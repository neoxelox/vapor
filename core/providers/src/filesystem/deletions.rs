//! The end of a compared deletion in a cloud folder on a disk.
//!
//! A compared deletion moves its file into an entry of its own in the
//! comparing area of the trash of the cloud folder
//! ([`super::comparing`]), compares what went with what the engine saw,
//! and puts a file that is not the one compared back. A put-back that
//! fails, or a stop in between, leaves the file in the comparing area,
//! where no listing and no reader of the trash shows it. So the deletion
//! leaves a record before the move ([`crate::deletion_checks`]), and a
//! changes poll ends the comparison of each record that is left. An
//! object that no listing shows, which the user said goes, leaves the
//! same kind of record, compared with what the question named. The
//! first poll of a run puts back each entry of an earlier run that no
//! record names.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use vapor_platform::fs_ops::FirstFailure;

use super::{
    FilesystemProvider, cloud_trash, cloud_trash_day, hex_of, holds_what_was_seen,
    is_what_was_seen, marker_identity, taken_root::TakenRoot, unlisted_object,
};
use crate::deletion_checks::{self, DeletionRecord, OpenCheck};
use crate::{DeleteOutcome, ProviderError, RemoteEntry, RemoteEntryKind, RemotePath};

/// Why the record of a deletion in another cloud folder than the one of
/// now ends. The engine looks into the folder that the profile left, when
/// it knows its path, and one line names each object that goes back.
const IN_ANOTHER_FOLDER: &str = "the profile syncs another cloud folder now; when a line says that Vapor put the object back, nothing is left to do";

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

/// One record of each kind that this provider stores, with every field
/// set, as a test of the records of two providers needs them.
#[cfg(test)]
pub(crate) fn records_of_each_kind(root: &Path, noted_at_ms: u64) -> Vec<String> {
    let root = root.display().to_string();
    [
        DiskDeletion::DeletionCheck(TakenOut {
            root: root.clone(),
            root_id: Some("root-identity".to_string()),
            path: "/docs/a.txt".to_string(),
            place: Some("comparing/1/a.txt".to_string()),
            size: 5,
            modified_s: 1_700_000_000,
            modified_ns: 1,
            keep: true,
            noted_at_ms,
        }),
        DiskDeletion::UnlistedCheck(TakenUnlisted {
            root,
            root_id: Some("root-identity".to_string()),
            folder: "/docs".to_string(),
            name: hex_of(b"b.txt"),
            place: Some("comparing/2".to_string()),
            directory: false,
            size: Some(5),
            modified_at_ms: 1_700_000_000_000,
            keep: true,
            noted_at_ms,
            path: "/docs/b.txt".to_string(),
        }),
    ]
    .iter()
    .map(|record| serde_json::to_string(record).expect("a record serializes"))
    .collect()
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

    /// Whether the trash keeps what the deletion removes.
    fn keeps(&self) -> bool {
        match self {
            Self::DeletionCheck(taken) => taken.keep,
            Self::UnlistedCheck(taken) => taken.keep,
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
            tag_is_of_a_move: false,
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
        cloud: &TakenRoot,
        taken: &Path,
        resolved: &Path,
        when: When,
    ) -> io::Result<DeleteOutcome> {
        let open = cloud.open()?;
        if let Some(folder) = resolved.parent() {
            // The folder can be gone by now: it held this one file.
            open.make_folders(folder)?;
        }
        match open.rename_to_a_free_name(taken, resolved) {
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
                let kept_at = super::keep_replaced_version(
                    taken,
                    resolved,
                    self.caps.as_ref(),
                    |from, to| open.rename_to_a_free_name(from, to),
                )?;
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

    /// Ends the comparison of each deletion whose end was lost, up to
    /// the budget of one poll, in the cloud root `cloud` that the poll
    /// read. A changes poll calls it, on a worker.
    pub(super) fn settle_deletion_checks(&self, cloud: &TakenRoot) {
        // The answer of a call on a volume is not lost, so none lands later.
        deletion_checks::settle(&self.deletions, |record| {
            self.end_a_lost_comparison(record, cloud)
                .map(|()| deletion_checks::Look::Ended)
        });
    }

    /// Puts back each entry that an earlier run of this install and
    /// profile left in its folder of the comparing area of `root`, and
    /// that no open record names: a stop came between the move and the
    /// end of its deletion, and nothing tells what was compared. An
    /// entry of a provider that still lives in this process stays. Keeping
    /// the object wins. It goes back to its path and replaces nothing;
    /// where the path is taken, it lands next to it, as a restore names
    /// it. It comes back with no op-id, as a file that is new in the
    /// cloud. The first changes poll of the provider calls it, on a
    /// worker, while the provider holds the root it took; the folders of
    /// other installs and other profiles are never read. The error is of
    /// an entry that could not go back, which waits there, or it says
    /// that the root is away: then nothing ran, and the sweep is still
    /// due. `comes_again` says of an error that this run sweeps the
    /// folder again for it: then no line is written for each try.
    /// `after_this_one` says what a line tells the user to expect.
    pub(super) fn sweep_comparing(
        &self,
        root: &Path,
        comes_again: impl Fn(&io::Error) -> bool,
        after_this_one: NextSweep,
    ) -> io::Result<()> {
        if !self.holds_the_root_it_took(root) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the cloud folder is away",
            ));
        }
        if !self.comparing.sweep_is_due() {
            return Ok(());
        }
        let entries = match self.comparing.entries_of_earlier_runs(root) {
            Ok(entries) => entries,
            Err(error) => {
                if !comes_again(&error) {
                    crate::logging::warning(
                        match after_this_one {
                            NextSweep::AtTheNextStart => {
                                "Could not read the comparing area of the cloud trash; what a stop left there stays until the profile starts again, and for good when the profile was removed"
                            }
                            NextSweep::Never => {
                                "Could not read the comparing area of the cloud trash; what a stop left there stays, and Vapor does not look there again"
                            }
                        },
                        &[
                            ("folder", self.comparing.folder(root).display().to_string()),
                            ("error", error.to_string()),
                        ],
                    );
                }
                return Err(error);
            }
        };
        let mut failed = Vec::new();
        let day = cloud_trash_day(SystemTime::now());
        let cloud = self.taken_root(root);
        for entry in entries {
            if self.an_open_record_names(root, &entry) {
                continue;
            }
            let mut moved = Vec::new();
            let result = super::comparing::put_back_into(&cloud, &entry, root, &day, &mut moved)
                .and_then(|()| vapor_platform::fs_ops::remove_empty_folder(&entry))
                .map(|()| self.comparing.remove_empty_folders(root, &entry));
            for path in &moved {
                self.remove_tags_under(path);
                crate::logging::info(
                    "Put back a cloud object that a deletion took out to compare: a stop ended the deletion, and no record of it is left",
                    &[("path", path.display().to_string())],
                );
            }
            if let Err(error) = result {
                failed.push((entry, error));
            }
        }
        let (swept, stay) = end_of_a_sweep(failed, comes_again);
        for (entry, error) in stay {
            crate::logging::warning(
                match after_this_one {
                    NextSweep::AtTheNextStart => {
                        "Could not put back a cloud object that a stopped deletion left in the comparing area of the cloud trash; it stays there until the profile starts again, and for good when the profile was removed"
                    }
                    NextSweep::Never => {
                        "Could not put back a cloud object that a stopped deletion left in the comparing area of the cloud trash; it stays there, and Vapor does not look there again: move it out by hand"
                    }
                },
                &[
                    ("path", object_in(&entry).display().to_string()),
                    ("entry", entry.display().to_string()),
                    ("error", error),
                ],
            );
        }
        swept
    }

    /// Whether an open record of a deletion in `root` has its object in
    /// `entry`. A record that did not note its place names no entry: its
    /// object goes back with the sweep.
    fn an_open_record_names(&self, root: &Path, entry: &Path) -> bool {
        let checks = deletion_checks::lock(&self.deletions);
        checks
            .records()
            .filter(|record| self.is_of_the_root(record, root))
            .filter_map(|record| record.place())
            .filter_map(|place| self.comparing.entry_of(root, &root.join(place)))
            .any(|(named, _)| named == entry)
    }

    /// Removes the op-id of each file at or under `path`. A link is not
    /// followed.
    fn remove_tags_under(&self, path: &Path) {
        let mut paths = vec![path.to_path_buf()];
        while let Some(current) = paths.pop() {
            match fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.is_dir() => paths.extend(
                    fs::read_dir(&current)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|child| child.path()),
                ),
                Ok(metadata) if metadata.is_file() => {
                    let _ = self.tags.remove(&current);
                }
                _ => {}
            }
        }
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
        cloud: &TakenRoot,
    ) -> Result<(), ProviderError> {
        let root = cloud.path();
        let taken_out = match record {
            DiskDeletion::DeletionCheck(taken_out) => taken_out,
            DiskDeletion::UnlistedCheck(taken) => {
                return self.end_a_lost_removal(record, taken, cloud);
            }
        };
        if !self.is_of_the_root(record, root) {
            deletion_checks::log_left_in_the_trash(record.path(), IN_ANOTHER_FOLDER);
            return Ok(());
        }
        let Some(place) = &taken_out.place else {
            log_left_to_the_sweep(&taken_out.path);
            return Ok(());
        };
        let taken = root.join(place);
        let Some((_, relative)) = self.comparing.entry_of(root, &taken) else {
            deletion_checks::log_left_in_the_trash(
                &taken_out.path,
                "its file is not in the comparing area of this profile",
            );
            return Ok(());
        };
        let failed = |error: io::Error| lost_end_error(root, &taken_out.path, &error);
        let path = RemotePath::new(&taken_out.path).map_err(|error| {
            ProviderError::permanent(format!("{} is no sync path: {error}", taken_out.path))
        })?;
        let seen = taken_out.seen(&path);
        match fs::symlink_metadata(&taken) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return end_with_no_entry(root, record, &relative, |place| {
                    is_what_was_seen(cloud, place, &seen)
                });
            }
            Err(error) => return Err(failed(error)),
            Ok(_) => {}
        }
        if holds_what_was_seen(cloud, &taken, &seen) {
            return self
                .end_as_seen(cloud, &taken, &relative, taken_out.keep)
                .map_err(failed);
        }
        let resolved = self.resolve_under(&path, root)?;
        self.put_back(cloud, &taken, &resolved, When::AfterALostEnd)
            .map_err(failed)?;
        self.comparing.remove_empty_folders(root, &taken);
        Ok(())
    }

    /// The end of a lost comparison for `taken`, an object that no
    /// listing shows: it stays in the trash when it is what the
    /// question named, and else goes back to its name.
    fn end_a_lost_removal(
        &self,
        record: &DiskDeletion,
        taken: &TakenUnlisted,
        cloud: &TakenRoot,
    ) -> Result<(), ProviderError> {
        let root = cloud.path();
        if !self.is_of_the_root(record, root) {
            deletion_checks::log_left_in_the_trash(record.path(), IN_ANOTHER_FOLDER);
            return Ok(());
        }
        let Some(place) = &taken.place else {
            log_left_to_the_sweep(&taken.path);
            return Ok(());
        };
        let holder = root.join(place);
        let Some((_, folder_there)) = self.comparing.entry_of(root, &holder) else {
            deletion_checks::log_left_in_the_trash(
                &taken.path,
                "its object is not in the comparing area of this profile",
            );
            return Ok(());
        };
        let failed = |error: io::Error| lost_end_error(root, &taken.path, &error);
        let in_the_trash = match named_in(&holder, &taken.name) {
            Ok(Some(in_the_trash)) => in_the_trash,
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(failed(error)),
            _ => {
                return end_with_no_entry(root, record, &folder_there, |folder| {
                    match named_in(folder, &taken.name)? {
                        Some(place) => is_the_one_named(&place, taken),
                        None => Ok(false),
                    }
                });
            }
        };
        let name = in_the_trash.file_name().unwrap_or_default();
        if is_the_one_named(&in_the_trash, taken).map_err(failed)? {
            let Some((_, relative)) = self.comparing.entry_of(root, &in_the_trash) else {
                return Ok(());
            };
            return self
                .end_as_seen(cloud, &in_the_trash, &relative, taken.keep)
                .map_err(failed);
        }
        let folder = RemotePath::new(&taken.folder).map_err(|error| {
            ProviderError::permanent(format!("{} is no sync path: {error}", taken.folder))
        })?;
        let resolved = self.resolve_under(&folder, root)?.join(name);
        self.put_back(cloud, &in_the_trash, &resolved, When::AfterALostEnd)
            .map_err(failed)?;
        self.comparing.remove_empty_folders(root, &in_the_trash);
        Ok(())
    }
}

/// When a folder is swept again, for the line about what stays there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NextSweep {
    /// At the next start of the profile, which an ended profile never has.
    AtTheNextStart,
    /// Never: the last look into a folder that a profile left.
    Never,
}

/// The object that `entry` of the comparing area holds, by its path in the
/// cloud folder: the way down to the first folder that holds not just one.
/// A link is an object, and nothing behind it is looked at.
fn object_in(entry: &Path) -> PathBuf {
    let is_a_folder = |path: &Path| fs::symlink_metadata(path).is_ok_and(|there| there.is_dir());
    let mut at = entry.to_path_buf();
    while is_a_folder(&at) {
        let mut children = fs::read_dir(&at).into_iter().flatten().flatten();
        let (Some(only), None) = (children.next(), children.next()) else {
            break;
        };
        at = only.path();
    }
    at.strip_prefix(entry).unwrap_or(&at).to_path_buf()
}

/// A cloud folder that no run of a profile syncs any more, with what
/// stopped deletions of the profile took out there to compare.
pub struct LeftFolder {
    provider: FilesystemProvider,
    root: std::path::PathBuf,
}

impl LeftFolder {
    /// Takes the folder at `cloud_root` when its marker holds `identity`.
    /// It makes no folder at that path and no marker. The error is
    /// `NotFound` when no folder is there, or another one, and it is
    /// permanent when another try of this process would come to the same.
    pub fn take(profile_id: &str, cloud_root: &str, identity: &str) -> Result<Self, ProviderError> {
        Self::take_by(
            FilesystemProvider::for_profile(profile_id),
            cloud_root,
            identity,
        )
    }

    fn take_by(
        provider: FilesystemProvider,
        cloud_root: &str,
        identity: &str,
    ) -> Result<Self, ProviderError> {
        if !provider.comparing.install_is_stored() {
            return Err(ProviderError::permanent(
                "vapor.json holds no device id, which names the folder of this install there",
            ));
        }
        let found = crate::Provider::take_cloud_root(&provider, cloud_root, Some(identity))?;
        if found.as_deref() != Some(identity) {
            return Err(ProviderError::not_found(format!(
                "the folder at {cloud_root} is not the cloud folder that the profile synced"
            )));
        }
        let root = provider.canonical_root()?;
        Ok(Self { provider, root })
    }

    /// The path of the folder, with its links resolved.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Puts back what waits there, as
    /// [`FilesystemProvider::sweep_comparing`] does at a start, and
    /// returns whether nothing of the profile waits there any more: an
    /// entry of a provider that still lives in this process stays. A
    /// disk that leaves meanwhile reads as an empty area, so the answer
    /// counts only when the folder was there for the sweep and is there
    /// after the listing. An error that is not permanent asks for one
    /// more look in this run. `looks_again` says whether the caller has
    /// one: the removal of a profile looks one time.
    pub fn put_back(&self, looks_again: bool) -> Result<bool, ProviderError> {
        let Self { provider, root } = self;
        let is_empty = provider
            .sweep_comparing(
                root,
                |error| {
                    looks_again
                        && look_error(root, error).kind
                            != vapor_shared::ProviderErrorKind::Permanent
                },
                if looks_again {
                    NextSweep::AtTheNextStart
                } else {
                    NextSweep::Never
                },
            )
            .and_then(|()| provider.comparing.holds_no_entry(root));
        if !provider.holds_the_root_it_took(root) {
            return Err(went_away(root));
        }
        is_empty.map_err(|error| look_error(root, &error))
    }
}

/// What a sweep answers when the entries in `failed` could not go back,
/// and the entries that the log names. An error for which the sweep comes
/// again in this run wins: the entries that failed for good get their
/// line from the last sweep, one time.
fn end_of_a_sweep(
    mut failed: Vec<(PathBuf, io::Error)>,
    comes_again: impl Fn(&io::Error) -> bool,
) -> (io::Result<()>, Vec<(PathBuf, String)>) {
    if let Some(at) = failed.iter().position(|(_, error)| comes_again(error)) {
        return (Err(failed.swap_remove(at).1), Vec::new());
    }
    let stay = failed
        .iter()
        .map(|(entry, error)| (entry.clone(), error.to_string()))
        .collect();
    (failed.pop().map_or(Ok(()), |(_, error)| Err(error)), stay)
}

fn went_away(root: &Path) -> ProviderError {
    ProviderError::cloud_root_unavailable(format!(
        "the cloud folder at {} went away",
        root.display()
    ))
}

/// What a failed step of a look into the left folder at `root` means.
/// "Not found" is a folder that was away for a moment, and can be back.
fn look_error(root: &Path, error: &io::Error) -> ProviderError {
    match error.kind() {
        io::ErrorKind::NotFound => went_away(root),
        _ => step_error(root, error.to_string(), error),
    }
}

/// The one line for a record that did not note where its object went:
/// a stop came between the move and the note. The object is in an entry
/// that no record names, and the first poll of the run puts it back.
fn log_left_to_the_sweep(path: &str) {
    crate::logging::info(
        "Ended the comparison of a deletion that stopped before it noted where its object went; the object goes back to its path with what the stop left in the comparing area",
        &[("path", path.to_string())],
    );
}

/// Ends `record`, whose object is not in its entry of the comparing area any
/// more, with the one line that the trash gives a reason for. An error is a
/// cloud folder that is away, before the look or after it: an empty folder
/// at its mount point holds no trash either, and says nothing.
fn end_with_no_entry(
    root: &Path,
    record: &DiskDeletion,
    relative: &Path,
    is_the_one: impl Fn(&Path) -> io::Result<bool>,
) -> Result<(), ProviderError> {
    let the_root_is_there = || {
        if holds_the_trash_of_the_deletion(root, record.root().1)? {
            return Ok(());
        }
        Err(ProviderError::cloud_root_unavailable(format!(
            "the folder at {} is not the cloud folder of the deletion of {}; the comparison waits for it",
            root.display(),
            record.path()
        )))
    };
    the_root_is_there()?;
    let trash = TrashSays::of(root, relative, record, is_the_one);
    if trash != TrashSays::Ended {
        the_root_is_there()?;
    }
    log_gone_from_its_entry(root, record, trash);
    Ok(())
}

/// What the trash of a cloud folder says of an object that a deletion took
/// out, and that is not in its entry of the comparing area any more.
#[derive(Debug, PartialEq, Eq)]
enum TrashSays {
    /// It holds what the deletion compared, so the deletion had ended.
    /// Only the end of its record was not stored.
    Ended,
    HoldsNone,
    /// Nothing could be checked, for this reason.
    Unknown(String),
}

/// How far a clock may go back between the note of a deletion and the name
/// of its folder in the trash.
const A_CLOCK_THAT_WENT_BACK_MS: u64 = 60 * 60 * 1_000;

impl TrashSays {
    /// Looks where the trash of the cloud folder `root` can hold the object
    /// of `record`: at the path `relative` in each day since the deletion
    /// began, and in the folders of their own there. `is_the_one` says
    /// whether such a place holds it.
    fn of(
        root: &Path,
        relative: &Path,
        record: &DiskDeletion,
        is_the_one: impl Fn(&Path) -> io::Result<bool>,
    ) -> Self {
        if !record.keeps() {
            return Self::Unknown("the trash is off".to_string());
        }
        let trash = super::cloud_trash_root(root);
        if fs::symlink_metadata(&trash).is_ok_and(|metadata| !metadata.is_dir()) {
            return Self::Unknown(format!("{} is no folder", trash.display()));
        }
        let began = SystemTime::UNIX_EPOCH + Duration::from_millis(record.noted_at_ms());
        let first_day = cloud_trash_day(began);
        let mut unread = FirstFailure::default();
        for day in cloud_trash::days(&trash, &mut unread) {
            if day < first_day {
                continue;
            }
            let day = trash.join(day);
            // A folder from long before the deletion holds another one. On
            // a share each deletion has a folder of its own, so they are
            // many. A clock can go back a little in between.
            let own_folders = unread.entries(&day).into_iter().filter(|entry| {
                let name = entry.file_name();
                name.to_str()
                    .and_then(cloud_trash::own_folder_ms)
                    .is_some_and(|made_at| {
                        made_at.saturating_add(A_CLOCK_THAT_WENT_BACK_MS) >= record.noted_at_ms()
                    })
            });
            let own_folders: Vec<_> = own_folders.map(|entry| entry.path()).collect();
            for folder in std::iter::once(day).chain(own_folders) {
                let place = folder.join(relative);
                let found = match is_the_one(&place) {
                    // A file is where the path has a folder.
                    Err(error) if error.kind() == io::ErrorKind::NotADirectory => Ok(false),
                    found => found,
                };
                if unread.note(&place, found) == Some(true) {
                    return Self::Ended;
                }
            }
        }
        unread.into_text().map_or(Self::HoldsNone, Self::Unknown)
    }
}

/// The one line for a record whose object is not in its entry of the
/// comparing area any more. A WARNING says whether the path of the object
/// in the cloud folder `root` holds one now: an earlier sweep can have put
/// it back.
fn log_gone_from_its_entry(root: &Path, record: &DiskDeletion, trash: TrashSays) {
    let path = ("path", record.path().to_string());
    let holds_an_object = fs::symlink_metadata(root.join(record.path())).is_ok();
    let holds_an_object = ("path_holds_an_object", holds_an_object.to_string());
    match trash {
        TrashSays::Ended => crate::logging::info(
            "A deletion had ended before the daemon stopped: what it compared is in the trash of the cloud folder",
            &[path],
        ),
        TrashSays::HoldsNone => crate::logging::warning(
            "The object that a stopped deletion took out is not in its entry of the comparing area any more: if its path holds no object and it was not the version that the deletion compared, that version is lost",
            &[path, holds_an_object],
        ),
        TrashSays::Unknown(reason) => crate::logging::warning(
            "Could not check whether a deletion had ended before the daemon stopped: the object that it took out is not in its entry of the comparing area any more",
            &[path, holds_an_object, ("reason", reason)],
        ),
    }
}

/// Whether the object at `place` is the one that the question of `taken`
/// named.
fn is_the_one_named(place: &Path, taken: &TakenUnlisted) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(place)?;
    let there = unlisted_object(place.file_name().unwrap_or_default(), &metadata);
    Ok(there.folder == taken.directory
        && there.size == taken.size
        && there.modified_at_ms == taken.modified_at_ms)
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

fn lost_end_error(root: &Path, path: &str, error: &io::Error) -> ProviderError {
    let message = format!("cannot end the comparison of the deletion of {path}: {error}");
    step_error(root, message, error)
}

/// What a failed step in the comparing area of `root` means. A cloud
/// folder that is not there, a full volume, a disk that does not answer
/// in time, and a folder that is busy spend no try of the check, and a
/// later try of the same run can pass.
fn step_error(root: &Path, message: String, error: &io::Error) -> ProviderError {
    if !root.is_dir() {
        return ProviderError::cloud_root_unavailable(message);
    }
    if crate::has_no_room(error) {
        ProviderError::storage_full(message)
    } else if super::ends_by_itself(error) {
        ProviderError::transient(message)
    } else {
        ProviderError::permanent(message)
    }
}

/// Whether the deletion of `record` was in the cloud folder at
/// `root`, whose root marker holds `identity`. One folder can have two
/// spellings when its name got other capitals: when the paths differ,
/// the identity decides.
fn is_of_the_root(record: &DiskDeletion, root: &Path, identity: Option<&str>) -> bool {
    let (recorded, root_id) = record.root();
    recorded == root.to_string_lossy() || root_id.is_some_and(|root_id| identity == Some(root_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::ListedCloudTrash;
    use crate::{FollowUpChange, Provider};

    struct Cloud {
        _dir: tempfile::TempDir,
        root: PathBuf,
        /// The identity in the root marker of the cloud folder.
        identity: String,
        provider: FilesystemProvider,
        keep: bool,
    }

    /// The cloud folder, open for one step of `provider`.
    fn open(
        provider: &FilesystemProvider,
        cloud: &Cloud,
    ) -> crate::filesystem::taken_root::OpenRoot {
        provider.taken_root(&cloud.root).open().expect("open")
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
        let identity = crate::root_marker::adopt(&folder, "device-test", SystemTime::now())
            .expect("adopt")
            .root_id;
        let provider = provider_on(&folder);
        if keep {
            provider.set_deleted_retention(Some(Duration::from_secs(30 * 86_400)));
        }
        let root = vapor_shared::paths::canonicalize(&folder).expect("root");
        provider
            .take_cloud_root(&root.to_string_lossy(), Some(&identity))
            .expect("taken");
        Cloud {
            _dir: dir,
            root,
            identity,
            provider,
            keep,
        }
    }

    /// A new run of the install whose device id is `device_id`, for the
    /// profile `default` of `cloud`. `vapor.json` holds the id when
    /// `stored` is set.
    fn run_of(cloud: &Cloud, device_id: &str, stored: bool) -> FilesystemProvider {
        let provider = provider_on(&cloud.root).of_install(device_id, stored, "default");
        if cloud.keep {
            provider.set_deleted_retention(Some(Duration::from_secs(30 * 86_400)));
        }
        provider
            .take_cloud_root(&cloud.root.to_string_lossy(), Some(&cloud.identity))
            .expect("taken");
        provider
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

    /// Takes the file at `path` out into the comparing area as a compared
    /// deletion does, and stops before the comparison, as a daemon that
    /// stops there does. The answer is the record that it left.
    fn take_out_and_stop(cloud: &Cloud, path: &str, seen: &RemoteEntry) -> String {
        take_out_by(&cloud.provider, cloud, path, seen, true)
    }

    /// [`take_out_and_stop`] by `provider`. With `noted` unset the stop
    /// comes before the record notes where the file went.
    fn take_out_by(
        provider: &FilesystemProvider,
        cloud: &Cloud,
        path: &str,
        seen: &RemoteEntry,
        noted: bool,
    ) -> String {
        let mut check = provider
            .open_deletion_check(&cloud.root, &remote(path), seen, cloud.keep)
            .expect("open");
        let taken = provider
            .comparing
            .take_in(
                &open(provider, cloud),
                &cloud.root.join(path),
                Path::new(path),
            )
            .expect("taken out");
        if noted {
            FilesystemProvider::note_the_place(&mut check, &cloud.root, &taken);
        }
        drop(check);
        let mut records = records_left(provider);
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

    /// The files that the comparing area holds, by their content.
    fn in_the_comparing_area(cloud: &Cloud) -> Vec<Vec<u8>> {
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
        walk(
            &super::super::cloud_trash_root(&cloud.root)
                .join(vapor_shared::constants::provider::CLOUD_TRASH_COMPARING_DIRECTORY),
            &mut found,
        );
        found.sort();
        found
    }

    /// The files of the comparing area, by their path in the trash.
    fn in_the_comparing_area_by_id(cloud: &Cloud) -> Vec<String> {
        let trash = super::super::cloud_trash_root(&cloud.root);
        let mut folders =
            vec![trash.join(vapor_shared::constants::provider::CLOUD_TRASH_COMPARING_DIRECTORY)];
        let mut ids = Vec::new();
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                if entry.path().is_dir() {
                    folders.push(entry.path());
                } else {
                    let inside = entry
                        .path()
                        .strip_prefix(&trash)
                        .expect("in the trash")
                        .to_path_buf();
                    let names: Vec<String> = inside
                        .components()
                        .map(|name| name.as_os_str().to_string_lossy().into_owned())
                        .collect();
                    ids.push(names.join("/"));
                }
            }
        }
        ids
    }

    /// The paths that the files listed in the trash had in the cloud
    /// folder.
    fn listed_in_the_trash(cloud: &Cloud) -> Vec<String> {
        let mut paths: Vec<String> = ListedCloudTrash::list(&cloud.root, &cloud.identity)
            .expect("the trash")
            .entries()
            .into_iter()
            .map(|entry| entry.original_path.as_str().to_string())
            .collect();
        paths.sort();
        paths
    }

    /// The records that `provider` reported as finished.
    fn finished(provider: &FilesystemProvider) -> Vec<String> {
        let mut records: Vec<String> = provider
            .take_follow_up_changes()
            .into_iter()
            .filter_map(|change| match change {
                FollowUpChange::Finished(record) => Some(record),
                FollowUpChange::Started(_) => None,
            })
            .collect();
        records.sort();
        records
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
            .comparing
            .take_in(
                &open(&cloud.provider, cloud),
                &cloud.root.join(folder).join(name),
                &Path::new(folder).join(name),
            )
            .expect("taken out");
        FilesystemProvider::note_the_place(&mut check, &cloud.root, &taken);
        drop(check);
        let mut records = records_left(&cloud.provider);
        assert_eq!(records.len(), 1, "the removal leaves one record");
        records.remove(0)
    }

    /// A path that is too long for the trash stops the deletion at each
    /// try, and no try leaves a folder behind.
    #[test]
    fn a_deletion_with_no_place_in_the_trash_leaves_the_object_and_no_folder() {
        let cloud = cloud(true);
        write(&cloud, "a.txt", b"one", 1_000);
        let too_long = Path::new(&"n".repeat(300)).join("a.txt");

        cloud
            .provider
            .comparing
            .take_in(
                &open(&cloud.provider, &cloud),
                &cloud.root.join("a.txt"),
                &too_long,
            )
            .expect_err("no folder has a name of 300 bytes");

        assert_eq!(fs::read(cloud.root.join("a.txt")).expect("stays"), b"one");
        let folder = cloud.provider.comparing.folder(&cloud.root);
        assert!(!folder.exists(), "an empty entry stays");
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
            crate::logging::seen::take_warnings();
            assert_eq!(
                next.resume_follow_ups(vec![elsewhere.clone()]),
                Vec::<String>::new()
            );
            poll(&next);
            assert!(!cloud.root.join("a.txt").exists(), "{root_id:?}");
            assert_eq!(in_the_trash(&cloud), vec![b"two".to_vec()], "{root_id:?}");
            let warned = crate::logging::seen::take_warnings();
            assert!(
                warned.len() == 1 && warned[0].contains(IN_ANOTHER_FOLDER),
                "nothing proves that the object goes back: {warned:?}"
            );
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
        let record = take_out_and_stop(&cloud, "a.txt", &look);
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
        assert_eq!(
            next.resume_follow_ups(vec![respelled.clone()]),
            Vec::<String>::new()
        );
        poll(&next);

        assert_eq!(fs::read(cloud.root.join("a.txt")).expect("back"), b"two");
        assert_eq!(
            next.take_follow_up_changes(),
            vec![FollowUpChange::Finished(respelled)]
        );
    }

    #[test]
    fn a_purge_never_reaches_a_file_whose_comparison_did_not_end() {
        let cloud = cloud(true);
        cloud
            .provider
            .set_deleted_retention(Some(Duration::from_secs(86_400)));
        // More files than one poll ends.
        let names: Vec<String> = (0..=deletion_checks::PER_POLL)
            .map(|number| format!("f{number}.txt"))
            .collect();
        for name in &names {
            write(&cloud, name, b"one", 1_000);
            let look = seen(&cloud, name);
            write(&cloud, name, b"two", 2_000);
            take_out_and_stop(&cloud, name, &look);
        }

        // The first poll ends all the comparisons but one, whose file
        // is still in the comparing area. A purge three days later than
        // that reaches nothing there.
        poll(&cloud.provider);
        assert_eq!(in_the_comparing_area(&cloud), vec![b"two".to_vec()]);
        let later = SystemTime::now() + Duration::from_secs(3 * 86_400);
        assert_eq!(cloud.provider.purge_trash(later), 0);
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

        vapor_platform::fs_ops::remove_empty_folder(&cloud.root).expect("no folder");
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
        for kind in [io::ErrorKind::StorageFull, io::ErrorKind::QuotaExceeded] {
            assert_eq!(
                kind_of(root, kind),
                vapor_shared::ProviderErrorKind::StorageFull,
                "{kind:?}"
            );
        }
        for kind in [
            io::ErrorKind::Interrupted,
            io::ErrorKind::TimedOut,
            io::ErrorKind::WouldBlock,
            io::ErrorKind::ResourceBusy,
            io::ErrorKind::StaleNetworkFileHandle,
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
        // A disk that is mounted in the folder has the kind of a busy
        // folder, and it can stay there for good.
        let mounted = vapor_platform::fs_ops::on_another_volume(&root.join("disk"));
        assert_eq!(mounted.kind(), io::ErrorKind::ResourceBusy);
        assert_eq!(
            lost_end_error(root, "a.txt", &mounted).kind,
            vapor_shared::ProviderErrorKind::Permanent
        );
    }

    /// Two entries can fail in different ways, and their order is chance.
    #[test]
    fn a_sweep_comes_again_for_one_busy_entry_and_names_the_others_one_time() {
        let failed = |kinds: [io::ErrorKind; 2]| {
            let entries = ["1-a", "2-b"].map(PathBuf::from);
            entries
                .into_iter()
                .zip(kinds.map(io::Error::from))
                .collect::<Vec<_>>()
        };
        let is_busy = |error: &io::Error| error.kind() == io::ErrorKind::ResourceBusy;
        let (busy, refused) = (io::ErrorKind::ResourceBusy, io::ErrorKind::PermissionDenied);
        for kinds in [[busy, refused], [refused, busy]] {
            let (swept, stay) = end_of_a_sweep(failed(kinds), is_busy);
            assert_eq!(swept.expect_err("an entry stays").kind(), busy);
            assert!(stay.is_empty(), "the next sweep names it: {stay:?}");

            // With no sweep to come, each of them is named.
            let (swept, stay) = end_of_a_sweep(failed(kinds), |_| false);
            assert!(swept.is_err());
            assert_eq!(stay.len(), 2, "{stay:?}");
        }
        let (swept, stay) = end_of_a_sweep(failed([refused, refused]), is_busy);
        assert_eq!(swept.expect_err("both stay").kind(), refused);
        assert_eq!(stay.len(), 2, "{stay:?}");
        let (swept, stay) = end_of_a_sweep(Vec::new(), is_busy);
        assert!(swept.is_ok() && stay.is_empty());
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

    #[test]
    fn a_stop_between_the_take_and_the_end_ends_at_the_next_start() {
        let cloud = cloud(true);
        let first = run_of(&cloud, "device-a", true);
        write(&cloud, "same.txt", b"same", 1_000);
        let look_same = seen(&cloud, "same.txt");
        write(&cloud, "changed.txt", b"one", 1_000);
        let look_changed = seen(&cloud, "changed.txt");
        write(&cloud, "changed.txt", b"two", 2_000);
        let mut records = vec![
            take_out_by(&first, &cloud, "same.txt", &look_same, true),
            take_out_by(&first, &cloud, "changed.txt", &look_changed, true),
        ];
        records.sort();
        drop(first);
        assert!(!cloud.root.join("same.txt").exists());
        assert!(!cloud.root.join("changed.txt").exists());
        assert!(
            listed_in_the_trash(&cloud).is_empty(),
            "a compared file was listed"
        );

        let next = run_of(&cloud, "device-a", true);
        assert!(next.resume_follow_ups(records.clone()).is_empty());
        poll(&next);

        assert!(
            !cloud.root.join("same.txt").exists(),
            "the file that was compared came back"
        );
        assert_eq!(
            fs::read(cloud.root.join("changed.txt")).expect("back"),
            b"two"
        );
        assert_eq!(listed_in_the_trash(&cloud), vec!["same.txt"]);
        assert!(in_the_comparing_area(&cloud).is_empty());
        assert_eq!(finished(&next), records);
    }

    /// The records of a deletion reach the database with the next tick. A
    /// daemon that is killed after it moved the file that it compared into
    /// the trash, and before that tick, leaves the record open.
    #[test]
    fn a_stop_after_the_move_into_the_trash_is_no_lost_version() {
        // With another deleted file at its place in the day, the file gets
        // a folder of its own there.
        for its_place_is_taken in [false, true] {
            let cloud = cloud(true);
            fs::create_dir_all(cloud.root.join("docs")).expect("folder");
            let first = run_of(&cloud, "device-a", true);
            if its_place_is_taken {
                write(&cloud, "docs/a.txt", b"an earlier one", 500);
                let earlier = seen(&cloud, "docs/a.txt");
                let record = take_out_by(&first, &cloud, "docs/a.txt", &earlier, true);
                assert!(first.resume_follow_ups(vec![record]).is_empty());
                poll(&first);
            }
            write(&cloud, "docs/a.txt", b"one", 1_000);
            let look = seen(&cloud, "docs/a.txt");
            let record = take_out_by(&first, &cloud, "docs/a.txt", &look, true);
            assert!(first.resume_follow_ups(vec![record.clone()]).is_empty());
            poll(&first);
            assert!(in_the_comparing_area(&cloud).is_empty());
            drop(first);
            crate::logging::seen::take();
            crate::logging::seen::take_warnings();

            let next = run_of(&cloud, "device-a", true);
            assert!(next.resume_follow_ups(vec![record.clone()]).is_empty());
            poll(&next);
            assert_eq!(finished(&next), vec![record.clone()]);
            assert_eq!(crate::logging::seen::take_warnings(), [""; 0]);
            assert!(
                crate::logging::seen::take()
                    .iter()
                    .any(|line| line.starts_with("A deletion had ended before the daemon stopped")),
                "taken: {its_place_is_taken}"
            );
            assert!(in_the_trash(&cloud).contains(&b"one".to_vec()));
            drop(next);

            // Another version at that place is no proof.
            let trash = super::super::cloud_trash_root(&cloud.root);
            fs::remove_dir_all(&trash).expect("the trash is emptied");
            write(&cloud, "docs/a.txt", b"two", 2_000);
            let other = seen(&cloud, "docs/a.txt");
            let last = run_of(&cloud, "device-a", true);
            let newer = take_out_by(&last, &cloud, "docs/a.txt", &other, true);
            assert!(last.resume_follow_ups(vec![newer]).is_empty());
            poll(&last);
            assert_eq!(in_the_trash(&cloud), vec![b"two".to_vec()]);
            assert!(last.resume_follow_ups(vec![record]).is_empty());
            poll(&last);
            let warned = crate::logging::seen::take_warnings();
            assert_eq!(warned.len(), 1, "{warned:?}");
            assert!(warned[0].contains("that version is lost"), "{warned:?}");
        }
    }

    #[test]
    fn a_stopped_deletion_that_the_trash_cannot_prove_says_so() {
        let cloud = cloud(false);
        let first = run_of(&cloud, "device-a", true);
        write(&cloud, "a.txt", b"one", 1_000);
        let record = take_out_by(&first, &cloud, "a.txt", &seen(&cloud, "a.txt"), true);
        assert!(first.resume_follow_ups(vec![record.clone()]).is_empty());
        poll(&first);
        drop(first);
        crate::logging::seen::take_warnings();

        let next = run_of(&cloud, "device-a", true);
        assert!(next.resume_follow_ups(vec![record.clone()]).is_empty());
        poll(&next);
        assert_eq!(finished(&next), vec![record]);
        let warned = crate::logging::seen::take_warnings();
        assert_eq!(warned.len(), 1, "{warned:?}");
        assert!(warned[0].starts_with("Could not check"), "{warned:?}");
        assert!(warned[0].contains("the trash is off"), "{warned:?}");
    }

    /// The file is there, and only its content is closed to this user.
    #[cfg(unix)]
    #[test]
    fn a_file_in_the_trash_that_cannot_be_opened_is_not_called_lost() {
        use std::os::unix::fs::PermissionsExt;
        let cloud = cloud(true);
        let first = run_of(&cloud, "device-a", true);
        write(&cloud, "a.txt", b"one", 1_000);
        let record = take_out_by(&first, &cloud, "a.txt", &seen(&cloud, "a.txt"), true);
        assert!(first.resume_follow_ups(vec![record.clone()]).is_empty());
        poll(&first);
        drop(first);
        let day = cloud_trash_day(SystemTime::now());
        let in_the_day = super::super::cloud_trash_root(&cloud.root)
            .join(day)
            .join("a.txt");
        fs::set_permissions(&in_the_day, fs::Permissions::from_mode(0o000)).expect("closed");
        crate::logging::seen::take_warnings();

        let next = run_of(&cloud, "device-a", true);
        assert!(next.resume_follow_ups(vec![record]).is_empty());
        poll(&next);
        let warned = crate::logging::seen::take_warnings();
        assert_eq!(warned.len(), 1, "{warned:?}");
        assert!(warned[0].starts_with("Could not check"), "{warned:?}");
    }

    #[cfg(unix)]
    #[test]
    fn the_object_of_an_entry_is_never_behind_a_link() {
        let temp = tempfile::TempDir::new().expect("temp");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&outside).expect("outside");
        fs::write(outside.join("mine.txt"), b"mine").expect("a file of the user");
        let entry = temp.path().join("entry");
        fs::create_dir_all(entry.join("docs")).expect("entry");
        std::os::unix::fs::symlink(&outside, entry.join("docs/link")).expect("link");
        assert_eq!(object_in(&entry), Path::new("docs/link"));
        fs::write(entry.join("docs/b.txt"), b"b").expect("a second one");
        assert_eq!(object_in(&entry), Path::new("docs"));
    }

    /// The last look is the one time that a person hears of the file.
    #[cfg(unix)]
    #[test]
    fn the_last_look_into_a_left_folder_names_the_file_that_stays() {
        use std::os::unix::fs::PermissionsExt;
        let cloud = cloud(true);
        fs::create_dir_all(cloud.root.join("docs")).expect("folder");
        write(&cloud, "docs/a.txt", b"a", 1_000);
        let ending = run_of(&cloud, "device-a", true);
        take_out_by(
            &ending,
            &cloud,
            "docs/a.txt",
            &seen(&cloud, "docs/a.txt"),
            false,
        );
        drop(ending);
        let docs = cloud.root.join("docs");
        fs::set_permissions(&docs, fs::Permissions::from_mode(0o555)).expect("locked");

        for (looks_again, says) in [
            (true, "until the profile starts again"),
            (false, "does not look there again"),
        ] {
            crate::logging::seen::take_warnings();
            let provider = provider_on(&cloud.root).of_install("device-a", true, "default");
            let look =
                LeftFolder::take_by(provider, &cloud.root.to_string_lossy(), &cloud.identity)
                    .expect("taken")
                    .put_back(looks_again);
            assert!(look.is_err());
            let warned = crate::logging::seen::take_warnings();
            assert_eq!(warned.len(), 1, "{looks_again}: {warned:?}");
            assert!(warned[0].contains(says), "{warned:?}");
            assert!(warned[0].contains("path=docs/a.txt"), "{warned:?}");
        }
        fs::set_permissions(&docs, fs::Permissions::from_mode(0o755)).expect("open");
        assert_eq!(in_the_comparing_area(&cloud), vec![b"a".to_vec()]);
    }

    /// A folder of the trash that cannot be read is no proof that it does
    /// not hold the file. A look that finds the file needs no other one.
    #[test]
    fn a_part_of_the_trash_that_cannot_be_read_says_nothing() {
        let cloud = cloud(true);
        let look = |answers: &[(&str, io::Result<bool>)]| {
            let record: DiskDeletion =
                serde_json::from_str(&records_of_each_kind(&cloud.root, 0)[0]).expect("a record");
            let trash = super::super::cloud_trash_root(&cloud.root);
            for (day, _) in answers {
                fs::create_dir_all(trash.join(day)).expect("a day");
            }
            TrashSays::of(&cloud.root, Path::new("a.txt"), &record, |place| {
                let (_, answer) = answers
                    .iter()
                    .find(|(day, _)| place == trash.join(day).join("a.txt"))
                    .expect("a place of a day");
                answer
                    .as_ref()
                    .copied()
                    .map_err(|error| io::Error::from(error.kind()))
            })
        };
        let refused = || Err(io::Error::from(io::ErrorKind::PermissionDenied));
        let gone = || Err(io::Error::from(io::ErrorKind::NotFound));
        let days = ["2026-12-01", "2026-12-02"];
        assert_eq!(
            look(&[(days[0], gone()), (days[1], Ok(false))]),
            TrashSays::HoldsNone
        );
        assert!(matches!(
            look(&[(days[0], refused()), (days[1], gone())]),
            TrashSays::Unknown(reason) if reason.contains("2026-12-01")
        ));
        assert_eq!(
            look(&[(days[0], refused()), (days[1], Ok(true))]),
            TrashSays::Ended
        );

        // A folder of its own from long before the deletion holds another
        // one, and is not asked.
        let noted = 5_000 + A_CLOCK_THAT_WENT_BACK_MS;
        let record: DiskDeletion =
            serde_json::from_str(&records_of_each_kind(&cloud.root, noted)[0]).expect("a record");
        let trash = super::super::cloud_trash_root(&cloud.root);
        for own in ["~4999-0", "~5000-0"] {
            fs::create_dir_all(trash.join(days[1]).join(own)).expect("a folder of its own");
        }
        let asked = std::cell::RefCell::new(Vec::new());
        let relative = Path::new("a.txt");
        TrashSays::of(&cloud.root, relative, &record, |place| {
            asked.borrow_mut().push(place.to_path_buf());
            Ok(false)
        });
        assert_eq!(
            asked.into_inner(),
            [
                trash.join(days[0]).join(relative),
                trash.join(days[1]).join(relative),
                trash.join(days[1]).join("~5000-0").join(relative),
            ]
        );
    }

    #[test]
    fn an_object_that_a_stop_left_with_no_record_goes_back_at_the_first_poll() {
        let cloud = cloud(true);
        let first = run_of(&cloud, "device-a", true);
        fs::create_dir_all(cloud.root.join("docs")).expect("folder");
        write(&cloud, "a.txt", b"a", 1_000);
        write(&cloud, "docs/b.txt", b"old b", 1_000);
        cloud
            .provider
            .tag_store()
            .write_op_id(&cloud.root.join("docs/b.txt"), "op-of-the-last-upload")
            .expect("tag");
        // The record of `a.txt` never noted where the file went, and the
        // one of `docs/b.txt` went with a database that was set aside.
        let unnoted = take_out_by(&first, &cloud, "a.txt", &seen(&cloud, "a.txt"), false);
        take_out_by(
            &first,
            &cloud,
            "docs/b.txt",
            &seen(&cloud, "docs/b.txt"),
            true,
        );
        drop(first);
        // A new file took the path of `docs/b.txt` meanwhile.
        write(&cloud, "docs/b.txt", b"new b", 2_000);

        let next = run_of(&cloud, "device-a", true);
        assert!(next.resume_follow_ups(vec![unnoted.clone()]).is_empty());
        poll(&next);

        assert_eq!(fs::read(cloud.root.join("a.txt")).expect("back"), b"a");
        assert_eq!(
            fs::read(cloud.root.join("docs/b.txt")).expect("the new file"),
            b"new b"
        );
        let beside: Vec<PathBuf> = fs::read_dir(cloud.root.join("docs"))
            .expect("docs")
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("b~restored-") && name.ends_with(".txt"))
            })
            .collect();
        assert_eq!(beside.len(), 1, "{beside:?}");
        assert_eq!(fs::read(&beside[0]).expect("beside"), b"old b");
        assert_eq!(
            next.tag_store().read_op_id(&beside[0]),
            None,
            "an object that came back is nobody's upload"
        );
        assert!(in_the_comparing_area(&cloud).is_empty());
        assert_eq!(finished(&next), vec![unnoted]);
        // One sweep for each run.
        write(&cloud, "c.txt", b"c", 1_000);
        take_out_by(&next, &cloud, "c.txt", &seen(&cloud, "c.txt"), false);
        poll(&next);
        assert_eq!(in_the_comparing_area(&cloud), vec![b"c".to_vec()]);
    }

    #[test]
    fn the_sweep_leaves_an_object_that_an_open_record_names() {
        let cloud = cloud(true);
        let first = run_of(&cloud, "device-a", true);
        // More deletions than one poll ends, each of the file it saw.
        let names: Vec<String> = (0..=deletion_checks::PER_POLL)
            .map(|number| format!("f{number}.txt"))
            .collect();
        let mut records = Vec::new();
        for name in &names {
            write(&cloud, name, b"one", 1_000);
            let look = seen(&cloud, name);
            records.push(take_out_by(&first, &cloud, name, &look, true));
        }
        drop(first);

        let next = run_of(&cloud, "device-a", true);
        assert!(next.resume_follow_ups(records).is_empty());
        poll(&next);
        assert_eq!(in_the_comparing_area(&cloud), vec![b"one".to_vec()]);
        poll(&next);

        for name in &names {
            assert!(!cloud.root.join(name).exists(), "{name} came back");
        }
        assert_eq!(listed_in_the_trash(&cloud).len(), names.len());
        assert!(in_the_comparing_area(&cloud).is_empty());
    }

    /// One install has a comparison open in a cloud folder. Another
    /// install of the same profile on that folder sweeps, purges, takes
    /// room, empties, and restores, and none of them reaches the file of
    /// the comparison. The next run of the first install ends it.
    #[test]
    fn a_comparison_of_one_install_outlasts_what_another_does_in_the_trash() {
        for trigger in ["sweep", "purge", "take", "empty", "restore"] {
            let cloud = cloud(true);
            let first = run_of(&cloud, "device-a", true);
            write(&cloud, "a.txt", b"compared", 1_000);
            let record = take_out_by(&first, &cloud, "a.txt", &seen(&cloud, "a.txt"), true);
            drop(first);
            // A file of the other install in the day that the compared
            // file goes into at its end.
            let today = super::super::cloud_trash_day(SystemTime::now());
            let old = super::super::cloud_trash_root(&cloud.root)
                .join(&today)
                .join("old.bin");
            fs::create_dir_all(old.parent().expect("a folder")).expect("day");
            fs::write(&old, vec![1u8; 30_000]).expect("file");

            let other = run_of(&cloud, "device-b", true);
            match trigger {
                "sweep" => poll(&other),
                "purge" => {
                    other.set_deleted_retention(Some(Duration::from_secs(86_400)));
                    let later = SystemTime::now() + Duration::from_secs(3 * 86_400);
                    assert_eq!(other.purge_trash(later), 1);
                }
                "take" => {
                    let other = other.with_volume_space(std::sync::Arc::new(
                        vapor_platform::InMemoryVolumeSpace::new(
                            vapor_platform::VolumeSpaceReading {
                                available_bytes: 10_000,
                                capacity_bytes: 1_000_000,
                            },
                        ),
                    ));
                    // The reading stays the same, so the take ends short.
                    let _ = other.make_room_for(&cloud.root, 20_000, &remote("new.bin"));
                    assert_eq!(other.take_trash_gifts().len(), 1);
                }
                "empty" => {
                    let trash =
                        ListedCloudTrash::list(&cloud.root, &cloud.identity).expect("the trash");
                    assert_eq!(trash.empty(), 1);
                }
                _ => {
                    let trash =
                        ListedCloudTrash::list(&cloud.root, &cloud.identity).expect("the trash");
                    let compared = in_the_comparing_area_by_id(&cloud);
                    assert_eq!(compared.len(), 1);
                    for id in [format!("{today}/a.txt"), compared[0].clone()] {
                        let refused = trash.restore(&id).expect_err("no restore");
                        assert_eq!(
                            refused.kind,
                            vapor_shared::ProviderErrorKind::NotFound,
                            "{id}"
                        );
                    }
                    assert_eq!(
                        trash
                            .restore(&format!("{today}/old.bin"))
                            .expect("restored")
                            .as_str(),
                        "old.bin"
                    );
                }
            }
            assert_eq!(old.exists(), trigger == "sweep", "{trigger}");
            assert!(!cloud.root.join("a.txt").exists(), "{trigger}");
            assert_eq!(
                in_the_comparing_area(&cloud),
                vec![b"compared".to_vec()],
                "{trigger}"
            );

            let next = run_of(&cloud, "device-a", true);
            assert!(next.resume_follow_ups(vec![record.clone()]).is_empty());
            poll(&next);
            assert!(!cloud.root.join("a.txt").exists(), "{trigger}");
            assert!(
                listed_in_the_trash(&cloud).contains(&"a.txt".to_string()),
                "{trigger}"
            );
            assert!(in_the_comparing_area(&cloud).is_empty(), "{trigger}");
            assert_eq!(finished(&next), vec![record], "{trigger}");
        }
    }

    /// A record comes from the database of its profile, so it ends its
    /// entry in the folder of an earlier device id: the version that the
    /// deletion compared goes into a day of the trash.
    #[test]
    fn a_record_ends_its_entry_in_the_folder_of_an_earlier_device_id() {
        let cloud = cloud(true);
        let first = run_of(&cloud, "device-a", true);
        write(&cloud, "a.txt", b"a", 1_000);
        let record = take_out_by(&first, &cloud, "a.txt", &seen(&cloud, "a.txt"), true);
        drop(first);

        let next = run_of(&cloud, "device-b", true);
        assert!(next.resume_follow_ups(vec![record.clone()]).is_empty());
        poll(&next);

        assert!(!cloud.root.join("a.txt").exists());
        assert_eq!(listed_in_the_trash(&cloud), vec!["a.txt"]);
        assert!(in_the_comparing_area(&cloud).is_empty());
        assert_eq!(finished(&next), vec![record]);
    }

    /// The device id changed between two runs, and the object that the
    /// deletion took out is not the version that it compared: it goes
    /// back to its path from the folder of the earlier id.
    #[test]
    fn a_version_goes_back_to_its_path_after_the_device_id_changed() {
        let cloud = cloud(true);
        let first = run_of(&cloud, "device-a", true);
        write(&cloud, "a.txt", b"one", 1_000);
        let look = seen(&cloud, "a.txt");
        write(&cloud, "a.txt", b"two", 2_000);
        let record = take_out_by(&first, &cloud, "a.txt", &look, true);
        drop(first);

        let next = run_of(&cloud, "device-b", true);
        assert!(next.resume_follow_ups(vec![record.clone()]).is_empty());
        poll(&next);

        assert_eq!(fs::read(cloud.root.join("a.txt")).expect("back"), b"two");
        assert!(listed_in_the_trash(&cloud).is_empty());
        assert!(in_the_comparing_area(&cloud).is_empty());
        assert_eq!(finished(&next), vec![record]);
    }

    /// An install that could not store its device id has an id for each
    /// run. A record still ends its comparison at the next run, and an
    /// object that no record names stays where the stop left it.
    #[test]
    fn an_install_with_no_stored_id_ends_a_comparison_by_its_record() {
        let cloud = cloud(true);
        let first = run_of(&cloud, "random-first", false);
        write(&cloud, "same.txt", b"same", 1_000);
        let look_same = seen(&cloud, "same.txt");
        write(&cloud, "changed.txt", b"one", 1_000);
        let look_changed = seen(&cloud, "changed.txt");
        write(&cloud, "changed.txt", b"two", 2_000);
        write(&cloud, "left.txt", b"left", 1_000);
        let look_left = seen(&cloud, "left.txt");
        let mut records = vec![
            take_out_by(&first, &cloud, "same.txt", &look_same, true),
            take_out_by(&first, &cloud, "changed.txt", &look_changed, true),
            take_out_by(&first, &cloud, "left.txt", &look_left, false),
        ];
        records.sort();
        drop(first);

        let next = run_of(&cloud, "random-next", false);
        assert!(next.resume_follow_ups(records.clone()).is_empty());
        poll(&next);

        assert!(!cloud.root.join("same.txt").exists());
        assert_eq!(listed_in_the_trash(&cloud), vec!["same.txt"]);
        assert_eq!(
            fs::read(cloud.root.join("changed.txt")).expect("back"),
            b"two"
        );
        assert!(!cloud.root.join("left.txt").exists());
        assert_eq!(in_the_comparing_area(&cloud), vec![b"left".to_vec()]);
        assert_eq!(finished(&next), records);
    }

    /// A runtime of the profile that still ends has a provider that
    /// lives, and its deletion can still run: the sweep of the next
    /// provider leaves its entry, and a later start puts it back.
    #[test]
    fn the_sweep_leaves_an_entry_of_a_provider_that_still_lives() {
        let cloud = cloud(true);
        let ending = run_of(&cloud, "device-a", true);
        write(&cloud, "a.txt", b"a", 1_000);
        take_out_by(&ending, &cloud, "a.txt", &seen(&cloud, "a.txt"), false);

        let next = run_of(&cloud, "device-a", true);
        poll(&next);
        assert_eq!(in_the_comparing_area(&cloud), vec![b"a".to_vec()]);
        drop(ending);
        poll(&next);
        assert_eq!(
            in_the_comparing_area(&cloud),
            vec![b"a".to_vec()],
            "one sweep for each run"
        );

        let later = run_of(&cloud, "device-a", true);
        poll(&later);
        assert_eq!(fs::read(cloud.root.join("a.txt")).expect("back"), b"a");
        assert!(in_the_comparing_area(&cloud).is_empty());
    }

    /// A folder that the profile left, or the one of a removed profile,
    /// has no next run. A look there puts the object back, in the folder
    /// that carries the identity and in no other one.
    #[test]
    fn a_look_into_a_left_folder_puts_back_what_a_stopped_deletion_took_out() {
        let cloud = cloud(true);
        write(&cloud, "a.txt", b"a", 1_000);
        let ending = run_of(&cloud, "device-a", true);
        take_out_by(&ending, &cloud, "a.txt", &seen(&cloud, "a.txt"), false);
        let provider = |device_id_is_stored| {
            provider_on(&cloud.root).of_install("device-a", device_id_is_stored, "default")
        };
        let take_by = |provider, identity: &str| {
            LeftFolder::take_by(provider, &cloud.root.to_string_lossy(), identity)
        };
        let look = |identity: &str| take_by(provider(true), identity)?.put_back(true);

        assert!(
            !look(&cloud.identity).expect("a look"),
            "the deletion can still run"
        );
        drop(ending);
        // An id of one run finds no entry of an earlier one.
        let error = take_by(provider(false), &cloud.identity)
            .map(|_| ())
            .expect_err("no stored device id");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Permanent);
        let marker = cloud
            .root
            .join(vapor_shared::constants::provider::ROOT_MARKER_FILE_NAME);
        let marked = fs::read(&marker).expect("marker");
        let error = look("another-folder").expect_err("not the folder of the profile");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::NotFound);
        assert_eq!(fs::read(&marker).expect("marker"), marked);
        assert_eq!(in_the_comparing_area(&cloud), vec![b"a".to_vec()]);

        // Its folder there cannot be read: the caller hears of it.
        let folder = provider(true).comparing.folder(&cloud.root);
        let aside = cloud.root.join(".vapor").join("aside");
        fs::rename(&folder, &aside).expect("aside");
        fs::write(&folder, b"no folder").expect("a file in its place");
        let error = look(&cloud.identity).expect_err("the entry stays there");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Permanent);
        fs::remove_file(&folder).expect("the file");
        fs::rename(&aside, &folder).expect("back");

        // The disk is away: the look makes no folder at its path.
        let before_it_left = provider(true);
        let away = cloud.root.with_extension("away");
        fs::rename(&cloud.root, &away).expect("away");
        let error = take_by(before_it_left, &cloud.identity)
            .map(|_| ())
            .expect_err("no folder there");
        assert_eq!(error.kind, vapor_shared::ProviderErrorKind::NotFound);
        assert!(!cloud.root.exists());
        fs::rename(&away, &cloud.root).expect("back");

        // It leaves after the look took it, and another disk can come to
        // its path: neither says that nothing waits.
        let took_it = take_by(provider(true), &cloud.identity).expect("taken");
        fs::rename(&cloud.root, &away).expect("away");
        for another_disk in [false, true] {
            if another_disk {
                fs::create_dir(&cloud.root).expect("another disk");
            }
            let error = took_it.put_back(true).expect_err("it went away");
            assert_eq!(
                error.kind,
                vapor_shared::ProviderErrorKind::CloudRootUnavailable
            );
        }
        // A sweep of a disk that is away never reads as one that ran: the
        // disk can be back before the answer is checked.
        let error = took_it
            .provider
            .sweep_comparing(&took_it.root, |_| false, NextSweep::AtTheNextStart)
            .expect_err("nothing was swept");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        vapor_platform::fs_ops::remove_empty_folder(&cloud.root).expect("the other disk leaves");
        fs::rename(&away, &cloud.root).expect("back");
        assert_eq!(
            look_error(&cloud.root, &error).kind,
            vapor_shared::ProviderErrorKind::CloudRootUnavailable,
            "the disk is back, and the look has to come again"
        );

        assert!(took_it.put_back(true).expect("a look"));
        assert_eq!(fs::read(cloud.root.join("a.txt")).expect("back"), b"a");
        assert!(in_the_comparing_area(&cloud).is_empty());
    }
}
