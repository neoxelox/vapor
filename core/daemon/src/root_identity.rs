//! Root identity: the check that the folders a profile syncs are the
//! folders it adopted, so an unplugged volume, an empty folder at a
//! mount point, or a re-created cloud folder is never mirrored as
//! "everything was deleted".
//!
//! Each side carries an identity: the local root a hidden
//! `.vapor-root` marker, the cloud root whatever the provider offers
//! (the same marker on a filesystem-backed root, the folder id on
//! Google Drive). The profile records both at adoption and compares at
//! every start and on a cadence. A root that is missing is waited for,
//! never re-created; a root that is present without the recorded
//! identity opens a `root-replaced` decision, and the profile holds
//! until the user answers `reattach` (merge without deleting anything)
//! or the original root returns.
//!
//! Next to each identity the profile records where it adopted the
//! root. A cloud place that the configuration names later, and that
//! holds no folder, is a folder that the user set, which is not the
//! adopted root gone missing: the profile makes and adopts it. A
//! profile that takes another folder as one of its roots drops its
//! sync index, which describes the folders that it had, and a local
//! root at another path takes the queue with it. Design:
//! `docs/architecture/data-flow.md` §Root identity.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sha2::{Digest, Sha256};
use vapor_platform::fs_ops::Refusal;
use vapor_providers::root_marker::{self, DiskNames};
use vapor_shared::constants;

use crate::left_cloud_folders::DiskFolder;
use crate::mirror_source::{SourceLook, look_at_a_folder};
use crate::path_filter::EventPathFilterOptions;
use crate::state_db::{DurableStateDb, StateDbError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootStatus {
    /// Present and carrying the recorded identity (or just adopted).
    Ready,
    /// The profile held for a local root that nothing told from another
    /// folder ([`RootStatus::Unknown`]), and the folder at its path has
    /// a marker now. The profile takes it as an answer takes a folder:
    /// from an empty index, with a merge that deletes nothing.
    Taken,
    /// Not there. Waited for; never re-created once adopted.
    Missing,
    /// Present, but not the root the profile adopted. `found` and
    /// `folder` are the two parts of a [`FoundFolder`].
    Replaced {
        expected: String,
        found: Option<String>,
        folder: Option<String>,
    },
    /// Could not be asked (a network failure, a permission); nothing
    /// changes until it can be.
    Unreachable(String),
    /// A local root that takes no marker, and that nothing else tells
    /// from another folder: its volume keeps no creation time for it and
    /// has no mark. Another disk at its path would read as the same root,
    /// and its files as deletions. The profile syncs nothing until the
    /// folder takes its marker, and says why.
    Unknown(UnknownRoot),
}

/// Why a profile cannot tell its local root from another folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownRoot {
    /// In words for the user, with what ends the wait.
    pub reason: String,
    /// The disk has no room for the marker.
    pub full: bool,
}

impl UnknownRoot {
    /// `cause`: why the marker could not be written, or `None` when no
    /// write was tried.
    fn no_marker(root: &Path, cause: Option<&str>) -> Self {
        let marker = match cause {
            Some(cause) => format!("it cannot write its marker there ({cause})"),
            None => "the folder has no marker of Vapor".to_string(),
        };
        Self {
            reason: format!(
                "Vapor cannot tell the local folder {} from another one: {marker}, and the disk \
                 gives the folder no creation time and no serial number. Nothing syncs until \
                 the folder takes the marker one time. Make the folder writable once (on a \
                 card, turn off the write protection); after that it can be read-only. If the \
                 disk can never be written, choose another folder",
                root.display()
            ),
            full: false,
        }
    }

    fn no_room(root: &Path) -> Self {
        Self {
            reason: format!(
                "the disk is full: Vapor needs a little room on the disk of the local folder {} \
                 to mark it as the folder of this profile. Free some room on the disk; \
                 Vapor tries again on its own",
                root.display()
            ),
            full: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootSide {
    Local,
    Cloud,
}

impl RootSide {
    pub fn label(self) -> &'static str {
        match self {
            RootSide::Local => "local",
            RootSide::Cloud => "cloud",
        }
    }

    /// Where the folder is, in a question to the user.
    fn place(self) -> &'static str {
        match self {
            RootSide::Local => "on this device",
            RootSide::Cloud => "in the cloud",
        }
    }

    fn state_key(self) -> &'static str {
        match self {
            RootSide::Local => constants::state::LOCAL_ROOT_IDENTITY_KEY,
            RootSide::Cloud => constants::state::CLOUD_ROOT_IDENTITY_KEY,
        }
    }

    fn place_key(self) -> &'static str {
        match self {
            RootSide::Local => constants::state::LOCAL_ROOT_PATH_KEY,
            RootSide::Cloud => constants::state::CLOUD_ROOT_PATH_KEY,
        }
    }

    fn names_key(self) -> &'static str {
        match self {
            RootSide::Local => constants::state::LOCAL_ROOT_NAMES_KEY,
            RootSide::Cloud => constants::state::CLOUD_ROOT_NAMES_KEY,
        }
    }
}

/// The identity a profile recorded for one side. An empty string means
/// the side has no identity: a backend without one, or a local root
/// whose marker could not be written. Such a local root is known by its
/// folder ([`recorded_local_folder`]). With no record of the folder
/// either, the profile adopted nothing and holds
/// ([`local_root_is_unknown`]).
pub fn recorded_identity(
    state_db: &DurableStateDb,
    side: RootSide,
) -> Result<Option<String>, StateDbError> {
    Ok(state_db.state(side.state_key())?.map(|entry| entry.value))
}

/// The identity of the root that the profile of the state database at
/// `database` adopted on `side`, for a caller that does not run the
/// profile; empty for a root known by its place alone. `None` with no
/// database (the profile never ran, so it put nothing in a trash) and
/// with no adopted root. The error says why the database cannot be
/// read. The database is not made, not written, and not set aside.
pub fn stored_identity(database: &Path, side: RootSide) -> Result<Option<String>, String> {
    read_stored(database, |state_db| recorded_identity(state_db, side)).map(Option::flatten)
}

/// The identity of the cloud folder that the profile adopted at `cloud_root`
/// of `provider`, as [`stored_identity`]. `None` also when the profile has
/// another place now that it did not adopt yet, and while a question asks
/// whether another folder is there.
pub fn stored_cloud_identity_at(
    database: &Path,
    provider: &str,
    cloud_root: &str,
) -> Result<Option<String>, String> {
    let adopted = read_stored(database, |state_db| {
        let is_in_question = state_db.decisions(false)?.iter().any(|asked| {
            asked.kind == constants::decision::KIND_ROOT_REPLACED
                && asked.evidence["side"] == RootSide::Cloud.label()
        });
        if is_in_question {
            return Ok(None);
        }
        adopted_cloud_root(state_db, provider, cloud_root, SystemTime::now())
    })?;
    Ok(adopted
        .flatten()
        .filter(|adopted| !adopted.elsewhere && !adopted.identity.is_empty())
        .map(|adopted| adopted.identity))
}

/// What `read` finds in the state database at `database`, for a caller
/// that does not run the profile, as [`stored_identity`]. `None` with
/// no database.
pub(crate) fn read_stored<T>(
    database: &Path,
    read: impl FnOnce(&DurableStateDb) -> Result<T, StateDbError>,
) -> Result<Option<T>, String> {
    let cannot_read = |error: &dyn std::fmt::Display| {
        format!(
            "cannot read the state database {}: {error}",
            database.display()
        )
    };
    match std::fs::metadata(database) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(cannot_read(&error)),
    }
    DurableStateDb::open_read_only(database)
        .and_then(|state_db| state_db.as_ref().map(read).transpose())
        .map_err(|error| cannot_read(&error))
}

pub fn record_identity(
    state_db: &mut DurableStateDb,
    side: RootSide,
    identity: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    state_db
        .set_state(side.state_key(), identity, now)
        .map(|_| ())
}

/// Where the profile adopted `side`. `None` before an adoption, and for
/// a root that a build adopted which recorded no place: such a root
/// reads as "still at the same place".
fn recorded_place(
    state_db: &DurableStateDb,
    side: RootSide,
) -> Result<Option<String>, StateDbError> {
    Ok(state_db.state(side.place_key())?.map(|entry| entry.value))
}

/// The provider of the cloud root that the profile adopted. `None`
/// before an adoption, and for a root that a build adopted which
/// recorded no place.
pub fn adopted_cloud_provider(state_db: &DurableStateDb) -> Result<Option<String>, StateDbError> {
    Ok(
        recorded_place(state_db, RootSide::Cloud)?.and_then(|place| {
            place
                .split_once('\n')
                .map(|(provider, _)| provider.to_string())
        }),
    )
}

/// The adopted cloud root, when it is a folder on a disk that a marker
/// tells from another one at its path.
pub(crate) fn adopted_disk_folder(
    state_db: &DurableStateDb,
) -> Result<Option<DiskFolder>, StateDbError> {
    let place = recorded_place(state_db, RootSide::Cloud)?;
    let identity = recorded_identity(state_db, RootSide::Cloud)?;
    Ok(place
        .as_deref()
        .and_then(|place| place.split_once('\n'))
        .filter(|(provider, _)| *provider == constants::provider::FILESYSTEM)
        .zip(identity.filter(|identity| !identity.is_empty()))
        .map(|((_, cloud_root), identity)| DiskFolder {
            cloud_root: cloud_root.to_string(),
            identity,
        }))
}

/// Records where the adopted local root is: `root`, with its links
/// resolved, as the paths of the sync index and of the queue start.
/// When the profile adopted its root at another path, everything that
/// it holds about the files of that folder goes in the same write
/// ([`DurableStateDb::forget_the_local_folder`]). Returns whether it
/// did. The folder at `root` is the one of the profile when this is
/// called: the user answered for it, it carries the recorded marker, or
/// the profile holds for it until it takes its marker.
pub fn settle_local_path(
    state_db: &mut DurableStateDb,
    root: &Path,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    // A state value is text. A root that is none has no record, and
    // reads as a root of an older build.
    let Some(text) = root.to_str() else {
        return Ok(false);
    };
    let recorded = recorded_place(state_db, RootSide::Local)?;
    // The text decides, and not whether the two name one folder: the
    // rows are keyed by the text of the path. The same folder under
    // another spelling (a root whose capitals changed on a volume that
    // folds case, a link where the folder was) leaves every row under
    // a path that nothing reads.
    let moved = recorded.as_deref().is_some_and(|recorded| recorded != text);
    state_db.in_one_write(|state_db| {
        if moved {
            let forgotten = state_db.forget_the_local_folder(now)?;
            crate::logging::info(
                "The local root is at another path; dropped the sync index, the queue, and the failures of the path before",
                &[
                    ("from", recorded.clone().unwrap_or_default()),
                    ("to", text.to_string()),
                    ("index_rows", forgotten.index_rows.to_string()),
                    ("queued_intents", forgotten.queued.to_string()),
                    ("failed_intents", forgotten.failed.to_string()),
                ],
            );
        } else {
            // What the profile queued while its configuration named a
            // folder that it never took.
            let strangers = state_db.discard_queued_outside(root)?;
            if strangers > 0 {
                crate::logging::info(
                    "Dropped queued intents for paths outside the local root",
                    &[
                        ("root", text.to_string()),
                        ("queued_intents", strangers.to_string()),
                    ],
                );
            }
        }
        if recorded.as_deref() != Some(text) {
            state_db.set_state(RootSide::Local.place_key(), text, now)?;
        }
        Ok(moved)
    })
}

/// How the disk of the local root at `root` takes names, as `ask` says it.
fn names_of_the_local_disk(root: &Path, ask: fn(&Path) -> DiskNames) -> DiskNames {
    #[cfg(test)]
    if let Some(names) = DISK_NAMES.with(|names| names.borrow().clone()) {
        return names;
    }
    ask(root)
}

/// How the disk of the local root at `root` takes names, for a profile whose
/// note says `noted`. It can ask a server, so a worker calls it.
pub(crate) fn names_of_the_local_root(root: &Path, noted: &DiskNames) -> DiskNames {
    asked_again(names_of_the_local_disk(root, DiskNames::of), noted, root)
}

/// `found` for the root at `root`, with the word of the server where a share
/// joined capitals and seems to keep them apart now.
fn asked_again(found: DiskNames, noted: &DiskNames, root: &Path) -> DiskNames {
    found.with_the_word_of_the_server(noted, || {
        #[cfg(test)]
        if let Some(answer) = SERVER_SAYS.get() {
            return answer.map_err(std::io::Error::from);
        }
        root_marker::the_server_joins_capitals(root)
    })
}

/// How the disk of the cloud root takes names, for a cloud folder on a disk
/// whose note says `noted`. It asks that disk, so a worker calls it.
pub(crate) fn names_of_the_cloud_disk(
    provider: &dyn vapor_providers::Provider,
    cloud_root: &str,
    noted: &DiskNames,
) -> DiskNames {
    #[cfg(test)]
    if let Some(names) = CLOUD_DISK_NAMES.with(|names| names.borrow().clone()) {
        return asked_again(names, noted, Path::new(cloud_root));
    }
    match provider.root_on_this_device(cloud_root) {
        Ok(Some(root)) => asked_again(DiskNames::of(&root), noted, &root),
        _ => DiskNames::default(),
    }
}

/// Whether nothing says that the disk of `root` takes names in another way
/// than the one that the profile noted. The engine asks it before each job.
/// So it opens a file only where the note says that a share keeps capitals
/// apart: there a look that misses a name can hide the step that costs a file.
fn takes_names_as_noted(state_db: &DurableStateDb, root: &Path) -> bool {
    match state_db.state(constants::state::LOCAL_ROOT_NAMES_KEY) {
        Ok(Some(noted)) => {
            let noted = DiskNames::read(&noted.value);
            let ask = match noted.joins_capitals {
                Some(false) => DiskNames::of,
                _ => DiskNames::at_a_look,
            };
            !noted.differs_from(&names_of_the_local_disk(root, ask))
        }
        Ok(None) => true,
        Err(_) => false,
    }
}

/// Drops the sync index when the adopted root is on a disk that takes names
/// in another way than the disk before. The user copied the folder: where the
/// new disk joins `Photos` and `photos`, or `A.txt` and `a.txt`, the copy
/// holds one of the two, and the row of the other one would read as a
/// removal. With no row, nothing is deleted on either side. Returns whether
/// the index went. The first note drops nothing, and a disk that says nothing
/// changes nothing. `found` is what the worker that looked at the root read.
pub fn settle_local_names(
    state_db: &mut DurableStateDb,
    root: &Path,
    found: DiskNames,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    settle_names(
        state_db,
        RootSide::Local,
        &root.display().to_string(),
        found,
        now,
    )
}

/// [`settle_local_names`] for the cloud root at `cloud_root`, with the names
/// that a worker `found`. The file that the copy of a cloud folder does not
/// hold would read as removed in the cloud, and the file of another name as
/// an edit there.
pub fn settle_cloud_names(
    state_db: &mut DurableStateDb,
    cloud_root: &str,
    found: DiskNames,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    settle_names(state_db, RootSide::Cloud, cloud_root, found, now)
}

/// What the profile noted of the disk of the root on `side`.
pub(crate) fn noted_names(
    state_db: &DurableStateDb,
    side: RootSide,
) -> Result<DiskNames, StateDbError> {
    let noted = state_db.state(side.names_key())?;
    Ok(noted.map_or_else(DiskNames::default, |entry| DiskNames::read(&entry.value)))
}

fn settle_names(
    state_db: &mut DurableStateDb,
    side: RootSide,
    root: &str,
    found: DiskNames,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let key = side.names_key();
    let noted = state_db.state(key)?.map(|entry| entry.value);
    let before = noted.as_deref().map(DiskNames::read).unwrap_or_default();
    let differs = before.differs_from(&found);
    // What the disk before said is no answer of another disk.
    let names = if differs { found } else { found.or(before) };
    let text = names.text();
    if noted.as_ref() == Some(&text) || names == DiskNames::default() {
        return Ok(false);
    }
    state_db.in_one_write(|state_db| {
        if differs {
            let rows = state_db.forget_the_sync_index()?;
            crate::logging::info(
                "A sync root is on a disk that takes names in another way; dropped the sync index of the disk before",
                &[
                    ("side", side.label().to_string()),
                    ("root", root.to_string()),
                    ("names_before", noted.clone().unwrap_or_default()),
                    ("names_now", text.clone()),
                    ("index_rows", rows.to_string()),
                ],
            );
        }
        state_db.set_state(key, &text, now)?;
        Ok(differs)
    })
}

/// Says whether the rows hold the number of each file and the time of its last
/// change, and takes both off all of them when something else gave them than the
/// folder and the volume that are here now. After the restore of a disk each file
/// has others, and none was replaced or changed. Returns whether the numbers of a
/// folder before went. A look that fails changes nothing, and neither does a folder
/// with no marker: the disk of the root can have left.
pub fn settle_file_numbers(
    state_db: &mut DurableStateDb,
    root: &Path,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let Ok(found) = what_gives_the_numbers(root) else {
        return Ok(false);
    };
    if std::fs::symlink_metadata(root_marker::marker_path(root)).is_err() {
        return Ok(false);
    }
    let key = constants::state::LOCAL_ROOT_NUMBERS_KEY;
    let noted = state_db.state(key)?.map(|entry| entry.value);
    if noted != found {
        state_db.in_one_write(|state_db| {
            let rows = state_db.forget_the_numbers_of_files()?;
            if noted.is_some() {
                crate::logging::info(
                    "Another volume or folder gives the files their numbers; dropped the ones of the sync index",
                    &[
                        ("path", root.display().to_string()),
                        ("index_rows", rows.to_string()),
                    ],
                );
            }
            match &found {
                Some(found) => state_db.set_state(key, found, now).map(|_| ()),
                None => state_db.delete_state(key).map(|_| ()),
            }
        })?;
    }
    state_db.keep_the_numbers_of_files(found.is_some());
    let keeps_change_times = vapor_platform::fs_ops::volume_keeps_change_times(root);
    #[cfg(test)]
    let keeps_change_times = keeps_change_times && !NO_CHANGE_TIMES.get();
    state_db.keep_the_change_times_of_files(found.is_some() && keeps_change_times);
    Ok(noted.is_some() && noted != found)
}

/// The value of [`constants::state::LOCAL_ROOT_NUMBERS_KEY`] for `root`.
/// `None` on a volume that keeps no numbers. No time of the folder counts on a
/// Mac: `tar` and `rsync` give the folder that they fill an older date.
fn what_gives_the_numbers(root: &Path) -> std::io::Result<Option<String>> {
    #[cfg(test)]
    if NOTHING_TELLS_FOLDERS_APART.get() {
        return Ok(None);
    }
    if !vapor_platform::fs_ops::volume_keeps_numbers(root)? {
        return Ok(None);
    }
    let folder = what_tells_a_folder_inside(root)
        .ok_or_else(|| std::io::Error::other("nothing tells the folder"))?;
    #[cfg(test)]
    let pinned = VOLUME_MARK.with(|mark| mark.borrow().clone());
    #[cfg(not(test))]
    let pinned = None;
    let mark = match pinned {
        Some(mark) => Some(mark),
        None => vapor_platform::fs_ops::mark_of_the_volume_of(root)?,
    };
    let volume = mark.map_or_else(
        || constants::state::NAMES_NOT_SAID.to_string(),
        |mark| digest_of_a_volume(&mark),
    );
    Ok(Some(format!("{folder} {volume}")))
}

/// The place of a cloud root as one state value: the provider on the
/// first line, then the folder path. A path alone does not say where a
/// folder is: `/Vapor` of one provider is no folder of another.
fn cloud_place(provider: &str, cloud_root: &str) -> String {
    format!("{provider}\n{cloud_root}")
}

/// Whether the record `place` names `cloud_root` of `provider`. Two
/// spellings of one path (a slash at the end) are one place.
fn is_cloud_place(place: &str, provider: &str, cloud_root: &str) -> bool {
    place
        .split_once('\n')
        .is_some_and(|(recorded_provider, recorded_root)| {
            recorded_provider == provider && Path::new(recorded_root) == Path::new(cloud_root)
        })
}

/// The ids of the folders on the way to the cloud root, the root last,
/// as the provider last found them for `cloud_root` of `provider`.
/// Empty with no record, and with a record for another place.
pub fn recorded_cloud_ancestry(
    state_db: &DurableStateDb,
    provider: &str,
    cloud_root: &str,
) -> Result<Vec<String>, StateDbError> {
    let Some(entry) = state_db.state(constants::state::CLOUD_ROOT_ANCESTRY_KEY)? else {
        return Ok(Vec::new());
    };
    let mut parts = entry.value.splitn(3, '\n');
    let (Some(recorded_provider), Some(recorded_root), Some(ids)) =
        (parts.next(), parts.next(), parts.next())
    else {
        return Ok(Vec::new());
    };
    if !is_cloud_place(
        &cloud_place(recorded_provider, recorded_root),
        provider,
        cloud_root,
    ) {
        return Ok(Vec::new());
    }
    Ok(ids.lines().map(str::to_string).collect())
}

/// Records the ids of [`recorded_cloud_ancestry`]. No id drops the
/// record.
pub fn record_cloud_ancestry(
    state_db: &mut DurableStateDb,
    provider: &str,
    cloud_root: &str,
    ancestry: &[String],
    now: SystemTime,
) -> Result<(), StateDbError> {
    if ancestry.is_empty() {
        return state_db
            .delete_state(constants::state::CLOUD_ROOT_ANCESTRY_KEY)
            .map(|_| ());
    }
    let mut value = cloud_place(provider, cloud_root);
    for id in ancestry {
        value.push('\n');
        value.push_str(id);
    }
    state_db
        .set_state(constants::state::CLOUD_ROOT_ANCESTRY_KEY, &value, now)
        .map(|_| ())
}

/// What a profile recorded about the cloud root that it adopted, set
/// against the cloud root that the configuration names now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdoptedCloudRoot {
    pub identity: String,
    /// The configuration names another place than the adopted one:
    /// another path, or another provider. The user set it. A root that
    /// is missing there is not the adopted root gone away.
    pub elsewhere: bool,
    /// The path of the adopted root, when it is a path of the same
    /// provider: only the provider can say whether another spelling
    /// of it names the same folder.
    pub adopted_at: Option<String>,
    /// What the profile recorded about a folder that it makes at that
    /// place: a place that the user set and that held none, or the
    /// answer `recreate`.
    pub creation: CloudCreation,
    /// How its disk took names, for a cloud folder on a disk.
    pub names: DiskNames,
}

/// The record that the profile makes the cloud folder at the place that
/// the configuration names, as it counts now.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum CloudCreation {
    /// No record for this place, or one with no identity that is old.
    #[default]
    None,
    /// The record has no identity and is recent: a try is on its way,
    /// or ended with no identity (a create whose answer did not come).
    /// A folder at the place can be the one that it made.
    Recent,
    /// A try made the folder at the place, or found it there, and it
    /// has this identity. No time limits it: a try after a long wait (a
    /// device that slept) still knows its folder.
    Made(String),
}

impl CloudCreation {
    pub fn is_recorded(&self) -> bool {
        *self != Self::None
    }

    /// Whether the folder at the place, which has the identity `found`,
    /// is the one that the profile makes.
    pub fn made(&self, found: Option<&str>) -> bool {
        match self {
            Self::None => false,
            Self::Recent => true,
            Self::Made(identity) => found == Some(identity.as_str()),
        }
    }
}

/// The place in a record of [`record_cloud_creation`], and the identity
/// of the folder that a try made there, when it has one.
fn creation_record(value: &str) -> (&str, Option<&str>) {
    match value.match_indices('\n').nth(1) {
        Some((at, _)) => (
            &value[..at],
            Some(&value[at + 1..]).filter(|identity| !identity.is_empty()),
        ),
        None => (value, None),
    }
}

pub fn adopted_cloud_root(
    state_db: &DurableStateDb,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<Option<AdoptedCloudRoot>, StateDbError> {
    let Some(identity) = recorded_identity(state_db, RootSide::Cloud)? else {
        return Ok(None);
    };
    let place = recorded_place(state_db, RootSide::Cloud)?;
    let elsewhere = place
        .as_deref()
        .is_some_and(|place| !is_cloud_place(place, provider, cloud_root));
    let adopted_at = place
        .as_deref()
        .and_then(|place| place.split_once('\n'))
        .filter(|(recorded_provider, _)| *recorded_provider == provider)
        .map(|(_, recorded_root)| recorded_root.to_string());
    // A record with no identity is for the attempt that it was written
    // for. A folder that is at the place long after it is one that
    // somebody else made, and it asks. A clock that went back makes the
    // record old.
    let recent = |written: SystemTime| {
        now.duration_since(written)
            .is_ok_and(|age| age.as_secs() <= constants::engine::CLOUD_ROOT_CREATION_RECORD_SECONDS)
    };
    let creation = match state_db.state(constants::state::CLOUD_ROOT_PENDING_KEY)? {
        Some(entry) => match creation_record(&entry.value) {
            (place, _) if !is_cloud_place(place, provider, cloud_root) => CloudCreation::None,
            (_, Some(made)) => CloudCreation::Made(made.to_string()),
            (_, None) if recent(entry.updated_at) => CloudCreation::Recent,
            (_, None) => CloudCreation::None,
        },
        None => CloudCreation::None,
    };
    Ok(Some(AdoptedCloudRoot {
        identity,
        elsewhere,
        adopted_at,
        creation,
        names: noted_names(state_db, RootSide::Cloud)?,
    }))
}

/// Records that the profile makes the folder at this place, before it
/// is made: at a place that the user set, or for the answer
/// `recreate`. A daemon that stops after the folder is there and before
/// its adoption is recorded finds a folder with an identity that it
/// does not know. With this record, the next start takes that folder
/// as its own and does not ask about it.
pub fn record_cloud_creation(
    state_db: &mut DurableStateDb,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    state_db
        .set_state(
            constants::state::CLOUD_ROOT_PENDING_KEY,
            &cloud_place(provider, cloud_root),
            now,
        )
        .map(|_| ())
}

/// Puts into the record of [`record_cloud_creation`] for this place
/// what a try learned about the folder that it made there. With the
/// identity of the folder, the record knows the folder by it from then
/// on, and not by the time of the try. With none, the try found no
/// folder at the place, and its create returned or got no answer: it
/// may have made a folder that it could not read. The record then
/// holds no identity, and counts from this try. An identity that it
/// held is of a folder that is gone. With no record for this place,
/// nothing is written.
pub fn note_made_cloud_folder(
    state_db: &mut DurableStateDb,
    provider: &str,
    cloud_root: &str,
    identity: Option<&str>,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let key = constants::state::CLOUD_ROOT_PENDING_KEY;
    let Some(entry) = state_db.state(key)? else {
        return Ok(());
    };
    let (place, made) = creation_record(&entry.value);
    if !is_cloud_place(place, provider, cloud_root) {
        return Ok(());
    }
    let value = match identity.filter(|identity| !identity.is_empty()) {
        Some(identity) if made == Some(identity) => return Ok(()),
        Some(identity) => format!("{place}\n{identity}"),
        None => place.to_string(),
    };
    state_db.set_state(key, &value, now).map(|_| ())
}

/// Drops the record of [`record_cloud_creation`]: the place it names
/// has a folder that the profile did not make, or the profile is back
/// at its adopted root.
pub fn forget_cloud_creation(state_db: &mut DurableStateDb) -> Result<(), StateDbError> {
    state_db
        .delete_state(constants::state::CLOUD_ROOT_PENDING_KEY)
        .map(|_| ())
}

/// The local root that a `recreate` answer makes: the answer, the path,
/// and the id of the marker that a worker writes into the folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalCreation {
    pub decision_id: i64,
    pub root_id: String,
}

/// The folder that is at a root in place of the adopted one. A question
/// about a replaced root names it in its evidence, and the answer is for
/// that folder only.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FoundFolder {
    /// The id of its marker, or the id that the provider has for it.
    /// `None` for a folder that Vapor never adopted.
    pub identity: Option<String>,
    /// What tells a local folder from another one at the same path, with
    /// a marker in it or with none ([`what_tells_the_folder`]).
    pub folder: Option<String>,
}

impl FoundFolder {
    /// A folder that is known by its identity alone.
    pub fn with_identity(identity: Option<String>) -> Self {
        Self {
            identity,
            folder: None,
        }
    }

    /// The folder that the evidence of a question names. A question
    /// about a missing root names none.
    pub fn named_by(evidence: &serde_json::Value) -> Self {
        let text = |key: &str| evidence[key].as_str().map(str::to_string);
        Self {
            identity: text(FOUND_IDENTITY),
            folder: text(FOUND_FOLDER),
        }
    }

    /// The evidence of the question about this folder at the root of
    /// `side`.
    pub fn evidence(&self, side: RootSide, root: &str) -> serde_json::Value {
        serde_json::json!({
            "side": side.label(),
            "root": root,
            FOUND_IDENTITY: self.identity,
            FOUND_FOLDER: self.folder,
        })
    }

    /// Whether this folder, which a question named, is the one that is
    /// there `now`. One that had no marker is the same folder with a
    /// marker in it: an answer whose write did not land gave it one, or
    /// another profile on the folder did.
    pub fn is_still(&self, now: &Self) -> bool {
        match (&self.identity, &now.identity) {
            (None, None) => self.folder == now.folder,
            (None, Some(_)) => self.folder.is_some() && self.folder == now.folder,
            (named, found) => named == found,
        }
    }
}

const FOUND_IDENTITY: &str = "found_identity";
const FOUND_FOLDER: &str = "found_folder";

/// How a record of [`what_tells_the_folder`] for a folder known by the
/// mark of its volume starts.
const VOLUME_MARK_PREFIX: &str = "volume-";

#[cfg(test)]
thread_local! {
    /// Every volume is one that does not tell its folders apart, for the code
    /// that runs on this thread.
    pub(crate) static NOTHING_TELLS_FOLDERS_APART: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// The volume keeps the number of a file, and no time of its last change, as
    /// HFS+ does.
    pub(crate) static NO_CHANGE_TIMES: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// What tells the folder at `path`, inside a root, from another one at the
/// same path ([`vapor_platform::fs_ops::what_tells_a_folder`]).
pub(crate) fn what_tells_a_folder_inside(path: &Path) -> Option<String> {
    #[cfg(test)]
    if NOTHING_TELLS_FOLDERS_APART.get() {
        return None;
    }
    vapor_platform::fs_ops::what_tells_a_folder(path)
}

/// What tells the folder at `root` from another one at the same path:
/// its number on the volume and the time when it was made. The number
/// alone does not: the top folder of each volume has the same one. The
/// number of the volume is no part of it, because a disk can get another
/// one each time that it is connected. FAT and exFAT keep no such time
/// for their top folder, the top folder of a card: that folder is known
/// by the mark of its volume ([`vapor_platform::fs_ops::volume_mark`]).
/// `None` for a folder with neither. A folder that the system does not
/// show is an error, and never another folder.
pub(crate) fn what_tells_the_folder(root: &Path) -> std::io::Result<Option<String>> {
    let metadata = std::fs::metadata(root)?;
    let made = metadata
        .created()
        .ok()
        .and_then(|made| made.duration_since(SystemTime::UNIX_EPOCH).ok())
        .filter(|made| !made.is_zero());
    #[cfg(test)]
    let made = made.filter(|_| !NO_FOLDER_TIME.with(std::cell::Cell::get));
    let node = vapor_platform::fs_ops::node_of_metadata(&metadata);
    if let Some(made) = made {
        let number = node
            .map(|node| node.number_on_the_volume().to_string())
            .unwrap_or_default();
        return Ok(Some(format!("{number}-{}", made.as_nanos())));
    }
    #[cfg(test)]
    let pinned = VOLUME_MARK.with(|mark| mark.borrow().clone());
    #[cfg(not(test))]
    let pinned = None;
    let mark = match pinned {
        Some(mark) => mark,
        None => match vapor_platform::fs_ops::volume_mark(root)? {
            Some(mark) => mark,
            None => return Ok(None),
        },
    };
    // The disk can leave between the two reads, and another folder take
    // the path: the mark is of the folder that was read, or of none.
    if vapor_platform::fs_ops::node_of_metadata(&std::fs::metadata(root)?) != node {
        return Err(std::io::Error::other(
            "another folder took the path while Vapor read it",
        ));
    }
    Ok(Some(digest_of_a_volume(&mark)))
}

/// A digest of the mark of a volume: the record shows in the evidence of a
/// question, and a mark can name a card of the user.
fn digest_of_a_volume(mark: &str) -> String {
    let digest = Sha256::digest(mark.as_bytes());
    let digest: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{VOLUME_MARK_PREFIX}{digest}")
}

/// Makes a folder at `root` that is another one than the last folder
/// there. A clock can give two folders one time, and the number of a
/// folder that went can be given again, so it is made until the two are
/// told apart.
#[cfg(test)]
pub(crate) fn another_folder_at(root: &Path) {
    thread_local! {
        static MADE: std::cell::RefCell<std::collections::HashSet<String>> = Default::default();
    }
    // A clock that does not move, or a volume that gives each new
    // folder the time of the last one, would loop for ever.
    const TRIES: usize = 10_000;
    for _ in 0..TRIES {
        std::fs::create_dir_all(root).expect("another folder");
        let folder = what_tells_the_folder(root)
            .expect("read")
            .expect("its number and its time");
        if MADE.with(|made| made.borrow_mut().insert(folder)) {
            return;
        }
        vapor_platform::fs_ops::remove_empty_folder(root).expect("made again");
    }
    panic!(
        "{TRIES} folders made at {} had a number and a time that an earlier folder had: \
         the clock of the volume does not move",
        root.display()
    );
}

/// What the profile recorded of the folder of its local root when the
/// marker could not be written ([`what_tells_the_folder`]). `None` for
/// a root with a marker, and for one with no creation time on a volume
/// with no mark.
pub fn recorded_local_folder(state_db: &DurableStateDb) -> Result<Option<String>, StateDbError> {
    Ok(state_db
        .state(constants::state::LOCAL_ROOT_FOLDER_KEY)?
        .map(|entry| entry.value))
}

/// Whether the profile holds for a local root that nothing tells from
/// another folder ([`RootStatus::Unknown`]): a folder was at the path,
/// and it has no marker and nothing that the profile could record of
/// it. The record outlives a restart, so the hold does too, and a
/// folder that leaves is waited for and not made again.
pub fn local_root_is_unknown(state_db: &DurableStateDb) -> Result<bool, StateDbError> {
    Ok(
        recorded_identity(state_db, RootSide::Local)?.is_some_and(|identity| identity.is_empty())
            && recorded_local_folder(state_db)?.is_none(),
    )
}

/// Whether the profile adopted its root of `side`. One that it holds for
/// because nothing tells it from another folder is not adopted yet
/// ([`local_root_is_unknown`]).
pub fn has_adopted(state_db: &DurableStateDb, side: RootSide) -> Result<bool, StateDbError> {
    Ok(recorded_identity(state_db, side)?.is_some()
        && !(side == RootSide::Local && local_root_is_unknown(state_db)?))
}

/// Whether `look` found the root of `side` that the profile adopted. As the
/// check of a root does, it goes by the marker or the id in the account,
/// and for a local root that took no marker by the record of its folder.
pub fn is_the_adopted_root(
    state_db: &DurableStateDb,
    side: RootSide,
    look: &SourceLook,
) -> Result<bool, StateDbError> {
    let Some(recorded) = recorded_identity(state_db, side)? else {
        return Ok(false);
    };
    if !recorded.is_empty() {
        return Ok(look.root.as_deref() == Some(recorded.as_str()));
    }
    Ok(match side {
        RootSide::Local => look.folder.is_some() && recorded_local_folder(state_db)? == look.folder,
        // The provider gives no root an identity: its place tells it.
        RootSide::Cloud => look.root.is_none(),
    })
}

/// Makes the next look at `root` a first contact when the profile holds
/// for a local root at another path ([`local_root_is_unknown`]). It
/// adopted no folder there, and the user chose this one in its place, so
/// nothing is asked about it. What the profile holds about the files of
/// the path before goes in the same write, with what the user confirmed
/// for a mirror of that path. A confirmation for the mirror of `mode`,
/// this path, and `cloud_root` stays.
///
/// Only a path that leads to another folder now is another path. One
/// that leads to no folder can be the same one with its disk away, and a
/// folder has another name after its capitals changed or a folder above
/// it became a link: the hold stands.
pub fn leave_an_unknown_local_root(
    state_db: &mut DurableStateDb,
    mode: vapor_shared::SyncMode,
    root: &Path,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let folder = |path: &Path| {
        vapor_shared::paths::canonicalize(path)
            .ok()
            .filter(|folder| folder.is_dir())
    };
    let Some(place) = recorded_place(state_db, RootSide::Local)? else {
        return Ok(());
    };
    let Some(chosen) = folder(root) else {
        return Ok(());
    };
    if folder(Path::new(&place)).as_ref() == Some(&chosen) || !local_root_is_unknown(state_db)? {
        return Ok(());
    }
    state_db.in_one_write(|state_db| {
        state_db.delete_state(RootSide::Local.state_key())?;
        // The path before goes too: with it, a hold that starts at this
        // path would read as one for the path before until the runtime
        // records this one.
        state_db.delete_state(RootSide::Local.place_key())?;
        state_db.forget_the_local_folder(now)?;
        crate::one_way::end_acknowledgement_of_another_mirror(
            state_db, mode, &chosen, provider, cloud_root, now,
        )
    })
}

/// Why a worker could not write the marker of a local root, and what
/// tells the folder from another one without it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoMarker {
    pub cause: String,
    /// [`what_tells_the_folder`] after the write: `None` for a folder
    /// with no creation time on a volume with no mark.
    pub folder: Option<String>,
    /// The volume has no room, or the quota of the user is used up.
    pub full: bool,
}

impl NoMarker {
    /// An error where the folder cannot be read after the write: it can
    /// have gone, or another folder can be at the path.
    fn of(root: &Path, error: &std::io::Error) -> std::io::Result<Self> {
        Ok(Self {
            cause: error.to_string(),
            folder: what_tells_the_folder(root)?,
            full: matches!(
                error.kind(),
                std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
            ),
        })
    }

    /// Why nothing tells the folder at `root` from another one, or
    /// `None` when its record does.
    pub fn unknown(&self, root: &Path) -> Option<UnknownRoot> {
        match (&self.folder, self.full) {
            (Some(_), _) => None,
            (None, true) => Some(UnknownRoot::no_room(root)),
            (None, false) => Some(UnknownRoot::no_marker(root, Some(&self.cause))),
        }
    }
}

/// What a record of [`what_tells_the_folder`] knows the folder by, as
/// the field of a log line.
fn known_by(folder: &str) -> (&'static str, String) {
    let by = if folder.starts_with(VOLUME_MARK_PREFIX) {
        "volume mark"
    } else {
        "number and creation time"
    };
    ("known_by", by.to_string())
}

/// The log line of a local root that is adopted by its folder, with no
/// marker.
fn note_no_marker(root: &Path, no_marker: &NoMarker) {
    let mut fields = vec![
        ("path", root.display().to_string()),
        ("error", no_marker.cause.clone()),
    ];
    fields.extend(no_marker.folder.as_deref().map(known_by));
    crate::logging::warning(
        "Cannot write the root marker into the local root; Vapor knows the folder without it, and tries the marker again at each check",
        &fields,
    );
}

/// Records the local root that a worker adopted: the identity of its
/// marker, or none and the folder that tells it from another one.
fn record_local_root(
    state_db: &mut DurableStateDb,
    adopted: &Result<MarkerSeen, NoMarker>,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let (identity, folder) = match adopted {
        Ok(seen) => (seen.root_id.as_str(), None),
        Err(no_marker) => ("", no_marker.folder.as_deref()),
    };
    record_identity(state_db, RootSide::Local, identity, now)?;
    record_marker_seen(state_db, adopted.as_ref().ok(), now)?;
    let key = constants::state::LOCAL_ROOT_FOLDER_KEY;
    match folder {
        Some(folder) => state_db.set_state(key, folder, now).map(|_| ()),
        None => state_db.delete_state(key).map(|_| ()),
    }
}

/// Records, before a worker writes the marker, the id that the answer
/// `decision_id` gives the local root that it makes at `root`. When the
/// write of the answer does not land (a full disk, a stop before the
/// tick that harvests the worker), the next look finds a marker that
/// the profile did not adopt. With this record, the folder is the
/// answer's, and the answer is applied, not asked again.
pub fn record_local_creation(
    state_db: &mut DurableStateDb,
    decision_id: i64,
    root: &Path,
    now: SystemTime,
) -> Result<LocalCreation, StateDbError> {
    let creation = LocalCreation {
        decision_id,
        root_id: root_marker::new_root_id(now),
    };
    state_db.set_state(
        constants::state::LOCAL_ROOT_PENDING_KEY,
        &format!(
            "{}\n{}\n{}",
            creation.decision_id,
            creation.root_id,
            root.display()
        ),
        now,
    )?;
    Ok(creation)
}

/// The record of [`record_local_creation`] for the local root at
/// `root`. It counts while its answer waits to be applied and the
/// profile is on the path that it names. A record that does not count
/// goes: the answer was applied or closed, or the profile is on
/// another folder.
pub fn local_creation(
    state_db: &mut DurableStateDb,
    root: &Path,
) -> Result<Option<LocalCreation>, StateDbError> {
    let Some(entry) = state_db.state(constants::state::LOCAL_ROOT_PENDING_KEY)? else {
        return Ok(None);
    };
    let mut parts = entry.value.splitn(3, '\n');
    let creation = match (parts.next(), parts.next(), parts.next()) {
        (Some(decision_id), Some(root_id), Some(path))
            if !root_id.is_empty() && same_local_folder(Path::new(path), root) =>
        {
            decision_id.parse().ok().map(|decision_id| LocalCreation {
                decision_id,
                root_id: root_id.to_string(),
            })
        }
        _ => None,
    };
    if let Some(creation) = creation
        && state_db
            .decision(creation.decision_id)?
            .is_some_and(|decision| decision.waits_to_be_applied())
    {
        return Ok(Some(creation));
    }
    forget_local_creation(state_db)?;
    Ok(None)
}

/// Drops the record of [`record_local_creation`].
pub fn forget_local_creation(state_db: &mut DurableStateDb) -> Result<(), StateDbError> {
    state_db
        .delete_state(constants::state::LOCAL_ROOT_PENDING_KEY)
        .map(|_| ())
}

/// Drops the record of [`record_local_creation`] when it is the one of
/// the answer `decision_id`, which was applied or closed.
pub fn forget_local_creation_of(
    state_db: &mut DurableStateDb,
    decision_id: i64,
) -> Result<(), StateDbError> {
    let names_it = state_db
        .state(constants::state::LOCAL_ROOT_PENDING_KEY)?
        .is_some_and(|entry| entry.value.split('\n').next() == Some(&decision_id.to_string()));
    if names_it {
        forget_local_creation(state_db)?;
    }
    Ok(())
}

/// Records the cloud root that the provider just adopted: its identity
/// and its place. When the profile had adopted another folder before,
/// the sync index goes in the same write, and the next whole-scope
/// scan merges the two sides. The rows describe the objects of the
/// folder before, and read against this one each of them is a file
/// that the cloud deleted. With no row, nothing is deleted on either
/// side. Every question about a path goes in that write too, with an
/// answer to one that was not applied yet: it is about the folder
/// before, and an answer would act on this one. The position in the
/// changes feed goes too: it is a position in the feed of the folder
/// before, and another provider cannot read it.
///
/// A folder of another provider also ends, in the same write, the
/// acknowledgement of a one-way mode (another provider is another pair of
/// roots), the slowdown that the provider before asked for, and the work that it
/// still owed. A folder before on a disk is noted: what a stopped
/// deletion took out there still goes back
/// ([`crate::left_cloud_folders`]). Returns whether the profile had
/// another folder before.
///
/// `names` is how the disk of the folder takes names. For the first contact of
/// a mirror with the folder that it copies from, `source` is its fingerprint
/// and what a look found: the same write compares the folder with the one that
/// the user confirmed.
pub fn adopt_cloud_on(
    state_db: &mut DurableStateDb,
    provider: &str,
    cloud_root: &str,
    identity: &str,
    names: &DiskNames,
    source: Option<(&str, &SourceLook)>,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let (dropped, ended) = state_db.in_one_write(|state_db| {
        let another_folder = recorded_identity(state_db, RootSide::Cloud)?.is_some();
        let another_provider =
            adopted_cloud_provider(state_db)?.is_some_and(|recorded| recorded != provider);
        if another_provider {
            crate::one_way::end_acknowledgement(state_db, now)?;
            state_db.delete_state(constants::state::RETRY_SLOWDOWN_UNTIL_KEY)?;
        }
        let ended = crate::follow_ups::end_the_records_of_other_providers(state_db, provider)?;
        let mut dropped = None;
        if another_folder {
            let rows = state_db.forget_the_sync_index()?;
            for cursor in
                state_db.states_with_prefix(constants::provider::CHANGES_CURSOR_STATE_KEY_PREFIX)?
            {
                state_db.delete_state(&cursor.key)?;
            }
            state_db.set_state(constants::state::MERGE_WITHOUT_DELETIONS_KEY, "1", now)?;
            dropped = Some((rows, state_db.withdraw_path_questions(now)?));
            state_db.forget_what_was_out_in_the_folder_before()?;
            state_db.end_the_waits_for_the_cloud_before(now)?;
        }
        crate::left_cloud_folders::note_the_one_before(
            state_db, provider, cloud_root, identity, now,
        )?;
        record_identity(state_db, RootSide::Cloud, identity, now)?;
        // The folder can be on another disk than the one before. The note of
        // this one is in the write that adopts the folder: files sync at once,
        // and the disk can change before the next check of the root.
        state_db.delete_state(RootSide::Cloud.names_key())?;
        settle_cloud_names(state_db, cloud_root, names.clone(), now)?;
        state_db.set_state(
            RootSide::Cloud.place_key(),
            &cloud_place(provider, cloud_root),
            now,
        )?;
        forget_cloud_creation(state_db)?;
        if let Some((mirror, look)) = source {
            crate::one_way::settle_the_source(state_db, mirror, look, now)?;
        }
        Ok((dropped, ended))
    })?;
    // Said after the write: one that fails drops nothing, and the next
    // try would say it again.
    crate::follow_ups::log_the_end_of_records(provider, ended);
    if let Some((rows, questions)) = &dropped {
        crate::logging::info(
            "The cloud root is another folder; dropped the sync index and the questions about paths of the folder before",
            &[
                ("cloud_root", cloud_root.to_string()),
                ("index_rows", rows.to_string()),
                ("questions", questions.to_string()),
            ],
        );
    }
    Ok(dropped.is_some())
}

/// [`adopt_cloud_on`] for a test that has no disk and no mirror at hand.
#[cfg(test)]
pub fn adopt_cloud(
    state_db: &mut DurableStateDb,
    provider: &str,
    cloud_root: &str,
    identity: &str,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let names = DiskNames::default();
    adopt_cloud_on(state_db, provider, cloud_root, identity, &names, None, now)
}

/// Records where the adopted cloud root is, when the record is missing
/// or names another place: a root that an older build adopted, and the
/// adopted folder under a path that the user gave it. The folder at
/// `cloud_root` carries the recorded identity when this is called, on a disk
/// that takes names as `names` says. Returns whether the folder is at another
/// place than before, which can be another disk: what waited for room at the
/// place before is due then.
pub fn note_cloud_place(
    state_db: &mut DurableStateDb,
    provider: &str,
    cloud_root: &str,
    names: DiskNames,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let place = cloud_place(provider, cloud_root);
    let before = recorded_place(state_db, RootSide::Cloud)?;
    let moved = before.as_ref().is_some_and(|before| *before != place);
    if moved {
        state_db.end_the_waits_for_the_cloud_before(now)?;
    }
    if before.as_ref() != Some(&place) {
        state_db.set_state(RootSide::Cloud.place_key(), &place, now)?;
    }
    if state_db
        .state(constants::state::CLOUD_ROOT_PENDING_KEY)?
        .is_some()
    {
        forget_cloud_creation(state_db)?;
    }
    settle_cloud_names(state_db, cloud_root, names, now)?;
    Ok(moved)
}

/// What a worker read of the marker of the local root: the identity in
/// it, and the size and the modification time of the file at that
/// read. The tick compares them with what the file has now, so the
/// tick thread never reads the marker itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkerSeen {
    pub root_id: String,
    pub size: u64,
    pub modified_ns: u128,
    /// The folder that carries it ([`FoundFolder::folder`]).
    pub folder: Option<String>,
}

impl MarkerSeen {
    fn found(&self) -> FoundFolder {
        FoundFolder {
            identity: Some(self.root_id.clone()),
            folder: self.folder.clone(),
        }
    }

    /// The reading as the state database keeps it.
    fn stamp(&self) -> String {
        format!("{} {}", self.size, self.modified_ns)
    }
}

/// The size and the modification time of a file, as the state database
/// keeps them. `None` for a file with no modification time.
fn file_stamp(metadata: &std::fs::Metadata) -> Option<(u64, u128)> {
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((metadata.len(), modified))
}

#[cfg(test)]
thread_local! {
    /// The reads and writes of a marker's content on this thread: a test
    /// that ticks asserts that its own thread made none.
    pub(crate) static MARKER_CONTENT_IO: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Runs once right after a worker adopts a marker, before it reads
    /// the marker back: another writer at that moment.
    static AFTER_ADOPT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs once right before a worker adopts a marker, after its look
    /// at the folder: another writer at that moment.
    static BEFORE_ADOPT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs once right after a worker reads a marker, before it reads the
    /// folder that holds it: another folder at that moment.
    pub(crate) static AFTER_MARKER_READ: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Each write of a marker on this thread fails with this kind while
    /// it is set, as on a full disk, a full quota, or a read-only volume.
    pub(crate) static ADOPT_FAILS: std::cell::Cell<Option<std::io::ErrorKind>> =
        const { std::cell::Cell::new(None) };
    /// The volume keeps no creation time for a folder on this thread,
    /// as FAT and exFAT do for their top folder.
    pub(crate) static NO_FOLDER_TIME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The mark of the volume of a folder on this thread, read as the
    /// top folder of a card.
    pub(crate) static VOLUME_MARK: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
    /// What the disk of each local root says on this thread while it is
    /// set.
    pub(crate) static DISK_NAMES: std::cell::RefCell<Option<DiskNames>> =
        const { std::cell::RefCell::new(None) };
    /// The same for the disk of each cloud root.
    pub(crate) static CLOUD_DISK_NAMES: std::cell::RefCell<Option<DiskNames>> =
        const { std::cell::RefCell::new(None) };
    /// What the server of a share answers on this thread: whether it joins
    /// capitals.
    pub(crate) static SERVER_SAYS: std::cell::Cell<Option<Result<bool, std::io::ErrorKind>>> =
        const { std::cell::Cell::new(None) };
}

/// Clears [`ADOPT_FAILS`], [`NO_FOLDER_TIME`], [`VOLUME_MARK`],
/// [`DISK_NAMES`], [`CLOUD_DISK_NAMES`], [`SERVER_SAYS`], and
/// [`AFTER_MARKER_READ`] on this thread when it is
/// dropped, also when a test fails before they run out.
#[cfg(test)]
pub(crate) struct DiskHooks;

#[cfg(test)]
impl Drop for DiskHooks {
    fn drop(&mut self) {
        ADOPT_FAILS.set(None);
        NO_FOLDER_TIME.set(false);
        VOLUME_MARK.with(|mark| mark.borrow_mut().take());
        DISK_NAMES.take();
        CLOUD_DISK_NAMES.take();
        SERVER_SAYS.take();
        AFTER_MARKER_READ.with(|hook| hook.borrow_mut().take());
    }
}

/// Every read and write of the content of a local marker goes through
/// here, and runs on a worker.
fn marker_content_io<T>(io: impl FnOnce() -> T) -> T {
    #[cfg(test)]
    MARKER_CONTENT_IO.with(|count| count.set(count.get() + 1));
    io()
}

/// The marker of `root` with the stamp of its file, `Ok(None)` for no
/// marker (or a file of that name that is no marker). A file that
/// changes while it is read gives no reading: what was read may not be
/// what the stamp describes. Nor does a folder at `root` that changes:
/// the marker of one folder would go with what tells another one apart
/// ([`what_tells_the_folder`]). A folder that leaves and comes back inside the read, with
/// another one at the path for that moment, still passes, as a marker
/// file that does the same does.
fn read_marker_seen(root: &Path) -> Result<Option<MarkerSeen>, String> {
    let path = root_marker::marker_path(root);
    let cannot_read = |error: std::io::Error| cannot_read_reason(root, &path, &error);
    let stamp = || match std::fs::metadata(&path) {
        Ok(metadata) => Ok(Some(file_stamp(&metadata))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(cannot_read(error)),
    };
    let folder_before = what_tells_the_folder(root);
    let before = stamp()?;
    let marker = marker_content_io(|| root_marker::read_marker(root)).map_err(cannot_read)?;
    let after = stamp()?;
    if before != after {
        return Err(format!("{} changed while it was read", path.display()));
    }
    #[cfg(test)]
    AFTER_MARKER_READ.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
    match (marker, after) {
        (Some(marker), Some(Some((size, modified_ns)))) => {
            let folder = what_tells_the_folder(root)
                .map_err(|error| cannot_read_reason(root, root, &error))?;
            if folder_before.ok().as_ref() != Some(&folder) {
                return Err(format!("{} changed while it was read", root.display()));
            }
            Ok(Some(MarkerSeen {
                root_id: marker.root_id,
                size,
                modified_ns,
                folder,
            }))
        }
        (Some(_), Some(None)) => Err(format!("{} has no modification time", path.display())),
        _ => Ok(None),
    }
}

/// Why `path`, which is the folder `root` or a file in it, cannot be
/// read. A refusal is what the user can change: the reason says where.
fn cannot_read_reason(root: &Path, path: &Path, error: &std::io::Error) -> String {
    match Refusal::of_a_read(error) {
        Some(refusal) => format!("cannot read {}: {}", root.display(), refusal.words()),
        None => format!("cannot read {}: {error}", path.display()),
    }
}

/// What the system says about the folder at the path of a local root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalRootFolder {
    There,
    /// The path names no folder.
    Gone,
    /// The system did not answer (a permission of a folder above it, a
    /// privacy rule, an I/O error), and why. The folder can be there.
    Refused(String),
}

/// Looks at the folder itself, through a symbolic link: a root that is
/// a link to a folder is that folder. Reads no file.
pub fn local_root_folder(root: &Path) -> LocalRootFolder {
    use std::io::ErrorKind;
    match std::fs::metadata(root) {
        Ok(metadata) if metadata.is_dir() => LocalRootFolder::There,
        Ok(_) => LocalRootFolder::Gone,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            LocalRootFolder::Gone
        }
        Err(error) => LocalRootFolder::Refused(cannot_read_reason(root, root, &error)),
    }
}

/// What a worker does with the local root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalRootTask {
    /// Read the marker.
    Check,
    /// With no identity recorded yet: adopt the folder. One that is
    /// missing is made first, where the mode makes it. For a mirror that
    /// copies from it, a look finds what the confirmation is compared
    /// with, by these ignore rules.
    FirstContact {
        makes_the_folder: bool,
        source_rules: Option<EventPathFilterOptions>,
    },
    /// Carry out `recreate`: make a folder that is missing, and adopt
    /// it. A folder that is there now was not made by the answer, and is
    /// only read.
    Recreate,
    /// Carry out `reattach`: adopt the folder that the question named,
    /// with the marker that it carries by then, or a fresh one. Another
    /// folder can have taken its place since: the user did not answer
    /// for that one, and it is only read.
    Reattach(FoundFolder),
    /// Write the marker that the root could not take, into the folder
    /// that the profile recorded ([`recorded_local_folder`]) and into no
    /// other one. With none recorded, only into a folder that nothing
    /// tells from another one either: the empty folder under the mount
    /// point of a disk that left has a creation time.
    Mark(Option<String>),
}

/// What a worker found at the local root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocalRootLook {
    Missing,
    /// The system did not let Vapor look at the folder, and why.
    Refused(String),
    /// The folder is there, with this marker, or with one that cannot
    /// be read.
    Present(Result<MarkerSeen, String>),
    /// The folder is there, with no marker. Carries what tells it from
    /// another one ([`FoundFolder::folder`]).
    Unmarked(Option<String>),
    /// The folder is adopted: the marker that it carries, or `Err` when
    /// it can hold none for now (a full disk) or ever (read-only).
    Adopted {
        marker: Result<MarkerSeen, NoMarker>,
        /// The look of a first contact, for a mirror that copies from the
        /// folder.
        source: Option<SourceLook>,
    },
    /// The folder could not be made.
    CannotMake(String),
    /// The path of the root in the configuration leads to this other
    /// path now: a link that got another target, or the folder under
    /// other capitals on a volume that folds case. No marker was read.
    Elsewhere(PathBuf),
}

/// Where the path of the local root in the configuration leads, when
/// that is not the folder that the runtime watches. The runtime
/// resolves the path one time, when the profile is composed, and a
/// watch does not follow a link that gets another target or a folder
/// that gets other capitals. `Missing` when the path leads to no folder
/// (a link whose target went). `None` when it leads to the watched
/// folder, or cannot be resolved for another reason: the look at the
/// watched folder decides then.
pub fn look_where_the_configured_path_leads(
    configured: &Path,
    watched: &Path,
) -> Option<LocalRootLook> {
    match vapor_shared::paths::canonicalize(configured) {
        Ok(resolved) if resolved == watched => None,
        Ok(resolved) if resolved.is_dir() => Some(LocalRootLook::Elsewhere(resolved)),
        Ok(_) => Some(LocalRootLook::Missing),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(LocalRootLook::Missing),
        Err(_) => None,
    }
}

/// [`look_at_local_root`] for the folder that the path in the
/// configuration leads to now, on a worker. A check and an answer see
/// the same folder: a path that leads elsewhere is `Elsewhere`, and the
/// watched folder is not looked at.
pub fn look_at_the_configured_local_root(
    configured: Option<&Path>,
    root: &Path,
    task: LocalRootTask,
    root_id: Option<&str>,
    device_id: &str,
    now: SystemTime,
) -> LocalRootLook {
    let led =
        configured.and_then(|configured| look_where_the_configured_path_leads(configured, root));
    let makes_the_folder = matches!(
        task,
        LocalRootTask::Recreate
            | LocalRootTask::FirstContact {
                makes_the_folder: true,
                ..
            }
    );
    match led {
        // The path leads to no folder while the watched folder is there:
        // a link whose target went. No folder is made through a link,
        // and the task waits for a path that leads to one. Any other
        // task finds the root missing.
        Some(LocalRootLook::Missing) if makes_the_folder && root.is_dir() => {
            LocalRootLook::CannotMake(
                "the path of the local root is a link to a folder that does not exist".to_string(),
            )
        }
        // The folder at the path went, and the task makes it.
        Some(LocalRootLook::Missing) if makes_the_folder => {
            look_at_local_root(root, task, root_id, device_id, now)
        }
        None => look_at_local_root(root, task, root_id, device_id, now),
        Some(look) => look,
    }
}

/// Makes the folder of a local root, with the folders above it. A
/// folder that is there stays as it is. The error is the cause, in
/// words for the user.
pub fn make_local_root(root: &Path) -> Result<(), String> {
    if local_root_folder(root) == LocalRootFolder::There {
        return Ok(());
    }
    std::fs::create_dir_all(root).map_err(|error| {
        // The folder that is there and that the new one goes into.
        let above = root.ancestors().skip(1).find(|above| above.is_dir());
        match above.and_then(|above| Refusal::of_a_change(&error, above)) {
            Some(Refusal::Macos) => Refusal::Macos.words(),
            Some(Refusal::Permissions) => Refusal::Permissions.cause().to_string(),
            None => error.to_string(),
        }
    })?;
    crate::logging::info(
        "Created missing local root",
        &[("path", root.display().to_string())],
    );
    Ok(())
}

/// Why a profile waits while its local root cannot be made: the folder
/// of a first contact, or the one that a `recreate` answer asks for. A
/// path on a disk that is not connected is refused as a permission.
pub fn cannot_make_reason(root: &Path, cause: &str) -> String {
    format!(
        "cannot make the local root {}: {cause}. If the folder is on a disk, connect the disk. \
         Vapor tries again on its own, and starts when the folder is there",
        root.display()
    )
}

/// Why a profile waits while the folder that an answer made or named as
/// its local root cannot be taken.
pub fn cannot_take_reason(root: &Path, cause: &str) -> String {
    format!(
        "the local root {} is there, but Vapor cannot use it yet: {cause}. \
         Vapor tries again on its own",
        root.display()
    )
}

/// Why a profile waits while the answer to a question about its cloud
/// root is not carried out. It does not say whether the folder is there:
/// a try whose request got no answer does not know it.
pub fn cloud_answer_waits_reason(cloud_root: &str, cause: &str) -> String {
    format!(
        "your answer about the cloud root {cloud_root} is not carried out yet: {cause}. \
         Vapor tries again on its own"
    )
}

/// Reads, makes, and adopts the local root, on a worker: every read and
/// write of its marker's content is here. Writes nothing to the state
/// database; the tick records what this found. A marker that the
/// adoption writes has the id `root_id`, recorded before by
/// [`record_local_creation`], or a fresh one.
pub fn look_at_local_root(
    root: &Path,
    task: LocalRootTask,
    root_id: Option<&str>,
    device_id: &str,
    now: SystemTime,
) -> LocalRootLook {
    let adopted = |marker| LocalRootLook::Adopted {
        marker,
        source: None,
    };
    let there = |seen: Result<Option<MarkerSeen>, String>| match seen.transpose() {
        Some(seen) => LocalRootLook::Present(seen),
        None => match what_tells_the_folder(root) {
            Ok(folder) => LocalRootLook::Unmarked(folder),
            Err(error) => LocalRootLook::Present(Err(cannot_read_reason(root, root, &error))),
        },
    };
    // Adopts the folder with the marker that it carries, or a fresh one
    // that the first of two adopters publishes. Only a marker that
    // cannot be written leaves the folder with no identity, and a folder
    // that cannot be read then is not adopted. A read after
    // it that does not find the same marker (another writer, another
    // folder at the path) adopts nothing: the tick holds or looks again.
    // An answer that recorded the id of its marker (`root_id`) adopts
    // that marker only. The folder had none when the answer looked, so
    // another one is of a folder that took its place since: the answer
    // asks about it.
    let adopt = || -> LocalRootLook {
        #[cfg(test)]
        BEFORE_ADOPT.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
        let marker = match marker_content_io(|| {
            #[cfg(test)]
            if let Some(kind) = ADOPT_FAILS.with(std::cell::Cell::get) {
                return Err(std::io::Error::from(kind));
            }
            match root_id {
                Some(root_id) => {
                    root_marker::adopt_with_id(root, root_id.to_string(), device_id, now)
                }
                None => root_marker::adopt(root, device_id, now),
            }
        }) {
            Ok(marker) => marker,
            Err(error) => {
                return match NoMarker::of(root, &error) {
                    Ok(no_marker) => adopted(Err(no_marker)),
                    Err(error) => LocalRootLook::Refused(cannot_read_reason(root, root, &error)),
                };
            }
        };
        #[cfg(test)]
        AFTER_ADOPT.with(|hook| hook.borrow_mut().take().map(|hook| hook()));
        match read_marker_seen(root) {
            Ok(Some(seen))
                if seen.root_id == marker.root_id
                    && root_id.is_none_or(|root_id| root_id == seen.root_id) =>
            {
                adopted(Ok(seen))
            }
            found => there(found),
        }
    };
    // Adopts the folder that the look found as `folder`. The folder can
    // go, and another one can come, while the marker is written. A write
    // that failed for that is no folder that can hold no marker, and a
    // marker that went into the folder that left adopts nothing: the
    // folder that is there now is read.
    let adopt_the_same = |folder: Option<String>| -> LocalRootLook {
        let look = adopt();
        if what_tells_the_folder(root).is_ok_and(|now| now == folder) {
            return look;
        }
        look_at_local_root(root, LocalRootTask::Check, None, device_id, now)
    };
    match (task, local_root_folder(root)) {
        // The folder that is made here is the one of the profile. A
        // folder that is there stays as it is.
        (
            LocalRootTask::FirstContact {
                makes_the_folder: true,
                ..
            },
            _,
        )
        | (LocalRootTask::Recreate, LocalRootFolder::Gone) => match make_local_root(root) {
            Ok(()) => adopt(),
            Err(error) => LocalRootLook::CannotMake(error),
        },
        (_, LocalRootFolder::Gone) => LocalRootLook::Missing,
        (_, LocalRootFolder::Refused(reason)) => LocalRootLook::Refused(reason),
        (LocalRootTask::FirstContact { source_rules, .. }, LocalRootFolder::There) => {
            let before = what_tells_the_folder(root).ok().flatten();
            match adopt() {
                LocalRootLook::Adopted { marker, .. } => LocalRootLook::Adopted {
                    marker,
                    source: source_rules.map(|rules| {
                        let mut look = look_at_a_folder(root, root, &rules);
                        // A disk that mounts at the path in between shows its
                        // files, and the marker is in the folder under it.
                        if look.folder != before {
                            look.folder = None;
                        }
                        look
                    }),
                },
                look => look,
            }
        }
        (LocalRootTask::Check, LocalRootFolder::There) => there(read_marker_seen(root)),
        (LocalRootTask::Recreate, LocalRootFolder::There) => {
            match read_marker_seen(root) {
                // The folder that this answer made, when a full drive or
                // a stop came before its marker: it holds nothing, or
                // only the marker that the answer staged.
                Ok(None)
                    if root_id
                        .is_some_and(|root_id| holds_only_its_staged_marker(root, root_id)) =>
                {
                    adopt()
                }
                found => there(found),
            }
        }
        (LocalRootTask::Reattach(found), LocalRootFolder::There) => {
            match there(read_marker_seen(root)) {
                LocalRootLook::Present(Ok(seen)) if found.is_still(&seen.found()) => {
                    adopted(Ok(seen))
                }
                LocalRootLook::Unmarked(folder)
                    if found.identity.is_none() && folder == found.folder =>
                {
                    adopt_the_same(folder)
                }
                // Another folder, or a marker that cannot be read. The
                // second one says nothing about which folder this is:
                // the answer waits.
                look => look,
            }
        }
        // Another folder, a marker, or a marker that cannot be read is
        // for the tick to judge.
        (LocalRootTask::Mark(recorded), LocalRootFolder::There) => {
            match there(read_marker_seen(root)) {
                LocalRootLook::Unmarked(folder) if folder == recorded => adopt_the_same(folder),
                look => look,
            }
        }
    }
}

/// Whether an entry of a sync root says nothing about the files of the
/// user: what Vapor itself puts there, and what an OS writes by itself
/// into a folder, next to a file, or at the root of a volume. A user who
/// took the rule for AppleDouble files out can own a file with such a
/// name. A folder with nothing else then gets a question more.
pub fn is_no_file_of_the_user(name: &str) -> bool {
    use constants::filtering;
    crate::path_filter::is_internal_name(name)
        || filtering::is_os_folder_file(name)
        || filtering::is_apple_double(name)
        || filtering::is_os_volume_folder(name)
}

/// Whether the folder at `root` holds nothing, or only the marker with
/// the id `root_id` before it got its name.
fn holds_only_its_staged_marker(root: &Path, root_id: &str) -> bool {
    let staged = root_marker::staging_name(root_id);
    std::fs::read_dir(root).is_ok_and(|mut entries| {
        entries.all(|entry| entry.is_ok_and(|entry| entry.file_name() == staged.as_str()))
    })
}

/// The size and the modification time of the marker file of `root`
/// now, from its metadata: no content is read. `None` with no marker
/// file.
pub fn marker_stamp(root: &Path) -> Option<(u64, u128)> {
    std::fs::metadata(root_marker::marker_path(root))
        .ok()
        .and_then(|metadata| file_stamp(&metadata))
}

/// Records the reading of a marker that carries the adopted identity:
/// the guards compare the marker file with it.
fn record_marker_seen(
    state_db: &mut DurableStateDb,
    seen: Option<&MarkerSeen>,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let key = constants::state::LOCAL_ROOT_MARKER_KEY;
    match seen {
        Some(seen) => {
            let stamp = seen.stamp();
            if state_db
                .state(key)?
                .is_none_or(|entry| entry.value != stamp)
            {
                state_db.set_state(key, &stamp, now)?;
            }
        }
        None => {
            state_db.delete_state(key)?;
        }
    }
    Ok(())
}

/// What a check of the local root at `root` asks a worker to do, from
/// what the profile recorded: the first contact, the marker that a root
/// with none gets at each check, or a read of the marker. A first
/// contact `makes_the_folder` unless a mirror copies from it, and looks
/// into it by the `source_rules` when the mirror is of this profile.
pub fn local_check_task(
    state_db: &mut DurableStateDb,
    root: &Path,
    makes_the_folder: bool,
    source_rules: Option<EventPathFilterOptions>,
) -> Result<LocalRootTask, StateDbError> {
    let read = LocalRootTask::Check;
    Ok(match recorded_identity(state_db, RootSide::Local)? {
        None => LocalRootTask::FirstContact {
            makes_the_folder,
            source_rules,
        },
        Some(identity) if identity.is_empty() => match recorded_local_folder(state_db)? {
            // The folder that a waiting answer made is only read: the
            // answer gives it its marker.
            None if local_creation(state_db, root)?.is_some() => read,
            folder => LocalRootTask::Mark(folder),
        },
        Some(_) => read,
    })
}

/// What the tick makes of a worker's look at the local root, against the
/// identity that the profile recorded. A first adoption is recorded
/// here, and so is the reading of a marker that carries the adopted
/// identity.
pub fn settle_local_look(
    state_db: &mut DurableStateDb,
    root: &Path,
    look: LocalRootLook,
    now: SystemTime,
) -> Result<RootStatus, StateDbError> {
    settle_local_look_of_a_mirror(state_db, root, look, None, now)
}

/// [`settle_local_look`] for a mirror that copies from this folder:
/// `mirror` is its fingerprint. The write of its first contact compares
/// the folder with the one that the user confirmed.
pub fn settle_local_look_of_a_mirror(
    state_db: &mut DurableStateDb,
    root: &Path,
    look: LocalRootLook,
    mirror: Option<&str>,
    now: SystemTime,
) -> Result<RootStatus, StateDbError> {
    let recorded = recorded_identity(state_db, RootSide::Local)?;
    let (no_marker, folder) = match recorded.as_deref() {
        Some("") => (true, recorded_local_folder(state_db)?),
        _ => (false, None),
    };
    let made_by_an_answer = match (&recorded, &look) {
        (Some(expected), LocalRootLook::Present(Ok(seen))) if seen.root_id != *expected => {
            local_creation(state_db, root)?.is_some_and(|creation| creation.root_id == seen.root_id)
        }
        // A folder with no marker can be the one that the answer made
        // before a full drive or a stop kept its marker out. The look of
        // the answer, on a worker, tells: it takes a folder that holds
        // nothing, and closes the answer on any other.
        (Some(_), LocalRootLook::Unmarked(_)) => local_creation(state_db, root)?.is_some(),
        _ => false,
    };
    // A root with no marker is the folder that the profile recorded. One
    // that nothing tells from another folder has no record, and a folder
    // with a creation time or a mark is not it. Nor is the one that an
    // answer made.
    let is_the_folder =
        |found: &Option<String>| *found == folder && (folder.is_some() || !made_by_an_answer);
    match (recorded, look) {
        // The folder of a first contact: making it is the work of Vapor,
        // and the next check tries again. The profile lost no folder, so
        // nothing is asked.
        (None, LocalRootLook::CannotMake(error)) => {
            Ok(RootStatus::Unreachable(cannot_make_reason(root, &error)))
        }
        (Some(_), LocalRootLook::CannotMake(error)) => {
            crate::logging::error(
                "Failed to create missing local root",
                &[("path", root.display().to_string()), ("error", error)],
            );
            Ok(RootStatus::Missing)
        }
        (_, LocalRootLook::Missing) => Ok(RootStatus::Missing),
        (_, LocalRootLook::Refused(reason)) => Ok(RootStatus::Unreachable(reason)),
        // The runtime composes the profile again on that path; until
        // then the folder it watches is in doubt.
        (_, LocalRootLook::Elsewhere(path)) => Ok(RootStatus::Unreachable(format!(
            "the path of the local root leads to {} now",
            path.display()
        ))),
        (
            None,
            LocalRootLook::Adopted {
                marker: adopted,
                source,
            },
        ) => {
            state_db.in_one_write(|state_db| {
                record_local_root(state_db, &adopted, now)?;
                // A folder that nothing tells from another one holds the
                // profile, and the write that gives it its marker ends the
                // confirmation: one question, and not two.
                let is_unknown = matches!(&adopted, Err(no_marker) if no_marker.folder.is_none());
                match (mirror, &source) {
                    (Some(mirror), Some(look)) if !is_unknown => {
                        crate::one_way::settle_the_source(state_db, mirror, look, now)
                    }
                    _ => Ok(()),
                }
            })?;
            match &adopted {
                Ok(seen) => crate::logging::info(
                    "Adopted the local root",
                    &[
                        ("path", root.display().to_string()),
                        ("root_id", seen.root_id.clone()),
                    ],
                ),
                Err(no_marker) => {
                    if let Some(unknown) = no_marker.unknown(root) {
                        return Ok(RootStatus::Unknown(unknown));
                    }
                    note_no_marker(root, no_marker);
                }
            }
            Ok(RootStatus::Ready)
        }
        // A marker that cannot be read (a privacy permission the user
        // refused, an I/O error) says nothing about which folder this
        // is. It is not a replacement.
        (Some(_), LocalRootLook::Present(Err(error))) => Ok(RootStatus::Unreachable(error)),
        (Some(expected), LocalRootLook::Present(Ok(seen))) if seen.root_id == expected => {
            record_marker_seen(state_db, Some(&seen), now)?;
            Ok(RootStatus::Ready)
        }
        // The folder of a root with no marker, with the marker that a
        // check wrote into it, or that another profile on the folder
        // wrote.
        (
            Some(_),
            LocalRootLook::Present(Ok(seen))
            | LocalRootLook::Adopted {
                marker: Ok(seen), ..
            },
        ) if no_marker && is_the_folder(&seen.folder) => {
            let known = folder.is_some();
            let dropped = state_db.in_one_write(|state_db| {
                record_local_root(state_db, &Ok(seen.clone()), now)?;
                if known {
                    return Ok(0);
                }
                // Nothing told this folder from another one before, so
                // what the profile holds about its files, and what the
                // user confirmed for a mirror, can be about another one.
                merge_after_an_answer(state_db, now)?;
                state_db.forget_the_sync_index()
            })?;
            crate::logging::info(
                "The local root holds its root marker now",
                &[
                    ("path", root.display().to_string()),
                    ("root_id", seen.root_id),
                    ("dropped_index_rows", dropped.to_string()),
                ],
            );
            Ok(if known {
                RootStatus::Ready
            } else {
                RootStatus::Taken
            })
        }
        (Some(_), LocalRootLook::Unmarked(found)) if no_marker && is_the_folder(&found) => {
            Ok(match folder {
                Some(_) => RootStatus::Ready,
                // The look of an answer, which tried no marker here.
                None => RootStatus::Unknown(UnknownRoot::no_marker(root, None)),
            })
        }
        // The marker still does not fit.
        (
            Some(_),
            LocalRootLook::Adopted {
                marker: Err(still), ..
            },
        ) if no_marker && is_the_folder(&still.folder) => {
            crate::logging::debug(
                "The root marker still does not fit into the local root",
                &[
                    ("path", root.display().to_string()),
                    ("error", still.cause.clone()),
                ],
            );
            Ok(still
                .unknown(root)
                .map_or(RootStatus::Ready, RootStatus::Unknown))
        }
        // The folder that a `recreate` answer made, and whose write did
        // not land: the answer waits to be applied, and its question
        // stands.
        (Some(_), LocalRootLook::Present(Ok(_)) | LocalRootLook::Unmarked(_))
            if made_by_an_answer =>
        {
            Ok(RootStatus::Missing)
        }
        (Some(expected), LocalRootLook::Present(Ok(seen))) => Ok(RootStatus::Replaced {
            expected,
            found: Some(seen.root_id),
            folder: seen.folder,
        }),
        (Some(expected), LocalRootLook::Unmarked(folder)) => Ok(RootStatus::Replaced {
            expected,
            found: None,
            folder,
        }),
        // The identity changed while the worker looked (an answer): the
        // next check reads the root again.
        (None, LocalRootLook::Present(_) | LocalRootLook::Unmarked(_))
        | (Some(_), LocalRootLook::Adopted { .. }) => Ok(RootStatus::Unreachable(
            "the identity of the local root changed while it was read".to_string(),
        )),
    }
}

/// The local root at the start of a profile of the daemon, as far as the
/// tick can tell without reading a file. `Ready`: the marker file still
/// has the size and the modification time that a worker read it with.
/// The reading is in the state database, so it outlives a restart.
/// `Missing`: the adopted folder is not there, or a first contact makes
/// none (`makes_the_folder`, as in [`local_check_task`]). `Unreachable`: the
/// system does not show it. `None`: a worker reads the root first. A
/// first contact makes the folder here, so that a watcher can start on
/// it, and the worker adopts it.
pub fn local_root_at_start(
    state_db: &DurableStateDb,
    root: &Path,
    makes_the_folder: bool,
) -> Result<Option<RootStatus>, StateDbError> {
    if recorded_identity(state_db, RootSide::Local)?.is_none() {
        if !makes_the_folder {
            return Ok(match local_root_folder(root) {
                LocalRootFolder::There => None,
                LocalRootFolder::Gone => Some(RootStatus::Missing),
                LocalRootFolder::Refused(reason) => Some(RootStatus::Unreachable(reason)),
            });
        }
        if let Err(error) = make_local_root(root) {
            crate::logging::error(
                "Failed to create missing local root",
                &[("path", root.display().to_string()), ("error", error)],
            );
            return Ok(Some(RootStatus::Missing));
        }
        return Ok(None);
    }
    Ok(match local_root_folder(root) {
        LocalRootFolder::Gone => Some(RootStatus::Missing),
        LocalRootFolder::Refused(reason) => Some(RootStatus::Unreachable(reason)),
        LocalRootFolder::There if local_root_is_adopted(state_db, root) => Some(RootStatus::Ready),
        LocalRootFolder::There => None,
    })
}

/// Whether two spellings of a local root name one folder, also when
/// the folder is missing: `/tmp/sync` and `/private/tmp/sync` on macOS,
/// or a parent reached through a link. The parents are resolved and
/// the names compared.
pub fn same_local_folder(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    let resolved = |path: &Path| -> Option<std::path::PathBuf> {
        let parent = vapor_shared::paths::canonicalize(path.parent()?).ok()?;
        Some(parent.join(path.file_name()?))
    };
    resolved(left).is_some_and(|left| Some(left) == resolved(right))
}

/// Checks the local root and adopts it when the profile has no recorded
/// identity yet (creating the directory then, and only then, where the
/// mode makes it), or gives it the marker that it could not take before,
/// on the thread that calls it: a runtime that is built on its own,
/// before it ticks. A profile of the daemon has a worker look at its
/// root.
pub fn check_local_root(
    state_db: &mut DurableStateDb,
    root: &Path,
    sync_mode: vapor_shared::SyncMode,
    device_id: &str,
    now: SystemTime,
) -> Result<RootStatus, StateDbError> {
    let makes_the_folder = offers_recreate(RootSide::Local, sync_mode);
    let task = local_check_task(state_db, root, makes_the_folder, None)?;
    let look = look_at_local_root(root, task, None, device_id, now);
    settle_local_look(state_db, root, look, now)
}

/// Whether the folder at `root` is the one this profile adopted, as far
/// as the tick can tell without reading a file. The daemon asks right
/// before it acts on what it found there. A file is "gone" from a root
/// that was swapped (a volume unmounted, a folder put in its place),
/// and the user deleted nothing: the periodic check has not seen the
/// swap yet. A worker read the marker and the state database holds the
/// size and the modification time of its file at that read: a marker
/// file that still has both carries what the worker read. The reading
/// is kept in the state database, so a reading from a run before this
/// one counts the same way while the file is unchanged. Any other
/// answer (no reading yet, no file, another size or time) vouches for
/// nothing, and the caller holds and asks for a new read. So does a disk
/// that takes names in another way than the profile noted: a copy of the
/// folder can keep the time of the marker. A root that
/// could hold no marker is the folder that the profile recorded, from
/// its metadata; with none recorded, nothing vouches for any folder. A
/// profile that never saw a root has nothing to lose.
pub fn local_root_is_adopted(state_db: &DurableStateDb, root: &Path) -> bool {
    match recorded_identity(state_db, RootSide::Local) {
        Ok(None) => true,
        Ok(Some(expected)) if expected.is_empty() => match recorded_local_folder(state_db) {
            Ok(Some(folder)) => {
                what_tells_the_folder(root).is_ok_and(|found| found.as_ref() == Some(&folder))
            }
            Ok(None) | Err(_) => false,
        },
        Ok(Some(_)) => {
            let Ok(Some(reading)) = state_db.state(constants::state::LOCAL_ROOT_MARKER_KEY) else {
                return false;
            };
            marker_stamp(root)
                .is_some_and(|(size, modified_ns)| reading.value == format!("{size} {modified_ns}"))
                && takes_names_as_noted(state_db, root)
        }
        Err(_) => false,
    }
}

/// The local root as a worker compares it right before it moves or
/// removes something in it: the folder, and the identity that the
/// profile adopted. A job can wait for a worker, and what it does to a
/// folder can take time. The periodic check has not seen a root that
/// was swapped meanwhile (a disk that left, and another one mounted at
/// the same path), and an item of the other root at the same relative
/// path is not the item that the planner judged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdoptedLocalRoot {
    root: PathBuf,
    known_by: KnownBy,
}

/// What tells the adopted local root from another folder.
#[derive(Clone, Debug, PartialEq, Eq)]
enum KnownBy {
    /// The identity in its marker.
    Marker(String),
    /// What tells its folder from another one, for a root with no
    /// marker ([`recorded_local_folder`]).
    Folder(String),
    /// Nothing: no folder vouches for it.
    Nothing,
}

impl AdoptedLocalRoot {
    /// What the profile recorded for `root`, read from the state
    /// database: no file is read, so the tick thread can call it.
    /// `Ok(None)` for a profile that never saw a root: there is nothing
    /// to compare.
    pub fn recorded(state_db: &DurableStateDb, root: &Path) -> Result<Option<Self>, StateDbError> {
        let known_by = match recorded_identity(state_db, RootSide::Local)? {
            None => None,
            Some(identity) if identity.is_empty() => {
                Some(recorded_local_folder(state_db)?.map_or(KnownBy::Nothing, KnownBy::Folder))
            }
            Some(identity) => Some(KnownBy::Marker(identity)),
        };
        Ok(known_by.map(|known_by| Self {
            root: root.to_path_buf(),
            known_by,
        }))
    }

    /// Whether the folder at the path is the adopted one now: it carries
    /// the adopted identity, or, for a root with no marker, it is the
    /// folder that the profile recorded. Reads the
    /// marker, so it runs on a worker. A folder with no marker, a marker
    /// of another identity, another folder, and a marker or a folder that
    /// cannot be read all answer no: none of them vouches for the root.
    pub fn is_there(&self) -> bool {
        match &self.known_by {
            KnownBy::Marker(identity) => matches!(
                read_marker_seen(&self.root),
                Ok(Some(seen)) if seen.root_id == *identity
            ),
            KnownBy::Folder(folder) => {
                what_tells_the_folder(&self.root).is_ok_and(|found| found.as_ref() == Some(folder))
            }
            KnownBy::Nothing => false,
        }
    }

    /// Why the marker, or the folder of a root with no marker, cannot be
    /// read, when it cannot. That says nothing about which folder is at
    /// the path, and the reason names what the user can change. `None`
    /// for what reads, for a folder with no marker, and for a folder that
    /// is not there.
    pub fn unreadable(&self) -> Option<String> {
        match &self.known_by {
            KnownBy::Marker(_) => read_marker_seen(&self.root).err(),
            KnownBy::Folder(_) => match what_tells_the_folder(&self.root) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    Some(cannot_read_reason(&self.root, &self.root, &error))
                }
                _ => None,
            },
            KnownBy::Nothing => None,
        }
    }
}

/// Why an intent waits when the folder at the local root is not known
/// to be the one that the profile adopted. `vapor diagnostics` shows it
/// with the intent.
pub const LOCAL_ROOT_NOT_ADOPTED: &str = "the local root is not the folder this profile adopted";

/// What a removal answers when it found another folder at the local
/// root than the one that the profile adopted, and so moved nothing.
#[derive(Debug)]
pub struct NotTheAdoptedRoot;

impl std::fmt::Display for NotTheAdoptedRoot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(LOCAL_ROOT_NOT_ADOPTED)
    }
}

impl std::error::Error for NotTheAdoptedRoot {}

/// The error of [`NotTheAdoptedRoot`].
pub fn not_the_adopted_root() -> std::io::Error {
    std::io::Error::other(NotTheAdoptedRoot)
}

/// Whether `error` says that the local root is not the adopted one.
pub fn is_not_the_adopted_root(error: &std::io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<NotTheAdoptedRoot>())
}

/// Re-adopts the local root after a `reattach` or a `recreate` answer:
/// the folder that a worker adopted ([`LocalRootTask`]) becomes
/// the profile's root, whatever marker it carried.
///
/// The sync index goes in the same write. It describes the folder that
/// the profile had, and read against this one each row is a file that
/// this device deleted. With no row, nothing is deleted on either
/// side. A folder at another path than the adopted one takes the queue
/// with it too ([`settle_local_path`]). Returns whether the folder is
/// at another path.
pub fn reattach_local(
    state_db: &mut DurableStateDb,
    root: &Path,
    adopted: &Result<MarkerSeen, NoMarker>,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    if let Err(no_marker) = adopted {
        note_no_marker(root, no_marker);
    }
    // A folder whose path cannot be resolved has no place to compare:
    // it keeps the queue, as a folder at the adopted path does.
    let resolved = vapor_shared::paths::canonicalize(root).ok();
    state_db.in_one_write(|state_db| {
        record_local_root(state_db, adopted, now)?;
        forget_local_creation(state_db)?;
        let moved = match &resolved {
            Some(resolved) => settle_local_path(state_db, resolved, now)?,
            None => false,
        };
        if !moved {
            let rows = state_db.forget_the_sync_index()?;
            crate::logging::info(
                "The local root is another folder; dropped the sync index of the folder before",
                &[
                    ("path", root.display().to_string()),
                    ("index_rows", rows.to_string()),
                ],
            );
        }
        // The folder of the answer can be on another disk.
        state_db.delete_state(constants::state::LOCAL_ROOT_NAMES_KEY)?;
        let names = names_of_the_local_disk(root, DiskNames::of);
        settle_local_names(state_db, root, names, now)?;
        Ok(moved)
    })
}

/// The writes that every answer about a root makes next to its new
/// identity: the flag for a merge with no deletion, the end of the
/// deletions that the queue holds, the end of the questions about the
/// paths of the folder before, and the end of the acknowledgement of a
/// one-way mode. The folder of an unknown root that takes its marker
/// ([`RootStatus::Taken`]) gets the same writes. A root that goes away
/// looks like deletions to a watcher, and those describe the outage, not
/// the user. A question about a path names a file of the folder before,
/// and an answer to it would act on the new one. A mirror ignores the
/// merge, so it asks again before it runs over the new folder. Part of
/// the one write of the answer, so no start finds the new identity
/// without them. Returns how many questions went.
pub fn merge_after_an_answer(
    state_db: &mut DurableStateDb,
    now: SystemTime,
) -> Result<usize, StateDbError> {
    use crate::event_intents::PendingIntentKind;
    state_db.set_state(constants::state::MERGE_WITHOUT_DELETIONS_KEY, "1", now)?;
    let paths = state_db.withdraw_path_questions(now)?;
    let mirror = crate::one_way::end_acknowledgement(state_db, now)?;
    for kind in [
        PendingIntentKind::Delete,
        PendingIntentKind::ApplyRemoteDelete,
    ] {
        state_db.discard_queued_of_kind(kind)?;
    }
    crate::type_mismatch::after_every_deletion_went(state_db)?;
    Ok(paths + mirror)
}

/// Withdraws every open question about the root of `side`, and says
/// how many there were.
pub fn withdraw_questions(
    state_db: &mut DurableStateDb,
    side: RootSide,
    now: SystemTime,
) -> Result<usize, StateDbError> {
    let open: Vec<i64> = state_db
        .decisions(false)?
        .into_iter()
        .filter(|decision| {
            (decision.kind == MISSING_DECISION_KIND || decision.kind == DECISION_KIND)
                && decision.evidence["side"] == side.label()
        })
        .map(|decision| decision.id)
        .collect();
    for id in &open {
        state_db.withdraw_decision(*id, now)?;
    }
    Ok(open.len())
}

/// Compares what the provider reports for the cloud root against the
/// recorded identity. `probe` is the provider's answer:
/// `Ok(identity)` when the root is there, `Err` for a missing root.
pub fn classify_cloud_probe(
    recorded: &str,
    probe: Result<Option<String>, vapor_providers::ProviderError>,
) -> RootStatus {
    if recorded.is_empty() {
        // Adopted without an identity: nothing to compare.
        return match probe {
            Ok(_) => RootStatus::Ready,
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                RootStatus::Missing
            }
            Err(error) => RootStatus::Unreachable(error.message),
        };
    }
    match probe {
        Ok(Some(found)) if found == recorded => RootStatus::Ready,
        Ok(found) => RootStatus::Replaced {
            expected: recorded.to_string(),
            found,
            folder: None,
        },
        Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
            RootStatus::Missing
        }
        Err(error) => RootStatus::Unreachable(error.message),
    }
}

pub use vapor_shared::constants::decision::{
    KIND_ROOT_MISSING as MISSING_DECISION_KIND, KIND_ROOT_REPLACED as DECISION_KIND,
    OPTION_REATTACH, OPTION_RECREATE,
};

/// The side that a one-way mode copies from. `two-way` has none.
pub fn source_of_the_mirror(sync_mode: vapor_shared::SyncMode) -> Option<RootSide> {
    [RootSide::Local, RootSide::Cloud]
        .into_iter()
        .find(|side| !offers_recreate(*side, sync_mode))
}

/// Whether Vapor makes the folder of a root in this mode: at a first
/// contact, and again when the question about a missing root is
/// answered so. A folder that Vapor makes is empty. Where it is the
/// source of truth of a mirror, the mirror then removes every file on
/// the other side, so Vapor never makes it, and the question offers
/// nothing.
pub fn offers_recreate(side: RootSide, sync_mode: vapor_shared::SyncMode) -> bool {
    use vapor_shared::SyncMode::{PullOnly, PushOnly, TwoWay};
    match (side, sync_mode) {
        (RootSide::Local, TwoWay) => true,
        (RootSide::Local, PullOnly) => true,
        (RootSide::Local, PushOnly) => false,
        (RootSide::Cloud, TwoWay) => true,
        (RootSide::Cloud, PullOnly) => false,
        (RootSide::Cloud, PushOnly) => true,
    }
}

/// Whether a first contact makes the local folder: in a mode that does,
/// and while no other profile copies from the folder (`neighbour`).
pub fn makes_the_local_root(sync_mode: vapor_shared::SyncMode, neighbour: Option<&str>) -> bool {
    offers_recreate(RootSide::Local, sync_mode) && neighbour.is_none()
}

/// What a profile knows about a root that is not there. Its status, its
/// question, and the answers that it offers follow from it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MissingRoot {
    /// The folder that the profile adopted.
    Adopted,
    /// The profile adopted a folder at another place, and the user set
    /// this one since.
    AtAnotherPlace,
    /// The profile adopted no folder of this side yet.
    FirstContact,
    /// The same for a local folder that the `push-only` profile named
    /// here copies from: nobody makes it.
    SourceOf(String),
}

/// What a mirror does when a folder comes to the path that it copies from,
/// before the profile adopted one.
fn next_of_a_mirror(mode: &str) -> String {
    format!(
        "When a folder is there, {mode} runs on its own only if it is the folder that you \
         confirmed, and it did not get empty since then. Otherwise Vapor asks you first"
    )
}

impl MissingRoot {
    /// `neighbour` is another profile whose mirror copies from the local
    /// folder of this one.
    pub fn local(
        state_db: &DurableStateDb,
        root: &Path,
        sync_mode: vapor_shared::SyncMode,
        neighbour: Option<&str>,
    ) -> Result<Self, StateDbError> {
        if recorded_identity(state_db, RootSide::Local)?.is_none() {
            return Ok(match neighbour {
                Some(mirror) if offers_recreate(RootSide::Local, sync_mode) => {
                    Self::SourceOf(mirror.to_string())
                }
                _ => Self::FirstContact,
            });
        }
        let root = vapor_shared::paths::canonicalize_ahead(root);
        Ok(match recorded_place(state_db, RootSide::Local)? {
            Some(place) if Some(place.as_str()) != root.to_str() => Self::AtAnotherPlace,
            _ => Self::Adopted,
        })
    }

    /// Where Vapor makes the folder, one at a new place is never missing.
    /// What is missing there is the adopted one, under another spelling
    /// of its path.
    pub fn cloud(
        state_db: &DurableStateDb,
        provider: &str,
        cloud_root: &str,
        sync_mode: vapor_shared::SyncMode,
    ) -> Result<Self, StateDbError> {
        if recorded_identity(state_db, RootSide::Cloud)?.is_none() {
            return Ok(Self::FirstContact);
        }
        Ok(match recorded_place(state_db, RootSide::Cloud)? {
            Some(place)
                if !is_cloud_place(&place, provider, cloud_root)
                    && !offers_recreate(RootSide::Cloud, sync_mode) =>
            {
                Self::AtAnotherPlace
            }
            _ => Self::Adopted,
        })
    }

    /// Whether the user can have the folder made again, empty.
    pub fn offers_recreate(&self, side: RootSide, sync_mode: vapor_shared::SyncMode) -> bool {
        offers_recreate(side, sync_mode) && !matches!(self, Self::SourceOf(_))
    }

    /// The answers that the question offers. With none, the profile waits
    /// for the folder, and the user can put it there or change the path
    /// or the mode.
    pub fn options(
        &self,
        side: RootSide,
        sync_mode: vapor_shared::SyncMode,
    ) -> Vec<crate::state_db::DecisionOption> {
        if self.offers_recreate(side, sync_mode) {
            missing_options(side, sync_mode)
        } else {
            Vec::new()
        }
    }

    /// What the question is about, for the surfaces. `mirror` is the
    /// profile whose mode keeps the folder from being made, when it is
    /// not the profile that asks.
    pub fn evidence(&self, side: RootSide, root: &str) -> serde_json::Value {
        let mut evidence = serde_json::json!({ "side": side.label(), "root": root });
        if let Self::SourceOf(mirror) = self {
            evidence["mirror"] = mirror.as_str().into();
        }
        evidence
    }

    /// Why the profile waits, for its status.
    pub fn reason(&self, side: RootSide, root: &str, sync_mode: vapor_shared::SyncMode) -> String {
        let mode = sync_mode.as_config_value();
        let is_the_source = !offers_recreate(side, sync_mode);
        let no_source =
            format!("Vapor makes no folder that a {mode} profile copies from, and waits for it");
        let why = match self {
            Self::Adopted => {
                "Vapor waits for it and never re-creates a folder it synced before".to_string()
            }
            Self::FirstContact if is_the_source => {
                format!("{no_source}. {}", next_of_a_mirror(mode))
            }
            Self::AtAnotherPlace if is_the_source => {
                format!("{no_source}. When a folder is there, Vapor asks before it syncs with it")
            }
            Self::FirstContact => "Vapor waits for it".to_string(),
            Self::AtAnotherPlace => {
                "the profile synced another folder before, so Vapor makes none here on its own"
                    .to_string()
            }
            Self::SourceOf(mirror) => format!(
                "Vapor makes no folder that the push-only profile `{mirror}` copies from, and \
                 waits for it"
            ),
        };
        format!("{} root {root} is missing; {why}", side.label())
    }

    /// The question, in words that are true for the mode of the profile.
    pub fn question(
        &self,
        side: RootSide,
        root: &str,
        sync_mode: vapor_shared::SyncMode,
    ) -> String {
        let mode = sync_mode.as_config_value();
        if let Self::SourceOf(mirror) = self {
            return format!(
                "The folder {root} on this device is missing (a path with a typing error, a volume \
                 unplugged, a folder moved or deleted). Profile `{mirror}` is push-only and \
                 copies from this folder too, so an empty one would empty its folder in the cloud. Vapor \
                 waits for it and makes no folder there, so nothing gets deleted anywhere. When a \
                 folder is there, Vapor goes on on its own, or give the profile another folder \
                 on this device."
            );
        }
        if !offers_recreate(side, sync_mode) {
            let (cause, this, other, put_back) = match side {
                RootSide::Local => (
                    "a volume unplugged, a folder moved or deleted",
                    "folder on this device",
                    "folder in the cloud",
                    "Put it back",
                ),
                RootSide::Cloud => (
                    "deleted, moved, or on a volume that is not mounted",
                    "folder in the cloud",
                    "folder on this device",
                    "Restore it",
                ),
            };
            let typed = match self {
                Self::Adopted => "",
                _ => "a path with a typing error, ",
            };
            let next = match self {
                Self::Adopted => format!("{put_back} and Vapor resumes on its own"),
                Self::AtAnotherPlace => {
                    "When a folder is there, Vapor asks before it syncs with it".to_string()
                }
                _ => next_of_a_mirror(mode),
            };
            return format!(
                "The folder {root} {place} is missing ({typed}{cause}). This profile is {mode}, so the \
                 {this} is the source of truth, and an empty one would empty the {other}. Vapor \
                 waits for it and makes no folder there, so nothing gets deleted anywhere. \
                 {next}. You can also give the profile another folder {place} or another sync mode.",
                place = side.place(),
            );
        }
        let question = match side {
            RootSide::Local if *self == Self::AtAnotherPlace => format!(
                "The folder {root} on this device is missing (a path with a typing error, a volume \
                 unplugged, a folder moved or deleted). This profile synced another folder \
                 before, so Vapor will not create one there on its own, and nothing gets deleted \
                 anywhere. When a folder is there, Vapor asks about it, unless it is the one from \
                 before, moved. Or re-create it empty and let the cloud fill it: nothing is \
                 deleted on either side."
            ),
            RootSide::Local => format!(
                "The folder {root} on this device is missing (a volume unplugged, a folder moved or \
                 deleted). Vapor is waiting for it and will not create a folder there on its own, \
                 so nothing gets deleted anywhere. Put it back and Vapor resumes on its own, or \
                 re-create it empty and let the cloud fill it: nothing is deleted on either side."
            ),
            RootSide::Cloud => format!(
                "The folder {root} in the cloud is missing (deleted, moved, or on a volume that is \
                 not mounted). Vapor is waiting for it and will not create it on its own, so nothing \
                 gets deleted anywhere. Restore it and Vapor resumes on its own, or re-create it \
                 empty and let this device fill it: nothing is deleted on either side."
            ),
        };
        match sync_mode {
            vapor_shared::SyncMode::TwoWay => question,
            _ => format!(
                "{question} This profile is {mode}, so Vapor asks you to confirm {mode} for the \
                 new folder before it fills it."
            ),
        }
    }
}

/// What the question about a missing root offers ([`offers_recreate`]).
/// Where it offers nothing, the profile waits for the folder, and the
/// user can put it back or change the path or the mode.
pub fn missing_options(
    side: RootSide,
    sync_mode: vapor_shared::SyncMode,
) -> Vec<crate::state_db::DecisionOption> {
    if !offers_recreate(side, sync_mode) {
        return Vec::new();
    }
    vec![crate::state_db::DecisionOption {
        key: OPTION_RECREATE.to_string(),
        label: "Make the Folder Again".to_string(),
    }]
}

/// What the question about a replaced root offers. The question says what
/// follows: a merge, or in a one-way profile the confirmation of the mirror
/// again, because the pair of roots is another one.
pub fn replaced_options() -> [crate::state_db::DecisionOption; 1] {
    [crate::state_db::DecisionOption {
        key: OPTION_REATTACH.to_string(),
        label: "Use This Folder".to_string(),
    }]
}

/// Refuses a `recreate` answer where the question offers none
/// ([`MissingRoot::offers_recreate`]): such an answer reaches the daemon only from a
/// question that offered it before (another mode, an older build). The
/// question opens again, in the words and with the options of the mode,
/// and nothing else changes. Returns why, for the log and the timeline.
pub fn refuse_recreate(
    state_db: &mut DurableStateDb,
    decision: &crate::state_db::DecisionRecord,
    side: RootSide,
    root: &str,
    missing: &MissingRoot,
    sync_mode: vapor_shared::SyncMode,
    now: SystemTime,
) -> Result<String, StateDbError> {
    let question = missing.question(side, root, sync_mode);
    let options = missing.options(side, sync_mode);
    state_db.in_one_write(|state_db| {
        state_db.reopen_decision(decision.id, now)?;
        // The folder that the refused answer was to make is no
        // folder of the profile.
        forget_local_creation_of(state_db, decision.id)?;
        state_db.update_open_decision(decision.id, &question, &options, &decision.evidence, now)?;
        Ok(())
    })?;
    let reason = format!(
        "a {} profile makes no empty {} folder: the mirror would empty the other side",
        sync_mode.as_config_value(),
        side.label()
    );
    crate::logging::warning(
        "Refused an answer to make a sync root again; the question is open again",
        &[
            ("decision_id", decision.id.to_string()),
            ("side", side.label().to_string()),
            ("sync_mode", sync_mode.as_config_value().to_string()),
            ("reason", reason.clone()),
        ],
    );
    Ok(reason)
}

/// The question a replaced root asks.
pub fn question(
    side: RootSide,
    root: &str,
    found: Option<&str>,
    sync_mode: vapor_shared::SyncMode,
) -> String {
    use vapor_shared::SyncMode;
    let what = match found {
        Some(_) => "a different sync folder",
        None => "a folder that Vapor never adopted",
    };
    let (back, other) = match side {
        RootSide::Local => ("Put the original folder back", "the cloud's"),
        RootSide::Cloud => ("Restore the original folder", "this device's"),
    };
    let reattach = match sync_mode {
        SyncMode::TwoWay => format!(
            "reattach this folder: its files and {other} are merged and nothing is deleted on \
             either side."
        ),
        // A mirror is no merge: the reattached folder is a new pair of
        // roots, and the mode is confirmed again before it runs.
        mode => {
            let (copy, source, place) = match mode {
                SyncMode::PullOnly => (
                    "the folder on this device",
                    "the folder in the cloud",
                    "on this device",
                ),
                _ => (
                    "the folder in the cloud",
                    "the folder on this device",
                    "in the cloud",
                ),
            };
            format!(
                "reattach this folder. This profile is {mode}, so Vapor then asks you to \
                 confirm {mode} again, and nothing is synced before you do. After that it \
                 makes {copy} an exact copy of {source}: it overwrites each file that differs \
                 {place}, and it removes each file that is only {place}.",
                mode = mode.as_config_value()
            )
        }
    };
    format!(
        "The folder {root} {} now holds {what}. Vapor is not syncing it, so nothing gets \
         deleted anywhere. {back} and Vapor resumes on its own, or {reattach}",
        side.place()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use vapor_shared::SyncMode;

    /// The check of a `two-way` profile.
    fn check_local_root(
        state_db: &mut DurableStateDb,
        root: &Path,
        device_id: &str,
        now: SystemTime,
    ) -> Result<RootStatus, StateDbError> {
        super::check_local_root(state_db, root, SyncMode::TwoWay, device_id, now)
    }

    fn db(temp: &TempDir) -> DurableStateDb {
        DurableStateDb::open(temp.path().join("state/vapor.sqlite")).expect("open")
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds)
    }

    /// A `reattach` answer for the folder at `root`, as a worker carries
    /// it out and the tick records it.
    fn reattach_here(
        state_db: &mut DurableStateDb,
        root: &Path,
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        let identity = root_marker::read_marker(root)
            .expect("read")
            .map(|marker| marker.root_id);
        let found = FoundFolder {
            folder: what_tells_the_folder(root).expect("read"),
            identity,
        };
        match look_at_local_root(root, LocalRootTask::Reattach(found), None, "dev", now) {
            LocalRootLook::Adopted {
                marker: adopted, ..
            } => reattach_local(state_db, root, &adopted, now),
            look => panic!("nothing to reattach: {look:?}"),
        }
    }

    #[test]
    fn an_answer_adopts_only_the_marker_that_it_recorded() {
        // Another writer puts its marker into the folder between the
        // look of a `recreate` answer and the adoption: in a folder that
        // the answer makes, and in an empty one that it finds. The
        // answer adopts nothing, and the folder reads as present with
        // the other marker, so the profile asks about it.
        for made in [true, false] {
            let temp = TempDir::new().expect("temp");
            let root = temp.path().join("Made");
            if !made {
                std::fs::create_dir_all(&root).expect("an empty folder");
            }
            let writer_root = root.clone();
            BEFORE_ADOPT.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    root_marker::write_marker(&writer_root, "other", at(3))
                        .expect("the other writer");
                }))
            });
            let look = look_at_local_root(
                &root,
                LocalRootTask::Recreate,
                Some("recorded"),
                "dev",
                at(2),
            );
            assert!(
                matches!(look, LocalRootLook::Present(Ok(ref seen)) if seen.root_id != "recorded"),
                "{look:?}"
            );
            assert_ne!(
                root_marker::read_marker(&root)
                    .expect("read")
                    .expect("marker")
                    .root_id,
                "recorded",
                "the marker of the other writer was replaced"
            );
        }
    }

    #[test]
    fn reattach_takes_no_folder_that_came_while_it_wrote_the_marker() {
        // The folder that the question named goes between the look of
        // the answer and the adoption, and another one can be there then.
        for another in [true, false] {
            let temp = TempDir::new().expect("temp");
            let root = temp.path().join("Asked");
            // Where the volume gives no folder number (Windows), one
            // clock step gives two folders one time: both folders come
            // from `another_folder_at`, which tells them apart.
            another_folder_at(&root);
            let named = FoundFolder {
                identity: None,
                folder: what_tells_the_folder(&root).expect("read"),
            };
            let (path, aside) = (root.clone(), temp.path().join("aside"));
            BEFORE_ADOPT.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    std::fs::rename(&path, aside).expect("the folder goes");
                    if another {
                        another_folder_at(&path);
                    }
                }))
            });
            let look = look_at_local_root(
                &root,
                LocalRootTask::Reattach(named.clone()),
                None,
                "dev",
                at(2),
            );
            match look {
                LocalRootLook::Missing => assert!(!another),
                LocalRootLook::Present(Ok(seen)) => {
                    assert!(another && !named.is_still(&seen.found()), "{seen:?}");
                }
                look => panic!("{look:?}"),
            }
        }
    }

    /// By the name alone: Windows makes no file whose name ends in a dot.
    #[test]
    fn an_apple_double_file_is_no_file_of_the_user() {
        for name in ["._.", "._.Trashes", "._.vapor-root", "._plan.txt"] {
            assert!(is_no_file_of_the_user(name), "{name}");
        }
        for name in ["plan.txt", ".plan.txt", "_plan.txt", "plan._txt"] {
            assert!(!is_no_file_of_the_user(name), "{name}");
        }
    }

    /// A disk mounts at the path after the marker went into the folder
    /// there: the look finds its files, and the profile adopted the other
    /// folder.
    #[test]
    fn a_look_that_finds_another_folder_than_the_adopted_one_is_for_no_yes() {
        for swaps in [false, true] {
            let temp = TempDir::new().expect("temp");
            let root = temp.path().join("Mounted");
            another_folder_at(&root);
            std::fs::write(root.join("mine.txt"), b"mine").expect("file");
            let (path, under) = (root.clone(), temp.path().join("under"));
            AFTER_ADOPT.with(|hook| {
                *hook.borrow_mut() = swaps.then(|| -> Box<dyn FnOnce()> {
                    Box::new(move || {
                        let marker =
                            std::fs::read(root_marker::marker_path(&path)).expect("marker");
                        std::fs::rename(&path, under).expect("under the disk");
                        another_folder_at(&path);
                        std::fs::write(path.join("other.txt"), b"other").expect("its file");
                        std::fs::write(root_marker::marker_path(&path), marker).expect("marker");
                    })
                })
            });
            let task = LocalRootTask::FirstContact {
                makes_the_folder: false,
                source_rules: Some(EventPathFilterOptions::default()),
            };
            match look_at_local_root(&root, task, None, "dev", at(2)) {
                LocalRootLook::Adopted {
                    source: Some(look), ..
                } => assert_eq!(look.for_a_yes().is_none(), swaps, "{look:?}"),
                look => panic!("{look:?}"),
            }
        }
    }

    #[test]
    fn a_marker_that_another_writer_replaces_at_once_is_never_adopted_as_no_identity() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("Shared");
        let another_writer = |root: &Path| {
            let root = root.to_path_buf();
            AFTER_ADOPT.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    root_marker::write_marker(&root, "other", at(3)).expect("the other writer");
                }))
            });
        };

        // A first contact: nothing is adopted this time, and the next look
        // adopts the marker that is there.
        let mut state_db = db(&temp);
        another_writer(&root);
        let look = look_at_local_root(
            &root,
            LocalRootTask::FirstContact {
                makes_the_folder: true,
                source_rules: None,
            },
            None,
            "dev",
            at(2),
        );
        assert!(matches!(look, LocalRootLook::Present(Ok(_))), "{look:?}");
        assert!(matches!(
            settle_local_look(&mut state_db, &root, look, at(2)).expect("settle"),
            RootStatus::Unreachable(_)
        ));
        assert_eq!(
            recorded_identity(&state_db, RootSide::Local).expect("read"),
            None
        );
        let there = root_marker::read_marker(&root)
            .expect("read")
            .expect("marker")
            .root_id;
        let look = look_at_local_root(
            &root,
            LocalRootTask::FirstContact {
                makes_the_folder: true,
                source_rules: None,
            },
            None,
            "dev",
            at(4),
        );
        assert_eq!(
            settle_local_look(&mut state_db, &root, look, at(4)).expect("settle"),
            RootStatus::Ready
        );
        assert_eq!(
            recorded_identity(&state_db, RootSide::Local)
                .expect("read")
                .as_deref(),
            Some(there.as_str())
        );

        // A `recreate`: the answer adopts nothing, and the identity that
        // the profile had stays, so the check of the root stays on.
        std::fs::remove_dir_all(&root).expect("gone");
        another_writer(&root);
        let look = look_at_local_root(&root, LocalRootTask::Recreate, None, "dev", at(5));
        assert!(matches!(look, LocalRootLook::Present(Ok(_))), "{look:?}");
        assert_eq!(
            recorded_identity(&state_db, RootSide::Local)
                .expect("read")
                .as_deref(),
            Some(there.as_str())
        );
    }

    #[test]
    fn a_worker_tells_the_adopted_root_from_a_folder_put_at_its_path() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Disk");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(1)).expect("adopt"),
            RootStatus::Ready
        );
        let adopted = AdoptedLocalRoot::recorded(&state_db, &root)
            .expect("read")
            .expect("an identity to compare");
        assert!(adopted.is_there());

        // The disk leaves: nothing is at the path.
        let away = temp.path().join("away");
        std::fs::rename(&root, &away).expect("the disk leaves");
        assert!(!adopted.is_there(), "a missing root vouches for nothing");

        // Another disk at the same path, with no marker, then with the
        // marker of another root.
        std::fs::create_dir_all(&root).expect("another disk");
        assert!(
            !adopted.is_there(),
            "a folder with no marker is another root"
        );
        root_marker::write_marker(&root, "another-device", at(2)).expect("its marker");
        assert!(
            !adopted.is_there(),
            "a marker of another identity is another root"
        );

        // The adopted disk is back.
        std::fs::remove_dir_all(&root).expect("the other disk leaves");
        std::fs::rename(&away, &root).expect("the disk is back");
        assert!(adopted.is_there());

        // Nothing vouches for a root with no marker and no record of its
        // folder, and a profile that never saw one compares nothing.
        record_identity(&mut state_db, RootSide::Local, "", at(3)).expect("record");
        let unknown = AdoptedLocalRoot::recorded(&state_db, &root)
            .expect("read")
            .expect("a root to compare");
        assert!(!unknown.is_there());
        state_db
            .delete_state(RootSide::Local.state_key())
            .expect("never seen");
        assert_eq!(
            AdoptedLocalRoot::recorded(&state_db, &root).expect("read"),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_marker_that_cannot_be_read_is_told_from_a_folder_with_none() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Disk");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(1)).expect("adopt"),
            RootStatus::Ready
        );
        let adopted = AdoptedLocalRoot::recorded(&state_db, &root)
            .expect("read")
            .expect("an identity to compare");
        assert_eq!(adopted.unreadable(), None);

        let marker = root_marker::marker_path(&root);
        std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o000)).expect("lock");
        if std::fs::read(&marker).is_ok() {
            // Running as a user that permissions do not stop.
            return;
        }
        let reason = adopted.unreadable();
        let there = adopted.is_there();
        std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o644)).expect("unlock");
        assert!(!there, "a marker that cannot be read vouches for nothing");
        assert!(
            reason
                .as_deref()
                .is_some_and(|reason| reason.contains("permission denied")),
            "the reason names what the user can change: {reason:?}"
        );

        // A folder with no marker is another root, and it reads well.
        std::fs::remove_file(&marker).expect("no marker");
        assert!(!adopted.is_there());
        assert_eq!(adopted.unreadable(), None);
    }

    /// A folder that takes no marker, on a volume that keeps no creation
    /// time for it and has no mark: nothing vouches for it, and the
    /// profile holds until the marker lands.
    #[test]
    fn a_root_that_nothing_tells_from_another_folder_is_held_until_it_takes_its_marker() {
        use std::io::ErrorKind;
        let _hooks = DiskHooks;
        for (kind, full) in [
            (ErrorKind::ReadOnlyFilesystem, false),
            (ErrorKind::PermissionDenied, false),
            (ErrorKind::StorageFull, true),
            (ErrorKind::QuotaExceeded, true),
        ] {
            let temp = TempDir::new().expect("temp");
            let mut state_db = db(&temp);
            let root = temp.path().join("Vapor");
            std::fs::create_dir_all(&root).expect("root");
            NO_FOLDER_TIME.set(true);
            ADOPT_FAILS.set(Some(kind));
            let holds = |state_db: &mut DurableStateDb, seconds| {
                match check_local_root(state_db, &root, "dev", at(seconds)).expect("check") {
                    RootStatus::Unknown(unknown) => {
                        assert_eq!(unknown.full, full, "{kind:?}");
                        assert!(
                            unknown.reason.contains(&root.display().to_string()),
                            "{kind:?}: {}",
                            unknown.reason
                        );
                        assert_eq!(
                            unknown.reason.contains("the disk is full"),
                            full,
                            "{kind:?}: {}",
                            unknown.reason
                        );
                    }
                    status => panic!("{kind:?}: {status:?}"),
                }
                assert!(!local_root_is_adopted(state_db, &root), "{kind:?}");
                assert!(
                    AdoptedLocalRoot::recorded(state_db, &root)
                        .expect("read")
                        .is_some_and(|adopted| !adopted.is_there()),
                    "{kind:?}: a worker moves nothing in it"
                );
                assert_eq!(
                    local_root_at_start(state_db, &root, true).expect("start"),
                    None,
                    "{kind:?}: a start waits for a look"
                );
            };
            // The first contact, and the check after it.
            holds(&mut state_db, 1);
            holds(&mut state_db, 2);

            // The disk leaves: no check makes a folder in its place.
            let away = temp.path().join("away");
            std::fs::rename(&root, &away).expect("the disk leaves");
            assert_eq!(
                check_local_root(&mut state_db, &root, "dev", at(3)).expect("check"),
                RootStatus::Missing,
                "{kind:?}"
            );
            assert!(!root.exists(), "{kind:?}");
            std::fs::rename(&away, &root).expect("the disk is back");

            // The marker lands. What the profile holds can be about
            // another folder: the index, a deletion in the queue, and
            // the confirmation of a mirror go.
            seed_index_and_queue(&mut state_db, &root.join("a.txt"));
            state_db
                .enqueue_intent(
                    &root.join("b.txt"),
                    crate::event_intents::PendingIntentKind::Delete,
                    at(4),
                )
                .expect("a deletion");
            let mode = vapor_shared::SyncMode::PushOnly;
            crate::one_way::acknowledge(&mut state_db, mode, &root, "filesystem", "/cloud", at(4))
                .expect("confirm");
            ADOPT_FAILS.set(None);
            assert_eq!(
                check_local_root(&mut state_db, &root, "dev", at(5)).expect("check"),
                RootStatus::Taken,
                "{kind:?}"
            );
            let marker = root_marker::read_marker(&root)
                .expect("read")
                .expect("the marker lands");
            assert_eq!(
                recorded_identity(&state_db, RootSide::Local).expect("read"),
                Some(marker.root_id)
            );
            assert_eq!(state_db.sync_index_count().expect("count"), 0);
            assert!(
                state_db
                    .queued_kinds_at(&root.join("b.txt"))
                    .expect("queue")
                    .is_empty(),
                "{kind:?}: the deletion is dropped"
            );
            assert!(
                state_db
                    .state(constants::state::MERGE_WITHOUT_DELETIONS_KEY)
                    .expect("read")
                    .is_some(),
                "{kind:?}: the next scan deletes nothing"
            );
            assert!(
                !crate::one_way::acknowledged(&state_db, mode, &root, "filesystem", "/cloud")
                    .expect("read"),
                "{kind:?}: the mirror asks again"
            );

            // Read-only again: the marker vouches for the folder.
            ADOPT_FAILS.set(Some(kind));
            assert_eq!(
                check_local_root(&mut state_db, &root, "dev", at(6)).expect("check"),
                RootStatus::Ready,
                "{kind:?}"
            );
            assert!(local_root_is_adopted(&state_db, &root), "{kind:?}");
            NO_FOLDER_TIME.set(false);
            ADOPT_FAILS.set(None);
        }
    }

    /// The empty folder under the mount point of a disk that left takes
    /// a marker, and it is not the folder that the profile holds for: it
    /// has a creation time.
    #[test]
    fn a_folder_that_can_be_told_apart_is_not_the_unknown_root() {
        let _hooks = DiskHooks;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        std::fs::create_dir_all(&root).expect("root");
        NO_FOLDER_TIME.set(true);
        ADOPT_FAILS.set(Some(std::io::ErrorKind::ReadOnlyFilesystem));
        let status = check_local_root(&mut state_db, &root, "dev", at(1)).expect("check");
        assert!(matches!(status, RootStatus::Unknown(_)), "{status:?}");
        NO_FOLDER_TIME.set(false);
        ADOPT_FAILS.set(None);

        // With no marker, and with one that another profile left there.
        for marked in [false, true] {
            if marked {
                root_marker::adopt(&root, "other", at(2)).expect("a marker of its own");
            }
            let status = check_local_root(&mut state_db, &root, "dev", at(3)).expect("check");
            match status {
                RootStatus::Replaced { found, folder, .. } => {
                    assert_eq!(found.is_some(), marked);
                    assert!(folder.is_some());
                }
                status => panic!("{status:?}"),
            }
            assert_eq!(
                root_marker::read_marker(&root).expect("read").is_some(),
                marked,
                "the check marks no folder that it cannot take"
            );
            assert!(local_root_is_unknown(&state_db).expect("read"));
        }
    }

    /// The path of a held root can lead to the same folder under another
    /// name: a folder above it became a link, or its capitals changed on
    /// a volume that folds case. The hold stands.
    #[test]
    fn the_same_folder_under_another_name_keeps_the_hold() {
        let temp = TempDir::new().expect("temp");
        let parent = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
        let mode = vapor_shared::SyncMode::TwoWay;
        let held = |name: &str, root: &Path| {
            let mut state_db =
                DurableStateDb::open(temp.path().join(format!("{name}.sqlite"))).expect("db");
            record_identity(&mut state_db, RootSide::Local, "", at(1)).expect("record");
            settle_local_path(&mut state_db, root, at(1)).expect("place");
            state_db
        };

        let card = parent.join("card");
        std::fs::create_dir(&card).expect("card");
        let mut state_db = held("capitals", &card);
        let respelled = parent.join("CARD");
        std::fs::rename(&card, &respelled).expect("other capitals");
        if vapor_shared::paths::canonicalize(&card).is_ok() {
            leave_an_unknown_local_root(&mut state_db, mode, &card, "filesystem", "/cloud", at(2))
                .expect("look");
            assert!(local_root_is_unknown(&state_db).expect("read"), "capitals");
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let (above, moved) = (parent.join("above"), parent.join("moved"));
            std::fs::create_dir_all(above.join("card")).expect("a folder above");
            let mut state_db = held("link", &above.join("card"));
            std::fs::rename(&above, &moved).expect("moved");
            symlink(&moved, &above).expect("a link in its place");
            leave_an_unknown_local_root(
                &mut state_db,
                mode,
                &above.join("card"),
                "filesystem",
                "/cloud",
                at(2),
            )
            .expect("look");
            assert!(local_root_is_unknown(&state_db).expect("read"), "a link");

            // The held folder itself became a link: the folder there is
            // for the look to judge.
            let target = parent.join("target");
            std::fs::create_dir(&target).expect("another folder");
            std::fs::rename(moved.join("card"), parent.join("away")).expect("the disk leaves");
            symlink(&target, moved.join("card")).expect("a link at its place");
            leave_an_unknown_local_root(
                &mut state_db,
                mode,
                &above.join("card"),
                "filesystem",
                "/cloud",
                at(3),
            )
            .expect("look");
            assert!(
                local_root_is_unknown(&state_db).expect("read"),
                "the folder"
            );
        }
    }

    /// A path that leads to a file is no other folder.
    #[test]
    fn a_file_at_the_path_keeps_the_hold() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let parent = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
        record_identity(&mut state_db, RootSide::Local, "", at(1)).expect("record");
        settle_local_path(&mut state_db, &parent.join("card"), at(1)).expect("place");
        let mode = vapor_shared::SyncMode::TwoWay;
        let file = parent.join("file");
        std::fs::write(&file, b"no folder").expect("file");
        leave_an_unknown_local_root(&mut state_db, mode, &file, "filesystem", "/cloud", at(2))
            .expect("look");
        assert!(local_root_is_unknown(&state_db).expect("read"));
    }

    /// An answer that confirmed the mirror for the path before, and that
    /// no daemon applied yet, ends with the hold, also when the user
    /// confirmed the mirror for the new path.
    #[test]
    fn an_answer_for_the_path_before_ends_with_the_hold() {
        use crate::one_way;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let parent = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
        let (held, chosen) = (parent.join("card"), parent.join("chosen"));
        std::fs::create_dir_all(&chosen).expect("chosen");
        let mode = vapor_shared::SyncMode::PullOnly;
        record_identity(&mut state_db, RootSide::Local, "", at(1)).expect("record");
        settle_local_path(&mut state_db, &held, at(1)).expect("place");
        let asked = one_way::ask(&mut state_db, mode, &held, "filesystem", "/cloud", at(1))
            .expect("ask")
            .expect("a question");
        state_db
            .resolve_decision(asked.question.id, one_way::OPTION_ENABLE, at(1))
            .expect("answer");
        one_way::acknowledge(&mut state_db, mode, &chosen, "filesystem", "/cloud", at(2))
            .expect("confirm");

        leave_an_unknown_local_root(&mut state_db, mode, &chosen, "filesystem", "/cloud", at(3))
            .expect("another path");
        assert!(
            !state_db
                .decision_waits_to_be_applied(asked.question.id)
                .expect("read"),
            "the answer was for the folder before"
        );
        assert!(
            one_way::acknowledged(&state_db, mode, &chosen, "filesystem", "/cloud").expect("read")
        );

        // Nor does a confirmation for a path that starts as the new one
        // does, with a line break or a tab in its name.
        for name in ["chosen\nbefore", "chosen\tbefore"] {
            let before = parent.join(name);
            record_identity(&mut state_db, RootSide::Local, "", at(4)).expect("record");
            settle_local_path(&mut state_db, &before, at(4)).expect("place");
            one_way::acknowledge(&mut state_db, mode, &before, "filesystem", "/cloud", at(4))
                .expect("confirm");
            leave_an_unknown_local_root(
                &mut state_db,
                mode,
                &chosen,
                "filesystem",
                "/cloud",
                at(5),
            )
            .expect("another path");
            assert!(
                !one_way::acknowledged(&state_db, mode, &before, "filesystem", "/cloud")
                    .expect("read"),
                "{name:?}"
            );
        }
    }

    /// The profile holds at the new path too, and the daemon stops after
    /// it recorded that and before it recorded the path. The next start
    /// finds the hold of this path, and no hold of the path before.
    #[test]
    fn a_stop_before_the_new_path_is_recorded_keeps_the_new_hold() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let parent = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
        let (held, chosen) = (parent.join("card"), parent.join("chosen"));
        for folder in [&held, &chosen] {
            std::fs::create_dir_all(folder).expect("folder");
        }
        let mode = vapor_shared::SyncMode::PushOnly;
        record_identity(&mut state_db, RootSide::Local, "", at(1)).expect("record");
        settle_local_path(&mut state_db, &held, at(1)).expect("place");
        crate::one_way::acknowledge(&mut state_db, mode, &chosen, "filesystem", "/cloud", at(2))
            .expect("confirm");
        // The daemon stops before the first look too.
        for seconds in [2, 3] {
            leave_an_unknown_local_root(
                &mut state_db,
                mode,
                &chosen,
                "filesystem",
                "/cloud",
                at(seconds),
            )
            .expect("a start");
            assert_eq!(
                recorded_identity(&state_db, RootSide::Local).expect("read"),
                None
            );
        }
        record_identity(&mut state_db, RootSide::Local, "", at(4)).expect("the hold at it");
        leave_an_unknown_local_root(&mut state_db, mode, &chosen, "filesystem", "/cloud", at(5))
            .expect("the next start");
        assert!(local_root_is_unknown(&state_db).expect("read"));
        assert!(
            crate::one_way::acknowledged(&state_db, mode, &chosen, "filesystem", "/cloud")
                .expect("read"),
            "what the user confirmed for the new path stays"
        );
    }

    /// Questions and answers wait for both mirrors: each one ends or
    /// stays by the mirror that it is for, the cloud folder included.
    #[test]
    fn each_question_and_answer_ends_with_its_own_mirror() {
        use crate::one_way;
        let mode = vapor_shared::SyncMode::PushOnly;
        for answered in [false, true] {
            let temp = TempDir::new().expect("temp");
            let mut state_db = db(&temp);
            let parent = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
            let (held, chosen) = (parent.join("card"), parent.join("chosen"));
            std::fs::create_dir_all(&chosen).expect("chosen");
            record_identity(&mut state_db, RootSide::Local, "", at(1)).expect("record");
            settle_local_path(&mut state_db, &held, at(1)).expect("place");
            let asked: Vec<(i64, bool)> = [
                (&held, "/cloud", false),
                (&held, "/new-cloud", false),
                (&chosen, "/cloud", false),
                (&chosen, "/new-cloud", true),
            ]
            .into_iter()
            .map(|(root, cloud_root, stays)| {
                let id = one_way::ask(&mut state_db, mode, root, "filesystem", cloud_root, at(1))
                    .expect("ask")
                    .expect("a question")
                    .question
                    .id;
                if answered {
                    state_db
                        .resolve_decision(id, one_way::OPTION_ENABLE, at(1))
                        .expect("answer");
                }
                (id, stays)
            })
            .collect();

            // The path and the cloud folder change in one edit.
            leave_an_unknown_local_root(
                &mut state_db,
                mode,
                &chosen,
                "filesystem",
                "/new-cloud",
                at(2),
            )
            .expect("another path");
            for (id, stays) in asked {
                let decision = state_db.decision(id).expect("read").expect("kept");
                let waits = if answered {
                    decision.waits_to_be_applied()
                } else {
                    decision.is_open()
                };
                assert_eq!(waits, stays, "answered: {answered}, {}", decision.evidence);
            }
        }
    }

    /// The mode of the profile changes with its path, in one edit of the
    /// configuration. What the user confirmed or answered counts for the
    /// mirror of the new mode and the new path only.
    #[test]
    fn a_change_of_the_mode_keeps_the_confirmation_of_the_new_mirror_only() {
        use crate::one_way;
        use vapor_shared::SyncMode::{PullOnly, PushOnly, TwoWay};
        let temp = TempDir::new().expect("temp");
        let parent = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
        let (held, chosen) = (parent.join("card"), parent.join("chosen"));
        for folder in [&held, &chosen] {
            std::fs::create_dir_all(folder).expect("folder");
        }
        for (asked, now_set, stays) in [
            (PushOnly, PushOnly, true),
            (PushOnly, PullOnly, false),
            (PushOnly, TwoWay, false),
        ] {
            for answered in [false, true] {
                let row = format!("{asked:?} to {now_set:?}, answered: {answered}");
                let mut state_db = DurableStateDb::open(
                    temp.path()
                        .join(format!("{asked:?}{now_set:?}{answered}.sqlite")),
                )
                .expect("db");
                record_identity(&mut state_db, RootSide::Local, "", at(1)).expect("record");
                settle_local_path(&mut state_db, &held, at(1)).expect("place");
                let question =
                    one_way::ask(&mut state_db, asked, &chosen, "filesystem", "/cloud", at(1))
                        .expect("ask")
                        .expect("a question")
                        .question
                        .id;
                if answered {
                    state_db
                        .resolve_decision(question, one_way::OPTION_ENABLE, at(1))
                        .expect("answer");
                } else {
                    one_way::acknowledge(
                        &mut state_db,
                        asked,
                        &chosen,
                        "filesystem",
                        "/cloud",
                        at(1),
                    )
                    .expect("confirm");
                }

                // The path is the same: a new mode ends no hold.
                leave_an_unknown_local_root(
                    &mut state_db,
                    now_set,
                    &held,
                    "filesystem",
                    "/cloud",
                    at(2),
                )
                .expect("the same path");
                assert!(local_root_is_unknown(&state_db).expect("read"), "{row}");

                leave_an_unknown_local_root(
                    &mut state_db,
                    now_set,
                    &chosen,
                    "filesystem",
                    "/cloud",
                    at(3),
                )
                .expect("another path");
                assert!(!local_root_is_unknown(&state_db).expect("read"), "{row}");
                let counts = if answered {
                    state_db
                        .decision_waits_to_be_applied(question)
                        .expect("read")
                } else {
                    one_way::acknowledged(&state_db, asked, &chosen, "filesystem", "/cloud")
                        .expect("read")
                };
                assert_eq!(counts, stays, "{row}");
            }
        }
    }

    /// The local path is a link that gets another target while the
    /// profile holds: another path. A folder that the system does not let
    /// Vapor resolve says nothing, and one that only cannot be listed is
    /// another folder, which the first look then waits for.
    #[cfg(unix)]
    #[test]
    fn a_link_to_another_folder_ends_the_hold_and_a_path_that_cannot_be_resolved_does_not() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = TempDir::new().expect("temp");
        let parent = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
        let mode = vapor_shared::SyncMode::PushOnly;
        let (held, other) = (parent.join("card"), parent.join("other"));
        std::fs::create_dir(&held).expect("card");
        std::fs::create_dir(&other).expect("other");
        let set_mode = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("mode");
        };
        let link = parent.join("link");
        symlink(&held, &link).expect("a link");
        let closed = parent.join("closed");
        std::fs::create_dir_all(closed.join("inside")).expect("closed");
        let unlisted = parent.join("unlisted");
        std::fs::create_dir(&unlisted).expect("unlisted");

        let ends_the_hold = |name: &str, path: &Path| {
            let mut state_db =
                DurableStateDb::open(temp.path().join(format!("{name}.sqlite"))).expect("db");
            record_identity(&mut state_db, RootSide::Local, "", at(1)).expect("record");
            settle_local_path(&mut state_db, &held, at(1)).expect("place");
            crate::one_way::acknowledge(&mut state_db, mode, &held, "filesystem", "/cloud", at(1))
                .expect("confirm");
            leave_an_unknown_local_root(&mut state_db, mode, path, "filesystem", "/cloud", at(2))
                .expect("look");
            let holds = local_root_is_unknown(&state_db).expect("read");
            assert_eq!(
                crate::one_way::acknowledged(&state_db, mode, &held, "filesystem", "/cloud")
                    .expect("read"),
                holds,
                "{name}: the confirmation ends with the hold"
            );
            !holds
        };
        assert!(!ends_the_hold("the link", &link));
        std::fs::remove_file(&link).expect("the link goes");
        symlink(&other, &link).expect("another target");
        assert!(ends_the_hold("another target", &link));

        set_mode(&unlisted, 0o000);
        let unlisted_ends_it = ends_the_hold("unlisted", &unlisted);
        set_mode(&unlisted, 0o755);
        assert!(unlisted_ends_it);

        set_mode(&closed, 0o000);
        let hidden = std::fs::metadata(closed.join("inside")).is_err();
        let closed_ends_it = ends_the_hold("closed", &closed.join("inside"));
        set_mode(&closed, 0o755);
        // A user that no permission stops sees the folder.
        assert_eq!(closed_ends_it, !hidden);
    }

    /// The user gives a profile that holds another folder: it adopted
    /// none before, so that is a first contact, with no question.
    #[test]
    fn a_profile_that_holds_takes_another_path_as_a_first_contact() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let parent = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
        let (held, chosen) = (parent.join("card"), parent.join("chosen"));
        record_identity(&mut state_db, RootSide::Local, "", at(1)).expect("record");
        settle_local_path(&mut state_db, &held, at(1)).expect("place");
        seed_index_and_queue(&mut state_db, &held.join("a.txt"));

        // The same path, and one that leads nowhere, are no other
        // folder: the disk of the profile can be away.
        let mode = vapor_shared::SyncMode::PushOnly;
        crate::one_way::acknowledge(&mut state_db, mode, &held, "filesystem", "/cloud", at(2))
            .expect("confirm");
        for path in [&held, &chosen] {
            leave_an_unknown_local_root(&mut state_db, mode, path, "filesystem", "/cloud", at(2))
                .expect("no other folder");
            assert!(local_root_is_unknown(&state_db).expect("read"));
            assert_eq!(state_db.sync_index_count().expect("count"), 1);
        }

        // Another folder, once it is there. What the profile holds about
        // the path before goes at once, with the confirmation for it: the
        // path can be set back while another disk is there.
        std::fs::create_dir_all(&chosen).expect("chosen");
        leave_an_unknown_local_root(&mut state_db, mode, &chosen, "filesystem", "/cloud", at(2))
            .expect("another path");
        assert!(
            !crate::one_way::acknowledged(&state_db, mode, &held, "filesystem", "/cloud")
                .expect("read")
        );

        // The user confirmed the mirror for the chosen folder already.
        record_identity(&mut state_db, RootSide::Local, "", at(2)).expect("record");
        settle_local_path(&mut state_db, &held, at(2)).expect("place");
        crate::one_way::acknowledge(&mut state_db, mode, &chosen, "filesystem", "/cloud", at(2))
            .expect("confirm");
        leave_an_unknown_local_root(&mut state_db, mode, &chosen, "filesystem", "/cloud", at(2))
            .expect("another path");
        assert_eq!(state_db.sync_index_count().expect("count"), 0);
        assert_eq!(state_db.queue_depth().expect("depth"), 0);
        assert!(
            crate::one_way::acknowledged(&state_db, mode, &chosen, "filesystem", "/cloud")
                .expect("read"),
            "the user confirmed the mirror for the chosen folder"
        );
        assert_eq!(
            check_local_root(&mut state_db, &chosen, "dev", at(2)).expect("check"),
            RootStatus::Ready
        );
        settle_local_path(&mut state_db, &chosen, at(2)).expect("settle");

        // An adopted root at another path stays the adopted one: the
        // user is asked about the folder there.
        let identity = recorded_identity(&state_db, RootSide::Local).expect("read");
        leave_an_unknown_local_root(&mut state_db, mode, &held, "filesystem", "/cloud", at(3))
            .expect("another path");
        assert_eq!(
            recorded_identity(&state_db, RootSide::Local).expect("read"),
            identity
        );
    }

    /// The top folder of a read-only card: no marker, no creation time,
    /// and the mark of its volume.
    #[test]
    fn a_read_only_card_is_known_by_the_mark_of_its_volume() {
        let _hooks = DiskHooks;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("CARD");
        std::fs::create_dir_all(&root).expect("root");
        let card = |mark: &str| {
            VOLUME_MARK.with(|pinned| *pinned.borrow_mut() = Some(mark.to_string()));
        };
        NO_FOLDER_TIME.set(true);
        ADOPT_FAILS.set(Some(std::io::ErrorKind::ReadOnlyFilesystem));
        card("card-a-uuid");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(1)).expect("first contact"),
            RootStatus::Ready
        );
        let recorded = recorded_local_folder(&state_db)
            .expect("read")
            .expect("known by its volume");
        assert!(
            recorded.starts_with(VOLUME_MARK_PREFIX) && !recorded.contains("card-a"),
            "a digest of the mark, and never the mark: {recorded}"
        );
        seed_index_and_queue(&mut state_db, &root.join("a.txt"));
        assert!(local_root_is_adopted(&state_db, &root));

        // Another card at the path is another root, for the guards of
        // the tick, for a worker before a removal, and for the check.
        card("card-b-uuid");
        assert!(!local_root_is_adopted(&state_db, &root));
        assert!(
            AdoptedLocalRoot::recorded(&state_db, &root)
                .expect("read")
                .is_some_and(|adopted| !adopted.is_there())
        );
        let status = check_local_root(&mut state_db, &root, "dev", at(2)).expect("check");
        assert!(
            matches!(&status, RootStatus::Replaced { found: None, folder: Some(folder), .. } if *folder != recorded),
            "{status:?}"
        );

        // The first card is back: the same root, with its index.
        card("card-a-uuid");
        assert!(local_root_is_adopted(&state_db, &root));
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(3)).expect("check"),
            RootStatus::Ready
        );
        assert_eq!(state_db.sync_index_count().expect("count"), 1);
    }

    /// The marker does not fit, and then the folder cannot be read: it
    /// went, or another folder took the path. Nothing is adopted and
    /// nothing is recorded, and the next check looks again.
    #[test]
    fn a_first_contact_adopts_nothing_when_the_folder_cannot_be_read_after_its_marker() {
        let _hooks = DiskHooks;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("CARD");
        let (path, aside) = (root.clone(), temp.path().join("aside"));
        BEFORE_ADOPT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                std::fs::rename(&path, aside).expect("the folder goes");
            }))
        });
        ADOPT_FAILS.set(Some(std::io::ErrorKind::ReadOnlyFilesystem));
        let status = check_local_root(&mut state_db, &root, "dev", at(1)).expect("first contact");
        assert!(matches!(status, RootStatus::Unreachable(_)), "{status:?}");
        assert_eq!(
            recorded_identity(&state_db, RootSide::Local).expect("read"),
            None
        );
        assert_eq!(recorded_local_folder(&state_db).expect("read"), None);
        assert_eq!(state_db.sync_index_count().expect("count"), 0);

        ADOPT_FAILS.set(None);
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(2)).expect("check"),
            RootStatus::Ready
        );
        let marker = root_marker::read_marker(&root)
            .expect("read")
            .expect("the marker lands");
        assert_eq!(
            recorded_identity(&state_db, RootSide::Local).expect("read"),
            Some(marker.root_id)
        );
    }

    /// The top folder of a full card at the first contact: the mark of
    /// its volume tells it from another card, so the profile does not
    /// wait for room. The marker lands when the card has room, and the
    /// index stays.
    #[test]
    fn a_full_card_with_a_volume_mark_syncs_until_its_marker_fits() {
        let _hooks = DiskHooks;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("CARD");
        std::fs::create_dir_all(&root).expect("root");
        NO_FOLDER_TIME.set(true);
        ADOPT_FAILS.set(Some(std::io::ErrorKind::StorageFull));
        VOLUME_MARK.with(|pinned| *pinned.borrow_mut() = Some("card-uuid".to_string()));
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(1)).expect("first contact"),
            RootStatus::Ready
        );
        assert_eq!(
            recorded_identity(&state_db, RootSide::Local)
                .expect("read")
                .as_deref(),
            Some("")
        );
        assert!(recorded_local_folder(&state_db).expect("read").is_some());
        seed_index_and_queue(&mut state_db, &root.join("a.txt"));

        ADOPT_FAILS.set(None);
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(2)).expect("check"),
            RootStatus::Ready
        );
        let marker = root_marker::read_marker(&root)
            .expect("read")
            .expect("the marker lands");
        assert_eq!(
            recorded_identity(&state_db, RootSide::Local).expect("read"),
            Some(marker.root_id)
        );
        assert_eq!(recorded_local_folder(&state_db).expect("read"), None);
        assert_eq!(state_db.sync_index_count().expect("count"), 1);
    }

    #[test]
    fn an_answer_whose_marker_does_not_fit_records_the_folder() {
        let _hooks = DiskHooks;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        another_folder_at(&root);
        let folder = what_tells_the_folder(&root).expect("read");
        let adopted = Err(NoMarker {
            cause: "No space left on device".to_string(),
            folder: folder.clone(),
            full: true,
        });
        seed_index_and_queue(&mut state_db, &root.join("a.txt"));
        reattach_local(&mut state_db, &root, &adopted, at(1)).expect("reattach");
        assert_eq!(
            recorded_identity(&state_db, RootSide::Local)
                .expect("read")
                .as_deref(),
            Some("")
        );
        assert_eq!(recorded_local_folder(&state_db).expect("read"), folder);
        assert_eq!(state_db.sync_index_count().expect("count"), 0);
        assert!(local_root_is_adopted(&state_db, &root));

        // A marker that lands later replaces the record of the folder.
        let seen = match look_at_local_root(
            &root,
            local_check_task(&mut state_db, &root, true, None).expect("task"),
            None,
            "dev",
            at(2),
        ) {
            LocalRootLook::Adopted {
                marker: Ok(seen), ..
            } => seen,
            look => panic!("the marker lands: {look:?}"),
        };
        reattach_local(&mut state_db, &root, &Ok(seen), at(3)).expect("reattach");
        assert_eq!(recorded_local_folder(&state_db).expect("read"), None);
    }

    #[test]
    fn a_root_whose_marker_did_not_fit_is_known_by_its_folder_until_it_does() {
        let _hooks = DiskHooks;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        another_folder_at(&root);
        // The disk is full at the first contact.
        ADOPT_FAILS.set(Some(std::io::ErrorKind::StorageFull));
        let first = check_local_root(&mut state_db, &root, "dev", at(1)).expect("first contact");
        assert_eq!(first, RootStatus::Ready, "sync goes on");
        assert_eq!(
            recorded_local_folder(&state_db).expect("read"),
            what_tells_the_folder(&root).expect("read")
        );
        seed_index_and_queue(&mut state_db, &root.join("a.txt"));
        // Each check tries the marker again, and sync goes on.
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(2)).expect("check"),
            RootStatus::Ready
        );
        assert!(root_marker::read_marker(&root).expect("read").is_none());
        assert_eq!(state_db.sync_index_count().expect("count"), 1);
        ADOPT_FAILS.set(None);

        // Another folder at the path is another root, for the check, for
        // the guards of the tick, and for a worker before a removal. The
        // disk has room now, and still no marker goes into that folder.
        let aside = temp.path().join("aside");
        std::fs::rename(&root, &aside).expect("the folder goes");
        another_folder_at(&root);
        assert!(!local_root_is_adopted(&state_db, &root));
        assert!(
            AdoptedLocalRoot::recorded(&state_db, &root)
                .expect("read")
                .is_some_and(|adopted| !adopted.is_there()),
            "a worker compares the folder"
        );
        let status = check_local_root(&mut state_db, &root, "dev", at(2)).expect("check");
        assert!(
            matches!(&status, RootStatus::Replaced { found: None, .. }),
            "{status:?}"
        );
        assert!(
            root_marker::read_marker(&root).expect("read").is_none(),
            "no marker goes into another folder"
        );

        // No folder at the path: a worker finds the root not there, and
        // nothing that it cannot read.
        vapor_platform::fs_ops::remove_empty_folder(&root).expect("the other folder goes");
        let adopted = AdoptedLocalRoot::recorded(&state_db, &root)
            .expect("read")
            .expect("known by its folder");
        assert!(!adopted.is_there());
        assert_eq!(adopted.unreadable(), None);

        // The folder is back, and the marker fits now: the profile takes
        // it, with the index of the folder.
        std::fs::rename(&aside, &root).expect("the folder is back");
        assert!(local_root_is_adopted(&state_db, &root));
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(3)).expect("check"),
            RootStatus::Ready
        );
        let marker = root_marker::read_marker(&root)
            .expect("read")
            .expect("the marker lands");
        assert_eq!(
            recorded_identity(&state_db, RootSide::Local).expect("read"),
            Some(marker.root_id)
        );
        assert_eq!(state_db.sync_index_count().expect("count"), 1);
    }

    #[test]
    fn an_unknown_root_leaves_the_folder_of_a_waiting_answer_to_the_answer() {
        use vapor_shared::SyncMode;
        let _hooks = DiskHooks;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("local");
        record_identity(&mut state_db, RootSide::Local, "", at(1)).expect("record");
        seed_index_and_queue(&mut state_db, &root.join("a.txt"));
        let id = state_db
            .create_decision(
                MISSING_DECISION_KIND,
                crate::state_db::DecisionScope::Profile,
                Some(&root),
                &MissingRoot::Adopted.question(
                    RootSide::Local,
                    &root.display().to_string(),
                    SyncMode::TwoWay,
                ),
                &missing_options(RootSide::Local, SyncMode::TwoWay),
                &serde_json::json!({ "side": "local", "root": root.display().to_string() }),
                at(2),
            )
            .expect("question");
        state_db
            .resolve_decision(id, OPTION_RECREATE, at(2))
            .expect("answer");
        record_local_creation(&mut state_db, id, &root, at(3)).expect("record");
        // The answer made the folder, and its marker is not in it yet: a
        // full disk whose new folder has no time, or a stop. No check
        // takes that folder for the root: the answer waits to be applied.
        std::fs::create_dir_all(&root).expect("made by the answer");
        NO_FOLDER_TIME.set(true);
        ADOPT_FAILS.set(Some(std::io::ErrorKind::StorageFull));
        for (step, room) in [(4, false), (5, true)] {
            if room {
                NO_FOLDER_TIME.set(false);
                ADOPT_FAILS.set(None);
            }
            assert_eq!(
                check_local_root(&mut state_db, &root, "dev", at(step)).expect("check"),
                RootStatus::Missing
            );
            assert!(
                root_marker::read_marker(&root).expect("read").is_none(),
                "a check writes no marker into it"
            );
            assert_eq!(
                recorded_identity(&state_db, RootSide::Local).expect("read"),
                Some(String::new())
            );
            assert_eq!(state_db.sync_index_count().expect("count"), 1);
        }
    }

    #[test]
    fn an_unmarked_folder_that_only_an_answer_looked_at_is_judged_by_what_tells_it() {
        // A look that only reads the folder, as an answer does when its
        // own folder went away before its marker landed. A folder that
        // something tells apart is another one than the unknown root.
        // One that nothing tells apart keeps the hold. The sync index
        // meets neither.
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("local");
        std::fs::create_dir_all(&root).expect("a folder at the path");
        record_identity(&mut state_db, RootSide::Local, "", at(1)).expect("record");
        seed_index_and_queue(&mut state_db, &root.join("a.txt"));
        let folder = what_tells_the_folder(&root).expect("read");
        assert!(folder.is_some());
        let status =
            settle_local_look(&mut state_db, &root, LocalRootLook::Unmarked(folder), at(2))
                .expect("settle");
        assert!(
            matches!(status, RootStatus::Replaced { found: None, .. }),
            "{status:?}"
        );
        let status = settle_local_look(&mut state_db, &root, LocalRootLook::Unmarked(None), at(3))
            .expect("settle");
        assert!(
            matches!(&status, RootStatus::Unknown(unknown) if !unknown.full),
            "{status:?}"
        );
        assert!(local_root_is_unknown(&state_db).expect("read"));
        assert_eq!(state_db.sync_index_count().expect("count"), 1);
    }

    #[test]
    fn a_marker_read_while_another_folder_takes_the_path_is_no_reading() {
        let _hooks = DiskHooks;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        another_folder_at(&root);
        ADOPT_FAILS.set(Some(std::io::ErrorKind::StorageFull));
        check_local_root(&mut state_db, &root, "dev", at(1)).expect("first contact");
        ADOPT_FAILS.set(None);
        let folder = recorded_local_folder(&state_db).expect("read");
        assert!(folder.is_some(), "known by its folder");
        seed_index_and_queue(&mut state_db, &root.join("a.txt"));

        // Another folder, with a marker of its own, is at the path when
        // the check reads the marker. The adopted folder is back before
        // the read of the folder.
        let adopted_aside = temp.path().join("adopted");
        let other_aside = temp.path().join("other");
        std::fs::rename(&root, &adopted_aside).expect("the folder goes");
        another_folder_at(&root);
        root_marker::adopt(&root, "other", at(2)).expect("a marker of its own");
        let (path, adopted, other) = (root.clone(), adopted_aside.clone(), other_aside.clone());
        AFTER_MARKER_READ.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                std::fs::rename(&path, &other).expect("the other folder goes");
                std::fs::rename(&adopted, &path).expect("the folder is back");
            }));
        });
        let status = check_local_root(&mut state_db, &root, "dev", at(3)).expect("check");
        assert!(matches!(status, RootStatus::Unreachable(_)), "{status:?}");
        assert_eq!(
            recorded_identity(&state_db, RootSide::Local).expect("read"),
            Some(String::new()),
            "the marker of the other folder is not the identity of this one"
        );
        assert_eq!(recorded_local_folder(&state_db).expect("read"), folder);
        assert_eq!(state_db.sync_index_count().expect("count"), 1);

        // The next check reads the adopted folder alone, and marks it.
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(4)).expect("check"),
            RootStatus::Ready
        );
        let marker = root_marker::read_marker(&root)
            .expect("read")
            .expect("the marker lands");
        assert_eq!(
            recorded_identity(&state_db, RootSide::Local).expect("read"),
            Some(marker.root_id)
        );
        assert_eq!(state_db.sync_index_count().expect("count"), 1);
        assert!(other_aside.is_dir());
    }

    #[test]
    fn a_missing_root_is_created_and_adopted_only_the_first_time() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(1)).expect("check"),
            RootStatus::Ready
        );
        assert!(root.is_dir(), "first adoption creates the folder");
        let recorded = recorded_identity(&state_db, RootSide::Local)
            .expect("read")
            .expect("recorded");
        assert_eq!(recorded.len(), 32);
        assert_eq!(
            root_marker::read_marker(&root)
                .expect("marker")
                .expect("written")
                .root_id,
            recorded
        );

        // The volume goes away: Vapor waits, and does not re-create it.
        std::fs::remove_dir_all(&root).expect("unplug");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(2)).expect("check"),
            RootStatus::Missing
        );
        assert!(!root.exists(), "a once-adopted root is never re-created");
    }

    /// A first look at a link whose target went, while the folder that it
    /// led to is there: nothing is made or adopted through the link.
    #[cfg(unix)]
    #[test]
    fn a_first_look_makes_and_adopts_nothing_through_a_link_that_leads_nowhere() {
        let temp = TempDir::new().expect("temp");
        let watched = vapor_shared::paths::canonicalize(temp.path())
            .expect("canonical")
            .join("before");
        std::fs::create_dir(&watched).expect("folder");
        let link = temp.path().join("Vapor");
        std::os::unix::fs::symlink(temp.path().join("nowhere"), &link).expect("link");
        for makes_the_folder in [true, false] {
            let look = look_at_the_configured_local_root(
                Some(&link),
                &watched,
                LocalRootTask::FirstContact {
                    makes_the_folder,
                    source_rules: None,
                },
                None,
                "dev",
                at(1),
            );
            match makes_the_folder {
                true => assert!(matches!(look, LocalRootLook::CannotMake(_)), "{look:?}"),
                false => assert_eq!(look, LocalRootLook::Missing),
            }
            assert!(!temp.path().join("nowhere").exists());
            assert!(root_marker::read_marker(&watched).expect("read").is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_root_that_is_a_link_to_a_folder_is_present_on_every_start() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let folder = temp.path().join("on-another-volume");
        std::fs::create_dir(&folder).expect("folder");
        let root = temp.path().join("Vapor");
        std::os::unix::fs::symlink(&folder, &root).expect("link");

        for start in 1..=3 {
            assert_eq!(
                check_local_root(&mut state_db, &root, "dev", at(start)).expect("check"),
                RootStatus::Ready,
                "start {start}"
            );
        }
        assert!(root_marker::read_marker(&folder).expect("marker").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_root_whose_marker_cannot_be_read_is_not_a_replacement() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        check_local_root(&mut state_db, &root, "dev", at(1)).expect("adopt");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).expect("lock");
        let status = check_local_root(&mut state_db, &root, "dev", at(2)).expect("check");
        let readable_anyway = std::fs::read_dir(&root).is_ok();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).expect("unlock");
        if readable_anyway {
            // Running as a user that permissions do not stop.
            return;
        }
        assert!(
            matches!(status, RootStatus::Unreachable(ref reason) if reason.contains("cannot read")),
            "{status:?}"
        );
    }

    /// A refusal is more than a permission: a disk that gives an I/O
    /// error, a loop of links above the folder.
    #[cfg(unix)]
    #[test]
    fn a_look_that_fails_for_another_cause_is_no_folder_that_is_gone() {
        let temp = TempDir::new().expect("temp");
        let around = temp.path().join("around");
        std::os::unix::fs::symlink(&around, &around).expect("a link to itself");
        let root = around.join("Vapor");
        assert!(
            matches!(
                local_root_folder(&root),
                LocalRootFolder::Refused(reason)
                    if reason.contains(&format!("cannot read {}", root.display()))
                        && !reason.contains("permission denied")
            ),
            "{:?}",
            local_root_folder(&root)
        );
    }

    /// The folder of a first contact that the system refuses between
    /// the start and the first look: the profile lost nothing, so
    /// nothing is asked.
    #[test]
    fn a_first_contact_that_cannot_make_its_folder_is_not_a_missing_root() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        let refused = || LocalRootLook::CannotMake("permission denied".to_string());
        let first = settle_local_look(&mut state_db, &root, refused(), at(1)).expect("settle");
        assert!(
            matches!(&first, RootStatus::Unreachable(reason)
                if reason.contains("cannot make the local root")
                    && reason.contains("permission denied")),
            "{first:?}"
        );

        record_identity(&mut state_db, RootSide::Local, "adopted", at(2)).expect("record");
        assert_eq!(
            settle_local_look(&mut state_db, &root, refused(), at(3)).expect("settle"),
            RootStatus::Missing,
            "the folder that the profile had is gone"
        );
    }

    /// A refusal says nothing about the folder: no check, no start, and
    /// no answer takes it for a folder that is gone, and no answer
    /// makes a folder.
    #[cfg(unix)]
    #[test]
    fn a_root_that_the_system_does_not_show_is_not_missing() {
        use std::os::unix::fs::PermissionsExt;
        // A root with a marker, and one that could hold none.
        for identity in [None, Some("")] {
            let temp = TempDir::new().expect("temp");
            let mut state_db = db(&temp);
            let home = temp.path().join("home");
            let root = home.join("Vapor");
            check_local_root(&mut state_db, &root, "dev", at(1)).expect("adopt");
            if let Some(identity) = identity {
                record_identity(&mut state_db, RootSide::Local, identity, at(1)).expect("record");
            }
            let mode = std::fs::Permissions::from_mode;
            std::fs::set_permissions(&home, mode(0o000)).expect("lock");
            if std::fs::metadata(&root).is_ok() {
                // Running as a user that permissions do not stop.
                std::fs::set_permissions(&home, mode(0o755)).expect("unlock");
                return;
            }
            let status = check_local_root(&mut state_db, &root, "dev", at(2)).expect("check");
            let at_start = local_root_at_start(&state_db, &root, true).expect("start");
            let adopted = local_root_is_adopted(&state_db, &root);
            let answers = [
                LocalRootTask::Recreate,
                LocalRootTask::Reattach(FoundFolder::default()),
            ]
            .map(|answer| look_at_local_root(&root, answer, None, "dev", at(3)));
            std::fs::set_permissions(&home, mode(0o755)).expect("unlock");

            let says_why = |reason: &str| {
                reason.contains(&format!("cannot read {}", root.display()))
                    && reason.contains("permission denied")
            };
            for status in [Some(status), at_start] {
                assert!(
                    matches!(&status, Some(RootStatus::Unreachable(reason)) if says_why(reason)),
                    "{identity:?}: {status:?}"
                );
            }
            assert!(!adopted, "{identity:?}: nothing vouches for the folder");
            for answer in answers {
                assert!(
                    matches!(&answer, LocalRootLook::Refused(reason) if says_why(reason)),
                    "{identity:?}: {answer:?}"
                );
            }
        }
    }

    #[test]
    fn a_folder_without_the_recorded_marker_is_a_replacement() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        check_local_root(&mut state_db, &root, "dev", at(1)).expect("adopt");
        let recorded = recorded_identity(&state_db, RootSide::Local)
            .expect("read")
            .expect("recorded");

        // An empty folder appears at the mount point.
        std::fs::remove_dir_all(&root).expect("unplug");
        std::fs::create_dir_all(&root).expect("empty folder at the path");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(2)).expect("check"),
            RootStatus::Replaced {
                expected: recorded.clone(),
                found: None,
                folder: what_tells_the_folder(&root).expect("read"),
            }
        );

        // Another profile's root (a different marker) is a replacement too.
        root_marker::write_marker(&root, "other", at(3)).expect("foreign marker");
        let status = check_local_root(&mut state_db, &root, "dev", at(3)).expect("check");
        assert!(
            matches!(&status, RootStatus::Replaced { expected, found: Some(found), .. } if *expected == recorded && *found != recorded),
            "{status:?}"
        );

        // Reattaching adopts what is there now.
        reattach_here(&mut state_db, &root, at(4)).expect("reattach");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(5)).expect("check"),
            RootStatus::Ready
        );
    }

    #[test]
    fn the_original_root_returning_is_ready_again_without_an_answer() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        check_local_root(&mut state_db, &root, "dev", at(1)).expect("adopt");
        let marker = std::fs::read(root_marker::marker_path(&root)).expect("marker bytes");
        std::fs::remove_dir_all(&root).expect("unplug");
        std::fs::create_dir_all(&root).expect("empty folder");
        assert!(matches!(
            check_local_root(&mut state_db, &root, "dev", at(2)).expect("check"),
            RootStatus::Replaced { .. }
        ));
        std::fs::write(root_marker::marker_path(&root), marker).expect("the volume is back");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(3)).expect("check"),
            RootStatus::Ready
        );
    }

    fn seed_index_and_queue(state_db: &mut DurableStateDb, file: &Path) {
        state_db
            .set_sync_index(file, "hash", 3, None, None, "op", at(1))
            .expect("index row");
        state_db
            .enqueue_intent(file, crate::event_intents::PendingIntentKind::Upload, at(1))
            .expect("intent");
    }

    /// An intent of `file` that failed for good.
    fn seed_failure(state_db: &mut DurableStateDb, file: &Path) {
        state_db
            .enqueue_intent(file, crate::event_intents::PendingIntentKind::Upload, at(1))
            .expect("intent");
        let leased = state_db
            .lease_next_ready(at(1))
            .expect("lease")
            .expect("leased");
        state_db
            .finalize_leased_failure(
                leased.id,
                crate::retry::RetryFailureKind::Permanent,
                "refused",
                at(1),
            )
            .expect("fail");
    }

    #[test]
    fn the_adopted_local_folder_at_another_path_drops_the_index_the_queue_and_the_failures() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let first = vapor_shared::paths::canonicalize(temp.path())
            .expect("canonical")
            .join("First");
        let second = first.with_file_name("Second");
        std::fs::create_dir_all(&first).expect("first");
        std::fs::create_dir_all(&second).expect("second");

        // The first record of a path drops nothing: this is the
        // adoption, and a database of an older build.
        seed_failure(&mut state_db, &first.join("locked.txt"));
        seed_index_and_queue(&mut state_db, &first.join("a.txt"));
        assert!(!settle_local_path(&mut state_db, &first, at(2)).expect("settle"));
        assert_eq!(state_db.sync_index_count().expect("count"), 1);
        assert_eq!(state_db.queue_depth().expect("depth"), 1);
        assert_eq!(state_db.failed_depth().expect("failed"), 1);

        // The same path again: nothing of the folder goes. An intent
        // for a path outside it goes, as the scan of a folder that the
        // configuration named for a while. The scan of the root itself
        // stays.
        for outside_or_root in [&second, &first] {
            state_db
                .enqueue_intent(
                    outside_or_root,
                    crate::event_intents::PendingIntentKind::ReconcileSubtree,
                    at(2),
                )
                .expect("intent");
        }
        assert_eq!(state_db.queue_depth().expect("depth"), 3);
        assert!(!settle_local_path(&mut state_db, &first, at(3)).expect("settle"));
        assert_eq!(state_db.sync_index_count().expect("count"), 1);
        assert_eq!(state_db.queue_depth().expect("depth"), 2);
        assert_eq!(state_db.failed_depth().expect("failed"), 1);
        assert!(state_db.queued_kinds_at(&second).expect("queue").is_empty());

        // Another path: every row, every intent, and every failure
        // names the path before, and all go in the write that records
        // the new one: `vapor status` counts no failure of a folder that
        // the profile left. So does a question about one path of that
        // folder. A question about the profile stays.
        let question = |state_db: &mut DurableStateDb, scope, path: &Path| {
            state_db
                .create_decision(
                    "any-kind",
                    scope,
                    Some(path),
                    "?",
                    &[],
                    &serde_json::json!({}),
                    at(3),
                )
                .expect("decision")
        };
        let about_a_path = question(
            &mut state_db,
            crate::state_db::DecisionScope::Path,
            &first.join("a.txt"),
        );
        let about_the_profile = question(
            &mut state_db,
            crate::state_db::DecisionScope::Profile,
            &second,
        );
        assert!(settle_local_path(&mut state_db, &second, at(4)).expect("settle"));
        assert_eq!(state_db.sync_index_count().expect("count"), 0);
        assert_eq!(state_db.queue_depth().expect("depth"), 0);
        assert_eq!(state_db.failed_depth().expect("failed"), 0);
        // Another spelling of the path is another path for the rows,
        // also where the volume takes both for one folder.
        let respelled = second.with_file_name("SECOND");
        seed_index_and_queue(&mut state_db, &second.join("a.txt"));
        assert!(settle_local_path(&mut state_db, &respelled, at(5)).expect("settle"));
        assert_eq!(state_db.sync_index_count().expect("count"), 0);
        assert_eq!(state_db.queue_depth().expect("depth"), 0);
        assert!(settle_local_path(&mut state_db, &second, at(5)).expect("settle"));
        let open: Vec<i64> = state_db
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .map(|decision| decision.id)
            .collect();
        assert_eq!(open, [about_the_profile]);
        assert_eq!(
            state_db
                .decision(about_a_path)
                .expect("read")
                .expect("kept in the history")
                .choice
                .as_deref(),
            Some("withdrawn")
        );
        assert!(!settle_local_path(&mut state_db, &second, at(5)).expect("settle"));
    }

    /// The disk answers for the root marker as it does for each other name,
    /// and a folder with no marker says nothing.
    #[test]
    fn the_marker_says_how_the_disk_takes_names() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("Vapor");
        std::fs::create_dir_all(&root).expect("root");
        assert_eq!(DiskNames::of(&root), DiskNames::default());

        let mut state_db = db(&temp);
        check_local_root(&mut state_db, &root, "dev", at(1)).expect("adopt");
        std::fs::write(root.join("Notes.txt"), b"notes").expect("file");
        let names = DiskNames::of(&root);
        assert_eq!(names.joins_capitals, Some(root.join("NOTES.TXT").exists()));
        assert_eq!(
            names.file_system.is_some(),
            cfg!(any(target_os = "macos", target_os = "linux"))
        );
        assert_eq!(DiskNames::read(&names.text()), names);
    }

    /// Another cloud folder has a disk of its own: its note is in the write
    /// that adopts it, and drops no row that the new folder has by then.
    #[test]
    fn another_cloud_folder_gets_a_note_of_its_own() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let names = |joins_capitals| DiskNames {
            joins_capitals: Some(joins_capitals),
            ..DiskNames::default()
        };
        let file = temp.path().join("a.txt");
        for (root, identity, found, noted) in [
            ("/one", "first", names(false), names(false)),
            ("/two", "second", names(true), names(true)),
            // A disk that says nothing leaves no note of the one before.
            (
                "/three",
                "third",
                DiskNames::default(),
                DiskNames::default(),
            ),
        ] {
            adopt_cloud_on(
                &mut state_db,
                "filesystem",
                root,
                identity,
                &found,
                None,
                at(1),
            )
            .expect("adopt");
            let adopted = adopted_cloud_root(&state_db, "filesystem", root, at(2));
            let adopted = adopted.expect("read").expect("adopted");
            assert_eq!(adopted.names, noted, "{root}");
            state_db
                .set_sync_index(&file, "hash", 3, None, None, "op", at(3))
                .expect("a file of the new folder");
            let dropped = settle_cloud_names(&mut state_db, root, names(true), at(4));
            assert_eq!(dropped.expect("note"), root == "/one", "{root}");
            let kept = state_db.sync_index(&file).expect("read").is_some();
            assert_eq!(kept, root != "/one", "{root}");
        }
    }

    /// A removal and a move that were out when the daemon stopped were in the cloud
    /// folder of that time. The provider hears of them, unless the profile takes another
    /// folder. The record of a file stays then too: the request can still land.
    #[test]
    fn a_removal_and_a_move_in_the_cloud_folder_before_are_told_to_nobody() {
        for (takes_another, told) in [(false, 1), (true, 0)] {
            let temp = TempDir::new().expect("temp");
            let mut state_db = db(&temp);
            let adopt = |state_db: &mut DurableStateDb, root: &str| {
                let names = DiskNames::default();
                adopt_cloud_on(state_db, "gdrive", root, root, &names, None, at(1)).expect("adopt")
            };
            adopt(&mut state_db, "/one");
            let seen = crate::state_db::SeenObject::file("a.txt");
            (state_db.record_removal_asked("id-1", "op-1", seen, at(2))).expect("record");
            let paths = (Path::new("/w/docs"), Path::new("/w/old/docs"));
            (state_db.record_folder_move_asked("id-2", "op-2", paths, at(2))).expect("record");
            let paths = (Path::new("/w/b.txt"), Path::new("/w/copy.txt"));
            (state_db.record_move_asked("id-3", "op-3", paths, at(2))).expect("record");
            if takes_another {
                adopt(&mut state_db, "/two");
            }
            let cut_off = state_db.removals_that_a_stop_cut_off(at(3)).expect("read");
            assert_eq!(cut_off.len(), told, "another folder: {takes_another}");
            let cut_off = state_db.moves_that_a_stop_cut_off(at(3)).expect("read");
            assert_eq!(cut_off.len(), 2 * told, "another folder: {takes_another}");
            let keeps_a_file = |id: &str| state_db.move_asked(id).expect("read").is_some();
            assert_eq!((keeps_a_file("id-2"), keeps_a_file("id-3")), (false, true));
            assert!(state_db.removal_is_asked("id-1").expect("read"));
        }
    }

    /// A share says "nothing there" from the memory of the Mac, of a name that
    /// it finds before and after. One index goes at most: when the first word
    /// was the wrong one. A share of another type is another disk all the same.
    #[test]
    fn a_share_that_joined_capitals_one_time_joins_them() {
        let share = |joins_capitals, file_system: &str| DiskNames {
            joins_capitals: Some(joins_capitals),
            file_system: Some(file_system.to_string()),
            can_miss_a_name: !joins_capitals,
        };
        let (joined, missed) = (share(true, "smbfs"), share(false, "smbfs"));
        let another = share(false, "nfs");
        for (first, drops_at_the_step) in [(&joined, None), (&missed, Some(2))] {
            let temp = TempDir::new().expect("temp");
            let mut state_db = db(&temp);
            let file = temp.path().join("a.txt");
            let steps = [first, &missed, &joined, &missed, &joined, &another];
            for (step, found) in steps.into_iter().enumerate() {
                state_db
                    .set_sync_index(&file, "hash", 3, None, None, "op", at(1))
                    .expect("index row");
                let dropped = settle_cloud_names(&mut state_db, "/one", found.clone(), at(2));
                let case = format!("first {first:?}, step {step}");
                let drops = drops_at_the_step == Some(step) || step == 5;
                assert_eq!(dropped.expect("settle"), drops, "{case}");
                assert_eq!(
                    state_db.sync_index(&file).expect("read").is_none(),
                    drops,
                    "{case}"
                );
            }
        }
    }

    /// Without an answer, the copy of a folder on a disk that keeps capitals
    /// apart would count as the disk before for good.
    #[test]
    fn a_disk_that_knows_no_question_to_a_server_answers_with_an_open() {
        let temp = TempDir::new().expect("temp");
        root_marker::adopt(temp.path(), "dev", at(0)).expect("marker");
        let asked = || root_marker::the_server_joins_capitals(temp.path());
        let joins = asked().expect("an answer");
        assert_eq!(
            DiskNames::of(temp.path()).joins_capitals,
            Some(joins),
            "the disk of the test"
        );
        vapor_platform::fs_ops::a_share::knows_no_question();
        assert_eq!(asked().expect("the answer of an open"), joins);
        std::fs::remove_file(root_marker::marker_path(temp.path())).expect("remove");
        asked().expect_err("no marker");
    }

    /// The numbers go when another disk or another folder gives them. An older
    /// date on the folder, which `tar` and `rsync` leave, is no other folder. A
    /// disk that left says nothing, also with an empty folder in its place.
    #[test]
    fn only_another_disk_or_folder_takes_the_numbers_off() {
        let _hooks = DiskHooks;
        let temp = TempDir::new().expect("temp");
        let [root, away] = ["root", "away"].map(|name| temp.path().join(name));
        std::fs::create_dir(&root).expect("root");
        root_marker::adopt(&root, "dev", at(0)).expect("marker");
        if what_tells_a_folder_inside(&root).is_none() {
            return;
        }
        let file = root.join("a.txt");
        let mut state_db = db(&temp);
        let row = |state_db: &mut DurableStateDb| {
            let version = crate::local_version::LocalVersion {
                modified_at: at(1),
                number: Some(u64::MAX - 1),
                changed_at: None,
            };
            state_db
                .record_synced_version(&file, "hash", 1, Some(version), None, "op", at(1))
                .expect("row");
        };
        let number = |state_db: &DurableStateDb| {
            let row = state_db.sync_index(&file).expect("read").expect("a row");
            row.local_number
        };
        let settle = |state_db: &mut DurableStateDb| {
            settle_file_numbers(state_db, &root, at(2)).expect("settle")
        };
        VOLUME_MARK.set(Some("one".to_string()));
        assert!(!settle(&mut state_db), "the first note");
        row(&mut state_db);
        assert_eq!(number(&state_db), Some(u64::MAX - 1));

        let folder = std::fs::File::open(&root).expect("the folder");
        let older = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(499_162_500);
        folder.set_modified(older).expect("an older date");
        assert!(!settle(&mut state_db), "an older date");
        std::fs::rename(&root, &away).expect("the disk leaves");
        assert!(!settle(&mut state_db), "no folder");
        std::fs::create_dir(&root).expect("an empty folder");
        assert!(!settle(&mut state_db), "an empty folder");
        assert_eq!(number(&state_db), Some(u64::MAX - 1));
        vapor_platform::fs_ops::remove_empty_folder(&root).expect("it goes");
        std::fs::rename(&away, &root).expect("the disk is back");

        VOLUME_MARK.set(Some("two".to_string()));
        assert!(settle(&mut state_db), "another disk");
        assert_eq!(number(&state_db), None);
        row(&mut state_db);
        std::fs::rename(&root, &away).expect("the folder leaves");
        std::fs::create_dir(&root).expect("a copy of the folder");
        let marker = root_marker::marker_path(&away);
        std::fs::copy(marker, root_marker::marker_path(&root)).expect("marker");
        assert!(settle(&mut state_db), "another folder");
        assert_eq!(number(&state_db), None);
    }

    /// The index goes when the disk takes names in another way than before: by
    /// capitals, in both directions, and by the type of its file system. The
    /// queue stays. The first note, the same answer again, and a word that the
    /// disk does not say drop nothing, in any order.
    #[test]
    fn a_disk_that_takes_names_in_another_way_drops_the_index() {
        let _hooks = DiskHooks;
        let of = |joins_capitals, file_system: &str| DiskNames {
            joins_capitals,
            file_system: Some(file_system.to_string()).filter(|name| !name.is_empty()),
            can_miss_a_name: false,
        };
        let (apart, joined) = (of(Some(false), "apfs"), of(Some(true), "apfs"));
        let card = of(Some(true), "exfat");
        let share = of(None, "smbfs");
        for (before, after) in [
            (&apart, &joined),
            (&joined, &apart),
            (&card, &joined),
            (&joined, &share),
        ] {
            let temp = TempDir::new().expect("temp");
            let mut state_db = db(&temp);
            let root = temp.path().join("Vapor");
            let file = root.join("a.txt");
            seed_index_and_queue(&mut state_db, &file);
            let nothing = DiskNames::default();
            let no_type = of(before.joins_capitals, "");
            // The new disk says later what it did not say at first.
            let all_words = DiskNames {
                joins_capitals: after.joins_capitals.or(Some(false)),
                ..after.clone()
            };
            let no_capitals = DiskNames {
                joins_capitals: None,
                ..before.clone()
            };
            for (step, (answer, drops)) in [
                (&nothing, false),
                (&no_type, false),
                (before, false),
                (&no_capitals, false),
                (&no_type, false),
                (&nothing, false),
                (before, false),
                (after, true),
                (after, false),
                (&nothing, false),
                (after, false),
                (&all_words, false),
            ]
            .into_iter()
            .enumerate()
            {
                let case = format!("{before:?}, then {after:?}, step {step}");
                state_db
                    .set_sync_index(&file, "hash", 3, None, None, "op", at(1))
                    .expect("index row");
                assert_eq!(
                    settle_local_names(&mut state_db, &root, answer.clone(), at(2))
                        .expect("settle"),
                    drops,
                    "{case}"
                );
                assert_eq!(
                    state_db.sync_index(&file).expect("read").is_none(),
                    drops,
                    "{case}"
                );
                assert_eq!(state_db.queue_depth().expect("depth"), 1, "{case}");
            }
        }
    }

    #[test]
    fn an_answer_for_another_local_folder_drops_the_index_and_keeps_the_queue_of_its_path() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        check_local_root(&mut state_db, &root, "dev", at(1)).expect("adopt");
        let resolved = vapor_shared::paths::canonicalize(&root).expect("canonical");
        settle_local_path(&mut state_db, &resolved, at(1)).expect("settle");
        seed_index_and_queue(&mut state_db, &resolved.join("a.txt"));

        // Another folder at the same path. Its files are at the paths
        // that the queue names, so the queue stays. The index says what
        // the folder before held, so it goes.
        std::fs::remove_dir_all(&root).expect("remove");
        std::fs::create_dir_all(&root).expect("another folder");
        assert!(!reattach_here(&mut state_db, &root, at(2)).expect("reattach"));
        assert_eq!(state_db.sync_index_count().expect("count"), 0);
        assert_eq!(state_db.queue_depth().expect("depth"), 1);

        // Another folder at another path: the queue goes too.
        seed_index_and_queue(&mut state_db, &resolved.join("b.txt"));
        let elsewhere = temp.path().join("Elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        assert!(reattach_here(&mut state_db, &elsewhere, at(3)).expect("reattach"));
        assert_eq!(state_db.sync_index_count().expect("count"), 0);
        assert_eq!(state_db.queue_depth().expect("depth"), 0);
        assert_eq!(
            check_local_root(&mut state_db, &elsewhere, "dev", at(4)).expect("check"),
            RootStatus::Ready
        );
    }

    #[test]
    fn a_cloud_root_is_elsewhere_only_when_the_record_names_another_place() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let adopted = |state_db: &DurableStateDb, provider: &str, root: &str| {
            adopted_cloud_root(state_db, provider, root, at(4)).expect("read")
        };
        // No root was adopted yet: the first contact.
        assert_eq!(adopted(&state_db, "filesystem", "/cloud/Vapor"), None);

        // A root that an older build adopted has an identity and no
        // place. Whatever the configuration names, it is not read as a
        // folder that the user set.
        record_identity(&mut state_db, RootSide::Cloud, "abc", at(1)).expect("record");
        for root in ["/cloud/Vapor", "/cloud/Other"] {
            assert_eq!(
                adopted(&state_db, "filesystem", root),
                Some(AdoptedCloudRoot {
                    identity: "abc".into(),
                    elsewhere: false,
                    adopted_at: None,
                    creation: CloudCreation::None,
                    names: Default::default(),
                })
            );
        }

        // The first check that finds the adopted identity records the
        // place.
        note_cloud_place(
            &mut state_db,
            "filesystem",
            "/cloud/Vapor",
            DiskNames::default(),
            at(2),
        )
        .expect("note");
        let here = |root: &str| {
            !adopted(&state_db, "filesystem", root)
                .expect("adopted")
                .elsewhere
        };
        assert!(here("/cloud/Vapor"));
        assert!(here("/cloud/Vapor/"), "a slash at the end is the same path");
        assert!(!here("/cloud/Other"));
        assert!(!here("/cloud/vapor"), "a provider can hold both spellings");
        assert_eq!(
            adopted(&state_db, "filesystem", "/cloud/vapor")
                .expect("adopted")
                .adopted_at
                .as_deref(),
            Some("/cloud/Vapor"),
            "the provider can say whether the two name one folder"
        );
        let other_provider = adopted(&state_db, "gdrive", "/cloud/Vapor").expect("adopted");
        assert!(
            other_provider.elsewhere && other_provider.adopted_at.is_none(),
            "the same path of another provider is another place"
        );

        // The record that the profile makes a folder counts for its
        // own place only.
        record_cloud_creation(&mut state_db, "filesystem", "/cloud/Other", at(3)).expect("record");
        assert!(
            adopted(&state_db, "filesystem", "/cloud/Other")
                .expect("adopted")
                .creation
                .is_recorded()
        );
        assert!(
            !adopted(&state_db, "filesystem", "/cloud/Third")
                .expect("adopted")
                .creation
                .is_recorded()
        );
        assert!(
            !adopted(&state_db, "filesystem", "/cloud/Vapor")
                .expect("adopted")
                .creation
                .is_recorded(),
            "the adopted root is never made again"
        );
        // The record is for the attempt that it was written for. Long
        // after it, a folder at that place is somebody else's.
        let limit = constants::engine::CLOUD_ROOT_CREATION_RECORD_SECONDS;
        let recorded_at = |state_db: &DurableStateDb, seconds_later: u64| {
            adopted_cloud_root(
                state_db,
                "filesystem",
                "/cloud/Other",
                at(3 + seconds_later),
            )
            .expect("read")
            .expect("adopted")
            .creation
        };
        assert_eq!(recorded_at(&state_db, limit), CloudCreation::Recent);
        assert_eq!(recorded_at(&state_db, limit + 1), CloudCreation::None);
        // A clock that went back gives the record no more time.
        assert_eq!(
            adopted_cloud_root(&state_db, "filesystem", "/cloud/Other", at(2))
                .expect("read")
                .expect("adopted")
                .creation,
            CloudCreation::None
        );

        // A try made the folder, and the record knows it by its
        // identity from then on, with no time limit: only that folder
        // is the one that the profile makes.
        record_cloud_creation(&mut state_db, "filesystem", "/cloud/Other", at(10)).expect("record");
        note_made_cloud_folder(
            &mut state_db,
            "filesystem",
            "/cloud/Other",
            Some("made"),
            at(11),
        )
        .expect("note");
        let creation = recorded_at(&state_db, 7 * 24 * 3600);
        assert_eq!(creation, CloudCreation::Made("made".into()));
        assert!(creation.made(Some("made")));
        assert!(!creation.made(Some("another")));
        assert!(!creation.made(None));
        // The identity is for the record of its own place only.
        note_made_cloud_folder(
            &mut state_db,
            "filesystem",
            "/cloud/Third",
            Some("third"),
            at(12),
        )
        .expect("note");
        assert_eq!(
            recorded_at(&state_db, 7 * 24 * 3600),
            CloudCreation::Made("made".into())
        );
        // A try that found no folder at the place made one and learned
        // no identity of it: the folder that the record knew is gone,
        // and the record counts from that try.
        note_made_cloud_folder(&mut state_db, "filesystem", "/cloud/Other", None, at(20))
            .expect("note");
        assert_eq!(
            recorded_at(&state_db, 17 + limit),
            CloudCreation::Recent,
            "the record counts from the try"
        );
        assert_eq!(recorded_at(&state_db, 18 + limit), CloudCreation::None);
        forget_cloud_creation(&mut state_db).expect("forget");
        note_made_cloud_folder(
            &mut state_db,
            "filesystem",
            "/cloud/Other",
            Some("made"),
            at(13),
        )
        .expect("note");
        assert_eq!(
            recorded_at(&state_db, 10),
            CloudCreation::None,
            "an identity with no record made one"
        );
    }

    /// An upload can wait for room in the cloud folder, or for its next try
    /// after that folder failed. Neither says a thing about another folder, or
    /// about the same one that the user copied to a larger disk.
    #[test]
    fn another_cloud_folder_ends_each_wait_for_the_one_before() {
        for (place, identity) in [("/cloud/Other", "xyz"), ("/larger/Vapor", "abc")] {
            let temp = TempDir::new().expect("temp");
            let mut state_db = db(&temp);
            adopt_cloud(&mut state_db, "filesystem", "/cloud/Vapor", "abc", at(0)).expect("adopt");
            let full = format!("{}it is full", constants::engine::CLOUD_FULL_WAIT_PREFIX);
            for name in ["room.bin", "retry.bin"] {
                let kind = crate::event_intents::PendingIntentKind::Upload;
                let path = temp.path().join("local").join(name);
                state_db.enqueue_intent(&path, kind, at(1)).expect("queue");
                let leased = state_db
                    .lease_next_ready(at(1))
                    .expect("lease")
                    .expect("a row");
                let failure = vapor_shared::RetryFailureKind::Transient;
                state_db
                    .schedule_retry(leased.id, failure, "the disk gave an error", at(1))
                    .expect("a failed try");
                if name == "room.bin" {
                    let again = state_db.lease_next_ready(at(3_600_000)).expect("lease");
                    let later = at(7_200_000);
                    state_db
                        .requeue_leased(again.expect("a row").id, later, Some(&full))
                        .expect("it waits for room");
                }
            }
            let rows = |state_db: &DurableStateDb| {
                let mut rows = state_db.list_queue_intents(4).expect("rows");
                rows.sort_by(|a, b| a.path.cmp(&b.path));
                rows
            };
            let before = rows(&state_db);
            assert_eq!(before.len(), 2);

            // The same folder at its place, seen again.
            let seen = |state_db: &mut DurableStateDb, place| {
                let names = DiskNames::default();
                note_cloud_place(state_db, "filesystem", place, names, at(1)).expect("note")
            };
            assert!(!seen(&mut state_db, "/cloud/Vapor"));
            assert_eq!(rows(&state_db), before);

            if identity == "abc" {
                assert!(seen(&mut state_db, place));
            } else {
                adopt_cloud(&mut state_db, "filesystem", place, identity, at(1)).expect("adopt");
            }
            assert_eq!(state_db.wait_for_cloud_room_message().expect("read"), None);
            for (row, before) in rows(&state_db).iter().zip(&before) {
                assert!(before.available_at > at(1), "it waited");
                assert_eq!(row.available_at, at(1), "{}", row.path.display());
                assert_eq!(row.attempt_count, before.attempt_count, "its tries stay");
            }
        }
    }

    #[test]
    fn adopting_another_cloud_folder_drops_the_index_and_asks_for_a_merge() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let file = temp.path().join("local/a.txt");

        // The first adoption has nothing to drop and asks for no merge.
        // A question about a path stays: it is about this folder.
        seed_index_and_queue(&mut state_db, &file);
        let question = state_db
            .create_decision(
                crate::type_mismatch::DECISION_KIND,
                crate::state_db::DecisionScope::Path,
                Some(&file),
                &crate::type_mismatch::question(&file, false, &[]),
                &crate::type_mismatch::options(false),
                &serde_json::json!({}),
                at(0),
            )
            .expect("ask");
        let is_open = |state_db: &DurableStateDb| {
            state_db
                .decision(question)
                .expect("read")
                .expect("the question")
                .applied_at
                .is_none()
        };
        assert!(
            !adopt_cloud(&mut state_db, "filesystem", "/cloud/Vapor", "abc", at(1)).expect("adopt")
        );
        assert_eq!(state_db.sync_index_count().expect("count"), 1);
        assert!(is_open(&state_db));
        assert!(
            state_db
                .state(constants::state::MERGE_WITHOUT_DELETIONS_KEY)
                .expect("read")
                .is_none()
        );

        // Another folder: the rows describe the folder before. The
        // queue names local paths, and those did not change.
        record_cloud_creation(&mut state_db, "filesystem", "/cloud/Other", at(2)).expect("record");
        let cursor = format!(
            "{}main",
            constants::provider::CHANGES_CURSOR_STATE_KEY_PREFIX
        );
        let slowdown = constants::state::RETRY_SLOWDOWN_UNTIL_KEY;
        for key in [cursor.as_str(), slowdown] {
            state_db.set_state(key, "9000", at(2)).expect("record");
        }
        let holds = |state_db: &DurableStateDb, key| state_db.state(key).expect("read").is_some();
        assert!(
            adopt_cloud(&mut state_db, "filesystem", "/cloud/Other", "xyz", at(3)).expect("adopt")
        );
        assert!(
            !holds(&state_db, &cursor),
            "a position in the feed of the folder before"
        );
        assert!(holds(&state_db, slowdown), "the same provider asked for it");
        assert_eq!(state_db.sync_index_count().expect("count"), 0);
        assert_eq!(state_db.queue_depth().expect("depth"), 1);
        // The question was about a path of the folder before: an
        // answer would act on a folder that it was not about.
        assert!(!is_open(&state_db));
        assert!(
            state_db
                .state(constants::state::MERGE_WITHOUT_DELETIONS_KEY)
                .expect("read")
                .is_some()
        );
        assert_eq!(
            adopted_cloud_root(&state_db, "filesystem", "/cloud/Other", at(3)).expect("read"),
            Some(AdoptedCloudRoot {
                identity: "xyz".into(),
                elsewhere: false,
                adopted_at: Some("/cloud/Other".into()),
                creation: CloudCreation::None,
                names: Default::default(),
            })
        );
        assert!(
            state_db
                .state(constants::state::CLOUD_ROOT_PENDING_KEY)
                .expect("read")
                .is_none(),
            "the record of the creation goes with the adoption"
        );

        // Another provider did not ask for the slowdown.
        assert!(adopt_cloud(&mut state_db, "gdrive", "/Other", "id", at(4)).expect("adopt"));
        assert!(!holds(&state_db, slowdown));
    }

    #[test]
    fn cloud_probes_classify_against_the_recorded_identity() {
        assert_eq!(
            classify_cloud_probe("abc", Ok(Some("abc".into()))),
            RootStatus::Ready
        );
        assert_eq!(
            classify_cloud_probe("abc", Ok(Some("xyz".into()))),
            RootStatus::Replaced {
                expected: "abc".into(),
                found: Some("xyz".into()),
                folder: None,
            }
        );
        assert_eq!(
            classify_cloud_probe("abc", Ok(None)),
            RootStatus::Replaced {
                expected: "abc".into(),
                found: None,
                folder: None,
            }
        );
        assert_eq!(
            classify_cloud_probe(
                "abc",
                Err(vapor_providers::ProviderError::not_found("gone"))
            ),
            RootStatus::Missing
        );
        // A backend without an identity can only be present or missing.
        assert_eq!(classify_cloud_probe("", Ok(None)), RootStatus::Ready);
        assert_eq!(
            classify_cloud_probe("", Err(vapor_providers::ProviderError::not_found("gone"))),
            RootStatus::Missing
        );
        assert_eq!(
            classify_cloud_probe("abc", Err(vapor_providers::ProviderError::transient("net"))),
            RootStatus::Unreachable("net".into())
        );
    }

    /// A folder that is missing at the place where the profile adopted it
    /// was synced before, and comes back. One at a place that the user
    /// set since is neither, and its texts do not say so.
    #[test]
    fn a_root_that_is_missing_at_another_place_was_never_synced_there() {
        use vapor_shared::SyncMode::{PullOnly, PushOnly, TwoWay};
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let (root, other) = (temp.path().join("home"), temp.path().join("other"));
        std::fs::create_dir_all(&root).expect("folder");
        let local = |state_db: &DurableStateDb, root: &Path, mode| {
            MissingRoot::local(state_db, root, mode, None).expect("local")
        };
        let cloud = |state_db: &DurableStateDb, root: &str, mode| {
            MissingRoot::cloud(state_db, "gdrive", root, mode).expect("cloud")
        };
        assert_eq!(local(&state_db, &root, TwoWay), MissingRoot::FirstContact);
        assert_eq!(cloud(&state_db, "/A", TwoWay), MissingRoot::FirstContact);

        reattach_here(&mut state_db, &root, at(1)).expect("adopt");
        adopt_cloud(&mut state_db, "gdrive", "/A", "id", at(1)).expect("adopt");
        std::fs::remove_dir_all(&root).expect("the folder goes");
        for mode in [TwoWay, PullOnly, PushOnly] {
            for (side, at_home, elsewhere) in [
                (
                    RootSide::Local,
                    local(&state_db, &root, mode),
                    local(&state_db, &other, mode),
                ),
                (
                    RootSide::Cloud,
                    cloud(&state_db, "/A", mode),
                    cloud(&state_db, "/B", mode),
                ),
            ] {
                let case = format!("{mode:?} {side:?}");
                assert_eq!(at_home, MissingRoot::Adopted, "{case}");
                let reason = at_home.reason(side, "here", mode);
                assert!(reason.contains("synced before"), "{case}: {reason}");
                let question = at_home.question(side, "here", mode);
                assert!(
                    question.contains("resumes on its own"),
                    "{case}: {question}"
                );
                // Vapor makes a cloud folder at a new place, but for a
                // mirror that copies from it.
                if side == RootSide::Cloud && mode != PullOnly {
                    assert_eq!(elsewhere, MissingRoot::Adopted, "{case}");
                    continue;
                }
                assert_eq!(elsewhere, MissingRoot::AtAnotherPlace, "{case}");
                let reason = elsewhere.reason(side, "there", mode);
                assert!(
                    !reason.contains("a folder it synced before"),
                    "{case}: {reason}"
                );
                let question = elsewhere.question(side, "there", mode);
                assert!(
                    question.contains("When a folder is there, Vapor asks")
                        && !question.contains("resumes on its own"),
                    "{case}: {question}"
                );
                assert_eq!(
                    elsewhere.options(side, mode).is_empty(),
                    !offers_recreate(side, mode),
                    "{case}"
                );
            }
        }
    }

    #[test]
    fn the_record_of_the_folder_that_an_answer_makes_lasts_as_long_as_the_answer() {
        use vapor_shared::SyncMode;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("local");
        let key = constants::state::LOCAL_ROOT_PENDING_KEY;
        let ask =
            |state_db: &mut DurableStateDb, at_seconds: u64| -> crate::state_db::DecisionRecord {
                let id = state_db
                    .create_decision(
                        MISSING_DECISION_KIND,
                        crate::state_db::DecisionScope::Profile,
                        Some(&root),
                        &MissingRoot::Adopted.question(
                            RootSide::Local,
                            &root.display().to_string(),
                            SyncMode::TwoWay,
                        ),
                        &missing_options(RootSide::Local, SyncMode::TwoWay),
                        &serde_json::json!({ "side": "local", "root": root.display().to_string() }),
                        at(at_seconds),
                    )
                    .expect("question");
                state_db
                    .resolve_decision(id, OPTION_RECREATE, at(at_seconds))
                    .expect("answer");
                state_db.decision(id).expect("read").expect("kept")
            };
        let answer = ask(&mut state_db, 1);
        let made = record_local_creation(&mut state_db, answer.id, &root, at(2)).expect("record");
        assert_eq!(
            local_creation(&mut state_db, &root).expect("read"),
            Some(made.clone())
        );

        // The profile is on another folder: the path in the
        // configuration changed, or the profile left and came back on
        // another one.
        assert_eq!(
            local_creation(&mut state_db, &temp.path().join("other")).expect("read"),
            None
        );
        assert!(state_db.state(key).expect("read").is_none());

        // The answer is closed with no action.
        record_local_creation(&mut state_db, answer.id, &root, at(3)).expect("record");
        state_db
            .mark_decision_applied(answer.id, at(4))
            .expect("close");
        assert_eq!(local_creation(&mut state_db, &root).expect("read"), None);
        assert!(state_db.state(key).expect("read").is_none());

        // The mode refuses the answer: the question opens again.
        let answer = ask(&mut state_db, 5);
        record_local_creation(&mut state_db, answer.id, &root, at(6)).expect("record");
        refuse_recreate(
            &mut state_db,
            &answer,
            RootSide::Local,
            &root.display().to_string(),
            &MissingRoot::Adopted,
            SyncMode::PushOnly,
            at(7),
        )
        .expect("refuse");
        assert!(state_db.state(key).expect("read").is_none());

        // The answer is applied: the write that adopts the folder takes
        // the record with it.
        let answer = ask(&mut state_db, 7);
        record_local_creation(&mut state_db, answer.id, &root, at(8)).expect("record");
        std::fs::create_dir_all(&root).expect("folder");
        reattach_here(&mut state_db, &root, at(9)).expect("apply");
        assert!(state_db.state(key).expect("read").is_none());

        // The record of an answer that is closed goes, and the record of
        // another answer stays.
        let later = ask(&mut state_db, 10);
        record_local_creation(&mut state_db, later.id, &root, at(11)).expect("record");
        forget_local_creation_of(&mut state_db, answer.id).expect("forget");
        assert!(state_db.state(key).expect("read").is_some());
        forget_local_creation_of(&mut state_db, later.id).expect("forget");
        assert!(state_db.state(key).expect("read").is_none());
    }
}
