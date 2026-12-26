//! The cloud side of a scenario: "the other device".
//!
//! A scenario of the `filesystem` provider writes into the cloud folder
//! with `std::fs`, because that folder is a directory. A cloud that is
//! a service has no directory, so the harness acts on it the way
//! another device does: through the provider crate. [`CloudSide`] takes
//! any [`Provider`], which keeps it free of what one backend needs, and
//! lets Tier 1 test it against the `filesystem` provider with no
//! network.
//!
//! Every write carries an op-id of a device id that no daemon under
//! test has, so a daemon never takes a change of the cloud side for an
//! echo of its own write.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use vapor_providers::{
    DeleteOutcome, DownloadRequest, HashAlgorithm, PlannedHash, Provider, ProviderError,
    RemoteEntry, RemoteEntryKind, RemotePath, RemotePrecondition, RemovalLook, TransferStep,
    UploadRequest,
};
use vapor_shared::ProviderErrorKind;

use crate::{Failure, ensure};

/// How often a call of the cloud side is tried when the cloud says
/// that it is busy, and how long it waits between two tries. A real
/// device tries again too; a scenario must not fail on one slow answer.
pub(crate) const BUSY_TRIES: u32 = 4;
pub(crate) const BUSY_PAUSE: Duration = Duration::from_secs(3);

/// One file of the cloud folder, as a listing reports it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CloudFile {
    pub size: u64,
    /// In the algorithm of the provider ([`CloudSide::hash_algorithm`]).
    pub hash: Option<String>,
    /// The id that the backend has for the object, when it has ids.
    pub id: Option<String>,
    /// When the content last changed in the cloud. An upload changes
    /// it, also one of the same bytes; a move of a folder above the
    /// file does not.
    pub modified: std::time::SystemTime,
}

/// Everything under the cloud folder.
#[derive(Clone, Debug, Default)]
pub struct CloudListing {
    /// Files by their path under the cloud folder.
    pub files: BTreeMap<String, CloudFile>,
    /// Folders by their path, each with its id when the backend has ids.
    pub folders: BTreeMap<String, Option<String>>,
    /// Names that the provider reports as not syncable, with the
    /// reason: two files with one name in one folder, a name that no
    /// path can hold.
    pub unsyncable: Vec<String>,
}

/// The calls that a cloud side gave up because the cloud said that it
/// was busy at every try.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GiveUps {
    pub busy: u64,
    /// Those of them where a try may have landed with its answer lost
    /// (a time-out, a failure of the server). A change that such a call
    /// made, or did not make, is not known.
    pub maybe_landed: u64,
}

pub struct CloudSide {
    provider: Box<dyn Provider>,
    /// A folder of the sandbox for the bytes on their way up or down.
    scratch: PathBuf,
    device_id: String,
    next_op: AtomicU64,
    gave_up_busy: AtomicU64,
    gave_up_maybe_landed: AtomicU64,
}

impl CloudSide {
    /// `provider` is rooted at the cloud folder of the scenario
    /// already. `device_id` names the other device in every op-id.
    pub fn new(provider: Box<dyn Provider>, device_id: &str, scratch: &Path) -> Self {
        Self {
            provider,
            scratch: scratch.to_path_buf(),
            device_id: device_id.to_string(),
            next_op: AtomicU64::new(1),
            gave_up_busy: AtomicU64::new(0),
            gave_up_maybe_landed: AtomicU64::new(0),
        }
    }

    /// The calls given up so far because the cloud was busy.
    pub fn give_ups(&self) -> GiveUps {
        GiveUps {
            busy: self.gave_up_busy.load(Ordering::Relaxed),
            maybe_landed: self.gave_up_maybe_landed.load(Ordering::Relaxed),
        }
    }

    pub fn hash_algorithm(&self) -> HashAlgorithm {
        self.provider.content_hash_algorithm()
    }

    fn op_id(&self) -> String {
        format!(
            "{}-other-op{}",
            self.device_id,
            self.next_op.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn path(raw: &str) -> Result<RemotePath, Failure> {
        RemotePath::new(raw)
            .map_err(|error| Failure::new(format!("{raw:?} is no path in the cloud: {error}")))
    }

    fn scratch_file(&self, purpose: &str) -> Result<PathBuf, Failure> {
        fs::create_dir_all(&self.scratch)?;
        Ok(self.scratch.join(format!(
            "{purpose}-{}",
            self.next_op.fetch_add(1, Ordering::Relaxed)
        )))
    }

    /// Makes a file, or gives a file that is there new content. The
    /// folders above it are made as a device makes them. No guard: the
    /// other device writes what it has.
    pub fn write(&self, path: &str, bytes: &[u8]) -> Result<(), Failure> {
        let remote_path = Self::path(path)?;
        let source = self.scratch_file("up")?;
        fs::write(&source, bytes)?;
        // A provider lands only bytes with the hash that the request
        // names, so the write names the hash of what it sends.
        let hash =
            vapor_providers::filesystem::hash_hex_of_file_with(&source, self.hash_algorithm())?;
        let planned_hash = PlannedHash::new(hash.clone())
            .ok_or_else(|| Failure::new(format!("{hash:?} is no hash of a file")))?;
        let outcome = self.patiently(&format!("write {path} in the cloud"), |answer_lost| {
            // A second upload of a new file can make a second file of
            // that name, so a write that landed is not made again.
            if answer_lost
                && self
                    .provider
                    .stat(&remote_path)?
                    .is_some_and(|entry| entry.content_hash.as_deref() == Some(hash.as_str()))
            {
                return Ok(());
            }
            let mut session = self.provider.begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash.clone(),
                local_source: source.clone(),
                remote_path: remote_path.clone(),
                op_id: self.op_id(),
                precondition: RemotePrecondition::None,
            })?;
            loop {
                let budget = session.step_bytes();
                if let TransferStep::Completed(_) = session.step(budget)? {
                    return Ok(());
                }
            }
        });
        let _ = fs::remove_file(&source);
        outcome
    }

    /// The content of a file, or `None` when the cloud has none there.
    pub fn read(&self, path: &str) -> Result<Option<Vec<u8>>, Failure> {
        let remote_path = Self::path(path)?;
        let destination = self.scratch_file("down")?;
        let fetched = self.patiently(&format!("read {path} from the cloud"), |_| {
            let mut session = match self.provider.begin_download(DownloadRequest {
                remote_path: remote_path.clone(),
                destination: destination.clone(),
            }) {
                Ok(session) => session,
                Err(error) if error.kind == ProviderErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(error),
            };
            loop {
                let budget = session.step_bytes();
                match session.step(budget) {
                    Ok(TransferStep::Completed(_)) => return Ok(true),
                    Ok(TransferStep::Progressed { .. }) => {}
                    Err(error) if error.kind == ProviderErrorKind::NotFound => return Ok(false),
                    Err(error) => return Err(error),
                }
            }
        });
        let bytes = match fetched {
            Ok(true) => fs::read(&destination).map(Some).map_err(Failure::from),
            Ok(false) => Ok(None),
            Err(error) => Err(error),
        };
        let _ = fs::remove_file(&destination);
        bytes
    }

    /// Removes a file or a folder with everything in it, the way the
    /// provider removes: into the trash of the cloud where it has one.
    pub fn remove(&self, path: &str) -> Result<(), Failure> {
        let remote_path = Self::path(path)?;
        let outcome = self.patiently(&format!("remove {path} in the cloud"), |answer_lost| {
            match self.provider.delete(&remote_path, &self.op_id(), None) {
                // The removal that lost its answer had landed.
                Err(error) if answer_lost && error.kind == ProviderErrorKind::NotFound => {
                    Ok(DeleteOutcome::Removed)
                }
                other => other,
            }
        })?;
        match outcome {
            DeleteOutcome::Removed => Ok(()),
            DeleteOutcome::NotAsSeen => Err(Failure::new(format!(
                "could not remove {path} in the cloud: the folder holds something, and this \
                 provider removes no folder with what it holds"
            ))),
            DeleteOutcome::KeptFor(objects) => Err(Failure::new(format!(
                "could not remove {path} in the cloud: the provider kept it for {} objects \
                 that no listing shows",
                objects.len()
            ))),
        }
    }

    /// Removes the file or the empty folder at `path` when it is still
    /// the object `seen`, as the engine removes what it compared.
    /// `false` when the provider kept it: it is not that object now.
    pub fn remove_what_was_seen(&self, path: &str, seen: &RemoteEntry) -> Result<bool, Failure> {
        let remote_path = Self::path(path)?;
        let outcome = self.patiently(
            &format!("remove {path} in the cloud as it was seen"),
            |answer_lost| match self
                .provider
                .delete(&remote_path, &self.op_id(), Some(seen))
            {
                // The removal that lost its answer had landed.
                Err(error) if answer_lost && error.kind == ProviderErrorKind::NotFound => {
                    Ok(DeleteOutcome::Removed)
                }
                other => other,
            },
        )?;
        Ok(outcome == DeleteOutcome::Removed)
    }

    /// Gives a file or a folder another name or another place, in one
    /// step: the object stays the same object.
    pub fn rename(&self, from: &str, to: &str) -> Result<(), Failure> {
        let (source, target) = (Self::path(from)?, Self::path(to)?);
        self.patiently(
            &format!("rename {from} to {to} in the cloud"),
            |answer_lost| {
                match self
                    .provider
                    .move_object(&source, &target, &self.op_id(), None, None)
                {
                    // The move that lost its answer had landed: the source
                    // is gone, and the target is there.
                    Err(error)
                        if answer_lost
                            && error.kind == ProviderErrorKind::NotFound
                            && self.provider.stat(&target)?.is_some() =>
                    {
                        Ok(())
                    }
                    other => other,
                }
            },
        )
    }

    /// Asks the cloud for a move that it has to refuse. Gives the kind of its
    /// answer and what the provider says about it, or `None` when the cloud
    /// made the move.
    pub fn refusal_of_a_move(
        &self,
        from: &str,
        to: &str,
    ) -> Result<Option<(ProviderErrorKind, String)>, Failure> {
        let (source, target) = (Self::path(from)?, Self::path(to)?);
        self.patiently(&format!("ask for a move of {from} to {to}"), |_| match self
            .provider
            .move_object(&source, &target, &self.op_id(), None, None)
        {
            Ok(()) => Ok(None),
            Err(error)
                if matches!(
                    error.kind,
                    ProviderErrorKind::Transient | ProviderErrorKind::RateLimited { .. }
                ) =>
            {
                Err(error)
            }
            Err(error) => Ok(Some((error.kind, error.message))),
        })
    }

    /// Has the provider take the folder at `cloud_root` as its root
    /// again, after the folder that it worked in went to the trash and
    /// another one took its path. Makes the folder when none is there.
    pub fn take_the_root(&self, cloud_root: &str) -> Result<(), Failure> {
        self.patiently(&format!("take {cloud_root} in the cloud"), |_| {
            self.provider.ensure_cloud_root(cloud_root)
        })
    }

    /// Has the provider take the folder at `cloud_root` as the daemon
    /// takes an adopted root, which makes no folder. `false` when no
    /// folder is there; the provider keeps the root that it had then.
    pub fn takes_without_making(&self, cloud_root: &str) -> Result<bool, Failure> {
        self.patiently(
            &format!("take {cloud_root} in the cloud, making nothing"),
            |_| match self.provider.take_cloud_root(cloud_root, None) {
                Ok(_) => Ok(true),
                Err(error) if error.kind == ProviderErrorKind::NotFound => Ok(false),
                Err(error) => Err(error),
            },
        )
    }

    /// What the cloud has at `path`: a file, a folder, or nothing.
    pub fn entry(&self, path: &str) -> Result<Option<RemoteEntry>, Failure> {
        let remote_path = Self::path(path)?;
        self.patiently(&format!("look at {path} in the cloud"), |_| {
            self.provider.stat(&remote_path)
        })
    }

    /// The look that the engine makes before it removes a file that the
    /// cloud shows no more. When the cloud hides the object with no
    /// removal behind it, the look brings it back and says so with
    /// `true`.
    pub fn bring_back_if_hidden(&self, path: &str) -> Result<bool, Failure> {
        let remote_path = Self::path(path)?;
        self.patiently(&format!("look for a removal of {path}"), |_| {
            match self.provider.look_for_removal(&remote_path, None)? {
                RemovalLook::Hidden(_) => {
                    self.provider.restore_hidden(&remote_path)?;
                    Ok(true)
                }
                RemovalLook::Present(_)
                | RemovalLook::Absent
                | RemovalLook::Moved(_)
                | RemovalLook::Shadowed => Ok(false),
            }
        })
    }

    /// The id of the object at `path`, when the backend has ids and
    /// something is there.
    pub fn id_of(&self, path: &str) -> Result<Option<String>, Failure> {
        Ok(self.entry(path)?.and_then(|entry| entry.id))
    }

    /// Everything under the cloud folder, one request for each folder.
    pub fn listing(&self) -> Result<CloudListing, Failure> {
        // A folder that gets another name or place while the walk runs
        // is not where the walk looks for it. The walk then starts
        // again, so the listing is of one moment.
        let mut walks = 0;
        loop {
            walks += 1;
            if let Some(listing) = self.walk()? {
                return Ok(listing);
            }
            ensure!(
                walks < BUSY_TRIES,
                "could not list the cloud folder: a folder in it moved during each of {walks} \
                 walks"
            );
        }
    }

    /// One walk of the cloud folder, or `None` when a folder that it
    /// found was gone when it came to list it.
    fn walk(&self) -> Result<Option<CloudListing>, Failure> {
        let mut listing = CloudListing::default();
        let mut pending = vec![RemotePath::root()];
        while let Some(directory) = pending.pop() {
            let page = self.patiently("list a folder of the cloud", |_| {
                match self.provider.enumerate_with_unsyncable(&directory) {
                    Err(error)
                        if error.kind == ProviderErrorKind::NotFound && !directory.is_root() =>
                    {
                        Ok(None)
                    }
                    other => other.map(Some),
                }
            })?;
            let Some(page) = page else {
                return Ok(None);
            };
            for name in page.unsyncable {
                listing.unsyncable.push(format!(
                    "{}{}: {}",
                    if directory.is_root() {
                        String::new()
                    } else {
                        format!("{directory}/")
                    },
                    name.name,
                    name.reason
                ));
            }
            for entry in page.entries {
                match entry.kind {
                    RemoteEntryKind::Directory => {
                        listing
                            .folders
                            .insert(entry.path.as_str().to_string(), entry.id.clone());
                        pending.push(entry.path);
                    }
                    RemoteEntryKind::File => {
                        listing.files.insert(
                            entry.path.as_str().to_string(),
                            CloudFile {
                                size: entry.size_bytes,
                                hash: entry.content_hash,
                                id: entry.id,
                                modified: entry.modified_at,
                            },
                        );
                    }
                }
            }
        }
        listing.unsyncable.sort();
        Ok(Some(listing))
    }

    /// Runs one call, and runs it again when the cloud says that it is
    /// busy. `call` learns whether an earlier try may have landed with
    /// its answer lost (a time-out, a failure of the server), so a
    /// change is never made twice.
    fn patiently<T>(
        &self,
        what: &str,
        mut call: impl FnMut(bool) -> Result<T, ProviderError>,
    ) -> Result<T, Failure> {
        let mut tries = 0;
        let mut answer_lost = false;
        loop {
            tries += 1;
            match call(answer_lost) {
                Ok(value) => return Ok(value),
                Err(error)
                    if tries < BUSY_TRIES
                        && matches!(
                            error.kind,
                            ProviderErrorKind::Transient | ProviderErrorKind::RateLimited { .. }
                        ) =>
                {
                    // A rate limit refuses the request; a time-out or
                    // a failure of the server may come after it landed.
                    answer_lost |= error.kind == ProviderErrorKind::Transient;
                    std::thread::sleep(BUSY_PAUSE);
                }
                Err(error) => {
                    if matches!(
                        error.kind,
                        ProviderErrorKind::Transient | ProviderErrorKind::RateLimited { .. }
                    ) {
                        self.gave_up_busy.fetch_add(1, Ordering::Relaxed);
                    }
                    // A try whose answer was lost may have landed, whatever
                    // the last try answered.
                    if answer_lost || error.kind == ProviderErrorKind::Transient {
                        self.gave_up_maybe_landed.fetch_add(1, Ordering::Relaxed);
                    }
                    return Err(Failure::new(format!("could not {what}: {error}")));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use vapor_providers::FilesystemProvider;

    fn cloud_side(temp: &TempDir) -> CloudSide {
        let root = temp.path().join("cloud");
        fs::create_dir_all(&root).unwrap();
        let provider = FilesystemProvider::with_root(&root).expect("provider");
        CloudSide::new(
            Box::new(provider),
            "other-device",
            &temp.path().join("scratch"),
        )
    }

    #[test]
    fn a_change_whose_answer_was_lost_may_have_landed_whatever_the_last_try_says() {
        let temp = TempDir::new().expect("temp");
        let cloud = cloud_side(&temp);
        let refused: Result<(), Failure> =
            cloud.patiently("write a.txt", |_| Err(ProviderError::permanent("refused")));
        assert!(refused.is_err());
        assert_eq!(cloud.give_ups(), GiveUps::default());

        let mut answers = vec![
            ProviderError::permanent("the name is taken now"),
            ProviderError::transient("the answer timed out"),
        ];
        let lost: Result<(), Failure> =
            cloud.patiently("write a.txt", |_| Err(answers.pop().unwrap()));
        assert!(lost.is_err());
        assert_eq!(
            cloud.give_ups(),
            GiveUps {
                busy: 0,
                maybe_landed: 1
            },
            "the first try may have written the file before its answer was lost"
        );
    }

    #[test]
    fn the_cloud_side_makes_edits_renames_moves_and_removes_files_and_folders() {
        let temp = TempDir::new().expect("temp");
        let cloud = cloud_side(&temp);

        cloud.write("notes/a.txt", b"first").expect("a new file");
        assert_eq!(
            cloud.read("notes/a.txt").unwrap().as_deref(),
            Some(&b"first"[..])
        );
        cloud
            .write("notes/a.txt", b"second, longer")
            .expect("an edit");
        assert_eq!(
            cloud.read("notes/a.txt").unwrap().as_deref(),
            Some(&b"second, longer"[..])
        );
        assert_eq!(cloud.read("notes/none.txt").unwrap(), None);

        cloud
            .rename("notes/a.txt", "notes/b.txt")
            .expect("a rename");
        cloud
            .rename("notes/b.txt", "archive/b.txt")
            .expect("a move");
        cloud.rename("archive", "old").expect("a folder rename");
        let listing = cloud.listing().expect("listing");
        assert_eq!(
            listing.files.keys().collect::<Vec<_>>(),
            vec!["old/b.txt"],
            "{listing:?}"
        );
        assert_eq!(listing.files["old/b.txt"].size, 14);
        assert!(listing.folders.contains_key("old"));
        assert!(listing.unsyncable.is_empty());
        assert!(cloud.entry("old").unwrap().is_some());

        cloud.remove("old/b.txt").expect("a removal");
        assert!(cloud.entry("old/b.txt").unwrap().is_none());
        assert!(cloud.listing().unwrap().files.is_empty());
        assert!(
            fs::read_dir(temp.path().join("scratch"))
                .unwrap()
                .next()
                .is_none(),
            "the bytes on their way stay in no file"
        );
    }

    #[test]
    fn a_path_that_leaves_the_cloud_folder_is_refused() {
        let temp = TempDir::new().expect("temp");
        let cloud = cloud_side(&temp);
        let error = cloud.write("../outside.txt", b"x").expect_err("refused");
        assert!(error.message.contains("is no path in the cloud"), "{error}");
        assert!(!temp.path().join("outside.txt").exists());
    }
}
