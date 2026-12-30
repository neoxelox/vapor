//! `vapor trash list|restore|empty`: what Vapor removed and keeps, in
//! two places. The trash of this device is under
//! `vapor_dir/trash/<profile>/`, and on the volume of a local folder
//! when that is another volume. The CLI reads and moves its files with
//! or without a running daemon. The trash that Vapor keeps in a cloud
//! folder on a disk is the other place, and the CLI acts on it directly
//! too: a file is in that trash only once the comparison of its
//! deletion ended, so no daemon acts on it any more. A restore and an
//! empty act on the files of their list only. A restored file lands in
//! its folder and syncs like any other write. Every trash on disk is in
//! reach: the one of a
//! profile that is disabled, and on this device the one of a profile
//! that left `vapor.json`, hold the user's files as much as the others.
//!
//! The sync mode of a profile says what this device may do with its
//! trash. In `pull-only` the cloud decides what the device has, so
//! nothing is restored, and the trash of the cloud folder is not
//! emptied. In `push-only` a file of the cloud folder comes back to the
//! local folder, and the mirror sends it to the cloud: a file that came
//! back in the cloud alone would go again.
//! Design: `docs/architecture/data-flow.md` §Remote to local.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use vapor_daemon::profiles::{ResolvedProfile, resolve_profiles};
use vapor_daemon::root_identity::{RootSide, stored_identity};
use vapor_daemon::trash::{LocalTrash, RestoreRefusal, TrashEntry, mark_of, restore_refusal};
use vapor_daemon::trash_copies::{CopyOf, CopyRefusal, TrashCopies, is_a_document};
use vapor_platform::fs_ops::FirstFailure;
use vapor_providers::filesystem::{
    CloudTrashEntry, ListedCloudTrash, UnreadCloudTrash, cloud_trash_root,
};
use vapor_shared::config::VaporConfig;
use vapor_shared::constants::trash as codes;
use vapor_shared::paths::stored_name;
use vapor_shared::{SyncMode, count_text};

use super::refusal::Refusal;

/// Where a trash entry is.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Location {
    /// The trash of this device.
    Device,
    /// The trash that Vapor keeps in a cloud folder on a disk.
    Cloud,
}

impl Location {
    fn name(self) -> &'static str {
        match self {
            Self::Device => codes::PLACE_DEVICE,
            Self::Cloud => codes::PLACE_CLOUD,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashEntryJson {
    pub profile_id: String,
    pub location: Location,
    pub id: String,
    pub original_path: PathBuf,
    pub kind: String,
    pub reason: String,
    pub discarded_at_ms: u64,
    pub size_bytes: u64,
    /// Where a restore puts the item, when nothing is at that path.
    /// `None` with a `refusal`.
    pub restores_to: Option<PathBuf>,
    /// The code with which a restore of the item refuses.
    pub refusal: Option<&'static str>,
    /// Where the item is in the trash. `None` when it left the trash after
    /// the list.
    #[serde(serialize_with = "lossy_or_none")]
    pub stored_at: Option<PathBuf>,
    /// Whether `copy` gives a copy of it to open: a file, and none that a
    /// person would start.
    pub can_open: bool,
}

/// What the trash of one profile in one place holds.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashPlaceJson {
    pub profile_id: String,
    pub location: Location,
    pub count: usize,
    pub size_bytes: u64,
    /// Changes when the set of items changes. `empty --mark` takes it.
    pub mark: String,
    /// The code with which an empty of the place refuses.
    pub refusal: Option<&'static str>,
}

/// Why a place is not in the list, or not all of it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnreadCode {
    /// Its folder is not there, or has no marker of a profile.
    Away,
    /// The system refused a read.
    Unreadable,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnreadPlaceJson {
    pub profile_id: String,
    pub location: Location,
    /// The folder of the profile, or the trash folder of this device.
    #[serde(serialize_with = "lossy")]
    pub path: PathBuf,
    pub code: UnreadCode,
    pub reason: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashListReport {
    pub entries: Vec<TrashEntryJson>,
    /// One for each profile and place that holds an item.
    pub places: Vec<TrashPlaceJson>,
    pub unread: Vec<UnreadPlaceJson>,
    /// Why `vapor.json` names no profile, when it cannot be read: the
    /// trash of a cloud folder or of a volume can be missing here.
    pub problems: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreReport {
    pub profile_id: String,
    pub location: Location,
    pub id: String,
    /// The path that the restore aimed at. `restoredTo` is another one
    /// when that path was taken.
    pub restores_to: PathBuf,
    pub restored_to: PathBuf,
}

/// What `empty` removed: in all, from the trash of this device, and
/// from the trash of the cloud folders.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmptyReport {
    pub removed: usize,
    pub device: usize,
    pub cloud: usize,
    pub passed_over: Vec<PassedOverPlaceJson>,
}

/// A place that holds items and that `empty` leaves as it is.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PassedOverPlaceJson {
    pub profile_id: String,
    pub location: Location,
    pub refusal: &'static str,
    pub reason: String,
}

/// What decides whether this device may put an item of a trash back,
/// and where: the profiles of `vapor.json` and their sync modes.
struct Rules {
    profiles: Vec<ResolvedProfile>,
    /// The local folder of each profile of `profiles`, as `vapor.json`
    /// writes it and with its links resolved, also when nothing is there:
    /// the trash of this device keeps the second form.
    local_folders: Vec<Vec<PathBuf>>,
    /// `false` with a `vapor.json` that cannot be used. The daemon syncs
    /// nothing with it, so the mode of no profile is known.
    modes_known: bool,
}

/// Why this device puts no item of a place back, or does not empty it.
#[derive(Clone, Debug, PartialEq)]
enum Held {
    /// `vapor.json` cannot be used, so the mode of no profile is known.
    ModesUnknown,
    /// The profile is `pull-only`: the cloud decides what the device has.
    PullOnly(String),
    /// The profile is `push-only` and has no local folder for a file of
    /// its cloud folder to come back to.
    NoLocalFolder(String),
    /// The `push-only` profile copies from the folder where the file would
    /// go, and that folder is not there. A restore would make it, with
    /// this file as the only one.
    SourceMissing { profile: String, folder: PathBuf },
}

impl Held {
    fn code(&self) -> &'static str {
        match self {
            Self::ModesUnknown => vapor_shared::constants::config::REFUSAL_UNREADABLE,
            Self::PullOnly(_) => codes::REFUSED_PULL_ONLY,
            Self::NoLocalFolder(_) | Self::SourceMissing { .. } => codes::REFUSED_RESTORE,
        }
    }

    /// The refusal of a restore of the item `id`.
    fn restore_refusal(&self, id: &str) -> Refusal {
        let message = match self {
            Self::ModesUnknown => format!(
                "vapor.json cannot be used, so the sync mode of the profile of trash entry {id} \
                 is not known, and nothing was restored. Correct vapor.json, then restore it again"
            ),
            Self::PullOnly(profile) => format!(
                "profile {profile} is pull-only: the cloud decides what this device has, so \
                 nothing was restored. Restore the file in the cloud, or on a device that can \
                 change the cloud folder"
            ),
            Self::NoLocalFolder(profile) => format!(
                "profile {profile} is push-only and has no local folder, so nothing was restored: \
                 a file that came back in the cloud folder alone would go again"
            ),
            Self::SourceMissing { profile, folder } => format!(
                "the folder {} is not there, and profile {profile} is push-only and copies from it. \
                 Vapor does not make that folder: with one file in it, the mirror would remove \
                 every other file in the cloud. Connect its disk or put the folder back, then \
                 restore the file again",
                folder.display()
            ),
        };
        Refusal {
            code: self.code(),
            message,
        }
    }
}

impl Rules {
    fn new(config: &VaporConfig, modes_known: bool) -> Self {
        let profiles = resolve_profiles(config);
        let local_folders = profiles
            .iter()
            .map(|profile| {
                let Some(written) = profile.scope.local_root.clone() else {
                    return Vec::new();
                };
                let resolved = vapor_shared::paths::canonicalize_ahead(&written);
                // A link whose folder is gone still says where it was.
                let target = std::fs::read_link(&written).ok().map(|target| {
                    let from = written.parent().unwrap_or(&written).join(target);
                    vapor_shared::paths::canonicalize_ahead(&from)
                });
                [Some(written), Some(resolved), target]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
            })
            .collect();
        Self {
            profiles,
            local_folders,
            modes_known,
        }
    }

    fn pulls(profile: &ResolvedProfile) -> bool {
        profile.scope.sync_mode == SyncMode::PullOnly
    }

    /// Why this device does not change the trash of the cloud folder of
    /// `profile_id`.
    fn cloud_held(&self, profile_id: &str) -> Option<Held> {
        if !self.modes_known {
            return Some(Held::ModesUnknown);
        }
        self.profiles
            .iter()
            .find(|profile| profile.id == profile_id && Self::pulls(profile))
            .map(|profile| Held::PullOnly(profile.id.clone()))
    }

    /// Where a restore puts the item of the trash of `profile_id` in
    /// `location` that was at `original` ([`Self::place_of`]). None goes
    /// into a folder that is not there and that a `push-only` profile
    /// copies from, whoever put the item in the trash.
    fn restores_to(
        &self,
        profile_id: &str,
        location: Location,
        original: &Path,
    ) -> Result<PathBuf, Held> {
        let place = self.place_of(profile_id, location, original)?;
        let missing = self
            .profiles
            .iter()
            .zip(&self.local_folders)
            .filter(|(profile, _)| profile.scope.sync_mode == SyncMode::PushOnly)
            .find_map(|(profile, folders)| {
                let folder = folders.iter().find(|folder| place.starts_with(folder))?;
                (!folder.is_dir()).then(|| Held::SourceMissing {
                    profile: profile.id.clone(),
                    folder: folder.clone(),
                })
            });
        missing.map_or(Ok(place), Err)
    }

    /// The path where the item of the trash of `profile_id` in `location`
    /// that was at `original` goes back to. A profile in `pull-only`
    /// restores nothing, wherever the path is. Nothing mirrors the path
    /// of an item of this device that is not in the local folder of its
    /// profile now (a profile that left `vapor.json`, or one that moved
    /// its folder), so it goes back, but not into the folder that a
    /// `pull-only` profile has now.
    fn place_of(
        &self,
        profile_id: &str,
        location: Location,
        original: &Path,
    ) -> Result<PathBuf, Held> {
        if !self.modes_known {
            return Err(Held::ModesUnknown);
        }
        let holds = |index: usize| {
            self.local_folders[index]
                .iter()
                .any(|folder| original.starts_with(folder))
        };
        let own = self
            .profiles
            .iter()
            .position(|profile| profile.id == profile_id);
        if let Some(index) = own {
            let profile = &self.profiles[index];
            if Self::pulls(profile) {
                return Err(Held::PullOnly(profile.id.clone()));
            }
            if location == Location::Cloud && profile.scope.sync_mode == SyncMode::PushOnly {
                let Some(local_root) = &profile.scope.local_root else {
                    return Err(Held::NoLocalFolder(profile.id.clone()));
                };
                if let Ok(relative) = original.strip_prefix(&profile.scope.cloud_root) {
                    return Ok(local_root.join(relative));
                }
            }
        }
        if location == Location::Device && !own.is_some_and(holds) {
            let holder = (0..self.profiles.len())
                .find(|&index| Self::pulls(&self.profiles[index]) && holds(index));
            if let Some(index) = holder {
                return Err(Held::PullOnly(self.profiles[index].id.clone()));
            }
        }
        Ok(original.to_path_buf())
    }
}

fn to_json(entry: TrashEntry, stored_at: Option<PathBuf>, rules: &Rules) -> TrashEntryJson {
    let restores_to = rules.restores_to(&entry.profile_id, Location::Device, &entry.original_path);
    TrashEntryJson {
        refusal: restores_to.as_ref().err().map(Held::code),
        restores_to: restores_to.ok(),
        can_open: stored_at
            .as_deref()
            .is_some_and(|stored| is_a_document(stored, entry.file_name.as_ref())),
        stored_at,
        profile_id: entry.profile_id,
        location: Location::Device,
        id: entry.id,
        original_path: entry.original_path,
        kind: entry.kind,
        reason: entry.reason,
        discarded_at_ms: entry.discarded_at_ms,
        size_bytes: entry.size_bytes,
    }
}

/// A folder on disk that holds files of the trash of one profile.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct TrashFolder {
    pub location: Location,
    #[serde(serialize_with = "lossy")]
    pub path: PathBuf,
}

fn lossy_or_none<S: serde::Serializer>(
    path: &Option<PathBuf>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match path {
        Some(path) => lossy(path, serializer),
        None => serializer.serialize_none(),
    }
}

/// A path as JSON can hold it, whatever its bytes are.
fn lossy<S: serde::Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&path.to_string_lossy())
}

/// The trash of one profile: the folders that hold files, and the places
/// that could not be read, where files can be too.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TrashOfProfile {
    pub folders: Vec<TrashFolder>,
    pub unread: Vec<UnreadPlaceJson>,
}

/// Looks for the trash of `profile` on this device and in its cloud
/// folder on a disk, each on a thread of its own. A disk that does not
/// answer within `limit` gives a place that could not be read.
pub fn of_profile(
    config_path: &Path,
    config: &VaporConfig,
    storage: &super::profiles::ProfileStorage,
    profile: &super::profiles::ProfileRow,
    limit: std::time::Duration,
) -> TrashOfProfile {
    let device_id = vapor_shared::device_id::persisted(config_path).unwrap_or_default();
    let end = std::time::Instant::now() + limit;
    let looks = [
        (Location::Device, profile.local_root.as_deref(), {
            let (config, storage, id) = (config.clone(), storage.clone(), profile.id.clone());
            answer_of(move || {
                let look = device_trashes(
                    &config,
                    &storage.trash,
                    &device_id,
                    &storage.state,
                    Some(&id),
                );
                let full = look
                    .trashes
                    .iter()
                    .filter(|trash| !trash.entries.is_empty());
                TrashOfProfile {
                    folders: full
                        .map(|trash| TrashFolder {
                            location: Location::Device,
                            path: trash.trash.root().to_path_buf(),
                        })
                        .collect(),
                    unread: look.unread,
                }
            })
        }),
        (Location::Cloud, profile.cloud_root.as_deref(), {
            let (config, storage, id) = (config.clone(), storage.clone(), profile.id.clone());
            answer_of(move || {
                let look = cloud_trashes(&config, &storage.state, Some(&id));
                let full = look
                    .trashes
                    .iter()
                    .filter(|trash| !trash.trash.file_keys().is_empty());
                TrashOfProfile {
                    folders: full
                        .map(|trash| TrashFolder {
                            location: Location::Cloud,
                            path: cloud_trash_root(&trash.cloud_root),
                        })
                        .collect(),
                    unread: look.unread,
                }
            })
        }),
    ];
    answers_until(end, &profile.id, looks)
}

/// The answers that come before `end`, with a place that could not be
/// read for each look that gives none.
fn answers_until<const LOOKS: usize>(
    end: std::time::Instant,
    profile_id: &str,
    looks: [(Location, Option<&str>, TrashAnswer); LOOKS],
) -> TrashOfProfile {
    let mut found = TrashOfProfile::default();
    for (location, folder, answer) in looks {
        match answer.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
            Ok(look) => {
                found.folders.extend(look.folders);
                found.unread.extend(look.unread);
            }
            Err(_) => found.unread.push(UnreadPlaceJson {
                profile_id: profile_id.to_string(),
                location,
                path: folder.map(PathBuf::from).unwrap_or_default(),
                code: UnreadCode::Unreadable,
                reason: "the disk does not answer".to_string(),
            }),
        }
    }
    found
}

type TrashAnswer = std::sync::mpsc::Receiver<TrashOfProfile>;

/// What `look` gives, from a thread of its own. The channel closes with
/// no answer when there is no such thread.
fn answer_of(look: impl FnOnce() -> TrashOfProfile + Send + 'static) -> TrashAnswer {
    let (found, answer) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("vapor-trash-look".to_string())
        .spawn(move || {
            let _ = found.send(look());
        });
    answer
}

/// The trash of the cloud folder of one profile whose cloud folder is
/// on a disk.
pub struct CloudTrashOf {
    pub profile_id: String,
    /// The cloud folder as `vapor.json` names it.
    pub cloud_root: PathBuf,
    trash: ListedCloudTrash,
}

impl CloudTrashOf {
    fn entries(&self) -> Vec<CloudTrashEntry> {
        self.trash.entries()
    }

    fn mark(&self) -> String {
        mark_of(self.trash.file_keys())
    }

    fn to_json(&self, entry: CloudTrashEntry, rules: &Rules) -> TrashEntryJson {
        let original_path = self.cloud_root.join(entry.original_path.as_str());
        let stored_at = self.trash.stored_at(&entry.id).ok();
        let can_open = stored_at
            .as_deref()
            .zip(original_path.file_name())
            .is_some_and(|(stored, name)| is_a_document(stored, name));
        let restores_to = rules.restores_to(&self.profile_id, Location::Cloud, &original_path);
        TrashEntryJson {
            refusal: restores_to.as_ref().err().map(Held::code),
            restores_to: restores_to.ok(),
            profile_id: self.profile_id.clone(),
            location: Location::Cloud,
            id: entry.id,
            original_path,
            kind: "file".to_string(),
            reason: String::new(),
            discarded_at_ms: entry.discarded_at_ms,
            size_bytes: entry.size_bytes,
            can_open,
            stored_at,
        }
    }
}

/// What a look at the trash in one place found.
struct Look<T> {
    trashes: Vec<T>,
    unread: Vec<UnreadPlaceJson>,
    /// Whether an item that is in none of `trashes` is not in the place
    /// at all. Not so with a row in `unread`, and with a folder that no
    /// row names because nothing tells that it is the one that the
    /// profile adopted: the folder of another root, or one that the
    /// state database says nothing about.
    complete: bool,
}

/// The trash of the cloud folder of each profile of `vapor.json` whose
/// cloud folder is on a disk, enabled or not, or of `profile` alone, and
/// the ones that could not be read. A profile that never adopted its
/// cloud folder put nothing in a trash, and a folder that is the root of
/// another profile is not its trash: such a profile has none here. It
/// reads this device's runtime directory and the cloud folders only.
fn cloud_trashes(
    config: &VaporConfig,
    state_directory: &Path,
    profile: Option<&str>,
) -> Look<CloudTrashOf> {
    let mut trashes = Vec::new();
    let mut unread = Vec::new();
    let mut complete = true;
    let profiles = resolve_profiles(config);
    for (profile_id, cloud_root) in vapor_daemon::profiles::cloud_folders_on_a_disk(&profiles) {
        if profile.is_some_and(|profile| profile != profile_id) {
            continue;
        }
        let mut not_read = |code, reason| {
            unread.push(UnreadPlaceJson {
                profile_id: profile_id.clone(),
                location: Location::Cloud,
                path: cloud_root.clone(),
                code,
                reason,
            });
        };
        let database =
            vapor_shared::runtime_paths::profile_database_path_in(state_directory, &profile_id);
        let identity = match stored_identity(&database, RootSide::Cloud) {
            Ok(Some(identity)) => identity,
            Ok(None) => {
                // With no database, the profile never ran.
                complete &= !database.exists();
                continue;
            }
            Err(reason) => {
                not_read(UnreadCode::Unreadable, reason);
                continue;
            }
        };
        match ListedCloudTrash::look(&cloud_root, &identity) {
            Ok(Some(trash)) => {
                if let Some(reason) = trash.unread() {
                    not_read(UnreadCode::Unreadable, reason.to_string());
                }
                trashes.push(CloudTrashOf {
                    profile_id,
                    cloud_root,
                    trash,
                });
            }
            Ok(None) => complete = false,
            Err(UnreadCloudTrash::Away(reason)) => not_read(UnreadCode::Away, reason),
            Err(UnreadCloudTrash::Unreadable(reason)) => not_read(UnreadCode::Unreadable, reason),
        }
    }
    Look {
        complete: complete && unread.is_empty(),
        trashes,
        unread,
    }
}

/// The entries of one profile folder of the trash of this device, as
/// one read found them.
struct DeviceTrash {
    profile_id: String,
    trash: LocalTrash,
    entries: Vec<TrashEntry>,
}

/// The trash of this device, one for each profile folder, or the ones of
/// `profile` alone, and what could not be read. The folders are: at home
/// under `trash_root`, and in the folder of this install (`device_id`,
/// the one of `vapor.json`) in the trash on the volume of each local
/// folder of `vapor.json`. These are the folders that the purge of the
/// daemon reads, so a profile that is disabled or that left
/// `vapor.json` is in reach as much as the others. The trash on a volume
/// that no local folder of `vapor.json` is on any more is not. The
/// folder of a profile of `vapor.json` at home can be a link, which the
/// runtime of the profile follows, and so it is read here too.
fn device_trashes(
    config: &VaporConfig,
    trash_root: &Path,
    device_id: &str,
    state_directory: &Path,
    profile: Option<&str>,
) -> Look<DeviceTrash> {
    let asked = |id: &str| profile.is_none_or(|profile| profile == id);
    let profiles = resolve_profiles(config);
    let local_roots: Vec<PathBuf> = profiles
        .iter()
        .filter_map(|profile| profile.scope.local_root.clone())
        .collect();
    let mut unread: Vec<UnreadPlaceJson> = Vec::new();
    let mut not_read = |profile_id: &str, path: &Path, code, reason: String| {
        let place = UnreadPlaceJson {
            profile_id: profile_id.to_string(),
            location: Location::Device,
            path: path.to_path_buf(),
            code,
            reason,
        };
        if !unread.contains(&place) {
            unread.push(place);
        }
    };
    let found = vapor_daemon::trash::look_at_trash_folders(trash_root, &local_roots, device_id);
    for (local_root, reason) in found.unread {
        // The trash of this device at home is the one of every profile.
        for profile in profiles
            .iter()
            .filter(|profile| local_root.is_none() || profile.scope.local_root == local_root)
        {
            let path = local_root.as_deref().unwrap_or(trash_root);
            not_read(&profile.id, path, UnreadCode::Unreadable, reason.clone());
        }
    }
    let mut folders = found.folders;
    let mut complete = true;
    for profile in &profiles {
        let home = trash_root.join(&profile.id);
        for folder in [trash_root, &home] {
            if let Some((code, reason)) = why_a_link_leads_nowhere(folder) {
                not_read(&profile.id, folder, code, reason);
            }
        }
        if home.is_dir() && !folders.iter().any(|(_, folder)| *folder == home) {
            // At home before a volume, as the others are.
            folders.insert(0, (profile.id.clone(), home));
        }
        if let Some(local_root) = &profile.scope.local_root {
            let database =
                vapor_shared::runtime_paths::profile_database_path_in(state_directory, &profile.id);
            match is_the_adopted_folder(local_root, &database) {
                Ok(adopted) => complete &= adopted || !asked(&profile.id),
                Err((code, reason)) => not_read(&profile.id, local_root, code, reason),
            }
        }
    }
    let mut trashes = Vec::new();
    for (profile_id, folder) in folders {
        // A restore stays in the local folder that the profile has
        // now, and goes through no link out of it.
        let sync_root = profiles
            .iter()
            .find(|profile| profile.id == profile_id)
            .and_then(|profile| profile.scope.local_root.clone());
        let trash = LocalTrash::open(&profile_id, folder)
            .with_sync_root(sync_root)
            .with_copies(TrashCopies::next_to(trash_root));
        let mut failure = FirstFailure::default();
        let entries = trash.list_or_why_not(&mut failure);
        if let Some(reason) = failure.into_text() {
            not_read(&profile_id, trash.root(), UnreadCode::Unreadable, reason);
        }
        trashes.push(DeviceTrash {
            profile_id,
            trash,
            entries,
        });
    }
    trashes.retain(|trash| asked(&trash.profile_id));
    unread.retain(|place| asked(&place.profile_id));
    Look {
        complete: complete && unread.is_empty(),
        trashes,
        unread,
    }
}

/// A folder of the trash of this device, with what it holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeviceFolder {
    pub profile_id: String,
    pub path: PathBuf,
    pub count: usize,
    pub size_bytes: u64,
}

/// Every folder of the trash of this device, and what could not be read.
pub fn device_folders(
    config: &VaporConfig,
    trash_root: &Path,
    device_id: &str,
    state_directory: &Path,
) -> (Vec<DeviceFolder>, Vec<UnreadPlaceJson>) {
    let look = device_trashes(config, trash_root, device_id, state_directory, None);
    let folders = look
        .trashes
        .into_iter()
        .map(|held| DeviceFolder {
            path: held.trash.root().to_path_buf(),
            count: held.entries.len(),
            size_bytes: held.entries.iter().map(|entry| entry.size_bytes).sum(),
            profile_id: held.profile_id,
        })
        .collect();
    (folders, look.unread)
}

/// Why the folder `path` of the trash is out of reach, when it is a link
/// to a folder that is not there or that the system does not show.
pub(super) fn why_a_link_leads_nowhere(path: &Path) -> Option<(UnreadCode, String)> {
    if !std::fs::symlink_metadata(path).ok()?.is_symlink() {
        return None;
    }
    let error = std::fs::metadata(path).err()?;
    Some(if error.kind() == io::ErrorKind::NotFound {
        let reason = "the trash folder is a link to a folder that is not there; its disk may not \
                      be connected";
        (UnreadCode::Away, reason.to_string())
    } else {
        let reason = format!("cannot read {}: {error}", path.display());
        (UnreadCode::Unreadable, reason)
    })
}

/// Whether `local_root` is the folder that the profile of the state
/// database `database` adopted, so that the trash on its disk is the one
/// of the profile. `true` also for a profile that never ran. The error is
/// for a folder whose disk can be away: its path looks like a folder of
/// the disk of the runtime directory then, so nothing else tells that a
/// trash is not read.
fn is_the_adopted_folder(local_root: &Path, database: &Path) -> Result<bool, (UnreadCode, String)> {
    let unreadable = |error: io::Error| {
        let reason = format!("cannot read {}: {error}", local_root.display());
        (UnreadCode::Unreadable, reason)
    };
    let is_there = match std::fs::metadata(local_root) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(unreadable(error)),
    };
    let marker = if is_there {
        vapor_providers::root_marker::read_marker(local_root).map_err(|error| {
            let reason = format!(
                "cannot read the marker of {}: {error}",
                local_root.display()
            );
            (UnreadCode::Unreadable, reason)
        })?
    } else {
        None
    };
    let adopted = stored_identity(database, RootSide::Local);
    if let Some(marker) = marker {
        // A root is there, so its disk is too: no row for it.
        return Ok(adopted.is_ok_and(|adopted| adopted.as_deref() == Some(&marker.root_id)));
    }
    let away = |reason: &str| Err((UnreadCode::Away, reason.to_string()));
    match adopted.map_err(|reason| (UnreadCode::Unreadable, reason))? {
        // A folder that could hold no marker when it was adopted.
        Some(identity) if is_there && identity.is_empty() => Ok(false),
        Some(_) if is_there => away(
            "the folder at this path does not have the marker of this profile; its disk may not \
             be connected",
        ),
        Some(_) => away("the local folder is not there; its disk may not be connected"),
        None => Ok(!database.exists()),
    }
}

fn mark_of_entries<'a>(entries: impl Iterator<Item = &'a TrashEntry>) -> String {
    // An id is never used twice.
    mark_of(entries.map(|entry| entry.id.clone().into_bytes()).collect())
}

/// Every entry of every profile in `location`, or in both places,
/// newest first, what each place holds, and the places that could not be
/// read.
pub fn list_trash(
    config: &VaporConfig,
    modes_known: bool,
    trash_root: &Path,
    device_id: &str,
    state_directory: &Path,
    location: Option<Location>,
) -> TrashListReport {
    let mut report = TrashListReport::default();
    let rules = Rules::new(config, modes_known);
    if location != Some(Location::Cloud) {
        let look = device_trashes(config, trash_root, device_id, state_directory, None);
        report.unread.extend(look.unread);
        // The folders of one profile are one place.
        let mut places: BTreeMap<String, Vec<(TrashEntry, Option<PathBuf>)>> = BTreeMap::new();
        for held in look.trashes {
            let stored = |entry: &TrashEntry| held.trash.stored_at(&entry.id);
            places.entry(held.profile_id).or_default().extend(
                held.entries
                    .into_iter()
                    .map(|entry| (stored(&entry), entry))
                    .map(|(stored_at, entry)| (entry, stored_at)),
            );
        }
        for (profile_id, entries) in places {
            report.places.push(TrashPlaceJson {
                profile_id,
                location: Location::Device,
                count: entries.len(),
                size_bytes: entries.iter().map(|(entry, _)| entry.size_bytes).sum(),
                mark: mark_of_entries(entries.iter().map(|(entry, _)| entry)),
                refusal: None,
            });
            report.entries.extend(
                entries
                    .into_iter()
                    .map(|(entry, stored_at)| to_json(entry, stored_at, &rules)),
            );
        }
    }
    if location != Some(Location::Device) {
        let look = cloud_trashes(config, state_directory, None);
        report.unread.extend(look.unread);
        for cloud in look.trashes {
            let entries = cloud.entries();
            report.places.push(TrashPlaceJson {
                profile_id: cloud.profile_id.clone(),
                location: Location::Cloud,
                count: entries.len(),
                size_bytes: entries.iter().map(|entry| entry.size_bytes).sum(),
                mark: cloud.mark(),
                refusal: rules.cloud_held(&cloud.profile_id).as_ref().map(Held::code),
            });
            report.entries.extend(
                entries
                    .into_iter()
                    .map(|entry| cloud.to_json(entry, &rules)),
            );
        }
    }
    report.places.retain(|place| place.count > 0);
    report
        .entries
        .sort_by_key(|entry| std::cmp::Reverse(entry.discarded_at_ms));
    report
}

/// Whether something that is no folder stands where a folder of `path`
/// must be: then no restore can make the folders of that path.
fn is_blocked(path: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .find(|ancestor| std::fs::symlink_metadata(ancestor).is_ok())
        .is_some_and(|nearest| match std::fs::metadata(nearest) {
            Ok(metadata) => !metadata.is_dir(),
            // A link that leads nowhere.
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        })
}

/// Puts one entry back. `profile` says which one when more than one
/// profile holds the id, and `location` limits the search to one place.
/// A refusal names its cause only where a look of its own found it, and
/// a restore that the mode of the profile does not allow changes
/// nothing. `config_was_read` is `false` with a `vapor.json` that cannot
/// be used: then no one knows every place, nor the mode of a profile,
/// and the restore refuses before it looks for the item.
#[allow(clippy::too_many_arguments)]
pub fn restore(
    config: &VaporConfig,
    config_was_read: bool,
    trash_root: &Path,
    device_id: &str,
    state_directory: &Path,
    id: &str,
    profile: Option<&str>,
    location: Option<Location>,
) -> Result<RestoreReport, Refusal> {
    if !config_was_read {
        return Err(Held::ModesUnknown.restore_refusal(id));
    }
    let rules = Rules::new(config, true);
    let mut on_device: Vec<(String, LocalTrash, PathBuf)> = Vec::new();
    let mut all_read = true;
    if location != Some(Location::Cloud) {
        let look = device_trashes(config, trash_root, device_id, state_directory, profile);
        all_read &= look.complete;
        for held in look.trashes {
            // Two folders of one profile that hold the id: the first
            // one, at home before a volume.
            if let Some(entry) = held.entries.iter().find(|entry| entry.id == id)
                && !on_device
                    .iter()
                    .any(|(held_by, _, _)| *held_by == held.profile_id)
            {
                on_device.push((held.profile_id, held.trash, entry.original_path.clone()));
            }
        }
    }
    // An id of a cloud trash holds file names, so the stored one counts
    // from here, in the form that the disk has.
    let mut in_cloud: Vec<(CloudTrashOf, TrashEntryJson)> = Vec::new();
    if location != Some(Location::Device) {
        let look = cloud_trashes(config, state_directory, profile);
        all_read &= look.complete;
        for cloud in look.trashes {
            let entries = cloud.entries();
            let held = stored_name(id, entries.iter().map(|entry| entry.id.as_str()))
                .map_err(|two| Refusal {
                    code: codes::REFUSED_RESTORE,
                    message: format!(
                        "the items {two}, in the trash in the cloud folder of {}; nothing was \
                         restored, move the one that you want out of the trash by hand",
                        cloud.profile_id
                    ),
                })?
                .and_then(|held| entries.iter().find(|entry| entry.id == held).cloned());
            if let Some(entry) = held {
                let entry = cloud.to_json(entry, &rules);
                in_cloud.push((cloud, entry));
            }
        }
    }
    if on_device.len() + in_cloud.len() > 1 {
        let mut holders: Vec<String> = on_device
            .iter()
            .map(|(profile_id, _, _)| format!("{profile_id} on this device"))
            .collect();
        holders.extend(
            in_cloud
                .iter()
                .map(|(cloud, _)| format!("{} in the cloud folder", cloud.profile_id)),
        );
        let narrow = if on_device.is_empty() || in_cloud.is_empty() {
            "--profile"
        } else {
            "--profile or --location"
        };
        return Err(Refusal {
            code: codes::REFUSED_RESTORE,
            message: format!(
                "trash entry {id} exists in several places ({}); pass {narrow}",
                holders.join(", ")
            ),
        });
    }
    let allowed = |profile_id: &str, location: Location, original: &Path| {
        rules
            .restores_to(profile_id, location, original)
            .map_err(|held| held.restore_refusal(id))
    };
    let cause_at = |original: &Path| {
        if is_blocked(original) {
            codes::REFUSED_BLOCKED
        } else {
            codes::REFUSED_RESTORE
        }
    };
    if let Some((profile_id, trash, original)) = on_device.first() {
        let restores_to = allowed(profile_id, Location::Device, original)?;
        let restored_to = trash.restore(id).map_err(|error| Refusal {
            code: match restore_refusal(&error) {
                Some(RestoreRefusal::InUse) => codes::REFUSED_IN_USE,
                Some(RestoreRefusal::Gone) => codes::REFUSED_GONE,
                None => cause_at(original),
            },
            message: format!("cannot restore trash entry {id}: {error}"),
        })?;
        return Ok(RestoreReport {
            profile_id: profile_id.clone(),
            location: Location::Device,
            id: id.to_string(),
            restores_to,
            restored_to,
        });
    }
    let Some((cloud, entry)) = in_cloud.first() else {
        return Err(if all_read {
            Refusal {
                code: codes::REFUSED_GONE,
                message: format!("no trash holds entry {id}"),
            }
        } else {
            // A place that was passed over can hold it.
            Refusal {
                code: codes::REFUSED_RESTORE,
                message: format!("no trash that could be read holds entry {id}"),
            }
        });
    };
    let target = allowed(&cloud.profile_id, Location::Cloud, &entry.original_path)?;
    let restored_to = if target == entry.original_path {
        cloud
            .trash
            .restore(&entry.id)
            .map(|restored| cloud.cloud_root.join(restored.as_str()))
    } else {
        let local = local_folder_of(
            &rules.profiles,
            &cloud.profile_id,
            trash_root,
            state_directory,
        )
        .map_err(|reason| Refusal {
            code: codes::REFUSED_RESTORE,
            message: format!("cannot restore trash entry {id}: {reason}"),
        })?;
        let day = entry.id.split('/').next().unwrap_or(&entry.id);
        cloud.trash.take_out(&entry.id, |file| {
            local.bring_in(file, &target, &entry.id, day)
        })
    }
    .map_err(|error| Refusal {
        code: if error.kind == vapor_shared::ProviderErrorKind::NotFound {
            codes::REFUSED_GONE
        } else {
            cause_at(&target)
        },
        message: format!("cannot restore trash entry {id}: {}", error.message),
    })?;
    if let Some(copies) = TrashCopies::next_to(trash_root) {
        copies.remove_of(CopyOf {
            profile_id: &cloud.profile_id,
            place: codes::PLACE_CLOUD,
            id: &entry.id,
        });
    }
    Ok(RestoreReport {
        profile_id: cloud.profile_id.clone(),
        location: Location::Cloud,
        id: entry.id.clone(),
        restores_to: target,
        restored_to,
    })
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyReport {
    pub profile_id: String,
    pub location: Location,
    pub id: String,
    #[serde(serialize_with = "lossy")]
    pub path: PathBuf,
}

/// A file of a trash that `copy` may copy.
struct Found {
    profile_id: String,
    location: Location,
    id: String,
    stored: PathBuf,
    name: std::ffi::OsString,
}

/// Makes a copy of an item for a person who opens it. The copy can only be
/// read, and the item stays as it is. The mode of a profile does not count:
/// nothing comes back to a sync root. `profile` and `location` limit the
/// search, as for `restore`.
#[allow(clippy::too_many_arguments)]
pub fn copy(
    config: &VaporConfig,
    trash_root: &Path,
    device_id: &str,
    state_directory: &Path,
    copies: &TrashCopies,
    id: &str,
    profile: Option<&str>,
    location: Option<Location>,
) -> Result<CopyReport, Refusal> {
    let refuse = |code, message| Err(Refusal { code, message });
    let mut found: Vec<Found> = Vec::new();
    let mut all_read = true;
    if location != Some(Location::Cloud) {
        let look = device_trashes(config, trash_root, device_id, state_directory, profile);
        all_read &= look.complete;
        found.extend(look.trashes.into_iter().filter_map(|held| {
            let entry = held.entries.iter().find(|entry| entry.id == id)?;
            Some(Found {
                stored: held.trash.stored_at(id)?,
                name: entry.file_name.clone().into(),
                profile_id: held.profile_id,
                location: Location::Device,
                id: id.to_string(),
            })
        }));
        // Two folders of one profile that hold the id: the first one.
        found.dedup_by(|a, b| a.profile_id == b.profile_id);
    }
    if location != Some(Location::Device) {
        let look = cloud_trashes(config, state_directory, profile);
        all_read &= look.complete;
        found.extend(look.trashes.into_iter().filter_map(|cloud| {
            let entries = cloud.entries();
            let held = stored_name(id, entries.iter().map(|entry| entry.id.as_str())).ok()??;
            let entry = entries.iter().find(|entry| entry.id == held)?;
            Some(Found {
                stored: cloud.trash.stored_at(held).ok()?,
                name: Path::new(entry.original_path.as_str())
                    .file_name()?
                    .to_os_string(),
                profile_id: cloud.profile_id,
                location: Location::Cloud,
                id: held.to_string(),
            })
        }));
    }
    let found = match (found.pop(), found.is_empty()) {
        (Some(only), true) => only,
        (Some(_), false) => {
            return refuse(
                codes::REFUSED_COPY,
                format!("trash entry {id} exists in several places; pass --profile or --location"),
            );
        }
        (None, _) if all_read => {
            return refuse(codes::REFUSED_GONE, format!("no trash holds entry {id}"));
        }
        // A place that was passed over can hold it.
        (None, _) => {
            return refuse(
                codes::REFUSED_COPY,
                format!("no trash that could be read holds entry {id}"),
            );
        }
    };
    if !is_a_document(&found.stored, &found.name) {
        return refuse(
            codes::REFUSED_KIND,
            format!(
                "trash entry {id} is a folder, a link, something that starts when it is opened, \
                 or a file with a name that an OS uses for its own; look at it in its place: {}",
                found.stored.display()
            ),
        );
    }
    let of = CopyOf {
        profile_id: &found.profile_id,
        place: found.location.name(),
        id: &found.id,
    };
    let space = vapor_platform::NativeVolumeSpace;
    let now = std::time::SystemTime::now();
    let make = || copies.make(of, &found.stored, &found.name, &space, now);
    // A purge takes every copy, also one that is being made.
    let made = make().or_else(|refusal| match refusal {
        CopyRefusal::Failed(error)
            if error.kind() == io::ErrorKind::NotFound && found.stored.exists() =>
        {
            make()
        }
        refusal => Err(refusal),
    });
    match made {
        Ok(path) => Ok(CopyReport {
            profile_id: found.profile_id,
            location: found.location,
            id: found.id,
            path,
        }),
        Err(CopyRefusal::NoRoom(missing)) => refuse(
            codes::REFUSED_NO_ROOM,
            format!(
                "a copy needs {} more room on the disk with the files of Vapor",
                vapor_shared::size_text(missing)
            ),
        ),
        Err(CopyRefusal::Failed(error))
            if error.kind() == io::ErrorKind::NotFound && !found.stored.exists() =>
        {
            refuse(codes::REFUSED_GONE, format!("no trash holds entry {id}"))
        }
        Err(CopyRefusal::Failed(error)) => refuse(
            codes::REFUSED_COPY,
            format!("cannot copy trash entry {id}: {error}"),
        ),
    }
}

/// Removes the copies of the item `id`, or every copy when there is none. Says
/// whether one stays, because a person edited it.
pub fn clear_copies(
    config: &VaporConfig,
    copies: &TrashCopies,
    id: Option<&str>,
    profile: &Option<String>,
    location: Option<Location>,
) -> Result<bool, Refusal> {
    let mut left = Vec::new();
    if let Some(id) = id {
        let profiles = match profile {
            Some(profile) => vec![profile.clone()],
            None => resolve_profiles(config)
                .into_iter()
                .map(|profile| profile.id)
                .collect(),
        };
        for profile_id in &profiles {
            for place in [Location::Device, Location::Cloud] {
                if location.is_none_or(|location| location == place) {
                    left.push(copies.remove_of(CopyOf {
                        profile_id,
                        place: place.name(),
                        id,
                    }));
                }
            }
        }
    } else {
        left.push(copies.remove_all());
    }
    let has_an_edit = left.iter().any(|left| left.has_an_edit);
    match left.into_iter().find_map(|left| left.failed) {
        Some((path, error)) => Err(Refusal {
            code: codes::REFUSED_COPY,
            message: format!("cannot remove {}: {error}", path.display()),
        }),
        None => Ok(has_an_edit),
    }
}

/// The local folder of `profile_id` for a file that comes from the trash
/// of its cloud folder. The error says why nothing can go there: the
/// folder is not there, or it is not the one that the profile syncs.
fn local_folder_of(
    profiles: &[ResolvedProfile],
    profile_id: &str,
    trash_root: &Path,
    state_directory: &Path,
) -> Result<LocalTrash, String> {
    let local_root = profiles
        .iter()
        .find(|profile| profile.id == profile_id)
        .and_then(|profile| profile.scope.local_root.clone())
        .ok_or_else(|| format!("profile {profile_id} has no local folder"))?;
    let database =
        vapor_shared::runtime_paths::profile_database_path_in(state_directory, profile_id);
    match is_the_adopted_folder(&local_root, &database) {
        Ok(true) => Ok(LocalTrash::open(profile_id, trash_root.join(profile_id))
            .with_sync_root(Some(local_root))),
        Ok(false) => Err(format!(
            "{} is not the folder that profile {profile_id} synced",
            local_root.display()
        )),
        Err((_, reason)) => Err(format!("{}: {reason}", local_root.display())),
    }
}

/// One place that `empty` removes from, with what it holds now.
pub struct EmptyPlace {
    pub location: Location,
    pub count: usize,
    pub size_bytes: u64,
    /// The folders of the trash of this device that the place is, each
    /// with the entries that it held at the list.
    trashes: Vec<DeviceTrash>,
    cloud: Option<CloudTrashOf>,
}

impl EmptyPlace {
    /// The mark that `list` gives for the same set of items.
    fn mark(&self) -> String {
        match &self.cloud {
            Some(cloud) => cloud.mark(),
            None => mark_of_entries(self.trashes.iter().flat_map(|trash| &trash.entries)),
        }
    }

    /// The question `empty` asks before it deletes the place for good.
    pub fn question(&self) -> String {
        let place = match &self.cloud {
            Some(cloud) => format!(
                "the trash of the cloud folder {}",
                cloud.cloud_root.display()
            ),
            None => "the trash of this device".to_string(),
        };
        format!(
            "Delete {} item(s) ({}) from {place} for good? They cannot be restored after this.",
            vapor_shared::count_text(self.count as u64),
            vapor_shared::size_text(self.size_bytes)
        )
    }
}

/// What `empty` would remove, place by place, and what it passes over.
pub struct ToEmpty {
    pub places: Vec<EmptyPlace>,
    pub passed_over: Vec<PassedOverPlaceJson>,
    modes_known: bool,
}

impl ToEmpty {
    /// Why `empty` refuses, when the caller asked for `location` and it
    /// may remove nothing that is there.
    pub fn refusal(&self, location: Option<Location>) -> Option<Refusal> {
        if location != Some(Location::Cloud) || !self.places.is_empty() {
            return None;
        }
        if !self.modes_known {
            return Some(Refusal {
                code: vapor_shared::constants::config::REFUSAL_UNREADABLE,
                message: "vapor.json cannot be used, so the sync mode of no profile is known: \
                          no trash of a cloud folder was emptied. Correct vapor.json, then empty \
                          it again"
                    .to_string(),
            });
        }
        let reasons: Vec<&str> = self
            .passed_over
            .iter()
            .map(|place| place.reason.as_str())
            .collect();
        Some(Refusal {
            code: self.passed_over.first()?.refusal,
            message: reasons.join("; "),
        })
    }
}

/// What `empty` would remove: the trash of this device first, then the
/// trash of each cloud folder on a disk. The cloud folder of a
/// `pull-only` profile is passed over: its trash is the one of every
/// device, and this device deletes nothing in the cloud. So is every
/// cloud folder when `modes_known` is `false`, with a `vapor.json` that
/// cannot be used; then an empty of the cloud folders alone looks for
/// none, and refuses. A place that holds nothing is left out.
pub fn empty_places(
    config: &VaporConfig,
    modes_known: bool,
    trash_root: &Path,
    device_id: &str,
    state_directory: &Path,
    profile: Option<&str>,
    location: Option<Location>,
) -> ToEmpty {
    let mut places = Vec::new();
    let mut passed_over = Vec::new();
    if location != Some(Location::Cloud) {
        let trashes =
            device_trashes(config, trash_root, device_id, state_directory, profile).trashes;
        let entries = || trashes.iter().flat_map(|trash| &trash.entries);
        places.push(EmptyPlace {
            location: Location::Device,
            count: entries().count(),
            size_bytes: entries().map(|entry| entry.size_bytes).sum(),
            trashes,
            cloud: None,
        });
    }
    if location != Some(Location::Device) && (modes_known || location.is_none()) {
        let rules = Rules::new(config, modes_known);
        for cloud in cloud_trashes(config, state_directory, profile).trashes {
            let entries = cloud.entries();
            if let Some(held) = rules.cloud_held(&cloud.profile_id) {
                if !entries.is_empty() {
                    let folder = cloud.cloud_root.display();
                    passed_over.push(PassedOverPlaceJson {
                        reason: match &held {
                            Held::PullOnly(profile) => format!(
                                "profile {profile} is pull-only: it deletes nothing in the \
                                 cloud, so it does not empty the trash of the cloud folder \
                                 {folder}. Empty it on a device that can change the cloud folder"
                            ),
                            _ => format!(
                                "vapor.json cannot be used, so the sync mode of profile {} is \
                                 not known: the trash of the cloud folder {folder} was not \
                                 emptied. Correct vapor.json, then empty it again",
                                cloud.profile_id
                            ),
                        },
                        refusal: held.code(),
                        profile_id: cloud.profile_id,
                        location: Location::Cloud,
                    });
                }
                continue;
            }
            places.push(EmptyPlace {
                location: Location::Cloud,
                count: entries.len(),
                size_bytes: entries.iter().map(|entry| entry.size_bytes).sum(),
                trashes: Vec::new(),
                cloud: Some(cloud),
            });
        }
    }
    places.retain(|place| place.count > 0);
    ToEmpty {
        places,
        passed_over,
        modes_known,
    }
}

/// Refuses `places`, what `empty` would remove of the trash of `profile`
/// in `location`, when they do not hold the set of items that had `mark`
/// in a list. The removal acts on the items of this read only, so no
/// item can come between this look and the removal.
pub fn refuse_another_set(
    places: &[EmptyPlace],
    profile: &str,
    location: Location,
    mark: &str,
) -> Result<(), Refusal> {
    if places.len() == 1 && places[0].mark() == mark {
        return Ok(());
    }
    let place = match location {
        Location::Device => "on this device",
        Location::Cloud => "in its cloud folder",
    };
    Err(Refusal {
        code: codes::REFUSED_CHANGED,
        message: format!(
            "the trash of profile {profile} {place} holds other items than the list with this \
             mark, or it cannot be read; nothing was removed. List it again with `vapor trash \
             list`"
        ),
    })
}

/// Removes what `places` held at the list, for good. The caller has the
/// user's confirmation for each.
pub fn empty(places: Vec<EmptyPlace>) -> EmptyReport {
    let mut report = EmptyReport::default();
    for place in places {
        match &place.cloud {
            None => {
                report.device += place
                    .trashes
                    .iter()
                    .map(|held| held.trash.empty(&held.entries))
                    .sum::<usize>();
            }
            Some(cloud) => report.cloud += cloud.trash.empty(),
        }
    }
    report.removed = report.device + report.cloud;
    report
}

/// Why an item has no restore, in the words of the text of `list`.
fn refusal_words(code: &str) -> &str {
    match code {
        codes::REFUSED_PULL_ONLY => "pull-only",
        vapor_shared::constants::config::REFUSAL_UNREADABLE => "vapor.json cannot be used",
        codes::REFUSED_RESTORE => "push-only with no local folder",
        other => other,
    }
}

pub fn render_list(report: &TrashListReport) -> String {
    if report.entries.is_empty() && report.unread.is_empty() && report.problems.is_empty() {
        return "The trash is empty.".to_string();
    }
    let mut lines = Vec::new();
    for entry in &report.entries {
        let line = match entry.location {
            Location::Device => format!(
                "{} [{}] {} {} ({}, {})",
                entry.id,
                entry.profile_id,
                entry.kind,
                entry.original_path.display(),
                entry.reason,
                vapor_shared::size_text(entry.size_bytes)
            ),
            Location::Cloud => format!(
                "{} [{}, cloud folder] {} {} ({})",
                entry.id,
                entry.profile_id,
                entry.kind,
                entry.original_path.display(),
                vapor_shared::size_text(entry.size_bytes)
            ),
        };
        lines.push(match entry.refusal {
            Some(code) => format!("{line}, no restore: {}", refusal_words(code)),
            None => line,
        });
    }
    if report.entries.is_empty() {
        lines.push("No item in the places that were read.".to_string());
    } else if report.entries.iter().all(|entry| entry.refusal.is_some()) {
        lines.push(format!(
            "{} item(s).",
            count_text(report.entries.len() as u64)
        ));
    } else {
        lines.push(format!(
            "{} item(s). Restore one with: vapor trash restore <id>",
            count_text(report.entries.len() as u64)
        ));
    }
    for place in &report.unread {
        lines.push(format!(
            "Not read: [{}{}] {}: {}",
            place.profile_id,
            match place.location {
                Location::Device => "",
                Location::Cloud => ", cloud folder",
            },
            place.path.display(),
            place.reason
        ));
    }
    for problem in &report.problems {
        lines.push(format!("problem: {problem}"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_shared::config::ProfileConfig;

    /// The device id of `vapor.json` in these tests.
    const DEVICE_ID: &str = "this-device";

    /// Profiles whose cloud folders are on a disk, each with a state
    /// that adopted its cloud folder.
    struct DiskProfiles {
        temp: tempfile::TempDir,
        trash_root: PathBuf,
        state: PathBuf,
        config: VaporConfig,
        /// `false` stands for a `vapor.json` that cannot be used.
        modes_known: bool,
    }

    impl DiskProfiles {
        fn new(ids: &[&str]) -> Self {
            use vapor_daemon::root_identity::{RootSide, record_identity};
            let temp = tempfile::TempDir::new().expect("temp");
            let trash_root = temp.path().join("trash");
            let state = temp.path().join("state");
            let mut profiles = Vec::new();
            for id in ids {
                let local = temp.path().join(format!("{id}-local"));
                let cloud = temp.path().join(format!("{id}-cloud"));
                std::fs::create_dir_all(&local).expect("local");
                std::fs::create_dir_all(&cloud).expect("cloud");
                let identity = vapor_providers::root_marker::adopt(
                    &cloud,
                    "testdev",
                    std::time::SystemTime::now(),
                )
                .expect("marker")
                .root_id;
                let database = vapor_shared::runtime_paths::profile_database_path_in(&state, id);
                std::fs::create_dir_all(database.parent().expect("a folder")).expect("state");
                let mut db = vapor_daemon::state_db::DurableStateDb::open(&database).expect("db");
                record_identity(
                    &mut db,
                    RootSide::Cloud,
                    &identity,
                    std::time::SystemTime::now(),
                )
                .expect("identity");
                profiles.push(ProfileConfig {
                    id: id.to_string(),
                    provider: Some(vapor_shared::constants::provider::FILESYSTEM.to_string()),
                    enabled: Some(true),
                    local_root: Some(local.display().to_string()),
                    cloud_root: Some(cloud.display().to_string()),
                    ..ProfileConfig::default()
                });
            }
            let disks = Self {
                temp,
                trash_root,
                state,
                config: VaporConfig {
                    profiles,
                    ..VaporConfig::default()
                },
                modes_known: true,
            };
            for id in ids {
                disks.adopt_local(id);
            }
            disks
        }

        fn cloud(&self, id: &str) -> PathBuf {
            self.temp.path().join(format!("{id}-cloud"))
        }

        /// Puts a file of `bytes` at `trash_id` in the trash of the
        /// cloud folder of `id`, and returns its path.
        fn discarded(&self, id: &str, trash_id: &str, bytes: &[u8]) -> PathBuf {
            let file =
                vapor_providers::filesystem::cloud_trash_root(&self.cloud(id)).join(trash_id);
            std::fs::create_dir_all(file.parent().expect("a folder")).expect("folder");
            std::fs::write(&file, bytes).expect("file");
            file
        }

        /// Puts a file of `bytes` in the trash of this device for `id`.
        fn discarded_on_device(&self, id: &str, bytes: &[u8]) -> String {
            let file = self.temp.path().join(format!("{id}-local")).join("old.txt");
            std::fs::write(&file, bytes).expect("seed");
            let disposition = LocalTrash::open(id, self.trash_root.join(id))
                .discard(&file, "cloud-delete", std::time::SystemTime::now(), &|| {
                    true
                })
                .expect("discard");
            let vapor_daemon::trash::Disposition::Managed(entry) = disposition else {
                panic!("managed trash expected");
            };
            entry
        }

        fn local(&self, id: &str) -> PathBuf {
            self.temp.path().join(format!("{id}-local"))
        }

        fn set_mode(&mut self, id: &str, mode: SyncMode) {
            let profile = self.config.profiles.iter_mut().find(|held| held.id == id);
            profile.expect("a profile").sync_mode = Some(mode.as_config_value().to_string());
        }

        /// Adopts the local folder of `id`, as its first start does.
        fn adopt_local(&self, id: &str) {
            let now = std::time::SystemTime::now();
            let identity = vapor_providers::root_marker::adopt(&self.local(id), "testdev", now)
                .expect("marker")
                .root_id;
            let database = vapor_shared::runtime_paths::profile_database_path_in(&self.state, id);
            let mut db = vapor_daemon::state_db::DurableStateDb::open(&database).expect("db");
            vapor_daemon::root_identity::record_identity(&mut db, RootSide::Local, &identity, now)
                .expect("identity");
        }

        fn copies(&self) -> TrashCopies {
            TrashCopies::in_directory(self.temp.path())
        }

        fn copy(&self, id: &str, location: Option<Location>) -> Result<PathBuf, Refusal> {
            super::copy(
                &self.config,
                &self.trash_root,
                DEVICE_ID,
                &self.state,
                &self.copies(),
                id,
                None,
                location,
            )
            .map(|report| report.path)
        }

        fn report(&self, location: Option<Location>) -> TrashListReport {
            list_trash(
                &self.config,
                self.modes_known,
                &self.trash_root,
                DEVICE_ID,
                &self.state,
                location,
            )
        }

        fn list(&self, location: Option<Location>) -> Vec<(Location, String)> {
            self.report(location)
                .entries
                .into_iter()
                .map(|entry| (entry.location, entry.id))
                .collect()
        }

        /// Each place that the list could not read, with its code.
        fn unread(&self, location: Option<Location>) -> Vec<(String, Location, UnreadCode)> {
            self.report(location)
                .unread
                .into_iter()
                .map(|place| (place.profile_id, place.location, place.code))
                .collect()
        }

        /// The mark of the one place of `id` in `location`.
        fn mark(&self, id: &str, location: Location) -> String {
            let mut places = self.report(Some(location)).places;
            places.retain(|place| place.profile_id == id);
            assert_eq!(places.len(), 1);
            places.remove(0).mark
        }

        /// `empty --mark` of one place: what it removed, or the code of
        /// the refusal.
        fn empty_with_mark(
            &self,
            id: &str,
            location: Location,
            mark: &str,
        ) -> Result<usize, &'static str> {
            let places = empty_places(
                &self.config,
                self.modes_known,
                &self.trash_root,
                DEVICE_ID,
                &self.state,
                Some(id),
                Some(location),
            )
            .places;
            refuse_another_set(&places, id, location, mark).map_err(|refusal| refusal.code)?;
            Ok(empty(places).removed)
        }

        fn restore(&self, id: &str, profile: Option<&str>) -> Result<RestoreReport, Refusal> {
            restore(
                &self.config,
                self.modes_known,
                &self.trash_root,
                DEVICE_ID,
                &self.state,
                id,
                profile,
                None,
            )
        }

        fn empty_places(&self) -> Vec<EmptyPlace> {
            self.to_empty(None).places
        }

        fn to_empty(&self, location: Option<Location>) -> ToEmpty {
            empty_places(
                &self.config,
                self.modes_known,
                &self.trash_root,
                DEVICE_ID,
                &self.state,
                None,
                location,
            )
        }

        fn empty(&self, places: Vec<EmptyPlace>) -> EmptyReport {
            empty(places)
        }
    }

    #[test]
    fn the_trash_of_a_disabled_and_of_a_removed_profile_is_in_reach() {
        let temp = tempfile::TempDir::new().expect("temp");
        let trash_root = temp.path().join("trash");
        let state = temp.path().join("state");
        let root = temp.path().join("root");
        std::fs::create_dir_all(&root).expect("root");
        let profile = |id: &str, enabled: bool| ProfileConfig {
            id: id.to_string(),
            enabled: Some(enabled),
            local_root: Some(root.join(id).display().to_string()),
            cloud_root: Some(format!("/{id}")),
            ..ProfileConfig::default()
        };
        let config = VaporConfig {
            profiles: vec![profile("work", true), profile("paused", false)],
            ..VaporConfig::default()
        };
        // One discarded file for a running profile, for a disabled one,
        // and for one that is no longer in vapor.json.
        let mut ids = Vec::new();
        for (index, id) in ["work", "paused", "gone"].iter().enumerate() {
            let file = root.join(format!("{id}.txt"));
            std::fs::write(&file, b"discarded").expect("seed");
            let trash = LocalTrash::open(id, trash_root.join(id));
            let disposition = trash
                .discard(
                    &file,
                    "cloud-delete",
                    std::time::SystemTime::UNIX_EPOCH
                        + std::time::Duration::from_secs(1_700_000_000 + index as u64),
                    &|| true,
                )
                .expect("discard");
            let vapor_daemon::trash::Disposition::Managed(entry) = disposition else {
                panic!("managed trash expected");
            };
            ids.push(entry);
        }

        let listed = list_trash(&config, true, &trash_root, DEVICE_ID, &state, None);
        let mut profiles: Vec<&str> = listed
            .entries
            .iter()
            .map(|entry| entry.profile_id.as_str())
            .collect();
        profiles.sort();
        assert_eq!(profiles, vec!["gone", "paused", "work"]);

        // Restore finds the entry of the removed profile with no flag.
        let restored = restore(
            &config,
            true,
            &trash_root,
            DEVICE_ID,
            &state,
            &ids[2],
            None,
            None,
        )
        .expect("restore");
        assert_eq!(restored.profile_id, "gone");
        assert_eq!(restored.location, Location::Device);
        assert!(root.join("gone.txt").is_file());

        let places = empty_places(&config, true, &trash_root, DEVICE_ID, &state, None, None).places;
        assert_eq!(places.len(), 1);
        assert_eq!((places[0].count, places[0].size_bytes), (2, 18));
        assert!(
            places[0]
                .question()
                .starts_with("Delete 2 item(s) (18 B) from the trash of this device for good?"),
            "{}",
            places[0].question()
        );
        let report = empty(places);
        assert_eq!((report.removed, report.device, report.cloud), (2, 2, 0));
        assert!(
            list_trash(&config, true, &trash_root, DEVICE_ID, &state, None)
                .entries
                .is_empty()
        );
    }

    #[test]
    fn the_trash_of_a_cloud_folder_on_a_disk_is_listed_restored_and_emptied() {
        let disks = DiskProfiles::new(&["disk"]);
        let cloud = disks.cloud("disk");
        disks.discarded("disk", "2026-12-06/docs/a.txt", b"first");
        disks.discarded("disk", "2026-12-05/b.txt", b"bb");
        let on_device = disks.discarded_on_device("disk", b"device");

        let listed = list_trash(
            &disks.config,
            true,
            &disks.trash_root,
            DEVICE_ID,
            &disks.state,
            None,
        );
        assert_eq!(listed.entries.len(), 3);
        let held: Vec<(Location, usize, u64)> = listed
            .places
            .iter()
            .map(|place| (place.location, place.count, place.size_bytes))
            .collect();
        assert_eq!(
            held,
            vec![(Location::Device, 1, 6), (Location::Cloud, 2, 7)]
        );
        let first = listed
            .entries
            .iter()
            .find(|entry| entry.id == "2026-12-06/docs/a.txt")
            .expect("the newest file of the cloud folder");
        assert_eq!(first.profile_id, "disk");
        assert_eq!(first.location, Location::Cloud);
        assert_eq!(first.original_path, cloud.join("docs/a.txt"));
        assert_eq!((first.kind.as_str(), first.reason.as_str()), ("file", ""));
        assert_eq!(first.discarded_at_ms, 1_796_515_200_000);
        assert_eq!(first.size_bytes, 5);
        assert_eq!(
            disks.list(Some(Location::Device)),
            vec![(Location::Device, on_device)]
        );
        assert_eq!(
            disks.list(Some(Location::Cloud)),
            vec![
                (Location::Cloud, "2026-12-06/docs/a.txt".to_string()),
                (Location::Cloud, "2026-12-05/b.txt".to_string()),
            ]
        );

        let restored = disks
            .restore("2026-12-06/docs/a.txt", None)
            .expect("restore");
        assert_eq!(
            (restored.profile_id.as_str(), restored.location),
            ("disk", Location::Cloud)
        );
        assert_eq!(restored.restored_to, cloud.join("docs/a.txt"));
        assert_eq!(
            std::fs::read(cloud.join("docs/a.txt")).expect("restored"),
            b"first"
        );

        // One question for each place, this device first.
        let places = disks.empty_places();
        let asked: Vec<(Location, usize, u64)> = places
            .iter()
            .map(|place| (place.location, place.count, place.size_bytes))
            .collect();
        assert_eq!(
            asked,
            vec![(Location::Device, 1, 6), (Location::Cloud, 1, 2)]
        );
        assert!(
            places[1].question().starts_with(&format!(
                "Delete 1 item(s) (2 B) from the trash of the cloud folder {} for good?",
                cloud.display()
            )),
            "{}",
            places[1].question()
        );
        // A "no" for this device keeps its trash.
        let cloud_only: Vec<EmptyPlace> = places
            .into_iter()
            .filter(|place| place.location == Location::Cloud)
            .collect();
        let report = disks.empty(cloud_only);
        assert_eq!((report.removed, report.device, report.cloud), (1, 0, 1));
        assert_eq!(disks.list(None).len(), 1);
        assert_eq!(disks.list(Some(Location::Device)).len(), 1);
    }

    /// The folder of a profile in the trash of the runtime directory can
    /// be a link to another disk: the runtime of the profile follows it,
    /// and so does the CLI.
    #[cfg(unix)]
    #[test]
    fn the_trash_of_a_profile_whose_folder_at_home_is_a_link_is_in_reach() {
        let disks = DiskProfiles::new(&["disk"]);
        let elsewhere = disks.temp.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        std::fs::create_dir_all(&disks.trash_root).expect("trash");
        std::os::unix::fs::symlink(&elsewhere, disks.trash_root.join("disk")).expect("link");
        let id = disks.discarded_on_device("disk", b"linked");

        let listed = disks.list(Some(Location::Device));
        assert_eq!(listed.len(), 1);
        let restored = disks.restore(&id, None).expect("restore");
        assert_eq!(
            (restored.profile_id.as_str(), restored.location),
            ("disk", Location::Device)
        );
        assert!(restored.restored_to.is_file());
    }

    /// The question of an empty names what its list held. An item that
    /// the daemon discards while the user reads the question stays.
    #[test]
    fn an_empty_of_this_device_removes_the_entries_of_its_list_only() {
        let disks = DiskProfiles::new(&["disk"]);
        let listed = disks.discarded_on_device("disk", b"listed");
        let places = disks.empty_places();
        assert_eq!((places.len(), places[0].count), (1, 1));
        let late = disks.discarded_on_device("disk", b"late");
        assert_ne!(listed, late);

        assert_eq!(disks.empty(places).device, 1);
        assert_eq!(
            disks.list(Some(Location::Device)),
            vec![(Location::Device, late)],
            "the entry that came after the list stays"
        );
    }

    /// An empty removes the files of its list only: a file that a
    /// deletion puts in the trash after the list stays, and so does a
    /// file that took the path of a listed one. A restore puts back a
    /// listed file only.
    #[test]
    fn a_restore_and_an_empty_act_on_the_files_of_their_list_only() {
        let disks = DiskProfiles::new(&["disk"]);
        let listed = disks.discarded("disk", "2026-12-06/a.txt", b"a");
        let replaced = disks.discarded("disk", "2026-12-06/b.txt", b"b");
        let places = disks.empty_places();
        assert_eq!(places[0].count, 2);

        let late = disks.discarded("disk", "2026-12-06/late.txt", b"late");
        std::fs::remove_file(&replaced).expect("an earlier restore");
        std::fs::write(&replaced, b"another deletion").expect("a new file at the path");
        let report = disks.empty(places);

        assert_eq!(report.cloud, 1);
        assert!(!listed.exists());
        assert!(late.is_file(), "a file that came after the list went");
        assert_eq!(
            std::fs::read(&replaced).expect("the new file"),
            b"another deletion"
        );
    }

    #[test]
    fn a_disk_that_does_not_answer_in_time_is_a_place_that_could_not_be_read() {
        let (_silent, no_answer) = std::sync::mpsc::channel();
        let there = TrashFolder {
            location: Location::Cloud,
            path: "/cloud/.vapor/cloud-trash".into(),
        };
        let look = TrashOfProfile {
            folders: vec![there.clone()],
            unread: Vec::new(),
        };
        let (answers, in_time) = std::sync::mpsc::channel();
        answers.send(look).expect("sent");
        let found = answers_until(
            std::time::Instant::now(),
            "work",
            [
                (Location::Device, Some("/local"), no_answer),
                (Location::Cloud, Some("/cloud"), in_time),
            ],
        );
        assert_eq!(found.folders, [there], "one disk does not hide the other");
        assert_eq!(found.unread.len(), 1);
        let place = &found.unread[0];
        assert_eq!(
            (
                place.profile_id.as_str(),
                place.location,
                place.path.as_path()
            ),
            ("work", Location::Device, Path::new("/local"))
        );
    }

    #[test]
    fn the_trash_of_one_profile_names_its_folders_and_a_folder_that_is_away() {
        let disks = DiskProfiles::new(&["disk", "other"]);
        disks.discarded("disk", "2026-12-06/a.txt", b"a");
        disks.discarded("other", "2026-12-06/b.txt", b"b");
        let config_path = disks.temp.path().join("vapor.json");
        let storage = super::super::profiles::ProfileStorage {
            state: disks.state.clone(),
            trash: disks.trash_root.clone(),
        };
        let profile = super::super::profiles::ProfileRow {
            id: "disk".to_string(),
            name: "disk".to_string(),
            provider: vapor_shared::constants::provider::FILESYSTEM.to_string(),
            local_root: Some(disks.local("disk").display().to_string()),
            cloud_root: Some(disks.cloud("disk").display().to_string()),
            sync_mode: "two-way".to_string(),
            enabled: true,
            resource_limits: None,
            idle_boost: None,
            problem: None,
        };
        let look = || {
            let limit = std::time::Duration::from_secs(30);
            of_profile(&config_path, &disks.config, &storage, &profile, limit)
        };
        let there = TrashFolder {
            location: Location::Cloud,
            path: cloud_trash_root(&disks.cloud("disk")),
        };
        let found = look();
        assert_eq!((found.folders, found.unread), (vec![there], vec![]));

        let away = disks.temp.path().join("unmounted");
        std::fs::rename(disks.cloud("disk"), away).expect("away");
        let found = look();
        assert_eq!(found.folders, []);
        assert_eq!(found.unread.len(), 1, "{found:?}");
        assert_eq!(found.unread[0].code, UnreadCode::Away);
        assert_eq!(found.unread[0].path, disks.cloud("disk"));
    }

    /// The profile is gone from `vapor.json` when this answer is
    /// written, so no name of a folder may fail it.
    #[cfg(unix)]
    #[test]
    fn a_folder_whose_name_is_not_text_has_a_row_in_the_answer() {
        use std::os::unix::ffi::OsStringExt;
        let folder = TrashFolder {
            location: Location::Device,
            path: std::ffi::OsString::from_vec(b"/disk\xff/trash".to_vec()).into(),
        };
        let row = serde_json::to_value(&folder).expect("json");
        assert_eq!(row["path"], "/disk\u{fffd}/trash");
    }

    /// A file whose name no list can show is in no question and in no
    /// count, so an empty leaves it, and the list names it as not read.
    #[cfg(unix)]
    #[test]
    fn an_empty_leaves_a_file_that_no_list_can_show() {
        let disks = DiskProfiles::new(&["disk"]);
        let shown = disks.discarded("disk", "2026-12-06/a.txt", b"a");
        let hidden = disks.discarded("disk", "2026-12-06/b\\c.txt", b"hidden");
        let row = vec![("disk".to_string(), Location::Cloud, UnreadCode::Unreadable)];

        assert_eq!(disks.list(None).len(), 1);
        assert_eq!(disks.unread(None), row);
        let places = disks.empty_places();
        assert_eq!((places.len(), places[0].count), (1, 1));
        let report = disks.empty(places);

        assert_eq!((report.removed, report.cloud), (1, 1));
        assert!(!shown.exists());
        assert_eq!(std::fs::read(&hidden).expect("the file stays"), b"hidden");
        assert_eq!(disks.unread(None), row);
    }

    /// The mark is the one of the set of items: the same in each list of
    /// the same set, and another one when an item comes, goes, or is
    /// replaced by one with the same name.
    #[test]
    fn the_mark_of_a_place_changes_with_its_set_of_items() {
        let disks = DiskProfiles::new(&["disk"]);
        let put = |location, name: &str, bytes: &[u8]| match location {
            Location::Device => {
                let file = disks.local("disk").join(name);
                std::fs::write(&file, bytes).expect("seed");
                let trash = LocalTrash::open("disk", disks.trash_root.join("disk"));
                trash
                    .discard(&file, "cloud-delete", std::time::SystemTime::now(), &|| {
                        true
                    })
                    .expect("discard");
            }
            Location::Cloud => {
                disks.discarded("disk", &format!("2026-12-06/{name}"), bytes);
            }
        };
        let take_back = |location, name: &str| {
            let id = disks
                .report(Some(location))
                .entries
                .into_iter()
                .find(|entry| entry.original_path.ends_with(name))
                .expect("listed")
                .id;
            let restored = disks.restore(&id, None).expect("restore").restored_to;
            std::fs::remove_file(restored).expect("remove");
        };
        for location in [Location::Device, Location::Cloud] {
            put(location, "a.txt", b"a");
            let one = disks.mark("disk", location);
            assert_eq!(one, disks.mark("disk", location), "{location:?}: two lists");

            put(location, "b.txt", b"b");
            let two = disks.mark("disk", location);
            assert_ne!(one, two, "{location:?}: an item came");

            take_back(location, "b.txt");
            assert_eq!(one, disks.mark("disk", location), "{location:?}: it went");

            take_back(location, "a.txt");
            put(location, "a.txt", b"b");
            if location == Location::Cloud {
                // A file system can give it the node of the first one.
                let file = disks.discarded("disk", "2026-12-06/a.txt", b"b");
                let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
                std::fs::File::options()
                    .write(true)
                    .open(file)
                    .and_then(|file| file.set_modified(later))
                    .expect("time");
            }
            let replaced = disks.mark("disk", location);
            assert_ne!(one, replaced, "{location:?}: the same name and size");
        }
    }

    /// With a mark, an empty removes the set that the caller saw, or
    /// nothing.
    #[test]
    fn an_empty_with_the_mark_of_another_set_removes_nothing() {
        let disks = DiskProfiles::new(&["disk", "other"]);
        disks.discarded_on_device("other", b"not asked for");
        for location in [Location::Device, Location::Cloud] {
            let put = |index: usize| match location {
                Location::Device => {
                    disks.discarded_on_device("disk", b"a");
                }
                Location::Cloud => {
                    disks.discarded("disk", &format!("2026-12-06/{index}.txt"), b"a");
                }
            };
            put(1);
            let seen = disks.mark("disk", location);
            put(2);
            assert_eq!(
                disks.empty_with_mark("disk", location, &seen),
                Err(codes::REFUSED_CHANGED)
            );
            assert_eq!(disks.report(Some(location)).places[0].count, 2);

            let seen = disks.mark("disk", location);
            assert_eq!(disks.empty_with_mark("disk", location, &seen), Ok(2));
            // Nothing is there now: that is another set too.
            assert_eq!(
                disks.empty_with_mark("disk", location, &seen),
                Err(codes::REFUSED_CHANGED)
            );
        }
        assert_eq!(
            disks.list(None).len(),
            1,
            "the other profile keeps its item"
        );
    }

    /// A cloud folder that is away, a local folder that is away, and a
    /// folder with no marker at either path are named. The rest of the
    /// trash is listed.
    #[test]
    fn a_place_whose_folder_is_away_is_named() {
        let disks = DiskProfiles::new(&["disk", "near"]);
        disks.discarded("disk", "2026-12-06/a.txt", b"a");
        let at_home = disks.discarded_on_device("disk", b"at home");
        assert_eq!(disks.unread(None), vec![]);

        let cases = [
            (Location::Cloud, disks.cloud("disk")),
            (Location::Device, disks.local("disk")),
        ];
        for (location, folder) in cases {
            let aside = folder.with_extension("aside");
            let items = disks.list(None);
            std::fs::rename(&folder, &aside).expect("the disk goes");
            let away = vec![("disk".to_string(), location, UnreadCode::Away)];
            assert_eq!(disks.unread(None), away);
            assert_eq!(disks.report(None).unread[0].path, folder);
            // The empty folder that a disk was mounted at.
            std::fs::create_dir(&folder).expect("an empty folder");
            assert_eq!(disks.unread(None), away);
            let other = match location {
                Location::Device => Location::Cloud,
                Location::Cloud => Location::Device,
            };
            assert_eq!(disks.unread(Some(other)), vec![]);
            assert!(
                disks
                    .list(None)
                    .contains(&(Location::Device, at_home.clone())),
                "the trash at home is read"
            );
            // An item can be on the disk that is away.
            let gone = disks.restore("nope", Some("disk")).expect_err("no item");
            assert_eq!(gone.code, codes::REFUSED_RESTORE);
            let gone = disks.restore("nope", Some("near")).expect_err("no item");
            assert_eq!(gone.code, codes::REFUSED_GONE);

            vapor_platform::fs_ops::remove_empty_folder(&folder).expect("the empty folder");
            std::fs::rename(&aside, &folder).expect("the disk is back");
            assert_eq!(disks.unread(None), vec![]);
            assert_eq!(disks.list(None), items);
        }
    }

    /// A state database that cannot be read says nothing about the cloud
    /// folder of its profile, so the place is named. The local folder has
    /// a marker, and needs no database to be known.
    #[test]
    fn a_place_whose_state_cannot_be_read_is_named() {
        let disks = DiskProfiles::new(&["disk"]);
        disks.discarded("disk", "2026-12-06/a.txt", b"a");
        let database = vapor_shared::runtime_paths::profile_database_path_in(&disks.state, "disk");
        std::fs::write(&database, b"no database at all, but a text").expect("damage");

        let report = disks.report(None);

        assert!(report.entries.is_empty());
        assert_eq!(report.unread.len(), 1);
        assert_eq!(report.unread[0].location, Location::Cloud);
        assert_eq!(report.unread[0].code, UnreadCode::Unreadable);
        assert!(
            report.unread[0]
                .reason
                .contains("cannot read the state database"),
            "{}",
            report.unread[0].reason
        );
    }

    /// A trash folder that the system does not let Vapor read is named:
    /// the one of a profile for that profile, and the one that holds
    /// them all for each profile.
    #[cfg(unix)]
    #[test]
    fn a_trash_folder_of_this_device_that_cannot_be_read_is_named() {
        use std::os::unix::fs::PermissionsExt;
        let disks = DiskProfiles::new(&["one", "two"]);
        let id = disks.discarded_on_device("one", b"1");
        disks.discarded_on_device("two", b"2");
        let unread_at = |folder: &Path| {
            let mode = |mode| {
                std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode))
                    .expect("mode");
            };
            mode(0o000);
            let unread = disks.unread(None);
            mode(0o700);
            unread
        };
        let row = |id: &str| (id.to_string(), Location::Device, UnreadCode::Unreadable);
        assert_eq!(unread_at(&disks.trash_root.join("one")), vec![row("one")]);
        assert_eq!(unread_at(&disks.trash_root), vec![row("one"), row("two")]);
        // One item of the trash, its metadata, and the marker of the
        // local folder.
        let item = disks.trash_root.join("one").join(&id);
        assert_eq!(unread_at(&item), vec![row("one")]);
        assert_eq!(unread_at(&item.join("meta.json")), vec![row("one")]);
        let marker = vapor_providers::root_marker::marker_path(&disks.local("two"));
        assert_eq!(unread_at(&marker), vec![row("two")]);
        assert_eq!(disks.unread(None), vec![]);
    }

    /// An item that the system does not let Vapor read is not gone.
    #[cfg(unix)]
    #[test]
    fn a_restore_of_an_item_that_cannot_be_read_does_not_say_that_it_is_gone() {
        use std::os::unix::fs::PermissionsExt;
        let disks = DiskProfiles::new(&["disk"]);
        let id = disks.discarded_on_device("disk", b"a");
        let item = disks.trash_root.join("disk").join(&id);
        let mode = |mode| {
            std::fs::set_permissions(&item, std::fs::Permissions::from_mode(mode)).expect("mode");
        };
        mode(0o000);
        let refused = disks.restore(&id, None);
        mode(0o700);
        assert_eq!(refused.expect_err("refused").code, codes::REFUSED_RESTORE);
        disks.restore(&id, None).expect("restore");
    }

    /// The folder of a profile at home, and the one that holds them all,
    /// can be a link to a disk that is away.
    #[cfg(unix)]
    #[test]
    fn a_trash_folder_that_is_a_link_to_a_disk_that_is_away_is_named() {
        let disks = DiskProfiles::new(&["one", "two"]);
        let elsewhere = disks.temp.path().join("elsewhere");
        let aside = disks.temp.path().join("aside");
        let row = |id: &str| (id.to_string(), Location::Device, UnreadCode::Away);
        std::fs::create_dir_all(&disks.trash_root).expect("trash");
        let of_one = disks.trash_root.join("one");
        for (link, rows) in [
            (&of_one, vec![row("one")]),
            (&disks.trash_root, vec![row("one"), row("two")]),
        ] {
            let _ = std::fs::remove_file(&of_one);
            let _ = std::fs::remove_dir_all(&disks.trash_root);
            std::fs::create_dir_all(link.parent().expect("a folder")).expect("folder");
            std::fs::create_dir(&elsewhere).expect("elsewhere");
            std::os::unix::fs::symlink(&elsewhere, link).expect("link");
            assert_eq!(disks.unread(None), vec![]);

            std::fs::rename(&elsewhere, &aside).expect("the disk goes");
            assert_eq!(disks.unread(None), rows);
            let refused = disks.restore("nope", Some("one")).expect_err("no item");
            assert_eq!(refused.code, codes::REFUSED_RESTORE);
            vapor_platform::fs_ops::remove_empty_folder(&aside).expect("the disk");
        }
    }

    /// A folder that is passed over with no row can hold the item, so the
    /// refusal does not say that it is gone.
    #[test]
    fn a_restore_does_not_say_gone_after_a_place_that_was_passed_over() {
        let code = |disks: &DiskProfiles| {
            let refused = disks.restore("nope", None).expect_err("no item");
            refused.code
        };
        let now = std::time::SystemTime::now();
        for cloud in [true, false] {
            let disks = DiskProfiles::new(&["disk"]);
            assert_eq!(code(&disks), codes::REFUSED_GONE);
            let root = if cloud {
                disks.cloud("disk")
            } else {
                disks.local("disk")
            };
            vapor_providers::root_marker::write_marker(&root, "otherdev", now)
                .expect("the marker of another root");
            assert_eq!(disks.unread(None), vec![]);
            assert_eq!(code(&disks), codes::REFUSED_RESTORE, "cloud: {cloud}");
        }

        // The daemon set the database aside, and the new one is empty.
        let disks = DiskProfiles::new(&["disk"]);
        let database = vapor_shared::runtime_paths::profile_database_path_in(&disks.state, "disk");
        std::fs::remove_file(&database).expect("aside");
        drop(vapor_daemon::state_db::DurableStateDb::open(&database).expect("a new one"));
        assert_eq!(code(&disks), codes::REFUSED_RESTORE);
    }

    /// A refused restore names a cause that the code checked, and says
    /// what it said before the codes came.
    #[test]
    fn a_refused_restore_names_the_cause_that_it_checked() {
        let disks = DiskProfiles::new(&["disk"]);

        let gone = disks.restore("nope", None).expect_err("no item");
        assert_eq!(gone.code, codes::REFUSED_GONE);
        assert_eq!(gone.message, "no trash holds entry nope");

        // Another command holds the entry: it has the lock of the entry.
        let id = disks.discarded_on_device("disk", b"held");
        let held = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(disks.trash_root.join("disk").join(format!("{id}.lock")))
            .expect("the lock file");
        held.lock().expect("the lock");
        let in_use = disks.restore(&id, None).expect_err("held");
        assert_eq!(in_use.code, codes::REFUSED_IN_USE, "{in_use:?}");
        drop(held);

        // A file stands where the folder of the item was, on each side.
        let folder = disks.local("disk").join("docs");
        std::fs::create_dir(&folder).expect("folder");
        std::fs::write(folder.join("a.txt"), b"a").expect("seed");
        LocalTrash::open("disk", disks.trash_root.join("disk"))
            .discard(
                &folder.join("a.txt"),
                "cloud-delete",
                std::time::SystemTime::now(),
                &|| true,
            )
            .expect("discard");
        vapor_platform::fs_ops::remove_empty_folder(&folder).expect("the folder goes");
        std::fs::write(&folder, b"a file").expect("a file at its path");
        disks.discarded("disk", "2026-12-06/docs/b.txt", b"b");
        std::fs::write(disks.cloud("disk").join("docs"), b"a file").expect("a file");
        let blocked: Vec<String> = disks
            .report(None)
            .entries
            .into_iter()
            .filter(|entry| {
                entry
                    .original_path
                    .parent()
                    .expect("folder")
                    .ends_with("docs")
            })
            .map(|entry| entry.id)
            .collect();
        assert_eq!(blocked.len(), 2);
        for id in &blocked {
            let refused = disks.restore(id, None).expect_err("a file is in the way");
            assert_eq!(refused.code, codes::REFUSED_BLOCKED, "{refused:?}");
            assert!(
                refused
                    .message
                    .starts_with(&format!("cannot restore trash entry {id}: ")),
                "{refused:?}"
            );
        }

        // The folder is free again: the item comes back.
        std::fs::remove_file(&folder).expect("the file goes");
        std::fs::remove_file(disks.cloud("disk").join("docs")).expect("the file goes");
        for id in &blocked {
            disks.restore(id, None).expect("restore");
        }
    }

    /// A folder that is missing is made again, so a restore that fails
    /// for another reason is not a folder in the way.
    #[cfg(unix)]
    #[test]
    fn a_restore_that_the_system_refuses_keeps_the_general_code() {
        use std::os::unix::fs::PermissionsExt;
        let disks = DiskProfiles::new(&["disk"]);
        let id = disks.discarded_on_device("disk", b"a");
        let local = disks.local("disk");
        let mode = |mode| {
            std::fs::set_permissions(&local, std::fs::Permissions::from_mode(mode)).expect("mode");
        };
        mode(0o500);
        let refused = disks.restore(&id, None);
        mode(0o700);
        let refused = refused.expect_err("the folder takes no file");
        assert_eq!(refused.code, codes::REFUSED_RESTORE, "{refused:?}");
        assert!(
            refused.message.starts_with("cannot restore trash entry"),
            "{refused:?}"
        );
        assert_eq!(disks.list(None).len(), 1);
    }

    #[test]
    fn an_id_in_the_trash_of_two_cloud_folders_needs_the_profile() {
        let disks = DiskProfiles::new(&["one", "two"]);
        let id = "2026-12-06/a.txt";
        disks.discarded("one", id, b"1");
        disks.discarded("two", id, b"2");

        let both = disks.restore(id, None).expect_err("two profiles hold it");
        assert!(
            both.message
                .contains("(one in the cloud folder, two in the cloud folder); pass --profile"),
            "{both:?}"
        );
        assert_eq!(both.code, codes::REFUSED_RESTORE);
        assert!(
            restore(
                &disks.config,
                true,
                &disks.trash_root,
                DEVICE_ID,
                &disks.state,
                id,
                None,
                Some(Location::Device),
            )
            .expect_err("not on this device")
            .message
            .contains("no trash holds entry")
        );
        let restored = disks.restore(id, Some("two")).expect("restore");
        assert_eq!(restored.restored_to, disks.cloud("two").join("a.txt"));
        assert_eq!(
            std::fs::read(disks.cloud("two").join("a.txt")).expect("restored"),
            b"2"
        );

        let places = |profile: Option<&str>, location: Option<Location>| {
            empty_places(
                &disks.config,
                true,
                &disks.trash_root,
                DEVICE_ID,
                &disks.state,
                profile,
                location,
            )
            .places
            .len()
        };
        assert_eq!(places(None, Some(Location::Cloud)), 1);
        assert_eq!(places(None, Some(Location::Device)), 0);
        assert_eq!(places(Some("one"), None), 1);
        assert_eq!(places(Some("two"), None), 0);
    }

    /// The id holds file names, and an argument of an app arrives with
    /// its accents decomposed.
    #[test]
    fn an_id_in_another_unicode_form_restores_the_item() {
        const COMPOSED: &str = "2026-12-06/caf\u{e9}/r\u{e9}sum\u{e9}.txt";
        const DECOMPOSED: &str = "2026-12-06/cafe\u{301}/re\u{301}sume\u{301}.txt";
        for (stored, given) in [(COMPOSED, DECOMPOSED), (DECOMPOSED, COMPOSED)] {
            let disks = DiskProfiles::new(&["one"]);
            disks.discarded("one", stored, b"1");
            let restored = disks.restore(given, None).expect("restore");
            assert_eq!(restored.id, stored);
            assert_eq!(std::fs::read(&restored.restored_to).expect("a file"), b"1");
            assert!(disks.report(None).entries.is_empty());
        }
    }

    /// A restore makes the folder of its file. It makes none that a
    /// `push-only` profile copies from: with one file in it, the mirror
    /// would remove the rest in the cloud.
    #[test]
    fn a_restore_does_not_make_the_missing_folder_that_a_mirror_copies_from() {
        let mut disks = DiskProfiles::new(&["mirror"]);
        let on_device = disks.discarded_on_device("mirror", b"a");
        disks.set_mode("mirror", SyncMode::PushOnly);
        let folder = disks.local("mirror");
        let away = folder.with_extension("away");
        std::fs::rename(&folder, &away).expect("the disk leaves");

        let refused = disks.restore(&on_device, None).expect_err("no folder");
        assert_eq!(refused.code, "trash-restore-failed");
        assert!(
            refused.message.contains("push-only and copies from it")
                && refused.message.contains("Connect its disk"),
            "{}",
            refused.message
        );
        assert!(!folder.exists());
        assert_eq!(disks.report(None).entries[0].restores_to, None);

        std::fs::rename(&away, &folder).expect("the disk is back");
        let restored = disks.restore(&on_device, None).expect("restore");
        assert!(restored.restored_to.starts_with(&folder));
    }

    /// The cloud decides what the device of a `pull-only` profile has, so
    /// this device puts no item back, in either place, and deletes
    /// nothing in the cloud.
    #[test]
    fn a_pull_only_profile_restores_nothing_and_empties_the_trash_of_this_device_only() {
        let mut disks = DiskProfiles::new(&["mirror"]);
        let on_device = disks.discarded_on_device("mirror", b"a");
        let in_cloud = disks.discarded("mirror", "2026-12-06/b.txt", b"b");
        disks.set_mode("mirror", SyncMode::PullOnly);

        let report = disks.report(None);
        assert_eq!(report.entries.len(), 2);
        for entry in &report.entries {
            assert_eq!(entry.refusal, Some("trash-pull-only"), "{entry:?}");
            assert_eq!(entry.restores_to, None, "{entry:?}");
        }
        let refused_empty: Vec<_> = report
            .places
            .iter()
            .map(|place| (place.location, place.refusal))
            .collect();
        assert_eq!(
            refused_empty,
            [
                (Location::Device, None),
                (Location::Cloud, Some("trash-pull-only"))
            ]
        );

        for id in [on_device.as_str(), "2026-12-06/b.txt"] {
            let refused = disks.restore(id, None).expect_err("pull-only");
            assert_eq!(refused.code, "trash-pull-only");
            assert!(refused.message.contains("profile mirror is pull-only"));
        }
        assert_eq!(disks.list(None).len(), 2, "a refusal changed the trash");
        assert!(!disks.local("mirror").join("old.txt").exists());
        assert!(!disks.cloud("mirror").join("b.txt").exists());

        // Asked for the cloud folder alone, the empty refuses. Asked for
        // the whole trash, it removes what is on this device.
        let refused = disks
            .to_empty(Some(Location::Cloud))
            .refusal(Some(Location::Cloud))
            .expect("refused");
        assert_eq!(refused.code, "trash-pull-only");
        let whole = disks.to_empty(None);
        assert!(whole.refusal(None).is_none());
        assert_eq!(
            whole
                .passed_over
                .iter()
                .map(|place| (place.profile_id.as_str(), place.location))
                .collect::<Vec<_>>(),
            [("mirror", Location::Cloud)]
        );
        assert_eq!(empty(whole.places).removed, 1);
        assert_eq!(disks.list(Some(Location::Device)), vec![]);
        assert!(in_cloud.is_file(), "the empty reached the cloud folder");
        // Nothing is left that this device may remove.
        assert!(disks.to_empty(None).places.is_empty());
        std::fs::remove_file(&in_cloud).expect("another device empties it");
        assert!(
            disks
                .to_empty(Some(Location::Cloud))
                .refusal(Some(Location::Cloud))
                .is_none(),
            "an empty trash is no refusal"
        );
    }

    /// The mirror would remove a file that came back in the cloud alone,
    /// so it comes back to the folder that the mirror copies from.
    #[test]
    fn an_item_of_the_cloud_folder_of_a_push_only_profile_comes_back_to_the_local_folder() {
        let mut disks = DiskProfiles::new(&["backup"]);
        disks.set_mode("backup", SyncMode::PushOnly);
        let file = disks.discarded("backup", "2026-12-06/docs/a.txt", b"first");
        disks.discarded(
            "backup",
            "2026-12-06/~1765000000000-0/docs/a.txt",
            b"second",
        );
        disks.discarded("backup", "2026-12-06/~1765000000000-1/docs/a.txt", b"third");
        let saved = std::fs::metadata(&file)
            .and_then(|metadata| metadata.modified())
            .expect("a time");
        let docs = disks.local("backup").join("docs");
        for entry in disks.report(None).entries {
            assert_eq!(entry.refusal, None);
            assert_eq!(
                entry.original_path,
                disks.cloud("backup").join("docs/a.txt")
            );
            assert_eq!(entry.restores_to, Some(docs.join("a.txt")));
        }

        for (id, name, bytes) in [
            ("2026-12-06/docs/a.txt", "a.txt", "first"),
            (
                "2026-12-06/~1765000000000-0/docs/a.txt",
                "a~restored-2026-12-06.txt",
                "second",
            ),
            (
                "2026-12-06/~1765000000000-1/docs/a.txt",
                "a~restored-2026-12-06-2.txt",
                "third",
            ),
        ] {
            let restored = disks.restore(id, None).expect("restore");
            assert_eq!(restored.location, Location::Cloud);
            assert_eq!(restored.restores_to, docs.join("a.txt"));
            assert_eq!(restored.restored_to, docs.join(name));
            assert_eq!(
                std::fs::read_to_string(docs.join(name)).expect("restored"),
                bytes
            );
        }
        assert_eq!(
            std::fs::metadata(docs.join("a.txt"))
                .and_then(|metadata| metadata.modified())
                .expect("a time"),
            saved
        );
        assert_eq!(disks.list(None), vec![], "the items stay in the trash");
        assert_eq!(
            std::fs::read_dir(&docs).expect("docs").count(),
            3,
            "a staging copy stays"
        );
        assert!(
            !disks.cloud("backup").join("docs").exists(),
            "the mirror would remove it there"
        );

        // An item of this device was in the local folder, and the mirror
        // sends it from there.
        let id = disks.discarded_on_device("backup", b"a");
        let restored = disks.restore(&id, None).expect("restore");
        assert_eq!(restored.restored_to, disks.local("backup").join("old.txt"));
    }

    #[test]
    fn a_push_only_restore_that_cannot_reach_the_local_folder_keeps_the_item() {
        let mut disks = DiskProfiles::new(&["backup"]);
        disks.set_mode("backup", SyncMode::PushOnly);
        let file = disks.discarded("backup", "2026-12-06/docs/a.txt", b"a");
        let local = disks.local("backup");
        let refused = |disks: &DiskProfiles, code: &str| {
            let refused = disks
                .restore("2026-12-06/docs/a.txt", None)
                .expect_err("refused");
            assert_eq!(refused.code, code, "{}", refused.message);
            assert_eq!(std::fs::read(&file).expect("kept"), b"a");
        };

        std::fs::write(local.join("docs"), b"a file").expect("in the way");
        refused(&disks, codes::REFUSED_BLOCKED);
        std::fs::remove_file(local.join("docs")).expect("free");

        // The folder is away, and then another folder is at its path.
        let aside = disks.temp.path().join("aside");
        std::fs::rename(&local, &aside).expect("away");
        refused(&disks, codes::REFUSED_RESTORE);
        assert!(!local.exists(), "a restore made the local folder");
        std::fs::create_dir(&local).expect("another folder");
        vapor_providers::root_marker::adopt(&local, "testdev", std::time::SystemTime::now())
            .expect("marker");
        refused(&disks, codes::REFUSED_RESTORE);
        assert!(!local.join("docs").exists());

        std::fs::remove_dir_all(&local).expect("it goes");
        std::fs::rename(&aside, &local).expect("back");
        disks
            .restore("2026-12-06/docs/a.txt", None)
            .expect("restore");
        assert_eq!(std::fs::read(local.join("docs/a.txt")).expect("back"), b"a");
    }

    /// A profile that left `vapor.json` has no mode, and nothing mirrors
    /// its folder, until another profile takes it.
    #[test]
    fn an_item_of_a_profile_that_left_goes_back_unless_a_pull_only_profile_has_its_folder() {
        let mut disks = DiskProfiles::new(&["left", "now"]);
        let id = disks.discarded_on_device("left", b"a");
        let folder = disks.local("left");
        disks.config.profiles.remove(0);
        disks.config.profiles[0].local_root = Some(folder.display().to_string());
        disks.set_mode("now", SyncMode::PullOnly);

        let refused = disks.restore(&id, None).expect_err("pull-only");
        assert_eq!(refused.code, "trash-pull-only");
        assert!(refused.message.contains("profile now is pull-only"));
        assert_eq!(
            disks.report(None).entries[0].refusal,
            Some("trash-pull-only")
        );

        disks.set_mode("now", SyncMode::TwoWay);
        let restored = disks.restore(&id, None).expect("restore");
        assert_eq!(restored.restored_to, folder.join("old.txt"));
    }

    /// The daemon syncs nothing with a `vapor.json` that cannot be used,
    /// so no one knows the mode of a profile: this device puts nothing
    /// back and deletes nothing in the cloud, in every mode.
    #[test]
    fn a_vapor_json_that_cannot_be_used_restores_nothing_and_empties_this_device_only() {
        let mut disks = DiskProfiles::new(&["home"]);
        let on_device = disks.discarded_on_device("home", b"a");
        let in_cloud = disks.discarded("home", "2026-12-06/b.txt", b"b");
        disks.modes_known = false;
        let unusable = vapor_shared::constants::config::REFUSAL_UNREADABLE;

        let report = disks.report(None);
        assert_eq!(report.entries.len(), 2);
        for entry in &report.entries {
            assert_eq!(entry.refusal, Some(unusable), "{entry:?}");
            assert_eq!(entry.restores_to, None, "{entry:?}");
        }
        let refused_empty: Vec<_> = report
            .places
            .iter()
            .map(|place| (place.location, place.refusal))
            .collect();
        assert_eq!(
            refused_empty,
            [(Location::Device, None), (Location::Cloud, Some(unusable))]
        );
        for id in [on_device.as_str(), "2026-12-06/b.txt"] {
            let refused = disks.restore(id, None).expect_err("no mode is known");
            assert_eq!(refused.code, unusable, "{}", refused.message);
        }
        assert_eq!(disks.list(None).len(), 2, "a refusal changed the trash");

        let refused = disks
            .to_empty(Some(Location::Cloud))
            .refusal(Some(Location::Cloud))
            .expect("refused");
        assert_eq!(refused.code, unusable);
        let whole = disks.to_empty(None);
        assert_eq!(
            whole
                .passed_over
                .iter()
                .map(|place| (place.location, place.refusal))
                .collect::<Vec<_>>(),
            [(Location::Cloud, unusable)]
        );
        assert_eq!(empty(whole.places).removed, 1);
        assert!(in_cloud.is_file(), "the empty reached the cloud folder");

        disks.modes_known = true;
        disks
            .restore("2026-12-06/b.txt", None)
            .expect("a two-way restore once vapor.json can be used");
    }

    /// A `vapor.json` that does not parse names no profile, so no
    /// cloud folder is found: a restore refuses before it looks.
    #[test]
    fn a_restore_refuses_before_any_search_when_vapor_json_does_not_parse() {
        let mut disks = DiskProfiles::new(&["home"]);
        disks.discarded("home", "2026-12-06/b.txt", b"b");
        disks.config = VaporConfig::default();
        disks.modes_known = false;

        let refused = disks
            .restore("2026-12-06/b.txt", None)
            .expect_err("no mode is known");
        assert_eq!(
            refused.code,
            vapor_shared::constants::config::REFUSAL_UNREADABLE,
            "{}",
            refused.message
        );
    }

    #[test]
    fn an_empty_of_the_cloud_refuses_before_any_search_when_vapor_json_does_not_parse() {
        let mut disks = DiskProfiles::new(&["home"]);
        let in_cloud = disks.discarded("home", "2026-12-06/b.txt", b"b");
        disks.config = VaporConfig::default();
        disks.modes_known = false;

        let to_empty = disks.to_empty(Some(Location::Cloud));
        assert!(to_empty.places.is_empty() && to_empty.passed_over.is_empty());
        let refused = to_empty
            .refusal(Some(Location::Cloud))
            .expect("an empty of the cloud folders refuses");
        assert_eq!(
            refused.code,
            vapor_shared::constants::config::REFUSAL_UNREADABLE
        );
        assert!(in_cloud.is_file());
    }

    /// The trash of this device keeps the real path of a file, and a
    /// profile can move its folder: neither lets an item back into the
    /// folder of a `pull-only` profile.
    #[cfg(unix)]
    #[test]
    fn the_folder_of_a_pull_only_profile_counts_by_its_real_path_and_after_a_move() {
        let mut disks = DiskProfiles::new(&["moved", "now"]);
        let folder = vapor_shared::paths::canonicalize(&disks.local("moved")).expect("real");
        let file = folder.join("old.txt");
        std::fs::write(&file, b"a").expect("seed");
        let disposition = LocalTrash::open("moved", disks.trash_root.join("moved"))
            .discard(&file, "cloud-delete", std::time::SystemTime::now(), &|| {
                true
            })
            .expect("discard");
        let vapor_daemon::trash::Disposition::Managed(id) = disposition else {
            panic!("managed trash expected");
        };
        let link = disks.temp.path().join("link");
        std::os::unix::fs::symlink(&folder, &link).expect("link");
        let elsewhere = disks.temp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("another folder");
        disks.config.profiles[0].local_root = Some(elsewhere.display().to_string());
        disks.config.profiles[1].local_root = Some(link.display().to_string());
        disks.set_mode("now", SyncMode::PullOnly);

        let refused = disks.restore(&id, None).expect_err("pull-only");
        assert_eq!(refused.code, "trash-pull-only", "{}", refused.message);
        assert!(refused.message.contains("profile now is pull-only"));
        assert!(!file.exists());
    }

    /// With no local folder, a file of the cloud folder of a `push-only`
    /// profile has nowhere to go that the mirror keeps.
    #[test]
    fn a_push_only_profile_with_no_local_folder_restores_nothing_of_its_cloud_folder() {
        let mut disks = DiskProfiles::new(&["backup"]);
        disks.set_mode("backup", SyncMode::PushOnly);
        let file = disks.discarded("backup", "2026-12-06/docs/a.txt", b"a");
        disks.config.profiles[0].local_root = Some("not/a/full/path".to_string());

        let report = disks.report(None);
        assert_eq!(report.entries.len(), 1);
        assert_eq!(report.entries[0].refusal, Some(codes::REFUSED_RESTORE));
        assert_eq!(report.entries[0].restores_to, None);
        let refused = disks
            .restore("2026-12-06/docs/a.txt", None)
            .expect_err("no local folder");
        assert_eq!(refused.code, codes::REFUSED_RESTORE);
        assert!(
            refused.message.contains("has no local folder"),
            "{}",
            refused.message
        );
        assert_eq!(std::fs::read(&file).expect("kept"), b"a");
        assert!(!disks.cloud("backup").join("docs/a.txt").exists());
    }

    #[test]
    fn restore_and_empty_json_shapes_are_locked() {
        let restored = RestoreReport {
            profile_id: "default".into(),
            location: Location::Cloud,
            id: "2026-12-06/docs/a.txt".into(),
            restores_to: PathBuf::from("/l/docs/a.txt"),
            restored_to: PathBuf::from("/l/docs/a~restored-2026-12-06.txt"),
        };
        assert_eq!(
            serde_json::to_string(&restored).expect("serialize"),
            r#"{"profileId":"default","location":"cloud","id":"2026-12-06/docs/a.txt","restoresTo":"/l/docs/a.txt","restoredTo":"/l/docs/a~restored-2026-12-06.txt"}"#
        );
        assert_eq!(
            serde_json::to_string(&EmptyReport {
                removed: 3,
                device: 1,
                cloud: 2,
                passed_over: vec![PassedOverPlaceJson {
                    profile_id: "mirror".into(),
                    location: Location::Cloud,
                    refusal: codes::REFUSED_PULL_ONLY,
                    reason: "why".into(),
                }],
            })
            .expect("serialize"),
            r#"{"removed":3,"device":1,"cloud":2,"passedOver":[{"profileId":"mirror","location":"cloud","refusal":"trash-pull-only","reason":"why"}]}"#
        );
    }

    #[test]
    fn json_shape_is_locked() {
        let report = TrashListReport {
            entries: vec![TrashEntryJson {
                profile_id: "default".into(),
                location: Location::Device,
                id: "1700000000000-0001".into(),
                original_path: PathBuf::from("/r/notes.txt"),
                kind: "file".into(),
                reason: "cloud-delete".into(),
                discarded_at_ms: 1_700_000_000_000,
                size_bytes: 12,
                restores_to: Some(PathBuf::from("/r/notes.txt")),
                refusal: None,
                stored_at: Some(PathBuf::from("/t/default/1700000000000-0001/notes.txt")),
                can_open: true,
            }],
            places: vec![TrashPlaceJson {
                profile_id: "default".into(),
                location: Location::Device,
                count: 1,
                size_bytes: 12,
                mark: "9f2c4be07a1d3358".into(),
                refusal: Some(codes::REFUSED_PULL_ONLY),
            }],
            unread: vec![UnreadPlaceJson {
                profile_id: "work".into(),
                location: Location::Cloud,
                path: PathBuf::from("/Volumes/Disk/Vapor"),
                code: UnreadCode::Away,
                reason: "the cloud folder is not there; its disk may not be connected".into(),
            }],
            problems: vec!["`profiles` in vapor.json has a value of the wrong shape".into()],
        };
        let rendered = serde_json::to_string_pretty(&report).expect("serialize");
        assert_eq!(
            rendered,
            r#"{
  "entries": [
    {
      "profileId": "default",
      "location": "device",
      "id": "1700000000000-0001",
      "originalPath": "/r/notes.txt",
      "kind": "file",
      "reason": "cloud-delete",
      "discardedAtMs": 1700000000000,
      "sizeBytes": 12,
      "restoresTo": "/r/notes.txt",
      "refusal": null,
      "storedAt": "/t/default/1700000000000-0001/notes.txt",
      "canOpen": true
    }
  ],
  "places": [
    {
      "profileId": "default",
      "location": "device",
      "count": 1,
      "sizeBytes": 12,
      "mark": "9f2c4be07a1d3358",
      "refusal": "trash-pull-only"
    }
  ],
  "unread": [
    {
      "profileId": "work",
      "location": "cloud",
      "path": "/Volumes/Disk/Vapor",
      "code": "away",
      "reason": "the cloud folder is not there; its disk may not be connected"
    }
  ],
  "problems": [
    "`profiles` in vapor.json has a value of the wrong shape"
  ]
}"#
        );
        assert_eq!(
            serde_json::to_string(&UnreadCode::Unreadable).expect("serialize"),
            r#""unreadable""#
        );
    }

    /// A person opens an item of each place, a program tries to save into the
    /// copy, and a restore brings back what was there.
    #[test]
    fn a_program_that_opened_an_item_changes_nothing_that_a_restore_brings_back() {
        let disks = DiskProfiles::new(&["disk"]);
        let in_the_cloud = "2026-12-06/docs/a.txt";
        disks.discarded("disk", in_the_cloud, b"first");
        let on_device = disks.discarded_on_device("disk", b"device");

        for (id, place, name, bytes) in [
            (
                on_device.as_str(),
                Location::Device,
                "old.txt",
                &b"device"[..],
            ),
            (in_the_cloud, Location::Cloud, "a.txt", &b"first"[..]),
        ] {
            let listed = disks.report(Some(place)).entries.remove(0);
            assert!(listed.can_open);
            let stored = listed.stored_at.expect("a place");
            assert_eq!(std::fs::read(&stored).expect("the item"), bytes);

            let copy = disks.copy(id, None).expect("a copy");
            assert_eq!(copy.file_name(), Some(name.as_ref()));
            assert_eq!(std::fs::read(&copy).expect("the copy"), bytes);
            assert!(std::fs::write(&copy, b"an edit").is_err());

            let restored = disks.restore(id, None).expect("restore").restored_to;
            assert_eq!(std::fs::read(restored).expect("restored"), bytes);
            assert!(!copy.exists(), "the copy goes with its item");
        }
    }

    #[cfg(unix)]
    #[test]
    fn to_clear_the_copies_takes_none_that_a_person_edited_and_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let disks = DiskProfiles::new(&["disk"]);
        let ids = ["2026-12-06/a.txt", "2026-12-06/b.txt"];
        let [first, second] = ids.map(|id| {
            disks.discarded("disk", id, b"text");
            disks.copy(id, None).expect("a copy")
        });
        let clear =
            |id| clear_copies(&disks.config, &disks.copies(), id, &None, None).expect("clear");
        assert!(!clear(Some(ids[0])));
        assert!(!first.exists() && second.exists());

        let rights = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(&second, rights).expect("mode");
        std::fs::write(&second, b"an edit").expect("write");
        assert!(clear(Some(ids[1])) && clear(None));
        assert_eq!(std::fs::read(&second).expect("read"), b"an edit");
    }

    #[test]
    fn a_folder_a_link_and_a_program_get_no_copy_and_say_where_they_are() {
        let disks = DiskProfiles::new(&["disk"]);
        let trash = LocalTrash::open("disk", disks.trash_root.join("disk"));
        let local = disks.local("disk");
        std::fs::create_dir(local.join("photos")).expect("folder");
        std::fs::write(local.join("photos/a.jpg"), b"x").expect("file");
        std::fs::write(local.join("Backup.command"), b"x").expect("file");
        #[cfg(unix)]
        std::os::unix::fs::symlink("photos", local.join("link")).expect("link");
        let names = std::fs::read_dir(&local).expect("list").flatten();
        for name in names.map(|entry| entry.path()) {
            if name.file_name().is_some_and(|name| {
                ["photos", "Backup.command", "link"].contains(&name.to_str().unwrap_or_default())
            }) {
                trash
                    .discard(&name, "cloud-delete", std::time::SystemTime::now(), &|| {
                        true
                    })
                    .expect("discard");
            }
        }
        let entries = disks.report(None).entries;
        assert_eq!(entries.len(), if cfg!(unix) { 3 } else { 2 });
        for entry in entries {
            let stored = entry.stored_at.expect("a place");
            assert!(!entry.can_open, "{}", stored.display());
            let refusal = disks.copy(&entry.id, None).expect_err("no copy");
            assert_eq!(refusal.code, codes::REFUSED_KIND);
            assert!(refusal.message.contains(&stored.display().to_string()));
        }
        assert!(!disks.temp.path().join("trash-copies").exists());
    }

    #[test]
    fn a_copy_of_an_item_that_is_gone_or_in_two_places_is_refused() {
        let disks = DiskProfiles::new(&["one", "two"]);
        let id = "2026-12-06/a.txt";
        disks.discarded("one", id, b"1");
        disks.discarded("two", id, b"2");
        let code = |id: &str| disks.copy(id, None).expect_err("refused").code;
        assert_eq!(code(id), codes::REFUSED_COPY);
        assert_eq!(code("2026-12-06/b.txt"), codes::REFUSED_GONE);
        assert_eq!(code("1-0000"), codes::REFUSED_GONE);
    }

    #[test]
    fn the_shape_and_the_codes_of_a_refusal_are_locked() {
        let refusal = Refusal {
            code: codes::REFUSED_CHANGED,
            message: "why".into(),
        };
        assert_eq!(
            serde_json::to_string(&refusal).expect("serialize"),
            r#"{"code":"trash-changed","message":"why"}"#
        );
        assert_eq!(
            [
                codes::REFUSED_IN_USE,
                codes::REFUSED_GONE,
                codes::REFUSED_BLOCKED,
                codes::REFUSED_RESTORE,
                codes::REFUSED_PULL_ONLY,
                codes::REFUSED_NO_ROOM,
                codes::REFUSED_KIND,
                codes::REFUSED_COPY,
            ],
            [
                "trash-in-use",
                "trash-gone",
                "trash-blocked",
                "trash-restore-failed",
                "trash-pull-only",
                "trash-no-room",
                "trash-not-a-document",
                "trash-copy-failed",
            ]
        );
    }

    #[test]
    fn text_rendering_names_the_restore_command_the_place_and_sizes() {
        let report = TrashListReport {
            entries: vec![
                TrashEntryJson {
                    profile_id: "default".into(),
                    location: Location::Device,
                    id: "1-0001".into(),
                    original_path: PathBuf::from("/r/big.bin"),
                    kind: "file".into(),
                    reason: "mirror-delete".into(),
                    discarded_at_ms: 1,
                    size_bytes: 3 * 1024 * 1024,
                    restores_to: Some(PathBuf::from("/r/big.bin")),
                    refusal: None,
                    stored_at: None,
                    can_open: false,
                },
                TrashEntryJson {
                    profile_id: "disk".into(),
                    location: Location::Cloud,
                    id: "2026-12-06/a.txt".into(),
                    original_path: PathBuf::from("/c/a.txt"),
                    kind: "file".into(),
                    reason: String::new(),
                    discarded_at_ms: 0,
                    size_bytes: 1,
                    restores_to: None,
                    refusal: Some(codes::REFUSED_PULL_ONLY),
                    stored_at: None,
                    can_open: false,
                },
            ],
            ..TrashListReport::default()
        };
        let rendered = render_list(&report);
        assert!(rendered.contains("3.0 MiB"), "{rendered}");
        assert!(
            rendered.contains(
                "2026-12-06/a.txt [disk, cloud folder] file /c/a.txt (1 B), no restore: pull-only"
            ),
            "{rendered}"
        );
        let mut report = report;
        report.entries[1].refusal = Some(vapor_shared::constants::config::REFUSAL_UNREADABLE);
        assert!(
            render_list(&report).contains("no restore: vapor.json cannot be used"),
            "a refusal that is not pull-only says so"
        );
        report.entries[1].refusal = Some(codes::REFUSED_PULL_ONLY);
        assert!(
            rendered.contains("(mirror-delete, 3.0 MiB)\n"),
            "{rendered}"
        );
        assert!(rendered.contains("vapor trash restore <id>"));
        // No command to give when none of the items goes back.
        report.entries.remove(0);
        assert!(render_list(&report).ends_with("\n1 item(s)."));
        assert_eq!(
            render_list(&TrashListReport::default()),
            "The trash is empty."
        );

        // A place that was not read can hold items.
        let away = UnreadPlaceJson {
            profile_id: "disk".into(),
            location: Location::Cloud,
            path: PathBuf::from("/Volumes/Disk/Vapor"),
            code: UnreadCode::Away,
            reason: "the cloud folder is not there; its disk may not be connected".into(),
        };
        assert_eq!(
            render_list(&TrashListReport {
                unread: vec![away],
                ..TrashListReport::default()
            }),
            "No item in the places that were read.\n\
             Not read: [disk, cloud folder] /Volumes/Disk/Vapor: the cloud folder is not there; \
             its disk may not be connected"
        );
        assert_eq!(
            render_list(&TrashListReport {
                problems: vec!["vapor.json cannot be read: it is cut off".into()],
                ..TrashListReport::default()
            }),
            "No item in the places that were read.\n\
             problem: vapor.json cannot be read: it is cut off"
        );
    }
}
