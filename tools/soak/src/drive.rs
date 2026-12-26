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

use vapor_e2e::cloud::{CloudFile, CloudListing, CloudSide};
use vapor_e2e::drive::{DriveChild, DriveRun};
use vapor_e2e::oracle::{FileFacts, ListedFile, OracleOptions, TreeOracle};
use vapor_e2e::secrets::Leak;
use vapor_providers::gdrive::md5_hex_of_bytes;
use vapor_providers::{HashAlgorithm, RemoteEntry, RemoteEntryKind, RemotePath};

use crate::Failure;
use crate::faults::FaultKind;
use crate::model::{CameBack, Model, Violation};
use crate::person::{Act, Desk, Text, Tree, known_text, places_of};
use crate::report::Attempts;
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
const DAEMON_REQUEST_LINE: &str = vapor_providers::gdrive::REQUEST_LOG_LINE;

/// Calls `each` with every line of the daemon log and of the files that
/// rotation set aside. Returns whether no line can be lost: rotation
/// drops a file only once its oldest kept generation exists.
fn each_log_line(log: &Path, mut each: impl FnMut(&str)) -> Result<bool, Failure> {
    for text in vapor_e2e::logs::kept_texts(log)? {
        text.lines().for_each(&mut each);
    }
    let oldest = vapor_shared::constants::runtime::LOG_FILE_GENERATIONS;
    Ok(!vapor_shared::logging::rotated_path(log, oldest).exists())
}

/// The requests that the daemon sent to Google Drive, counted in its
/// log and in the files that rotation set aside, and whether the count
/// is complete; when it is not, the count is a lower bound.
pub fn daemon_requests(log: &Path) -> Result<(u64, bool), Failure> {
    let mut count = 0;
    let complete = each_log_line(log, |line| {
        if line.contains(DAEMON_REQUEST_LINE) {
            count += 1;
        }
    })?;
    Ok((count, complete))
}

/// Whether the daemon read the changes feed to its end since `since_ms`: it asked
/// for the changes two times with no other request in between, so the first answer
/// held nothing to look at. One read can take most of a minute, because it asks for
/// the folders above each object that changed in the account, and it can have more
/// than one page.
pub fn read_the_feed_since(log: &Path, since_ms: u64) -> Result<bool, Failure> {
    let mut requests = Vec::new();
    each_log_line(log, |line| {
        let at = line.split_whitespace().next().unwrap_or_default();
        if line.contains(DAEMON_REQUEST_LINE)
            && let Ok(at) = at.parse::<u64>()
            && at >= since_ms
        {
            let is_a_read = line.trim_end().ends_with("endpoint=drive/v3/changes");
            requests.push((at, is_a_read));
        }
    })?;
    // A log file set aside comes after the live one.
    requests.sort_by_key(|(at, _)| *at);
    let last = requests.iter().rev().take(2);
    Ok(requests.len() > 1 && last.into_iter().all(|(_, is_a_read)| *is_a_read))
}

/// The attempts of the daemon in each span `[from, to)` of Unix
/// milliseconds, read from the time at the start of each log line.
pub fn daemon_attempts(log: &Path, spans: &[(u64, u64)]) -> Result<Vec<Attempts>, Failure> {
    let mut found = vec![Attempts::default(); spans.len()];
    each_log_line(log, |line| {
        let Some(at) = line
            .split_whitespace()
            .next()
            .and_then(|stamp| stamp.parse::<u64>().ok())
        else {
            return;
        };
        let Some(index) = spans
            .iter()
            .position(|(from, to)| (*from..*to).contains(&at))
        else {
            return;
        };
        let attempts = &mut found[index];
        if line.contains(DAEMON_REQUEST_LINE) {
            attempts.attempts += 1;
        } else if line.contains(vapor_providers::gdrive::FAILED_REQUEST_LOG_LINE) {
            attempts.failed += 1;
            if line.contains("outcome=unreachable") {
                attempts.unreachable += 1;
            }
        }
    })?;
    Ok(found)
}

pub(crate) fn md5_of_file(path: &Path) -> Result<String, Failure> {
    Ok(vapor_providers::filesystem::hash_hex_of_file_with(
        path,
        HashAlgorithm::Md5,
    )?)
}

/// The listing of the cloud folder from the objects of each folder
/// (`children`, by folder id), with no rule of the provider: every live
/// object counts. A second object at a path, and a name that no path
/// can hold, go into `unsyncable`, and a second folder of one name is
/// read too. The checks read no time, so a file has none.
pub fn listing_from_drive(
    root_id: &str,
    mut children: impl FnMut(&str) -> Result<Vec<DriveChild>, Failure>,
) -> Result<CloudListing, Failure> {
    let mut listing = CloudListing::default();
    let mut pending = vec![(RemotePath::root(), root_id.to_string())];
    while let Some((folder, id)) = pending.pop() {
        let mut objects = children(&id)?;
        objects.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        for object in objects {
            let Ok(path) = folder.join(&object.name) else {
                let above = if folder.is_root() {
                    String::new()
                } else {
                    format!("{folder}/")
                };
                listing.unsyncable.push(format!(
                    "{above}{}: no path can hold this name",
                    object.name
                ));
                continue;
            };
            let key = path.as_str().to_string();
            let taken = listing.files.contains_key(&key) || listing.folders.contains_key(&key);
            if taken {
                listing
                    .unsyncable
                    .push(format!("{key}: two objects have this name"));
            }
            if object.folder {
                if !taken {
                    listing.folders.insert(key, Some(object.id.clone()));
                }
                pending.push((path, object.id));
            } else if !taken {
                listing.files.insert(
                    key,
                    CloudFile {
                        size: object.size,
                        hash: object.md5,
                        id: Some(object.id),
                        modified: std::time::UNIX_EPOCH,
                    },
                );
            }
        }
    }
    listing.unsyncable.sort();
    listing.unsyncable.dedup();
    Ok(listing)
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

/// The version that the last write of `hash` went over, from the versions of a
/// file with the oldest first. A write that lost its answer is there twice.
fn went_over<'a>(versions: &'a [String], hash: &str) -> Option<&'a String> {
    let at = versions.iter().rposition(|version| version == hash)?;
    versions[..at].iter().rfind(|version| *version != hash)
}

/// How far an operation of the other device got before it failed.
#[derive(Default)]
struct Steps {
    /// A call that changes the cloud started.
    changing: bool,
    /// The file of a restore went to the trash.
    removed_its_file: bool,
    /// Whether a change landed cannot be known.
    unknown: bool,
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
    /// What the person deleted on the other device: the id by its slot.
    trashed: BTreeMap<usize, String>,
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
            trashed: BTreeMap::new(),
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

    /// The other device: it changes the cloud root through the provider.
    pub fn side(&self) -> &CloudSide {
        &self.side
    }

    /// The requests that the driver sent to Google so far.
    pub fn requests(&self) -> u64 {
        self.run.requests()
    }

    /// Of those, the requests to Drive so far, by kind and answer.
    pub fn request_counts(&self) -> Vec<vapor_providers::RequestCount> {
        self.run.request_counts()
    }

    /// Adds the tokens of `document`, a sign-in that the store of the
    /// sandbox holds, to what [`Self::leaks`] looks for.
    pub fn watch_sign_in(&self, document: &str) -> Result<(), Failure> {
        self.run.watch_sign_in(document)
    }

    /// `text` with every secret of the run replaced by a note, and the
    /// kinds of secret that were in it.
    pub fn scrub(&self, text: &str) -> (String, Vec<String>) {
        self.run.guard.scrub(text)
    }

    /// Where the secrets of the run went that should not have: every
    /// file under `roots` that holds one.
    pub fn leaks(&self, roots: &[&Path]) -> Vec<Leak> {
        roots
            .iter()
            .flat_map(|root| self.run.guard.scan_tree(root))
            .collect()
    }

    /// Keeps the run folder for a person to look at, or ends it in the
    /// account: for good after a `green` run, else in the trash.
    pub fn finish(&self, keep: bool, green: bool) -> Result<(), Failure> {
        if keep {
            self.run.keep();
            Ok(())
        } else {
            self.run.finish(green)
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
        let (result, was_busy) = self.judged(op.kind(), |cloud, steps| {
            cloud.apply_op(op, seed, version, size, steps)
        })?;
        Ok(match result {
            Ok(bytes) => Outcome::Applied(bytes),
            Err(not_applied) if was_busy => Outcome::Busy(not_applied),
            Err(not_applied) => Outcome::NotApplied(not_applied),
        })
    }

    /// Runs a change, and says whether a change that failed did so because the
    /// account was busy at every try.
    #[allow(clippy::type_complexity)]
    fn judged<T>(
        &mut self,
        kind: &str,
        change: impl FnOnce(&mut Self, &mut Steps) -> Result<T, Failure>,
    ) -> Result<(Result<T, NotApplied>, bool), Failure> {
        let give_ups = |cloud: &Self| {
            let (side, run) = (cloud.side.give_ups(), cloud.run.give_ups());
            (side.busy + run.busy, side.maybe_landed + run.maybe_landed)
        };
        let (busy_before, maybe_landed_before) = give_ups(self);
        let mut steps = Steps::default();
        let failure = match change(self, &mut steps) {
            Ok(done) => return Ok((Ok(done), false)),
            Err(failure) => failure,
        };
        let (busy_after, maybe_landed_after) = give_ups(self);
        if steps.changing && (steps.unknown || maybe_landed_after > maybe_landed_before) {
            return Err(Failure::new(format!(
                "Google Drive did not answer a {kind} at any try, and a try may have landed, so \
                 the driver cannot know what the cloud holds: {}",
                failure.message
            )));
        }
        let not_applied = NotApplied {
            failure,
            removed_its_file: steps.removed_its_file,
        };
        Ok((Err(not_applied), busy_after > busy_before))
    }

    /// The slots of a story begin at one again.
    pub fn a_round_begins(&mut self) {
        self.trashed.clear();
    }

    /// Whether the cloud has a file with these bytes at `path`.
    pub fn holds(&self, path: &str, bytes: &[u8]) -> Result<bool, Failure> {
        let entry = self.side.entry(path)?;
        Ok(entry.is_some_and(|entry| entry.content_hash == Some(md5_hex_of_bytes(bytes))))
    }

    /// The files under `folder` with their MD5, from the objects of each folder.
    /// Two objects with one name are two files.
    pub fn tree_of(&self, folder: &str) -> Result<Tree, Failure> {
        let Some(id) = self.side.id_of(folder)? else {
            return Ok(Tree::new());
        };
        let listing = listing_from_drive(&id, |id| self.run.children(id))?;
        let files = listing.files.into_iter();
        let files = files.map(|(path, file)| (path, file.hash.unwrap_or_default()));
        let twice = listing
            .unsyncable
            .into_iter()
            .map(|name| (name, String::new()));
        Ok(files
            .chain(twice)
            .map(|(path, hash)| (format!("{folder}/{path}"), hash))
            .collect())
    }

    /// Does an act of a person on the other device. Gives the text that the file
    /// had, and whether a failure says that the account was busy.
    #[allow(clippy::type_complexity)]
    pub fn act(
        &mut self,
        act: &Act,
        desk: &Desk,
        seed: u64,
    ) -> Result<(Result<Option<Text>, NotApplied>, bool), Failure> {
        self.pace();
        self.judged("change of a person", |cloud, steps| {
            cloud.do_act(act, desk, seed, steps)
        })
    }

    fn do_act(
        &mut self,
        act: &Act,
        desk: &Desk,
        seed: u64,
        steps: &mut Steps,
    ) -> Result<Option<Text>, Failure> {
        let mut path = None;
        let mut opened = None;
        let mut met = None;
        if let Some((at, is_new)) = places_of(act) {
            for place in at {
                let looked = match (is_new, place.rsplit_once('/')) {
                    (true, Some((folder, _))) => folder,
                    _ => place,
                };
                if let Some(entry) = self.side.entry(looked)? {
                    opened = entry.id.filter(|_| !is_new);
                    let hash = entry.content_hash.filter(|_| !is_new);
                    met =
                        hash.and_then(|hash| known_text(desk, act, seed, &hash, &md5_hex_of_bytes));
                    path = Some(place.clone());
                    break;
                }
            }
        }
        steps.changing = true;
        match act {
            Act::Unpack { files, .. } => {
                for (_, path, text) in files {
                    self.side.write(path, &text.bytes(seed))?;
                    self.pace();
                }
            }
            Act::NewFolder { dir } => {
                let dir = format!("{}/{dir}", self.cloud_root);
                self.run.make_folder(&dir)?;
            }
            Act::Save { at, text, .. } => {
                let path = path.as_ref().unwrap_or(&at[0]);
                let bytes = text.bytes(seed);
                // The file that was looked at, with the name and the place that
                // this device gave it since then.
                let saved = match &opened {
                    Some(id) => self.run.save_over(id, &bytes)?,
                    None => false,
                };
                if !saved {
                    self.side.write(path, &bytes)?;
                } else if let Some(id) = &opened {
                    // This device can save between the look and the write too.
                    // Google Drive then puts the write over that text.
                    let versions = self.run.versions(id)?;
                    met = went_over(&versions, &md5_hex_of_bytes(&bytes))
                        .and_then(|hash| known_text(desk, act, seed, hash, &md5_hex_of_bytes))
                        .or(met);
                }
            }
            Act::Move { from, to, .. } => {
                self.refuse_a_taken_name(from, to)?;
                self.side.rename(from, to)?;
            }
            Act::Swap { a, b, via } => {
                // An earlier try can have ended half way, at a busy account.
                let goes_on = self.side.id_of(via)?.is_some();
                if !goes_on {
                    self.side.rename(a, via)?;
                }
                if !goes_on || self.side.id_of(b)?.is_some() {
                    self.side.rename(b, a)?;
                }
                self.side.rename(via, b)?;
            }
            Act::Duplicate { copies, .. } => {
                for (_, of, copy) in copies {
                    self.side.write(copy, &desk.text_of(*of).bytes(seed))?;
                    self.pace();
                }
            }
            Act::Trash {
                slot,
                at,
                is_folder,
                ..
            } => {
                // An earlier try can have ended after the deletion, at a busy account.
                let id = match (self.trashed.get(slot).cloned(), opened) {
                    (Some(id), _) => id,
                    (None, opened) => {
                        let id = match opened {
                            Some(id) => id,
                            None => self.side.id_of(&at[0])?.ok_or_else(|| {
                                steps.changing = false;
                                Failure::new(format!("the cloud has nothing at {}", at[0]))
                            })?,
                        };
                        self.run.trash(&id)?;
                        self.trashed.insert(*slot, id.clone());
                        id
                    }
                };
                if !is_folder {
                    // The version of this moment goes with the file, also one that
                    // this device saved after the look.
                    let versions = self.run.versions(&id)?;
                    let last = versions.last();
                    met = last
                        .and_then(|hash| known_text(desk, act, seed, hash, &md5_hex_of_bytes))
                        .or(met);
                }
            }
            Act::PutBack { slot, path } => {
                let id = self.trashed.get(slot);
                let id = id.ok_or_else(|| Failure::new(format!("{path} was not deleted here")))?;
                self.run.untrash(id)?;
            }
            Act::Looks
            | Act::LidCloses
            | Act::LidOpens
            | Act::InternetGoes
            | Act::InternetComesBack => {}
        }
        Ok(met)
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

    /// The operation, call by call. `steps` says how far a failed one
    /// got.
    fn apply_op(
        &self,
        op: &Op,
        seed: u64,
        version: u64,
        size: u64,
        steps: &mut Steps,
    ) -> Result<Option<Vec<u8>>, Failure> {
        match op {
            Op::Create { path, .. } | Op::Overwrite { path, .. } => {
                let bytes = content_for(seed, path, version, size);
                steps.changing = true;
                self.side.write(path, &bytes)?;
                Ok(Some(bytes))
            }
            Op::SameSizeEdit { path } => {
                let current = self.file(path)?.size_bytes;
                let bytes = content_for(seed, path, version, current);
                steps.changing = true;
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
                steps.changing = true;
                self.side.write(path, &bytes)?;
                Ok(Some(bytes))
            }
            Op::Rename { from, to } | Op::Move { from, to } => {
                if from == to {
                    return Err(Failure::new(format!("{to} is in that folder already")));
                }
                self.file(from)?;
                self.refuse_a_taken_name(from, to)?;
                steps.changing = true;
                self.side.rename(from, to)?;
                Ok(None)
            }
            Op::Delete { path } => {
                self.file(path)?;
                steps.changing = true;
                self.side.remove(path)?;
                Ok(None)
            }
            Op::DeleteTree { dir } => {
                self.folder_at(dir)?;
                steps.changing = true;
                self.side.remove(dir)?;
                Ok(None)
            }
            Op::Restore { path, pause_ms } => {
                // A person takes the file out of the trash: the same
                // object, with its bytes and its time.
                let id = self.file(path)?.id.ok_or_else(|| {
                    Failure::new(format!("Google Drive gave the file at {path} no id"))
                })?;
                steps.changing = true;
                self.side.remove(path)?;
                steps.removed_its_file = true;
                std::thread::sleep(Duration::from_millis(*pause_ms));
                if let Err(failure) = self.run.untrash(&id) {
                    // A request whose answer was lost may have landed:
                    // the object says whether it did.
                    match self.run.object_state(&id) {
                        Ok(Some(state)) if !state.trashed => {}
                        Ok(_) => return Err(failure),
                        Err(_) => {
                            steps.unknown = true;
                            return Err(failure);
                        }
                    }
                }
                Ok(None)
            }
            Op::Mkdir { dir } => {
                steps.changing = true;
                self.run
                    .make_folder(&format!("{}/{dir}", self.cloud_root))?;
                Ok(None)
            }
            Op::Chmod { .. } => Err(Failure::new("Google Drive keeps no executable bit")),
            Op::RenameDir { from, to } | Op::MoveDir { from, to } => {
                self.folder_at(from)?;
                self.refuse_a_taken_name(from, to)?;
                steps.changing = true;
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
        let listing = listing_from_drive(&self.root_id, |id| self.run.children(id))?;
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
    fn the_raw_listing_shows_every_live_object_that_the_provider_could_hide() {
        let child = |id: &str, name: &str, folder: bool, md5: Option<&str>| DriveChild {
            id: id.to_string(),
            name: name.to_string(),
            folder,
            md5: md5.map(str::to_string),
            size: 3,
        };
        let listing = listing_from_drive("root", |id| {
            Ok(match id {
                "root" => vec![
                    child("f2", "a.txt", false, Some("aa")),
                    child("f1", "a.txt", false, Some("aa")),
                    child("d1", "docs", true, None),
                    child("d2", "docs", true, None),
                    child("f3", "x/y", false, Some("bb")),
                    child("g1", "notes", false, None),
                ],
                "d1" => vec![child("f4", "b.md", false, Some("cc"))],
                "d2" => vec![
                    child("f5", "b.md", false, Some("cc")),
                    child("f6", "c.md", false, Some("dd")),
                ],
                other => panic!("no folder {other}"),
            })
        })
        .unwrap();
        assert_eq!(
            listing.files.keys().map(String::as_str).collect::<Vec<_>>(),
            ["a.txt", "docs/b.md", "docs/c.md", "notes"],
            "the files of a second folder of one name are read too"
        );
        assert_eq!(listing.files["a.txt"].id.as_deref(), Some("f1"));
        assert_eq!(
            listing.files["notes"].hash, None,
            "a document of Google is listed, with no hash"
        );
        assert_eq!(
            listing.unsyncable,
            [
                "a.txt: two objects have this name",
                "docs/b.md: two objects have this name",
                "docs: two objects have this name",
                "x/y: no path can hold this name",
            ]
        );
        assert_eq!(
            unsyncable_names(&listing.unsyncable)
                .iter()
                .map(|violation| violation.path.as_str())
                .collect::<Vec<_>>(),
            ["a.txt", "docs/b.md", "docs", "x/y"]
        );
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

    #[test]
    fn a_save_goes_over_the_version_before_it() {
        let versions = ["first", "of-this-device", "saved", "saved", "later"].map(String::from);
        assert_eq!(
            went_over(&versions, "saved"),
            Some(&"of-this-device".to_string())
        );
        assert_eq!(went_over(&versions, "first"), None);
        assert_eq!(went_over(&versions, "of-nobody"), None);
    }

    #[test]
    fn a_read_of_the_feed_is_over_when_nothing_was_left_to_ask() {
        let temp = TempDir::new().unwrap();
        let log = temp.path().join("vapord.log");
        let request = |at: u64, endpoint: &str| {
            format!(
                "{at} [DEBUG] (providers): {DAEMON_REQUEST_LINE}. method=GET endpoint={endpoint}\n"
            )
        };
        let read = |at| request(at, "drive/v3/changes");
        let folder = |at| request(at, "drive/v3/files/{id}");
        let over = |lines: &[String]| {
            fs::write(&log, lines.concat()).unwrap();
            read_the_feed_since(&log, 1_500).unwrap()
        };
        assert!(!over(&[
            read(1_000),
            read(2_000),
            folder(2_100),
            folder(9_000)
        ]));
        assert!(
            !over(&[read(2_000), folder(2_100), read(9_000), folder(9_100)]),
            "the second page"
        );
        assert!(over(&[
            read(2_000),
            folder(2_100),
            read(9_000),
            read(14_000)
        ]));
        assert!(
            !over(&[read(2_000), read(7_000), read(12_000), folder(12_100)]),
            "a change that came late"
        );
        fs::write(temp.path().join("vapord.log.1"), read(2_000)).unwrap();
        assert!(over(&[read(7_000)]), "a file set aside");
    }

    #[test]
    fn the_attempts_of_the_daemon_fall_in_the_span_of_their_time() {
        let temp = TempDir::new().unwrap();
        let log = temp.path().join("vapord.log");
        let line = |at: u64, message: &str, fields: &str| {
            format!("{at} [DEBUG] (providers): {message}. method=GET endpoint=files{fields}\n")
        };
        let request = |at| line(at, DAEMON_REQUEST_LINE, "");
        let failed = |at, outcome: &str| {
            line(
                at,
                vapor_providers::gdrive::FAILED_REQUEST_LOG_LINE,
                &format!(" outcome={outcome}"),
            )
        };
        fs::write(
            temp.path().join("vapord.log.1"),
            request(1_000) + &failed(1_001, "unreachable"),
        )
        .unwrap();
        fs::write(
            &log,
            request(1_500)
                + &failed(1_501, "503")
                + &request(2_000)
                + &line(2_100, "Took an intent", "")
                + &request(2_999)
                + &request(3_000),
        )
        .unwrap();
        assert_eq!(
            daemon_attempts(&log, &[(1_000, 2_000), (2_000, 3_000)]).unwrap(),
            vec![
                Attempts {
                    attempts: 2,
                    failed: 2,
                    unreachable: 1
                },
                Attempts {
                    attempts: 2,
                    failed: 0,
                    unreachable: 0
                },
            ]
        );
    }
}
