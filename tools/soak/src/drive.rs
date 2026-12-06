//! Google Drive as the cloud side of a soak. The cloud root is a folder
//! of the dedicated test account, the other device acts on it through
//! the provider crate, as the e2e harness does, and the oracle reads it
//! as a listing: one request for each folder after each phase.
//!
//! A listing gives an MD5 for each file, so the model keeps the MD5 of
//! every content it made, and the six checks of a tree run on the
//! listing. Two checks belong to Google Drive alone: no two objects
//! hold one name in one folder, and a file that left the folder is in
//! the trash of the account, never gone for good. The listing cannot
//! show the executable bit, a modification time, an old revision, or an
//! object that came and went inside one phase.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use vapor_e2e::cloud::{CloudListing, CloudSide};
use vapor_e2e::drive::DriveRun;
use vapor_e2e::oracle::{FileFacts, ListedFile, OracleOptions, TreeOracle};
use vapor_e2e::secrets::Leak;
use vapor_providers::{HashAlgorithm, RemoteEntry, RemoteEntryKind};

use crate::Failure;
use crate::faults::FaultKind;
use crate::model::{CameBack, Model, Violation};
use crate::workload::{NotApplied, Op, case_only, content_for};

/// What the name of a run folder starts with when the run names no
/// prefix.
pub const DEFAULT_PREFIX: &str = "VaporSoak-";

/// The shortest time between the starts of two operations of the
/// other device. The account is shared, and the daemon under test
/// sends its own requests.
const OP_SPACING: Duration = Duration::from_secs(1);
/// How many folders above an object a look for the trash climbs.
const MOST_FOLDERS_ABOVE: usize = 16;

/// Why a fault does not run against Google Drive, when it does not.
pub fn refused_fault(kind: FaultKind) -> Option<&'static str> {
    match kind {
        FaultKind::DiskFull => Some(
            "disk-full fills a volume, and Google Drive has none: the quota of the test account \
             is shared with every other run",
        ),
        FaultKind::CloudRootPermissions => Some(
            "cloud-root-permissions cannot happen: the owner of a folder in Google Drive always \
             keeps access to it",
        ),
        FaultKind::CloudRootVanish => Some(
            "cloud-root-vanish renames the folder, which keeps its id in Google Drive, and the \
             e2e suite covers that case",
        ),
        _ => None,
    }
}

/// Why a load does not run against Google Drive, when it does not.
pub fn refused_load(name: &str) -> Option<&'static str> {
    match name {
        "bulk" => Some(
            "bulk makes thousands of files in a phase: more requests than the shared test \
             account takes",
        ),
        "large" => Some(
            "large writes files of 96 MiB again and again: more than the shared quota of the \
             test account holds",
        ),
        _ => None,
    }
}

/// What an operation of the other device did.
#[derive(Debug)]
pub enum Outcome {
    /// It applied. The bytes of the file it wrote, when it wrote one.
    Applied(Option<Vec<u8>>),
    /// It did not apply, for a reason of the trees.
    NotApplied(NotApplied),
    /// Google Drive refused it as busy at every try, and nothing
    /// changed.
    Busy(NotApplied),
}

/// Where an object is that left the listing of the cloud folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Whereabouts {
    /// In the trash of the account, by itself or with a folder above
    /// it.
    Trash,
    /// Google Drive has no object of that id, or no folder above it.
    Gone,
    /// Live in the cloud folder: the listing did not show it.
    InTheFolder,
    /// Live outside the cloud folder.
    Elsewhere,
}

/// The violation of a file that left the listing, by where it is now.
pub fn left_the_listing(path: &str, id: &str, whereabouts: Whereabouts) -> Option<Violation> {
    let (kind, detail) = match whereabouts {
        Whereabouts::Trash => return None,
        Whereabouts::Gone => (
            "gone-for-good",
            format!(
                "the object {id} left the cloud folder and is not in the trash of Google Drive: \
                 removed for good, which no removal may do"
            ),
        ),
        Whereabouts::InTheFolder => (
            "listing-missed",
            format!(
                "the object {id} is live in the cloud folder, and the listing of the oracle did \
                 not show it"
            ),
        ),
        Whereabouts::Elsewhere => (
            "left-the-folder",
            format!(
                "the object {id} is live outside the cloud folder: a move took it out of the \
                 folder that syncs"
            ),
        ),
    };
    Some(Violation {
        kind: kind.to_string(),
        path: path.to_string(),
        detail,
    })
}

/// The files of the listing before, path by id, that this listing
/// does not hold.
pub fn ids_that_left<'a>(
    before: &'a BTreeMap<String, String>,
    listing: &CloudListing,
) -> Vec<(&'a String, &'a String)> {
    let now: BTreeSet<&str> = listing
        .files
        .values()
        .filter_map(|file| file.id.as_deref())
        .collect();
    before
        .iter()
        .filter(|(id, _)| !now.contains(id.as_str()))
        .collect()
}

/// The names of the listing that do not sync: two objects with one
/// name in one folder, or a name that no path can hold. The workload
/// makes neither, so each one is a violation.
pub fn unsyncable_names(unsyncable: &[String]) -> Vec<Violation> {
    unsyncable
        .iter()
        .map(|entry| Violation {
            kind: "unsyncable-name".to_string(),
            path: entry
                .split_once(": ")
                .map_or(entry.as_str(), |(path, _)| path)
                .to_string(),
            detail: format!("the cloud folder holds a name that does not sync: {entry}"),
        })
        .collect()
}

/// The key of a listed content in the model: its SHA-256 when the
/// generator made it, else a key that no content of the generator has,
/// so the checks name it as an invention.
fn content_key(model: &Model, md5: Option<&str>) -> String {
    match md5 {
        Some(md5) => model
            .sha256_of_md5(md5)
            .map(str::to_string)
            .unwrap_or_else(|| format!("md5:{md5}")),
        None => "no hash in the listing".to_string(),
    }
}

/// The line that the daemon logs at debug level before each request
/// to the Drive API. A refresh of the access token logs no such line.
const DAEMON_REQUEST_LINE: &str = "Sending a request to Google Drive";

/// The requests that the daemon sent to Google Drive, counted in its
/// log and in the files that rotation set aside, and whether the count
/// is complete. Rotation drops a file only once its oldest kept
/// generation exists, so before then no line can be lost; after, the
/// count is a lower bound.
pub fn daemon_requests(log: &Path) -> Result<(u64, bool), Failure> {
    let generations = vapor_shared::constants::runtime::LOG_FILE_GENERATIONS;
    let generation = |number: u32| {
        let mut name = log.as_os_str().to_owned();
        name.push(format!(".{number}"));
        std::path::PathBuf::from(name)
    };
    let mut count = 0;
    for path in std::iter::once(log.to_path_buf()).chain((1..=generations).map(generation)) {
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        count += String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|line| line.contains(DAEMON_REQUEST_LINE))
            .count() as u64;
    }
    Ok((count, !generation(generations).exists()))
}

fn md5_of_file(path: &Path) -> Result<String, Failure> {
    Ok(vapor_providers::filesystem::hash_hex_of_file_with(
        path,
        HashAlgorithm::Md5,
    )?)
}

/// The oracle over a listing of the cloud folder: every check of the
/// model, and the names of the folder that do not sync.
pub fn check_listing(
    model: &Model,
    local_root: &Path,
    listing: &CloudListing,
) -> Result<(Vec<Violation>, Vec<CameBack>), Failure> {
    let oracle = TreeOracle::new(&OracleOptions {
        extra_ignore_rules: Vec::new(),
        compare_mode: false,
    })?;
    let listed: BTreeMap<String, ListedFile> = listing
        .files
        .iter()
        .map(|(path, file)| {
            (
                path.clone(),
                ListedFile {
                    size: file.size,
                    hash: file.hash.clone(),
                },
            )
        })
        .collect();
    let comparison = oracle.compare_with_listing(local_root, &listed, &md5_of_file)?;
    let (local, skipped) = oracle.snapshot(local_root)?;
    let cloud: BTreeMap<String, FileFacts> = listing
        .files
        .iter()
        .filter(|(path, _)| !oracle.listed_path_is_ignored(path))
        .map(|(path, file)| {
            (
                path.clone(),
                FileFacts {
                    size: file.size,
                    executable: false,
                    sha256: content_key(model, file.hash.as_deref()),
                },
            )
        })
        .collect();
    let (mut violations, came_back) =
        model.check_trees(&local, &cloud, comparison.differences, skipped);
    violations.extend(unsyncable_names(&listing.unsyncable));
    Ok((violations, came_back))
}

/// The cloud side of a soak in Google Drive.
pub struct DriveCloud {
    run: Arc<DriveRun>,
    side: CloudSide,
    /// The cloud root of the profile, from the top of the account.
    pub cloud_root: String,
    root_id: String,
    last_op: Option<Instant>,
    /// The files of the last listing, path by id.
    listed: BTreeMap<String, String>,
}

impl DriveCloud {
    /// Makes the run folder `/<prefix><run id>` and the cloud root
    /// `root` in it. The folder stays in the account as long as
    /// `sandbox` does, when the run does not move it to the trash.
    pub fn start(
        repo_root: &Path,
        sandbox: &Path,
        run_id: &str,
        prefix: &str,
    ) -> Result<Self, Failure> {
        let run = DriveRun::start_kept(repo_root, sandbox, run_id, prefix)?;
        let cloud_root = format!("/{}/root", run.folder());
        let side = run.cloud_side(&cloud_root, &sandbox.join("other-device"))?;
        let root_id = run
            .folder_id(&cloud_root)?
            .ok_or_else(|| Failure::new(format!("Google Drive gave {cloud_root} no id")))?;
        Ok(Self {
            run,
            side,
            cloud_root,
            root_id,
            last_op: None,
            listed: BTreeMap::new(),
        })
    }

    /// The sign-in of the test account, for the standard input of
    /// `vapor auth login --token -`.
    pub fn sign_in_document(&self) -> Result<String, Failure> {
        Ok(self.run.sign_in()?.document())
    }

    pub fn folder(&self) -> &str {
        self.run.folder()
    }

    /// The requests that the driver sent to Google so far.
    pub fn requests(&self) -> u64 {
        self.run.requests()
    }

    /// Adds the tokens of `document`, a sign-in that the store of the
    /// sandbox holds, to what [`Self::leaks`] looks for.
    pub fn watch_sign_in(&self, document: &str) -> Result<(), Failure> {
        self.run.watch_sign_in(document)
    }

    /// Where the secrets of the run went that should not have: every
    /// file under `roots` that holds one.
    pub fn leaks(&self, roots: &[&Path]) -> Vec<Leak> {
        roots
            .iter()
            .flat_map(|root| self.run.guard.scan_tree(root))
            .collect()
    }

    /// Moves the run folder to the trash, or keeps it for a person to
    /// look at.
    pub fn finish(&self, keep: bool) -> Result<(), Failure> {
        if keep {
            self.run.keep();
            Ok(())
        } else {
            self.run.finish()
        }
    }

    /// Waits until the last operation started at least [`OP_SPACING`]
    /// ago.
    fn pace(&mut self) {
        if let Some(last) = self.last_op {
            let next = last + OP_SPACING;
            let now = Instant::now();
            if now < next {
                std::thread::sleep(next - now);
            }
        }
        self.last_op = Some(Instant::now());
    }

    /// Applies one operation of the other device. An error means that
    /// the cloud did not answer a change at any try and the change may
    /// have landed: the model cannot know what the cloud holds, and the
    /// run must stop.
    pub fn apply(
        &mut self,
        op: &Op,
        seed: u64,
        version: u64,
        size: u64,
    ) -> Result<Outcome, Failure> {
        self.pace();
        let before = self.side.give_ups();
        let mut removed_its_file = false;
        let mut changing = false;
        let result = self.apply_op(
            op,
            seed,
            version,
            size,
            &mut removed_its_file,
            &mut changing,
        );
        let failure = match result {
            Ok(bytes) => return Ok(Outcome::Applied(bytes)),
            Err(failure) => failure,
        };
        let after = self.side.give_ups();
        if changing && after.maybe_landed > before.maybe_landed {
            return Err(Failure::new(format!(
                "Google Drive did not answer a {} at any try, and a try may have landed, so \
                 the driver cannot know what the cloud holds: {}",
                op.kind(),
                failure.message
            )));
        }
        let not_applied = NotApplied {
            failure,
            removed_its_file,
        };
        Ok(if after.busy > before.busy {
            Outcome::Busy(not_applied)
        } else {
            Outcome::NotApplied(not_applied)
        })
    }

    /// The file at `path`, or a failure that says it is not there.
    fn file(&self, path: &str) -> Result<RemoteEntry, Failure> {
        match self.side.entry(path)? {
            Some(entry) if entry.kind == RemoteEntryKind::File => Ok(entry),
            _ => Err(Failure::new(format!("the cloud has no file at {path}"))),
        }
    }

    fn folder_at(&self, path: &str) -> Result<RemoteEntry, Failure> {
        match self.side.entry(path)? {
            Some(entry) if entry.kind == RemoteEntryKind::Directory => Ok(entry),
            _ => Err(Failure::new(format!("{path} is not a folder in the cloud"))),
        }
    }

    /// A move or a rename never replaces what has the new name, as on
    /// a disk.
    fn refuse_a_taken_name(&self, from: &str, to: &str) -> Result<(), Failure> {
        if !case_only(from, to) && self.side.entry(to)?.is_some() {
            return Err(Failure::new(format!("{to} exists already")));
        }
        Ok(())
    }

    /// The operation, call by call. `changing` is set while a call that
    /// changes the cloud runs, so a failure says whether it may have
    /// changed something.
    fn apply_op(
        &self,
        op: &Op,
        seed: u64,
        version: u64,
        size: u64,
        removed_its_file: &mut bool,
        changing: &mut bool,
    ) -> Result<Option<Vec<u8>>, Failure> {
        match op {
            Op::Create { path, .. } | Op::Overwrite { path, .. } => {
                let bytes = content_for(seed, path, version, size);
                *changing = true;
                self.side.write(path, &bytes)?;
                Ok(Some(bytes))
            }
            Op::SameSizeEdit { path } => {
                let current = self.file(path)?.size_bytes;
                let bytes = content_for(seed, path, version, current);
                *changing = true;
                self.side.write(path, &bytes)?;
                Ok(Some(bytes))
            }
            Op::Append { path, bytes: count } => {
                // Google Drive takes no append: the device sends the
                // whole file again.
                let mut bytes = self
                    .side
                    .read(path)?
                    .ok_or_else(|| Failure::new(format!("the cloud has no file at {path}")))?;
                bytes.extend(content_for(
                    seed,
                    &format!("{path}#append"),
                    version,
                    *count,
                ));
                *changing = true;
                self.side.write(path, &bytes)?;
                Ok(Some(bytes))
            }
            Op::Rename { from, to } | Op::Move { from, to } => {
                if from == to {
                    return Err(Failure::new(format!("{to} is in that folder already")));
                }
                self.file(from)?;
                self.refuse_a_taken_name(from, to)?;
                *changing = true;
                self.side.rename(from, to)?;
                Ok(None)
            }
            Op::Delete { path } => {
                self.file(path)?;
                *changing = true;
                self.side.remove(path)?;
                Ok(None)
            }
            Op::DeleteTree { dir } => {
                self.folder_at(dir)?;
                *changing = true;
                self.side.remove(dir)?;
                Ok(None)
            }
            Op::Restore { path, pause_ms } => {
                // A person takes the file out of the trash: the same
                // object, with its bytes and its time.
                let id = self.file(path)?.id.ok_or_else(|| {
                    Failure::new(format!("Google Drive gave the file at {path} no id"))
                })?;
                *changing = true;
                self.side.remove(path)?;
                *removed_its_file = true;
                std::thread::sleep(Duration::from_millis(*pause_ms));
                if let Err(failure) = self.run.untrash(&id) {
                    // A request whose answer was lost may have landed.
                    match self.run.object_state(&id) {
                        Ok(Some(state)) if !state.trashed => {}
                        _ => return Err(failure),
                    }
                }
                Ok(None)
            }
            Op::Mkdir { dir } => {
                *changing = true;
                self.run
                    .make_folder(&format!("{}/{dir}", self.cloud_root))?;
                Ok(None)
            }
            Op::Chmod { .. } => Err(Failure::new("Google Drive keeps no executable bit")),
            Op::RenameDir { from, to } | Op::MoveDir { from, to } => {
                self.folder_at(from)?;
                self.refuse_a_taken_name(from, to)?;
                *changing = true;
                self.side.rename(from, to)?;
                Ok(None)
            }
        }
    }

    /// The oracle of a phase: the checks of [`check_listing`], and a
    /// look at each file that left the folder since the listing of the
    /// phase before.
    pub fn check(
        &mut self,
        model: &Model,
        local_root: &Path,
    ) -> Result<(Vec<Violation>, Vec<CameBack>), Failure> {
        let listing = self.side.listing()?;
        let (mut violations, came_back) = check_listing(model, local_root, &listing)?;
        for (id, path) in ids_that_left(&self.listed, &listing) {
            let whereabouts = self.whereabouts(id)?;
            violations.extend(left_the_listing(path, id, whereabouts));
        }
        self.listed = listing
            .files
            .iter()
            .filter_map(|(path, file)| file.id.clone().map(|id| (id, path.clone())))
            .collect();
        Ok((violations, came_back))
    }

    /// Where the object `id` is: one request for it, and one for each
    /// folder above it until one is in the trash or is the cloud root.
    fn whereabouts(&self, id: &str) -> Result<Whereabouts, Failure> {
        let Some(mut state) = self.run.object_state(id)? else {
            return Ok(Whereabouts::Gone);
        };
        for _ in 0..MOST_FOLDERS_ABOVE {
            // Google Drive marks what a folder in the trash holds a
            // moment after the folder went, so a live mark is not the
            // last word until the folders above say so too.
            if state.trashed {
                return Ok(Whereabouts::Trash);
            }
            if state.parents.contains(&self.root_id) {
                return Ok(Whereabouts::InTheFolder);
            }
            let Some(parent) = state.parents.first().cloned() else {
                return Ok(Whereabouts::Elsewhere);
            };
            state = match self.run.object_state(&parent)? {
                Some(state) => state,
                None => return Ok(Whereabouts::Gone),
            };
        }
        Ok(Whereabouts::Elsewhere)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Expected, SyncMode};
    use crate::workload::Side;
    use std::fs;
    use std::time::SystemTime;
    use tempfile::TempDir;
    use vapor_e2e::cloud::CloudFile;

    /// A model with two synced files, the local tree that holds them,
    /// and the listing of a cloud folder that holds them too.
    fn synced(temp: &TempDir) -> (Model, std::path::PathBuf, CloudListing) {
        let mut model = Model::new(1, SyncMode::TwoWay);
        let local = temp.path().join("local");
        let mut listing = CloudListing::default();
        for (index, path) in ["a.txt", "docs/b.md"].into_iter().enumerate() {
            let version = model.allocate_version();
            let bytes = content_for(1, path, version, 300 + index as u64);
            let target = local.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(&target, &bytes).unwrap();
            let written = Expected::of(version, &bytes, false, Side::Local);
            listing.files.insert(
                path.to_string(),
                CloudFile {
                    size: written.size,
                    hash: Some(written.md5.clone()),
                    id: Some(format!("id-{index}")),
                    modified: SystemTime::UNIX_EPOCH,
                },
            );
            model.record(
                Side::Local,
                &Op::Create {
                    path: path.to_string(),
                    size: crate::workload::SizeClass::Small,
                },
                Some(written),
            );
        }
        (model, local, listing)
    }

    fn kinds(violations: &[Violation]) -> Vec<(&str, &str)> {
        violations
            .iter()
            .map(|violation| (violation.kind.as_str(), violation.path.as_str()))
            .collect()
    }

    #[test]
    fn a_listing_that_matches_the_model_and_the_local_tree_is_clean() {
        let temp = TempDir::new().unwrap();
        let (model, local, listing) = synced(&temp);
        let (violations, came_back) = check_listing(&model, &local, &listing).unwrap();
        assert!(violations.is_empty(), "{violations:?}");
        assert!(came_back.is_empty());
    }

    #[test]
    fn a_file_that_the_listing_lost_is_a_loss() {
        let temp = TempDir::new().unwrap();
        let (model, local, mut listing) = synced(&temp);
        listing.files.remove("docs/b.md");
        let (violations, _) = check_listing(&model, &local, &listing).unwrap();
        let found = kinds(&violations);
        assert!(found.contains(&("loss", "docs/b.md")), "{found:?}");
        assert!(found.contains(&("divergence", "docs/b.md")), "{found:?}");
    }

    #[test]
    fn a_listed_file_with_content_the_workload_never_wrote_is_an_invention() {
        let temp = TempDir::new().unwrap();
        let (model, local, mut listing) = synced(&temp);
        let invented = b"no version of the workload holds these bytes";
        listing.files.insert(
            "c.txt".to_string(),
            CloudFile {
                size: invented.len() as u64,
                hash: Some(vapor_providers::gdrive::md5_hex_of_bytes(invented)),
                id: Some("id-c".to_string()),
                modified: SystemTime::UNIX_EPOCH,
            },
        );
        // The same name, with other bytes than the model expects.
        listing.files.get_mut("a.txt").unwrap().hash =
            Some(vapor_providers::gdrive::md5_hex_of_bytes(invented));
        let (violations, _) = check_listing(&model, &local, &listing).unwrap();
        let found = kinds(&violations);
        assert!(found.contains(&("invention", "c.txt")), "{found:?}");
        assert!(found.contains(&("invention", "a.txt")), "{found:?}");
        assert!(found.contains(&("wrong-content", "a.txt")), "{found:?}");
    }

    #[test]
    fn two_objects_with_one_name_are_a_violation() {
        let temp = TempDir::new().unwrap();
        let (model, local, mut listing) = synced(&temp);
        listing
            .unsyncable
            .push("docs/b.md: 2 objects share this name in one folder".to_string());
        let (violations, _) = check_listing(&model, &local, &listing).unwrap();
        assert_eq!(kinds(&violations), [("unsyncable-name", "docs/b.md")]);
    }

    #[test]
    fn a_file_that_left_the_folder_must_be_in_the_trash() {
        let temp = TempDir::new().unwrap();
        let (_, _, listing) = synced(&temp);
        let before: BTreeMap<String, String> = [
            ("id-0", "a.txt"),
            ("id-1", "docs/b.md"),
            ("id-gone", "old.txt"),
            ("id-moved", "elsewhere.txt"),
        ]
        .into_iter()
        .map(|(id, path)| (id.to_string(), path.to_string()))
        .collect();
        let left = ids_that_left(&before, &listing);
        assert_eq!(
            left.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            ["id-gone", "id-moved"]
        );
        assert_eq!(
            left_the_listing("old.txt", "id-gone", Whereabouts::Trash),
            None
        );
        let gone = left_the_listing("old.txt", "id-gone", Whereabouts::Gone).unwrap();
        assert_eq!(
            (gone.kind.as_str(), gone.path.as_str()),
            ("gone-for-good", "old.txt")
        );
        let away = left_the_listing("elsewhere.txt", "id-moved", Whereabouts::Elsewhere).unwrap();
        assert_eq!(away.kind, "left-the-folder");
        let missed = left_the_listing("a.txt", "id-0", Whereabouts::InTheFolder).unwrap();
        assert_eq!(missed.kind, "listing-missed");
    }

    #[test]
    fn the_daemon_requests_are_counted_in_every_kept_log_file() {
        let temp = TempDir::new().unwrap();
        let log = temp.path().join("vapord.log");
        let line = |what: &str| format!("2026-12-06T10:00:00Z DEBUG {what} method=GET\n");
        fs::write(
            &log,
            line(DAEMON_REQUEST_LINE) + &line("Took an intent") + &line(DAEMON_REQUEST_LINE),
        )
        .unwrap();
        fs::write(temp.path().join("vapord.log.1"), line(DAEMON_REQUEST_LINE)).unwrap();
        assert_eq!(daemon_requests(&log).unwrap(), (3, true));

        let oldest = vapor_shared::constants::runtime::LOG_FILE_GENERATIONS;
        fs::write(temp.path().join(format!("vapord.log.{oldest}")), "").unwrap();
        assert_eq!(
            daemon_requests(&log).unwrap(),
            (3, false),
            "once the oldest generation exists, rotation may have dropped lines"
        );
    }
}
