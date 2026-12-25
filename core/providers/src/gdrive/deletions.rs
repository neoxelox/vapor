//! The end of a compared deletion in Google Drive.
//!
//! A compared deletion sends its object to the trash, and the answer
//! of that request is the object as it went: the comparison reads it,
//! and an object that is not the one compared comes back out of the
//! trash. A request whose answer does not come can still have landed,
//! so the deletion leaves a record before it sends the request
//! ([`crate::deletion_checks`]), and a changes poll reads the object
//! of each record that is left by its id. An object that no listing
//! shows, which the user said goes, leaves the same kind of record,
//! compared with what the question named.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::{
    API_BASE, FILE_FIELDS, FOLDER_MIME, GdFile, GdFileList, GoogleDriveProvider, OnTheWay,
    a_listing_shows, is_google_native_non_folder, is_the_named_object, is_the_object_seen,
    named_children_url, oauth, parse_rfc3339_millis, twins, unlisted_object,
};
use crate::deletion_checks::{self, DeletionRecord, Look, OpenCheck};
use crate::{DeleteOutcome, ProviderError, RemoteEntry, RemoteEntryKind, RemotePath, logging};

/// What the daemon stores for one compared deletion in Google Drive.
/// It holds ids, a path, a size, and a hash: no token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum DriveDeletion {
    DeletionCheck(Trashed),
    UnlistedCheck(TrashedUnlisted),
}

/// An object that no listing shows, which a `remove` answer sent to
/// the trash, and what the question named of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TrashedUnlisted {
    /// The cloud root the folder was in.
    root_id: String,
    /// The folder that held the object.
    folder_id: String,
    id: String,
    name: String,
    directory: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    modified_at_ms: u64,
    noted_at_ms: u64,
    /// The sync path of the folder and the name, for the log.
    path: String,
    #[serde(default, skip_serializing_if = "is_none_of_them")]
    earlier: u32,
}

impl TrashedUnlisted {
    /// The sync path of the folder that held the object.
    fn folder(&self) -> Result<RemotePath, ProviderError> {
        self.path
            .strip_suffix(&format!("/{}", self.name))
            .and_then(|folder| RemotePath::new(folder).ok())
            .ok_or_else(|| {
                ProviderError::permanent(format!(
                    "{} names no sync path of a folder that holds {}",
                    self.path, self.name
                ))
            })
    }

    fn named(&self) -> crate::UnlistedObject {
        crate::UnlistedObject {
            id: self.id.clone(),
            name: self.name.clone(),
            modified_at_ms: self.modified_at_ms,
            size: self.size,
            folder: self.directory,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Trashed {
    /// The cloud root the deletion was in.
    root_id: String,
    /// The object that the deletion sent to the trash.
    id: String,
    path: String,
    folder: bool,
    /// What the engine saw of a file.
    size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    md5: Option<String>,
    /// The folder that held the object at the look of the deletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder_id: Option<String>,
    /// The tag of the deletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    op_id: Option<String>,
    noted_at_ms: u64,
    #[serde(default, skip_serializing_if = "is_none_of_them")]
    earlier: u32,
}

fn is_none_of_them(earlier: &u32) -> bool {
    *earlier == 0
}

/// One record of each kind of a deletion that this provider stores,
/// with every field set.
#[cfg(test)]
pub(super) fn records_of_each_kind(noted_at_ms: u64) -> Vec<String> {
    [
        DriveDeletion::DeletionCheck(Trashed {
            root_id: "root-id".to_string(),
            id: "file-a".to_string(),
            path: "/docs/a.txt".to_string(),
            folder: false,
            size: 5,
            md5: Some("5d41402abc4b2a76b9719d911017c592".to_string()),
            folder_id: Some("folder-docs".to_string()),
            op_id: Some("op-1".to_string()),
            noted_at_ms,
            earlier: 1,
        }),
        DriveDeletion::UnlistedCheck(TrashedUnlisted {
            root_id: "root-id".to_string(),
            folder_id: "folder-docs".to_string(),
            id: "file-b".to_string(),
            name: "b.txt".to_string(),
            directory: false,
            size: Some(5),
            modified_at_ms: 1_700_000_000_000,
            noted_at_ms,
            path: "/docs/b.txt".to_string(),
            earlier: 1,
        }),
    ]
    .iter()
    .map(|record| serde_json::to_string(record).expect("a record serializes"))
    .collect()
}

impl DeletionRecord for DriveDeletion {
    fn object(&self) -> Option<&str> {
        match self {
            Self::DeletionCheck(trashed) => Some(&trashed.id),
            Self::UnlistedCheck(trashed) => Some(&trashed.id),
        }
    }

    fn path(&self) -> &str {
        match self {
            Self::DeletionCheck(trashed) => &trashed.path,
            Self::UnlistedCheck(trashed) => &trashed.path,
        }
    }

    fn noted_at_ms(&self) -> u64 {
        match self {
            Self::DeletionCheck(trashed) => trashed.noted_at_ms,
            Self::UnlistedCheck(trashed) => trashed.noted_at_ms,
        }
    }

    fn earlier(&self) -> u32 {
        match self {
            Self::DeletionCheck(trashed) => trashed.earlier,
            Self::UnlistedCheck(trashed) => trashed.earlier,
        }
    }

    fn set_earlier(&mut self, earlier: u32) {
        match self {
            Self::DeletionCheck(trashed) => trashed.earlier = earlier,
            Self::UnlistedCheck(trashed) => trashed.earlier = earlier,
        }
    }

    fn is_of_the_deletion_of(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::DeletionCheck(one), Self::DeletionCheck(other)) => {
                one.op_id.is_some() && one.op_id == other.op_id
            }
            _ => false,
        }
    }

    fn set_noted_at_ms(&mut self, noted_at_ms: u64) {
        match self {
            Self::DeletionCheck(trashed) => trashed.noted_at_ms = noted_at_ms,
            Self::UnlistedCheck(trashed) => trashed.noted_at_ms = noted_at_ms,
        }
    }
}

impl Trashed {
    /// The look of the engine that the deletion compares with.
    fn seen(&self, path: &RemotePath) -> RemoteEntry {
        RemoteEntry {
            path: path.clone(),
            kind: if self.folder {
                RemoteEntryKind::Directory
            } else {
                RemoteEntryKind::File
            },
            size_bytes: self.size,
            modified_at: SystemTime::UNIX_EPOCH,
            content_hash: self.md5.clone(),
            op_id: None,
            id: Some(self.id.clone()),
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

/// How a put-back ended.
enum PutBack {
    /// The object is out of the trash, under this name.
    Back(String),
    /// The object is gone for good.
    GoneForGood,
}

/// The names that a copy of a replaced version can get next to its
/// file, after the name of the file itself.
const COPY_NAMES: u64 = 8;

impl GoogleDriveProvider {
    /// Opens the check of the compared deletion `op_id` of `file` at `path`,
    /// before its request goes out.
    pub(super) fn open_deletion_check(
        &self,
        path: &RemotePath,
        file: &GdFile,
        op_id: &str,
        seen: &RemoteEntry,
    ) -> Result<OpenCheck<DriveDeletion>, ProviderError> {
        let folder_id = file.parents.first().map(String::as_str);
        let record = self.deletion_record(path, (&file.id, folder_id), op_id, seen)?;
        OpenCheck::begin(&self.deletions, record)
    }

    /// The daemon stopped while the deletion `op_id` of `seen` was out, maybe before
    /// it stored the record of its check.
    pub(super) fn check_a_deletion_after_a_stop(
        &self,
        seen: &RemoteEntry,
        op_id: &str,
    ) -> Result<(), ProviderError> {
        let Some(id) = seen.id.as_deref() else {
            return Ok(());
        };
        let folder_id = self.folder_that_the_engine_knows(&seen.path)?;
        let record = self.deletion_record(&seen.path, (id, folder_id.as_deref()), op_id, seen)?;
        deletion_checks::begin_after_a_stop(&self.deletions, record)
    }

    /// The id of the folder of `path`, from the ids that the engine gave back at the
    /// start. No request.
    pub(super) fn folder_that_the_engine_knows(
        &self,
        path: &RemotePath,
    ) -> Result<Option<String>, ProviderError> {
        let folder = folder_of(path);
        if folder.is_root() {
            return self.require_root_id().map(Some);
        }
        let id_by_path = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(id_by_path.get(folder.as_str()).cloned())
    }

    fn deletion_record(
        &self,
        path: &RemotePath,
        (id, folder_id): (&str, Option<&str>),
        op_id: &str,
        seen: &RemoteEntry,
    ) -> Result<DriveDeletion, ProviderError> {
        Ok(DriveDeletion::DeletionCheck(Trashed {
            root_id: self.require_root_id()?,
            id: id.to_string(),
            path: path.as_str().to_string(),
            folder: seen.kind == RemoteEntryKind::Directory,
            size: seen.size_bytes,
            md5: seen.content_hash.clone(),
            folder_id: folder_id.map(str::to_string),
            op_id: (!op_id.is_empty()).then(|| op_id.to_string()),
            noted_at_ms: super::epoch_millis_now(),
            earlier: 0,
        }))
    }

    /// Opens the check of the removal of `named`, an object that no
    /// listing shows in the folder `folder_id` at `folder`, before its
    /// request goes out.
    pub(super) fn open_unlisted_check(
        &self,
        folder: &RemotePath,
        folder_id: &str,
        named: &crate::UnlistedObject,
    ) -> Result<OpenCheck<DriveDeletion>, ProviderError> {
        let record = DriveDeletion::UnlistedCheck(TrashedUnlisted {
            root_id: self.require_root_id()?,
            folder_id: folder_id.to_string(),
            id: named.id.clone(),
            name: named.name.clone(),
            directory: named.folder,
            size: named.size,
            modified_at_ms: named.modified_at_ms,
            noted_at_ms: super::epoch_millis_now(),
            path: format!("{}/{}", folder.as_str(), named.name),
            earlier: 0,
        });
        OpenCheck::begin(&self.deletions, record)
    }

    /// Ends the comparison of a deletion: `gone` is the object as it
    /// went to the trash, and `seen` is what the engine saw. `folder_id` is the
    /// folder that held the object then, when that is known.
    ///
    /// The request goes by the id, so it also takes an object that got another name
    /// or another folder since the look: from another device, or by a move of this one
    /// that lands late. The path does not name that object, so it comes back where it
    /// is.
    pub(super) fn end_the_comparison(
        &self,
        path: &RemotePath,
        (seen, folder_id): (&RemoteEntry, Option<&str>),
        gone: &GdFile,
        when: When,
    ) -> Result<DeleteOutcome, ProviderError> {
        let is_at_its_place = path.file_name() == Some(gone.name.as_str())
            && folder_id.is_none_or(|folder_id| gone.parents.iter().any(|id| id == folder_id));
        if !is_at_its_place {
            self.take_out_where_it_is(&gone.id)?;
            logging::info(
                "Took an object back out of the trash of Google Drive: it got another name or folder after the look of the deletion",
                &[
                    ("path", path.as_str().to_string()),
                    ("name", gone.name.clone()),
                ],
            );
            return Ok(DeleteOutcome::NotAsSeen);
        }
        if gone.mime_type == FOLDER_MIME {
            // Drive takes a folder with everything in it. An entry
            // that came in after the listing of the deletion went with
            // it. When this listing fails, the folder stays in the
            // trash on the listing of a moment before: its way back
            // would bring back every entry that a deletion removed
            // from it.
            let went = self.went_with_the_folder(&gone.id)?;
            if went.is_empty() {
                return Ok(DeleteOutcome::Removed);
            }
            // An object that no listing shows came in too: no deletion
            // compared it, so it does not go with the folder either.
            if let Err(error) = self.move_out_of_the_folder_in_the_trash(path, &gone.id, &went) {
                // The entries have no other way out of the trash than
                // with the folder. Keeping them wins over the
                // deletions that come back with it.
                let back =
                    self.put_back_under_a_free_name(path.as_str(), &folder_of(path), gone)?;
                self.evict_path(path.as_str());
                if let PutBack::Back(name) = back {
                    logging::warning(
                        "Took a folder back out of the trash of Google Drive with every entry in it: an entry that no deletion compared could not move out of it",
                        &[
                            ("path", path.as_str().to_string()),
                            ("name", name),
                            ("error", error.to_string()),
                        ],
                    );
                } else {
                    deletion_checks::log_gone_for_good(path.as_str());
                }
                return Ok(DeleteOutcome::NotAsSeen);
            }
            logging::info(
                "Moved entries out of a folder in the trash of Google Drive: they came in after the deletion saw the folder empty",
                &[
                    ("path", path.as_str().to_string()),
                    ("entries", went.len().to_string()),
                ],
            );
            if went.iter().any(a_listing_shows) {
                return Ok(DeleteOutcome::NotAsSeen);
            }
            return Ok(DeleteOutcome::KeptFor(
                went.iter().map(unlisted_object).collect(),
            ));
        }
        if is_the_object_seen(&Self::entry_from_file(path, gone), seen) {
            return Ok(DeleteOutcome::Removed);
        }
        match self.put_back_under_a_free_name(path.as_str(), &folder_of(path), gone)? {
            PutBack::Back(name) => logging::info(
                match when {
                    When::InTheDeletion => {
                        "Took an object back out of the trash of Google Drive: it is not the object that the deletion compared"
                    }
                    When::AfterALostEnd => {
                        "Took an object back out of the trash of Google Drive after a deletion whose comparison did not end: it is not the object that the deletion compared"
                    }
                },
                &[("path", path.as_str().to_string()), ("name", name)],
            ),
            PutBack::GoneForGood => deletion_checks::log_gone_for_good(path.as_str()),
        }
        Ok(DeleteOutcome::NotAsSeen)
    }

    /// Takes `object`, which a deletion of `path` sent to the trash,
    /// back out of it, under its own name when that is free in its
    /// folder, and else under the name of a copy of a replaced version
    /// next to it. The new name goes in the request that takes the
    /// object out of the trash, so the folder never holds two objects
    /// under one name.
    ///
    /// Drive takes an object out of the trash into the folder it was
    /// in, also when that folder is in the trash now or outside the
    /// cloud folder, where no device sees it. The same request then
    /// moves the object into `folder`, the folder of `path` under the
    /// cloud root, made again when it is not there.
    fn put_back_under_a_free_name(
        &self,
        path: &str,
        folder: &RemotePath,
        object: &GdFile,
    ) -> Result<PutBack, ProviderError> {
        let root_id = self.require_root_id()?;
        let (folder, moved_from) = match object.parents.first() {
            Some(folder) if self.handle().folder_is_under_the_root(folder, &root_id)? => {
                (folder.clone(), None)
            }
            was_in => {
                let folder = self.folder_made_again(folder)?;
                // Taken back out of the trash since the read above.
                let moved_from = Some(was_in.cloned())
                    .filter(|was_in| was_in.as_deref() != Some(folder.as_str()));
                (folder, moved_from)
            }
        };
        let name = self.free_name(&folder, object, &object.name)?;
        let mut change = serde_json::json!({ "trashed": false });
        if name != object.name {
            change["name"] = serde_json::Value::String(name.clone());
        }
        let mut url = format!("{API_BASE}/files/{}?fields=id", object.id);
        // The object and the folder it goes into are not taken out
        // while the request that moves it runs.
        let _open = match &moved_from {
            Some(was_in) => {
                url.push_str(&format!("&addParents={}", oauth::url_encode(&folder)));
                if let Some(was_in) = was_in {
                    url.push_str(&format!("&removeParents={}", oauth::url_encode(was_in)));
                }
                Some(twins::OpenUpload::begin(
                    &self.twins,
                    Some(&object.id),
                    Some(&folder),
                )?)
            }
            None => None,
        };
        let back: Result<GdFile, ProviderError> = self.api_json("PATCH", url, Some(change));
        match back {
            Ok(_) => Ok(PutBack::Back(name)),
            // A move answers 404 also for a folder that it names.
            Err(error)
                if error.kind == vapor_shared::ProviderErrorKind::NotFound
                    && moved_from.is_some()
                    && self.object_is_there(&object.id)? =>
            {
                Err(ProviderError::permanent(format!(
                    "the move of {path} out of the trash names a folder that Drive does not find: {}",
                    error.message
                )))
            }
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                Ok(PutBack::GoneForGood)
            }
            Err(error) => Err(error),
        }
    }

    /// The id of the folder at `folder`, made again when it is not there.
    pub(super) fn folder_made_again(&self, folder: &RemotePath) -> Result<String, ProviderError> {
        // The cache can trust a folder on the way to the path
        // that went to the trash a moment ago.
        if let Some(top) = folder
            .as_str()
            .split('/')
            .next()
            .filter(|top| !top.is_empty())
        {
            self.evict_path(top);
        }
        // A file that has the name of a folder on the way would
        // take the object into a file, which Drive refuses at
        // each poll until the record ends.
        Ok(self.ensure_folders(folder, OnTheWay::FoldersOnly, None)?.0)
    }

    /// `wanted` when no other live object in `folder` has that name, and else the name of
    /// a copy of a replaced version next to it, for `object`.
    pub(super) fn free_name(
        &self,
        folder: &str,
        object: &GdFile,
        wanted: &str,
    ) -> Result<String, ProviderError> {
        let at_ms = object
            .modified_time
            .as_deref()
            .and_then(parse_rfc3339_millis)
            .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |age| age.as_millis() as u64);
        let copies = std::iter::once(None)
            .chain((2..=COPY_NAMES).map(Some))
            .map(|sequence| {
                vapor_shared::conflict::copy_name(
                    wanted,
                    vapor_shared::constants::conflict::REPLACED_VERSION,
                    at_ms,
                    sequence,
                )
            });
        for name in std::iter::once(wanted.to_string()).chain(copies) {
            let found: GdFileList =
                self.api_json("GET", named_children_url(folder, &name), None)?;
            let is_another = |file: &GdFile| {
                file.id != object.id
                    && file.name == name
                    && !is_google_native_non_folder(&file.mime_type)
            };
            if !found.files.iter().any(is_another) {
                return Ok(name);
            }
        }
        Err(ProviderError::permanent(
            "every name for an object that comes back out of the trash is taken",
        ))
    }

    /// Takes the object `id` out of the trash in the folder where it is: Vapor does not
    /// move an object that another act moved.
    fn take_out_where_it_is(&self, id: &str) -> Result<(), ProviderError> {
        let _: GdFile = self.api_json(
            "PATCH",
            format!("{API_BASE}/files/{id}?fields=id"),
            Some(serde_json::json!({ "trashed": false })),
        )?;
        Ok(())
    }

    /// Whether Drive still has the object `id`, in its trash or not.
    fn object_is_there(&self, id: &str) -> Result<bool, ProviderError> {
        let read: Result<GdFile, ProviderError> =
            self.api_json("GET", format!("{API_BASE}/files/{id}?fields=id"), None);
        match read {
            Ok(_) => Ok(true),
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Ends the comparison of each deletion whose end was lost, up to
    /// the budget of one poll. A changes poll calls it, on a worker.
    pub(super) fn settle_deletion_checks(&self) {
        deletion_checks::settle(&self.deletions, |record| self.end_a_lost_comparison(record));
    }

    /// Makes the check of each deletion due again whose object `is_named`
    /// knows. Whether one waited for that.
    pub(super) fn look_again_at_deletions(&self, is_named: impl Fn(&str) -> bool) -> bool {
        deletion_checks::look_again_at(&self.deletions, is_named)
    }

    fn end_a_lost_comparison(
        &self,
        record: &DriveDeletion,
    ) -> Result<Look<DriveDeletion>, ProviderError> {
        let trashed = match record {
            DriveDeletion::DeletionCheck(trashed) => trashed,
            DriveDeletion::UnlistedCheck(trashed) => return self.end_a_lost_removal(trashed),
        };
        if trashed.root_id != self.require_root_id()? {
            // The object is outside the cloud folder that the profile
            // syncs now, and Vapor writes nothing there.
            deletion_checks::log_left_in_the_trash(
                &trashed.path,
                "the profile syncs another cloud folder now",
            );
            return Ok(Look::Ended);
        }
        let url = format!(
            "{API_BASE}/files/{}?fields={FILE_FIELDS},explicitlyTrashed",
            trashed.id
        );
        let object: GdFile = match self.api_json("GET", url, None) {
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                deletion_checks::log_gone_for_good(&trashed.path);
                return Ok(Look::Ended);
            }
            object => object?,
        };
        // Out of the trash, or there only with a folder above it: the
        // request of the deletion did not land yet, or a person or another
        // device took the object back out.
        if !object.explicitly_trashed {
            return Ok(Look::CanStillLand);
        }
        let path = RemotePath::new(&trashed.path).map_err(|error| {
            ProviderError::permanent(format!("{} is no sync path: {error}", trashed.path))
        })?;
        // The path does not name an object in the trash, and the
        // way out of the trash looks it up.
        self.evict_path(path.as_str());
        let outcome = self.end_the_comparison(
            &path,
            (&trashed.seen(&path), trashed.folder_id.as_deref()),
            &object,
            When::AfterALostEnd,
        )?;
        // A poll has no way to ask the user. The folder is back at its
        // path with what no listing shows, and the next removal of it
        // asks.
        if let DeleteOutcome::KeptFor(objects) = &outcome {
            logging::warning(
                "A cloud folder whose deletion lost its answer stays with files that do not sync, and no question is asked; remove the folder again to be asked about them",
                &[
                    ("path", path.as_str().to_string()),
                    ("files", objects.len().to_string()),
                ],
            );
        }
        Ok(match outcome {
            DeleteOutcome::Removed => Look::Ended,
            DeleteOutcome::NotAsSeen | DeleteOutcome::KeptFor(_) => Look::CameBack,
        })
    }

    /// The end of a lost comparison for `trashed`, an object that no
    /// listing shows: it stays in the trash when it is what the
    /// question named, and else comes back out of it.
    fn end_a_lost_removal(
        &self,
        trashed: &TrashedUnlisted,
    ) -> Result<Look<DriveDeletion>, ProviderError> {
        if trashed.root_id != self.require_root_id()? {
            deletion_checks::log_left_in_the_trash(
                &trashed.path,
                "the profile syncs another cloud folder now",
            );
            return Ok(Look::Ended);
        }
        let url = format!(
            "{API_BASE}/files/{}?fields={FILE_FIELDS},explicitlyTrashed",
            trashed.id
        );
        let object: GdFile = match self.api_json("GET", url, None) {
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                deletion_checks::log_gone_for_good(&trashed.path);
                return Ok(Look::Ended);
            }
            object => object?,
        };
        // Out of the trash: the request did not land yet, or a person took
        // the object back out.
        if !object.explicitly_trashed {
            return Ok(Look::CanStillLand);
        }
        if is_the_named_object(
            &GdFile {
                trashed: false,
                ..object.clone()
            },
            &trashed.folder_id,
            &trashed.named(),
        ) {
            return Ok(Look::Ended);
        }
        // Another act moved it out of the folder that the question named
        // before the request, which goes by id, found it. It comes out of
        // the trash in the folder where it is now: Vapor does not move an
        // object that another act moved.
        if !object.parents.contains(&trashed.folder_id) {
            self.take_out_where_it_is(&trashed.id)?;
            logging::info(
                "Took an object back out of the trash of Google Drive after a removal whose comparison did not end: it left the folder that the question named, and it stays in its folder",
                &[("path", trashed.path.clone())],
            );
            return Ok(Look::CameBack);
        }
        // Back into its folder, or, when that folder is in the trash or
        // out of the cloud root now, into the folder of its path, as a
        // compared deletion puts an object back.
        match self.put_back_under_a_free_name(&trashed.path, &trashed.folder()?, &object)? {
            PutBack::Back(name) => {
                logging::info(
                    "Took an object back out of the trash of Google Drive after a removal whose comparison did not end: it is not the object that the question named",
                    &[("path", trashed.path.clone()), ("name", name)],
                );
                Ok(Look::CameBack)
            }
            PutBack::GoneForGood => {
                deletion_checks::log_gone_for_good(&trashed.path);
                Ok(Look::Ended)
            }
        }
    }
}

/// The folder of `path`: the cloud root for an entry at the top.
pub(super) fn folder_of(path: &RemotePath) -> RemotePath {
    path.parent().unwrap_or_else(RemotePath::root)
}
