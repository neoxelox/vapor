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
//! Design: `docs/architecture/data-flow.md` §Remote to local.

use std::path::{Path, PathBuf};

use serde::Serialize;
use vapor_daemon::profiles::resolve_profiles;
use vapor_daemon::trash::{LocalTrash, TrashEntry};
use vapor_providers::filesystem::{CloudTrashEntry, ListedCloudTrash};
use vapor_shared::config::VaporConfig;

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
    trash: ListedCloudTrash,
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
}

/// The trash of `cloud_root`, when the folder is the cloud root that
/// the profile of the state database `database` adopted. It reads this
/// device's runtime directory only.
fn open_cloud_trash(database: &Path, cloud_root: &Path) -> Option<ListedCloudTrash> {
    let identity = vapor_daemon::root_identity::stored_cloud_identity(database)?;
    ListedCloudTrash::list(cloud_root, &identity)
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
                trash,
            })
        })
        .collect()
}

/// The trash of this device, one for each profile folder: at home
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
) -> Vec<(String, LocalTrash)> {
    let profiles = resolve_profiles(config);
    let local_roots: Vec<PathBuf> = profiles
        .iter()
        .filter_map(|profile| profile.scope.local_root.clone())
        .collect();
    let mut folders =
        vapor_daemon::trash::profile_trash_folders(trash_root, &local_roots, device_id);
    for profile in &profiles {
        let home = trash_root.join(&profile.id);
        if home.is_dir() && !folders.iter().any(|(_, folder)| *folder == home) {
            // At home before a volume, as the others are.
            folders.insert(0, (profile.id.clone(), home));
        }
    }
    folders
        .into_iter()
        .map(|(profile_id, folder)| {
            // A restore stays in the local folder that the profile has
            // now, and goes through no link out of it.
            let sync_root = profiles
                .iter()
                .find(|profile| profile.id == profile_id)
                .and_then(|profile| profile.scope.local_root.clone());
            let trash = LocalTrash::open(&profile_id, folder).with_sync_root(sync_root);
            (profile_id, trash)
        })
        .collect()
}

/// Every entry of every profile in `location`, or in both places,
/// newest first.
pub fn list_trash(
    config: &VaporConfig,
    trash_root: &Path,
    device_id: &str,
    state_directory: &Path,
    location: Option<Location>,
) -> TrashListReport {
    let mut entries: Vec<TrashEntryJson> = Vec::new();
    if location != Some(Location::Cloud) {
        entries.extend(
            device_trashes(config, trash_root, device_id)
                .iter()
                .flat_map(|(_, trash)| trash.list())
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
    device_id: &str,
    state_directory: &Path,
    id: &str,
    profile: Option<&str>,
    location: Option<Location>,
) -> Result<RestoreReport, String> {
    let mut on_device: Vec<(String, LocalTrash)> = Vec::new();
    if location != Some(Location::Cloud) {
        for (profile_id, trash) in device_trashes(config, trash_root, device_id) {
            // Two folders of one profile that hold the id: the first
            // one, at home before a volume.
            if profile.is_none_or(|profile| profile == profile_id)
                && trash.entry(id).is_some()
                && !on_device.iter().any(|(held_by, _)| *held_by == profile_id)
            {
                on_device.push((profile_id, trash));
            }
        }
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
            .map(|(profile_id, _)| format!("{profile_id} on this device"))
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
    if let Some((profile_id, trash)) = on_device.first() {
        let restored_to = trash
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
    let restored_to = cloud
        .trash
        .restore(id)
        .map_err(|error| format!("cannot restore trash entry {id}: {}", error.message))?;
    Ok(RestoreReport {
        profile_id: cloud.profile_id.clone(),
        location: Location::Cloud,
        id: id.to_string(),
        restored_to: cloud.cloud_root.join(restored_to.as_str()),
    })
}

/// One place that `empty` removes from, with what it holds now.
pub struct EmptyPlace {
    pub location: Location,
    pub count: usize,
    pub size_bytes: u64,
    /// The folders of the trash of this device that the place is, each
    /// with the entries that it held at the list.
    trashes: Vec<(LocalTrash, Vec<TrashEntry>)>,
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
    device_id: &str,
    state_directory: &Path,
    profile: Option<&str>,
    location: Option<Location>,
) -> Vec<EmptyPlace> {
    let mut places = Vec::new();
    if location != Some(Location::Cloud) {
        let trashes: Vec<(LocalTrash, Vec<TrashEntry>)> =
            device_trashes(config, trash_root, device_id)
                .into_iter()
                .filter(|(profile_id, _)| profile.is_none_or(|profile| profile == profile_id))
                .map(|(_, trash)| {
                    let entries = trash.list();
                    (trash, entries)
                })
                .collect();
        let entries = || trashes.iter().flat_map(|(_, entries)| entries);
        places.push(EmptyPlace {
            location: Location::Device,
            count: entries().count(),
            size_bytes: entries().map(|entry| entry.size_bytes).sum(),
            trashes,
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
                trashes: Vec::new(),
                cloud: Some(cloud),
            });
        }
    }
    places.retain(|place| place.count > 0);
    places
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
                    .map(|(trash, entries)| trash.empty(entries))
                    .sum::<usize>();
            }
            Some(cloud) => report.cloud += cloud.trash.empty(),
        }
    }
    report.removed = report.device + report.cloud;
    report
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

    /// The device id of `vapor.json` in these tests.
    const DEVICE_ID: &str = "this-device";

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
            list_trash(
                &self.config,
                &self.trash_root,
                DEVICE_ID,
                &self.state,
                location,
            )
            .entries
            .into_iter()
            .map(|entry| (entry.location, entry.id))
            .collect()
        }

        fn restore(&self, id: &str, profile: Option<&str>) -> Result<RestoreReport, String> {
            restore(
                &self.config,
                &self.trash_root,
                DEVICE_ID,
                &self.state,
                id,
                profile,
                None,
            )
        }

        fn empty_places(&self) -> Vec<EmptyPlace> {
            empty_places(
                &self.config,
                &self.trash_root,
                DEVICE_ID,
                &self.state,
                None,
                None,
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

        let listed = list_trash(&config, &trash_root, DEVICE_ID, &state, None);
        let mut profiles: Vec<&str> = listed
            .entries
            .iter()
            .map(|entry| entry.profile_id.as_str())
            .collect();
        profiles.sort();
        assert_eq!(profiles, vec!["gone", "paused", "work"]);

        // Restore finds the entry of the removed profile with no flag.
        let restored =
            restore(&config, &trash_root, DEVICE_ID, &state, &ids[2], None, None).expect("restore");
        assert_eq!(restored.profile_id, "gone");
        assert_eq!(restored.location, Location::Device);
        assert!(root.join("gone.txt").is_file());

        let places = empty_places(&config, &trash_root, DEVICE_ID, &state, None, None);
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
            list_trash(&config, &trash_root, DEVICE_ID, &state, None)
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
            &disks.trash_root,
            DEVICE_ID,
            &disks.state,
            None,
        );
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
    fn an_id_in_the_trash_of_two_cloud_folders_needs_the_profile() {
        let disks = DiskProfiles::new(&["one", "two"]);
        let id = "2026-12-06/a.txt";
        disks.discarded("one", id, b"1");
        disks.discarded("two", id, b"2");

        let both = disks.restore(id, None).expect_err("two profiles hold it");
        assert!(
            both.contains("(one in the cloud folder, two in the cloud folder); pass --profile"),
            "{both}"
        );
        assert!(
            restore(
                &disks.config,
                &disks.trash_root,
                DEVICE_ID,
                &disks.state,
                id,
                None,
                Some(Location::Device),
            )
            .expect_err("not on this device")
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
                &disks.trash_root,
                DEVICE_ID,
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
