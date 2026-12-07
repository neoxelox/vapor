//! `vapor trash list|restore|empty`: what Vapor removed and keeps, in
//! two places. The trash of this device is under
//! `vapor_dir/trash/<profile>/`, and on the volume of a local folder
//! when that is another volume. The CLI reads and moves its files with
//! or without a running daemon. The trash that Vapor keeps in a cloud
//! folder on a disk is the other place. For a profile that the daemon
//! runs, a restore and an empty there go through the daemon, so no
//! deletion of the daemon is between the move of a file and the note
//! of its place. For any other profile, they work from the records that
//! the profile stored. A restored file lands in its folder and syncs
//! like any other write. Every trash on disk is in reach: the one of a
//! profile that is disabled, and on this device the one of a profile
//! that left `vapor.json`, hold the user's files as much as the others.
//! Design: `docs/architecture/data-flow.md` §Remote to local.

use std::path::{Path, PathBuf};

use serde::Serialize;
use vapor_daemon::profiles::resolve_profiles;
use vapor_daemon::root_identity::StoredCloudRoot;
use vapor_daemon::singleton::{SingletonLock, SingletonLockError};
use vapor_daemon::trash::{LocalTrash, TrashEntry};
use vapor_ipc::{ClientError, CloudTrashRequest, CloudTrashResponse, ErrorBody};
use vapor_providers::filesystem::{CloudTrashEntry, ListedCloudTrash, StoredCloudTrash};
use vapor_shared::config::VaporConfig;

use super::ipc::IpcCliError;

/// Where a trash entry is.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Location {
    /// The trash of this device.
    Device,
    /// The trash that Vapor keeps in a cloud folder on a disk.
    Cloud,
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
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashListReport {
    pub entries: Vec<TrashEntryJson>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreReport {
    pub profile_id: String,
    pub location: Location,
    pub id: String,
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
}

/// What `vapor trash` asks of the daemon for the trash of a cloud
/// folder.
pub trait TrashDaemon {
    /// Runs `request` on the trash of the cloud folder of `profile` in
    /// the daemon.
    fn call(
        &mut self,
        profile: &str,
        request: CloudTrashRequest,
    ) -> Result<CloudTrashResponse, IpcCliError>;

    /// Takes the lock that a daemon holds on its runtime directory for
    /// its whole life, and holds it until the answer drops. `Err` says
    /// that a daemon holds it, or why it cannot be taken.
    fn hold_the_runtime_directory(&mut self) -> Result<Box<dyn std::any::Any>, String>;
}

/// The daemon of this runtime directory.
pub struct Daemon;

impl TrashDaemon for Daemon {
    fn call(
        &mut self,
        profile: &str,
        request: CloudTrashRequest,
    ) -> Result<CloudTrashResponse, IpcCliError> {
        super::ipc::cloud_trash(profile, request)
    }

    fn hold_the_runtime_directory(&mut self) -> Result<Box<dyn std::any::Any>, String> {
        held_or_refused(SingletonLock::acquire_for_current_vapor_dir())
    }
}

/// The lock that `taken` took, or why `vapor trash` acts on no file.
fn held_or_refused(
    taken: Result<SingletonLock, SingletonLockError>,
) -> Result<Box<dyn std::any::Any>, String> {
    match taken {
        Ok(lock) => Ok(Box::new(lock)),
        Err(SingletonLockError::AlreadyRunning(_)) => Err(
            "a daemon that does not answer, or another vapor command, holds the runtime \
             directory: try again in a moment"
                .to_string(),
        ),
        Err(error) => Err(format!("cannot tell whether a daemon runs: {error}")),
    }
}

/// A closure in a test answers for the daemon and holds nothing.
#[cfg(test)]
impl<F> TrashDaemon for F
where
    F: FnMut(&str, CloudTrashRequest) -> Result<CloudTrashResponse, IpcCliError>,
{
    fn call(
        &mut self,
        profile: &str,
        request: CloudTrashRequest,
    ) -> Result<CloudTrashResponse, IpcCliError> {
        self(profile, request)
    }

    fn hold_the_runtime_directory(&mut self) -> Result<Box<dyn std::any::Any>, String> {
        Ok(Box::new(()))
    }
}

fn to_json(entry: TrashEntry) -> TrashEntryJson {
    TrashEntryJson {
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

/// The trash of the cloud folder of one profile whose cloud folder is
/// on a disk.
pub struct CloudTrashOf {
    pub profile_id: String,
    /// The cloud folder as `vapor.json` names it.
    pub cloud_root: PathBuf,
    /// The state database of the profile, which holds its records.
    database: PathBuf,
    trash: StoredCloudTrash,
}

impl CloudTrashOf {
    fn entries(&self) -> Vec<CloudTrashEntry> {
        self.trash.entries()
    }

    fn to_json(&self, entry: CloudTrashEntry) -> TrashEntryJson {
        TrashEntryJson {
            profile_id: self.profile_id.clone(),
            location: Location::Cloud,
            id: entry.id,
            original_path: self.cloud_root.join(entry.original_path.as_str()),
            kind: "file".to_string(),
            reason: String::new(),
            discarded_at_ms: entry.discarded_at_ms,
            size_bytes: entry.size_bytes,
        }
    }

    /// Runs `request` through the daemon when it holds the profile, and
    /// with `direct` when no daemon holds it. The direct way lists the
    /// trash before it asks, and reads the records of the profile after
    /// the answer. A file in the list was in the trash before the ask:
    /// the runtime that moved it there still ran or still ended at the
    /// ask, and then the daemon holds the profile; or it had ended, and
    /// its records were stored before they are read here. A file that
    /// came after the list is not acted on.
    ///
    /// With no daemon on the socket, a daemon can still run with no IPC
    /// server, or still stop: the records are read from the state
    /// database of the profile while the lock of the runtime directory
    /// is held, which a daemon holds for its whole life. The hold covers
    /// that read only. The trash on the disk of the cloud folder is read
    /// after it, so a disk that does not answer keeps no daemon from
    /// its start. A daemon that starts meanwhile fails for a moment
    /// only, and moves only files that come after the list.
    fn act<T>(
        &self,
        request: CloudTrashRequest,
        daemon: &mut dyn TrashDaemon,
        direct: impl FnOnce(&StoredCloudTrash) -> Result<T, String>,
        from_daemon: impl FnOnce(CloudTrashResponse) -> T,
    ) -> Result<T, String> {
        let listed = self.list_again()?;
        match daemon.call(&self.profile_id, request) {
            Ok(answer) if answer.held && answer.error.is_empty() => Ok(from_daemon(answer)),
            Ok(answer) if answer.held => Err(answer.error),
            Ok(_) => direct(&self.with_records(listed, self.stored())?),
            Err(IpcCliError::DaemonNotRunning) => {
                let hold = daemon.hold_the_runtime_directory()?;
                let stored = self.stored();
                drop(hold);
                direct(&self.with_records(listed, stored)?)
            }
            Err(IpcCliError::Client(ClientError::Server(ErrorBody::MethodNotFound(_)))) => Err(
                "the daemon that runs is older than this vapor and cannot act on the trash of a \
                 cloud folder: restart it with `vapor service restart`, then try again"
                    .to_string(),
            ),
            Err(error) => Err(error.to_string()),
        }
    }

    fn list_again(&self) -> Result<ListedCloudTrash, String> {
        vapor_daemon::root_identity::stored_cloud_root(&self.database)
            .and_then(|stored| ListedCloudTrash::list(&self.cloud_root, &stored.identity))
            .ok_or_else(|| self.not_the_adopted_folder())
    }

    /// The adopted cloud root and the records that the state database of
    /// the profile holds. It reads this device's runtime directory only.
    fn stored(&self) -> Option<StoredCloudRoot> {
        vapor_daemon::root_identity::stored_cloud_root(&self.database)
    }

    fn with_records(
        &self,
        listed: ListedCloudTrash,
        stored: Option<StoredCloudRoot>,
    ) -> Result<StoredCloudTrash, String> {
        stored
            .and_then(|stored| listed.with_records(&stored.identity, &stored.follow_ups))
            .ok_or_else(|| self.not_the_adopted_folder())
    }

    fn not_the_adopted_folder(&self) -> String {
        format!(
            "the cloud folder {} is not the one that profile {} adopted, or cannot be read",
            self.cloud_root.display(),
            self.profile_id
        )
    }
}

/// The trash of `cloud_root` with the records of the state database
/// `database`, when the folder is the cloud root that the profile
/// adopted.
fn open_cloud_trash(database: &Path, cloud_root: &Path) -> Option<StoredCloudTrash> {
    let stored = vapor_daemon::root_identity::stored_cloud_root(database)?;
    StoredCloudTrash::open(cloud_root, &stored.identity, &stored.follow_ups)
}

/// The trash of the cloud folder of each profile of `vapor.json` whose
/// cloud folder is on a disk, enabled or not, or of `profile` alone. A
/// profile that never adopted its cloud folder put nothing in a trash,
/// and a folder that is not the one it adopted is not its trash: such
/// a profile has none here.
fn cloud_trashes(
    config: &VaporConfig,
    state_directory: &Path,
    profile: Option<&str>,
) -> Vec<CloudTrashOf> {
    vapor_daemon::profiles::cloud_folders_on_a_disk(&resolve_profiles(config))
        .into_iter()
        .filter(|(id, _)| profile.is_none_or(|profile| profile == id))
        .filter_map(|(profile_id, cloud_root)| {
            let database =
                vapor_shared::runtime_paths::profile_database_path_in(state_directory, &profile_id);
            let trash = open_cloud_trash(&database, &cloud_root)?;
            Some(CloudTrashOf {
                profile_id,
                cloud_root,
                database,
                trash,
            })
        })
        .collect()
}

/// Every profile that can hold a trash on this device: the profiles of
/// `vapor.json`, enabled or not, and every profile directory under
/// `trash_root`, which is what a removed profile leaves.
fn trash_profile_ids(config: &VaporConfig, trash_root: &Path) -> Vec<String> {
    let mut ids: Vec<String> = resolve_profiles(config)
        .into_iter()
        .map(|profile| profile.id)
        .collect();
    let on_disk = std::fs::read_dir(trash_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|name| vapor_daemon::profiles::is_valid_profile_id(name));
    for id in on_disk {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// The profile's trash on this device, home location plus the sync
/// root's volume when that is another volume.
fn open(config: &VaporConfig, trash_root: &Path, profile_id: &str) -> LocalTrash {
    let sync_root = resolve_profiles(config)
        .into_iter()
        .find(|profile| profile.id == profile_id)
        .and_then(|profile| profile.scope.local_root);
    LocalTrash::open(profile_id, trash_root.join(profile_id)).with_sync_root(sync_root)
}

/// Every entry of every profile in `location`, or in both places,
/// newest first.
pub fn list_trash(
    config: &VaporConfig,
    trash_root: &Path,
    state_directory: &Path,
    location: Option<Location>,
) -> TrashListReport {
    let mut entries: Vec<TrashEntryJson> = Vec::new();
    if location != Some(Location::Cloud) {
        entries.extend(
            trash_profile_ids(config, trash_root)
                .iter()
                .flat_map(|profile_id| open(config, trash_root, profile_id).list())
                .map(to_json),
        );
    }
    if location != Some(Location::Device) {
        for cloud in cloud_trashes(config, state_directory, None) {
            entries.extend(
                cloud
                    .entries()
                    .into_iter()
                    .map(|entry| cloud.to_json(entry)),
            );
        }
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.discarded_at_ms));
    TrashListReport { entries }
}

/// Puts one entry back. `profile` says which one when more than one
/// profile holds the id, and `location` limits the search to one place.
#[allow(clippy::too_many_arguments)]
pub fn restore(
    config: &VaporConfig,
    trash_root: &Path,
    state_directory: &Path,
    id: &str,
    profile: Option<&str>,
    location: Option<Location>,
    daemon: &mut dyn TrashDaemon,
) -> Result<RestoreReport, String> {
    let mut on_device: Vec<String> = Vec::new();
    if location != Some(Location::Cloud) {
        on_device = trash_profile_ids(config, trash_root)
            .into_iter()
            .filter(|profile_id| profile.is_none_or(|profile| profile == profile_id))
            .filter(|profile_id| open(config, trash_root, profile_id).entry(id).is_some())
            .collect();
    }
    let mut in_cloud: Vec<CloudTrashOf> = Vec::new();
    if location != Some(Location::Device) {
        in_cloud = cloud_trashes(config, state_directory, profile)
            .into_iter()
            .filter(|cloud| cloud.entries().iter().any(|entry| entry.id == id))
            .collect();
    }
    if on_device.len() + in_cloud.len() > 1 {
        let mut holders: Vec<String> = on_device
            .iter()
            .map(|profile_id| format!("{profile_id} on this device"))
            .collect();
        holders.extend(
            in_cloud
                .iter()
                .map(|cloud| format!("{} in the cloud folder", cloud.profile_id)),
        );
        let narrow = if on_device.is_empty() || in_cloud.is_empty() {
            "--profile"
        } else {
            "--profile or --location"
        };
        return Err(format!(
            "trash entry {id} exists in several places ({}); pass {narrow}",
            holders.join(", ")
        ));
    }
    if let Some(profile_id) = on_device.first() {
        let restored_to = open(config, trash_root, profile_id)
            .restore(id)
            .map_err(|error| format!("cannot restore trash entry {id}: {error}"))?;
        return Ok(RestoreReport {
            profile_id: profile_id.clone(),
            location: Location::Device,
            id: id.to_string(),
            restored_to,
        });
    }
    let Some(cloud) = in_cloud.first() else {
        return Err(format!("no trash holds entry {id}"));
    };
    let restore = CloudTrashRequest::Restore { id: id.to_string() };
    let restored_to = cloud
        .act(
            restore,
            daemon,
            |trash| {
                trash
                    .restore(id)
                    .map(|path| path.as_str().to_string())
                    .map_err(|error| error.message)
            },
            |answer| answer.restored_to,
        )
        .map_err(|error| format!("cannot restore trash entry {id}: {error}"))?;
    Ok(RestoreReport {
        profile_id: cloud.profile_id.clone(),
        location: Location::Cloud,
        id: id.to_string(),
        restored_to: cloud.cloud_root.join(restored_to),
    })
}

/// One place that `empty` removes from, with what it holds now.
pub struct EmptyPlace {
    pub location: Location,
    pub count: usize,
    pub size_bytes: u64,
    /// The profiles whose trash on this device the place is.
    profiles: Vec<String>,
    cloud: Option<CloudTrashOf>,
}

impl EmptyPlace {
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
            self.count,
            vapor_shared::size_text(self.size_bytes)
        )
    }
}

/// What `empty` would remove, place by place: the trash of this device
/// first, then the trash of each cloud folder on a disk. A place that
/// holds nothing is left out.
pub fn empty_places(
    config: &VaporConfig,
    trash_root: &Path,
    state_directory: &Path,
    profile: Option<&str>,
    location: Option<Location>,
) -> Vec<EmptyPlace> {
    let mut places = Vec::new();
    if location != Some(Location::Cloud) {
        let profiles = match profile {
            Some(profile) => vec![profile.to_string()],
            None => trash_profile_ids(config, trash_root),
        };
        let entries: Vec<TrashEntry> = profiles
            .iter()
            .flat_map(|profile_id| open(config, trash_root, profile_id).list())
            .collect();
        places.push(EmptyPlace {
            location: Location::Device,
            count: entries.len(),
            size_bytes: entries.iter().map(|entry| entry.size_bytes).sum(),
            profiles,
            cloud: None,
        });
    }
    if location != Some(Location::Device) {
        for cloud in cloud_trashes(config, state_directory, profile) {
            let entries = cloud.entries();
            places.push(EmptyPlace {
                location: Location::Cloud,
                count: entries.len(),
                size_bytes: entries.iter().map(|entry| entry.size_bytes).sum(),
                profiles: Vec::new(),
                cloud: Some(cloud),
            });
        }
    }
    places.retain(|place| place.count > 0);
    places
}

/// Removes everything in `places`, for good. The caller has the user's
/// confirmation for each. A place that fails does not stop the others.
pub fn empty(
    config: &VaporConfig,
    trash_root: &Path,
    places: Vec<EmptyPlace>,
    daemon: &mut dyn TrashDaemon,
) -> Result<EmptyReport, String> {
    let mut report = EmptyReport::default();
    let mut failures = Vec::new();
    for place in places {
        match &place.cloud {
            None => {
                report.device += place
                    .profiles
                    .iter()
                    .map(|profile_id| open(config, trash_root, profile_id).empty())
                    .sum::<usize>();
            }
            Some(cloud) => match cloud.act(
                CloudTrashRequest::Empty,
                daemon,
                |trash| Ok(trash.empty()),
                |answer| usize::try_from(answer.removed).unwrap_or(usize::MAX),
            ) {
                Ok(removed) => report.cloud += removed,
                Err(error) => failures.push(format!(
                    "cannot empty the trash of the cloud folder {}: {error}",
                    cloud.cloud_root.display()
                )),
            },
        }
    }
    report.removed = report.device + report.cloud;
    if failures.is_empty() {
        return Ok(report);
    }
    if report.removed > 0 {
        failures.push(format!(
            "{} item(s) were removed from the other places",
            report.removed
        ));
    }
    Err(failures.join("; "))
}

pub fn render_list(report: &TrashListReport) -> String {
    if report.entries.is_empty() {
        return "The trash is empty.".to_string();
    }
    let mut lines = Vec::new();
    for entry in &report.entries {
        lines.push(match entry.location {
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
        });
    }
    lines.push(format!(
        "{} item(s). Restore one with: vapor trash restore <id>",
        report.entries.len()
    ));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_shared::config::ProfileConfig;

    fn no_daemon(_: &str, _: CloudTrashRequest) -> Result<CloudTrashResponse, IpcCliError> {
        Err(IpcCliError::DaemonNotRunning)
    }

    /// Profiles whose cloud folders are on a disk, each with a state
    /// that adopted its cloud folder.
    struct DiskProfiles {
        temp: tempfile::TempDir,
        trash_root: PathBuf,
        state: PathBuf,
        config: VaporConfig,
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
            Self {
                temp,
                trash_root,
                state,
                config: VaporConfig {
                    profiles,
                    ..VaporConfig::default()
                },
            }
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

        fn list(&self, location: Option<Location>) -> Vec<(Location, String)> {
            list_trash(&self.config, &self.trash_root, &self.state, location)
                .entries
                .into_iter()
                .map(|entry| (entry.location, entry.id))
                .collect()
        }

        fn restore(
            &self,
            id: &str,
            profile: Option<&str>,
            daemon: &mut dyn TrashDaemon,
        ) -> Result<RestoreReport, String> {
            restore(
                &self.config,
                &self.trash_root,
                &self.state,
                id,
                profile,
                None,
                daemon,
            )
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

        let listed = list_trash(&config, &trash_root, &state, None);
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
            &trash_root,
            &state,
            &ids[2],
            None,
            None,
            &mut no_daemon,
        )
        .expect("restore");
        assert_eq!(restored.profile_id, "gone");
        assert_eq!(restored.location, Location::Device);
        assert!(root.join("gone.txt").is_file());

        let places = empty_places(&config, &trash_root, &state, None, None);
        assert_eq!(places.len(), 1);
        assert_eq!((places[0].count, places[0].size_bytes), (2, 18));
        assert!(
            places[0]
                .question()
                .starts_with("Delete 2 item(s) (18 B) from the trash of this device for good?"),
            "{}",
            places[0].question()
        );
        let report = empty(&config, &trash_root, places, &mut no_daemon).expect("empty");
        assert_eq!((report.removed, report.device, report.cloud), (2, 2, 0));
        assert!(
            list_trash(&config, &trash_root, &state, None)
                .entries
                .is_empty()
        );
    }

    #[test]
    fn the_trash_of_a_cloud_folder_on_a_disk_is_listed_restored_and_emptied_with_no_daemon() {
        let disks = DiskProfiles::new(&["disk"]);
        let cloud = disks.cloud("disk");
        disks.discarded("disk", "2026-12-06/docs/a.txt", b"first");
        disks.discarded("disk", "2026-12-05/b.txt", b"bb");
        let on_device = disks.discarded_on_device("disk", b"device");

        let listed = list_trash(&disks.config, &disks.trash_root, &disks.state, None);
        assert_eq!(listed.entries.len(), 3);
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
            .restore("2026-12-06/docs/a.txt", None, &mut no_daemon)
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
        let places = empty_places(&disks.config, &disks.trash_root, &disks.state, None, None);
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
        let report =
            empty(&disks.config, &disks.trash_root, cloud_only, &mut no_daemon).expect("empty");
        assert_eq!((report.removed, report.device, report.cloud), (1, 0, 1));
        assert_eq!(disks.list(None).len(), 1);
        assert_eq!(disks.list(Some(Location::Device)).len(), 1);
    }

    #[test]
    fn a_profile_that_the_daemon_runs_restores_and_empties_through_the_daemon() {
        let disks = DiskProfiles::new(&["disk"]);
        let in_trash = disks.discarded("disk", "2026-12-06/a.txt", b"a");
        let mut asked = Vec::new();
        let mut daemon = |profile: &str,
                          request: CloudTrashRequest|
         -> Result<CloudTrashResponse, IpcCliError> {
            asked.push((profile.to_string(), request));
            Ok(CloudTrashResponse {
                schema_version: 1,
                held: true,
                restored_to: "a~restored-2026-12-07.txt".to_string(),
                removed: 4,
                error: String::new(),
            })
        };
        let restored = disks
            .restore("2026-12-06/a.txt", None, &mut daemon)
            .expect("restore");
        assert_eq!(
            restored.restored_to,
            disks.cloud("disk").join("a~restored-2026-12-07.txt")
        );
        let places = empty_places(&disks.config, &disks.trash_root, &disks.state, None, None);
        let report = empty(&disks.config, &disks.trash_root, places, &mut daemon).expect("empty");
        assert_eq!((report.removed, report.cloud), (4, 4));
        // The daemon did the work: the command moved no file itself.
        assert!(in_trash.is_file());
        assert_eq!(
            asked,
            vec![
                (
                    "disk".to_string(),
                    CloudTrashRequest::Restore {
                        id: "2026-12-06/a.txt".to_string()
                    }
                ),
                ("disk".to_string(), CloudTrashRequest::Empty),
            ]
        );
    }

    #[test]
    fn a_daemon_that_fails_is_said_and_only_a_daemon_that_does_not_hold_the_profile_lets_the_command_act()
     {
        let disks = DiskProfiles::new(&["disk"]);
        let in_trash = disks.discarded("disk", "2026-12-06/a.txt", b"a");
        let id = "2026-12-06/a.txt";
        let answer = |held: bool, error: &str| {
            let error = error.to_string();
            move |_: &str, _: CloudTrashRequest| -> Result<CloudTrashResponse, IpcCliError> {
                Ok(CloudTrashResponse {
                    schema_version: 1,
                    held,
                    restored_to: String::new(),
                    removed: 0,
                    error: error.clone(),
                })
            }
        };

        let failed = disks
            .restore(id, None, &mut answer(true, "the cloud folder is not there"))
            .expect_err("the daemon failed");
        assert!(failed.contains("the cloud folder is not there"), "{failed}");
        let older = disks
            .restore(id, None, &mut |_: &str,
                                     _: CloudTrashRequest|
             -> Result<
                CloudTrashResponse,
                IpcCliError,
            > {
                Err(IpcCliError::Client(ClientError::Server(
                    ErrorBody::MethodNotFound("CloudTrash".to_string()),
                )))
            })
            .expect_err("an older daemon");
        assert!(older.contains("vapor service restart"), "{older}");
        disks
            .restore(id, None, &mut |_: &str,
                                     _: CloudTrashRequest|
             -> Result<
                CloudTrashResponse,
                IpcCliError,
            > {
                Err(IpcCliError::DaemonUnresponsive)
            })
            .expect_err("a daemon that does not answer");
        let ended = disks
            .restore(id, None, &mut |_: &str,
                                     _: CloudTrashRequest|
             -> Result<
                CloudTrashResponse,
                IpcCliError,
            > {
                Err(IpcCliError::ConnectionEnded)
            })
            .expect_err("a daemon that ended the connection");
        assert!(ended.contains("try again"), "{ended}");
        let ending = disks
            .restore(
                id,
                None,
                &mut answer(true, "a runtime of profile disk still ends"),
            )
            .expect_err("a runtime that still ends");
        assert!(ending.contains("still ends"), "{ending}");
        assert!(in_trash.is_file(), "a failure moved the file");

        // A daemon that runs, with no runtime for this profile.
        let restored = disks
            .restore(id, None, &mut answer(false, ""))
            .expect("restore");
        assert_eq!(restored.restored_to, disks.cloud("disk").join("a.txt"));
        assert!(!in_trash.exists());
    }

    /// The direct way lists the trash, asks the daemon, and reads the
    /// records after the answer. A runtime that ended at the ask stored
    /// its records: its file stays. A deletion after the list put a file
    /// in the trash: the direct way does not act on it.
    #[test]
    fn the_direct_way_lists_before_it_asks_and_reads_the_records_after() {
        let disks = DiskProfiles::new(&["disk"]);
        let compared = disks.discarded("disk", "2026-12-06/a.txt", b"a");
        let other = disks.discarded("disk", "2026-12-06/b.txt", b"b");
        let places = empty_places(&disks.config, &disks.trash_root, &disks.state, None, None);
        assert_eq!(places[0].count, 2);

        let root = vapor_shared::paths::canonicalize(&disks.cloud("disk")).expect("cloud");
        let record = serde_json::json!({
            "deletionCheck": {
                "root": root.to_string_lossy(),
                "path": "a.txt",
                "place": ".vapor/cloud-trash/2026-12-06/a.txt",
                "size": 1,
                "modifiedS": 0,
                "modifiedNs": 0,
                "keep": true,
                "notedAtMs": 0,
            }
        });
        let database = vapor_shared::runtime_paths::profile_database_path_in(&disks.state, "disk");
        let late = vapor_providers::filesystem::cloud_trash_root(&disks.cloud("disk"))
            .join("2026-12-06/late.txt");
        let mut ended_at_the_ask =
            |_: &str, _: CloudTrashRequest| -> Result<CloudTrashResponse, IpcCliError> {
                // The runtime that took `a.txt` out ended and stored its
                // record; a deletion of another runtime came after the
                // list.
                vapor_daemon::state_db::DurableStateDb::open(&database)
                    .expect("db")
                    .set_state(
                        &format!(
                            "{}op-1",
                            vapor_shared::constants::provider::FOLLOW_UP_STATE_KEY_PREFIX
                        ),
                        &record.to_string(),
                        std::time::SystemTime::now(),
                    )
                    .expect("record");
                std::fs::write(&late, b"late").expect("a late file");
                Err(IpcCliError::DaemonNotRunning)
            };

        let report = empty(
            &disks.config,
            &disks.trash_root,
            places,
            &mut ended_at_the_ask,
        )
        .expect("empty");
        assert_eq!(report.cloud, 1);
        assert!(compared.is_file(), "the file of a compared deletion went");
        assert!(late.is_file(), "a file that came after the list went");
        assert!(!other.exists());
    }

    /// A daemon that is not on the socket, whose runtime directory has
    /// its lock at `lock`. When `late` is set, a daemon starts the
    /// moment that the hold ends, and puts `late` in the trash. When
    /// `linked` is set, the second path gets a link to the first one
    /// at that moment.
    struct NotOnTheSocket {
        lock: PathBuf,
        late: Option<PathBuf>,
        linked: Option<(PathBuf, PathBuf)>,
    }

    struct Hold {
        lock: Option<SingletonLock>,
        late: Option<PathBuf>,
        linked: Option<(PathBuf, PathBuf)>,
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            drop(self.lock.take());
            if let Some(late) = &self.late {
                std::fs::write(late, b"late").expect("a late file");
            }
            if let Some((file, link)) = &self.linked {
                std::fs::create_dir_all(link.parent().expect("a folder")).expect("folder");
                std::fs::hard_link(file, link).expect("a link");
            }
        }
    }

    impl TrashDaemon for NotOnTheSocket {
        fn call(
            &mut self,
            _: &str,
            _: CloudTrashRequest,
        ) -> Result<CloudTrashResponse, IpcCliError> {
            Err(IpcCliError::DaemonNotRunning)
        }

        fn hold_the_runtime_directory(&mut self) -> Result<Box<dyn std::any::Any>, String> {
            match SingletonLock::acquire(&self.lock) {
                Ok(lock) => Ok(Box::new(Hold {
                    lock: Some(lock),
                    late: self.late.clone(),
                    linked: self.linked.clone(),
                })),
                Err(error) => held_or_refused(Err(error)),
            }
        }
    }

    /// A daemon that is not on the socket can still run with no IPC
    /// server, or still stop and store its records: while it holds the
    /// runtime directory, the direct way acts on no file.
    #[test]
    fn the_direct_way_acts_on_no_file_while_a_daemon_holds_the_runtime_directory() {
        let disks = DiskProfiles::new(&["disk"]);
        let file = disks.discarded("disk", "2026-12-06/a.txt", b"a");
        let lock = disks.temp.path().join("vapord.lock");
        let held = SingletonLock::acquire(&lock).expect("a daemon that does not answer");
        let mut daemon = NotOnTheSocket {
            lock: lock.clone(),
            late: None,
            linked: None,
        };

        let refused = disks
            .restore("2026-12-06/a.txt", Some("disk"), &mut daemon)
            .expect_err("held");
        assert!(refused.contains("does not answer"), "{refused}");
        let places = empty_places(&disks.config, &disks.trash_root, &disks.state, None, None);
        let refused =
            empty(&disks.config, &disks.trash_root, places, &mut daemon).expect_err("held");
        assert!(refused.contains("does not answer"), "{refused}");
        assert!(file.is_file());

        drop(held);
        let places = empty_places(&disks.config, &disks.trash_root, &disks.state, None, None);
        let report = empty(&disks.config, &disks.trash_root, places, &mut daemon).expect("empty");
        assert_eq!(report.cloud, 1);
        assert!(!file.exists());
    }

    /// The hold ends before the act. A file that a daemon puts in the
    /// trash after it is not in the list, and stays.
    #[test]
    fn a_file_that_comes_after_the_hold_stays() {
        let disks = DiskProfiles::new(&["disk"]);
        let listed = disks.discarded("disk", "2026-12-06/a.txt", b"a");
        let late = vapor_providers::filesystem::cloud_trash_root(&disks.cloud("disk"))
            .join("2026-12-06/late.txt");
        let mut daemon = NotOnTheSocket {
            lock: disks.temp.path().join("vapord.lock"),
            late: Some(late.clone()),
            linked: None,
        };

        let places = empty_places(&disks.config, &disks.trash_root, &disks.state, None, None);
        let report = empty(&disks.config, &disks.trash_root, places, &mut daemon).expect("empty");

        assert_eq!(report.cloud, 1);
        assert!(!listed.exists());
        assert!(late.is_file(), "a file that came after the hold went");
    }

    /// The hold covers the read of the state database only: the trash
    /// on the disk of the cloud folder is read after it. A record whose
    /// place reaches a listed file by another path from the moment the
    /// hold ends keeps that file.
    #[cfg(unix)]
    #[test]
    fn the_cloud_folder_is_read_after_the_hold() {
        let disks = DiskProfiles::new(&["disk"]);
        let listed = disks.discarded("disk", "2026-12-06/docs/b.txt", b"b");
        let place = vapor_providers::filesystem::cloud_trash_root(&disks.cloud("disk"))
            .join("2026-12-06/link/b.txt");
        let root = vapor_shared::paths::canonicalize(&disks.cloud("disk")).expect("cloud");
        let record = serde_json::json!({
            "deletionCheck": {
                "root": root.to_string_lossy(),
                "path": "link/b.txt",
                "place": ".vapor/cloud-trash/2026-12-06/link/b.txt",
                "size": 1,
                "modifiedS": 0,
                "modifiedNs": 0,
                "keep": true,
                "notedAtMs": 0,
            }
        });
        let database = vapor_shared::runtime_paths::profile_database_path_in(&disks.state, "disk");
        vapor_daemon::state_db::DurableStateDb::open(&database)
            .expect("db")
            .set_state(
                &format!(
                    "{}op-1",
                    vapor_shared::constants::provider::FOLLOW_UP_STATE_KEY_PREFIX
                ),
                &record.to_string(),
                std::time::SystemTime::now(),
            )
            .expect("record");
        let mut daemon = NotOnTheSocket {
            lock: disks.temp.path().join("vapord.lock"),
            late: None,
            linked: Some((listed.clone(), place)),
        };

        let places = empty_places(&disks.config, &disks.trash_root, &disks.state, None, None);
        let report = empty(&disks.config, &disks.trash_root, places, &mut daemon).expect("empty");

        assert_eq!(report.cloud, 0);
        assert!(listed.is_file(), "the place was read under the hold");
    }

    #[test]
    fn an_id_in_the_trash_of_two_cloud_folders_needs_the_profile() {
        let disks = DiskProfiles::new(&["one", "two"]);
        let id = "2026-12-06/a.txt";
        disks.discarded("one", id, b"1");
        disks.discarded("two", id, b"2");

        let both = disks
            .restore(id, None, &mut no_daemon)
            .expect_err("two profiles hold it");
        assert!(
            both.contains("(one in the cloud folder, two in the cloud folder); pass --profile"),
            "{both}"
        );
        assert!(
            restore(
                &disks.config,
                &disks.trash_root,
                &disks.state,
                id,
                None,
                Some(Location::Device),
                &mut no_daemon,
            )
            .expect_err("not on this device")
            .contains("no trash holds entry")
        );
        let restored = disks
            .restore(id, Some("two"), &mut no_daemon)
            .expect("restore");
        assert_eq!(restored.restored_to, disks.cloud("two").join("a.txt"));
        assert_eq!(
            std::fs::read(disks.cloud("two").join("a.txt")).expect("restored"),
            b"2"
        );

        let places = |profile: Option<&str>, location: Option<Location>| {
            empty_places(
                &disks.config,
                &disks.trash_root,
                &disks.state,
                profile,
                location,
            )
            .len()
        };
        assert_eq!(places(None, Some(Location::Cloud)), 1);
        assert_eq!(places(None, Some(Location::Device)), 0);
        assert_eq!(places(Some("one"), None), 1);
        assert_eq!(places(Some("two"), None), 0);
    }

    #[test]
    fn restore_and_empty_json_shapes_are_locked() {
        let restored = RestoreReport {
            profile_id: "default".into(),
            location: Location::Cloud,
            id: "2026-12-06/docs/a.txt".into(),
            restored_to: PathBuf::from("/c/docs/a.txt"),
        };
        assert_eq!(
            serde_json::to_string(&restored).expect("serialize"),
            r#"{"profileId":"default","location":"cloud","id":"2026-12-06/docs/a.txt","restoredTo":"/c/docs/a.txt"}"#
        );
        assert_eq!(
            serde_json::to_string(&EmptyReport {
                removed: 3,
                device: 1,
                cloud: 2,
            })
            .expect("serialize"),
            r#"{"removed":3,"device":1,"cloud":2}"#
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
            }],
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
      "sizeBytes": 12
    }
  ]
}"#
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
                },
            ],
        };
        let rendered = render_list(&report);
        assert!(rendered.contains("3.0 MiB"), "{rendered}");
        assert!(
            rendered.contains("2026-12-06/a.txt [disk, cloud folder] file /c/a.txt (1 B)"),
            "{rendered}"
        );
        assert!(rendered.contains("vapor trash restore <id>"));
        assert_eq!(
            render_list(&TrashListReport { entries: vec![] }),
            "The trash is empty."
        );
    }
}
