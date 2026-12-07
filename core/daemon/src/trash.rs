//! The managed trash: where a file goes when Vapor itself removes it
//! from this device, so a wrong deletion can be undone here without
//! the cloud's own trash (which the filesystem provider does not have).
//!
//! Layout: `vapor_dir/trash/<profile>/<entry id>/` holds the payload
//! under its original file name and a `meta.json` next to it with the
//! original path, when and why it was discarded. A sync root on
//! another volume (an external drive) gets a second location on that
//! volume, `<volume root>/.vapor/trash/<profile>/`, with the same
//! layout, so a discard there is a rename on that drive and never a
//! copy onto this one; both locations are listed, restored from, and
//! purged together. Entries older than the retention window are
//! purged by the daemon. With `trash.useSystem` the user's own
//! trash is tried first (the Finder's Trash on macOS) and the managed
//! trash is the fallback, so a discard never silently degrades to an
//! unlink.
//!
//! The trash takes nothing of another volume. A disk mounted inside a
//! folder is not the folder's content: a folder that holds one is not
//! moved, a disk mounted while the folder moves is put back with it,
//! and no removal of the trash (a purge, `vapor trash empty`, a trash
//! that is off) enters a volume other than the one it starts on.
//!
//! Design: `docs/architecture/data-flow.md` §Remote to local.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use vapor_platform::TrashBin;
use vapor_platform::fs_ops;
use vapor_platform::mounts::{self, MountTable, NameRule, NativeMountTable};
use vapor_shared::constants;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrashSettings {
    pub enabled: bool,
    pub retention: Duration,
    pub use_system: bool,
}

impl Default for TrashSettings {
    fn default() -> Self {
        Self {
            enabled: constants::trash::DEFAULT_ENABLED,
            retention: Duration::from_secs(
                u64::from(constants::trash::DEFAULT_RETENTION_DAYS) * 86_400,
            ),
            use_system: constants::trash::DEFAULT_USE_SYSTEM,
        }
    }
}

impl TrashSettings {
    pub fn resolve(config: &vapor_shared::config::VaporConfig) -> Self {
        let configured = &config.trash;
        Self {
            enabled: configured.enabled,
            retention: Duration::from_secs(u64::from(configured.retention_days) * 86_400),
            use_system: configured.use_system,
        }
    }
}

/// Where a discarded item ended up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Disposition {
    /// In the managed trash, under this entry id.
    Managed(String),
    /// In the user's own trash, at this path.
    System(PathBuf),
    /// Unlinked: the trash is disabled.
    Removed,
}

/// The `meta.json` of a managed-trash entry.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrashEntry {
    pub id: String,
    pub profile_id: String,
    pub original_path: PathBuf,
    pub file_name: String,
    /// `file` or `directory`.
    pub kind: String,
    pub reason: String,
    pub discarded_at_ms: u64,
    pub size_bytes: u64,
}

impl TrashEntry {
    pub fn discarded_at(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(self.discarded_at_ms)
    }
}

pub struct LocalTrash {
    profile_id: String,
    /// The home location, under the runtime directory.
    root: PathBuf,
    /// The profile's local sync root, when known: the one place
    /// discards come from, and so the one other volume that may hold
    /// a location of its own.
    sync_root: Option<PathBuf>,
    /// Tests stand in a second location without a second volume.
    #[cfg(test)]
    pinned_volume: Option<PathBuf>,
    /// Tests stand in a trash on another volume: the rename of an item
    /// into an entry answers `CrossesDevices`, as the OS does there.
    #[cfg(test)]
    pub(crate) rename_crosses_devices: bool,
    /// Tests run code between the look at the mounts and the move of
    /// a folder (a disk mounted there), and after the move.
    #[cfg(test)]
    pub(crate) before_move: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    pub(crate) after_move: Option<Arc<dyn Fn() + Send + Sync>>,
    settings: TrashSettings,
    system: Arc<dyn TrashBin>,
    /// The mounts of the host: where a disk is, with no folder read.
    mounts: Arc<dyn MountTable>,
    sequence: AtomicU64,
}

impl std::fmt::Debug for LocalTrash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalTrash")
            .field("profile_id", &self.profile_id)
            .field("root", &self.root)
            .field("sync_root", &self.sync_root)
            .field("settings", &self.settings)
            .finish()
    }
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl LocalTrash {
    pub fn new(
        profile_id: &str,
        root: PathBuf,
        settings: TrashSettings,
        system: Arc<dyn TrashBin>,
    ) -> Self {
        Self {
            profile_id: profile_id.to_string(),
            root,
            sync_root: None,
            #[cfg(test)]
            pinned_volume: None,
            #[cfg(test)]
            rename_crosses_devices: false,
            #[cfg(test)]
            before_move: None,
            #[cfg(test)]
            after_move: None,
            settings,
            system,
            mounts: Arc::new(NativeMountTable::for_current_host()),
            sequence: AtomicU64::new(0),
        }
    }

    /// Another list of mounts than the one of the host.
    #[cfg(test)]
    pub(crate) fn with_mounts(mut self, mounts: Arc<dyn MountTable>) -> Self {
        self.mounts = mounts;
        self
    }

    /// Opens a profile's managed trash for reading and restoring; the
    /// CLI uses this without a daemon.
    pub fn open(profile_id: &str, root: PathBuf) -> Self {
        Self::new(
            profile_id,
            root,
            TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        )
    }

    /// Names the profile's local sync root, which is where every
    /// discard comes from. When that root sits on another volume, the
    /// trash keeps a location there too.
    pub fn with_sync_root(mut self, sync_root: Option<PathBuf>) -> Self {
        self.sync_root = sync_root;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The location on the sync root's volume, when that volume is not
    /// the runtime directory's. `None` while the sync root is absent
    /// (an unplugged drive) or unknown.
    pub fn volume_root(&self) -> Option<PathBuf> {
        #[cfg(test)]
        if self.pinned_volume.is_some() {
            return self.pinned_volume.clone();
        }
        let sync_root = self.sync_root.as_ref()?;
        self.volume_location_for(sync_root)
    }

    fn volume_location_for(&self, path: &Path) -> Option<PathBuf> {
        #[cfg(test)]
        if let Some(pinned) = &self.pinned_volume {
            return Some(pinned.clone());
        }
        volume_trash_folder(path, &self.root).map(|folder| folder.join(&self.profile_id))
    }

    /// Every location that may hold entries: the home one and, when
    /// present, the sync root's volume.
    fn locations(&self) -> Vec<PathBuf> {
        let mut locations = vec![self.root.clone()];
        if let Some(volume) = self.volume_root()
            && volume.is_dir()
        {
            locations.push(volume);
        }
        locations
    }

    /// The location a discard of `path` lands in: the home one when
    /// `path` is on its volume, else the location on `path`'s volume,
    /// created on first use. A volume that refuses the directory (read
    /// only) falls back to the home location, which then costs a copy.
    /// The volume is the one of the sync root when it is known, which
    /// every item that goes is on: a disk mounted at a folder above the
    /// item since it was looked at gets no trash folder.
    fn location_for(&self, path: &Path) -> PathBuf {
        match self.volume_location_for(self.sync_root.as_deref().unwrap_or(path)) {
            Some(volume) => match vapor_shared::runtime_paths::ensure_private_directory(&volume) {
                Ok(()) => volume,
                Err(error) => {
                    crate::logging::warning(
                        "The sync root's volume refused a trash directory; the item is copied to the runtime directory's trash instead",
                        &[
                            ("volume_trash", volume.display().to_string()),
                            ("error", error.to_string()),
                        ],
                    );
                    self.root.clone()
                }
            },
            None => self.root.clone(),
        }
    }

    pub fn settings(&self) -> TrashSettings {
        self.settings
    }

    pub fn configure(&mut self, settings: TrashSettings) {
        self.settings = settings;
    }

    /// This trash with other settings. The daemon shares one trash with
    /// its workers, so a change of the settings makes a new one.
    pub fn with_settings(&self, settings: TrashSettings) -> Self {
        Self {
            profile_id: self.profile_id.clone(),
            root: self.root.clone(),
            sync_root: self.sync_root.clone(),
            #[cfg(test)]
            pinned_volume: self.pinned_volume.clone(),
            #[cfg(test)]
            rename_crosses_devices: self.rename_crosses_devices,
            #[cfg(test)]
            before_move: self.before_move.clone(),
            #[cfg(test)]
            after_move: self.after_move.clone(),
            settings,
            system: self.system.clone(),
            mounts: self.mounts.clone(),
            sequence: AtomicU64::new(self.sequence.load(std::sync::atomic::Ordering::Relaxed)),
        }
    }

    /// Discards `path` (a file or a directory) for `reason`: into the
    /// user's trash when configured and possible, else into the
    /// managed trash, else (trash disabled) by unlinking. The path is
    /// gone from its original place when this returns `Ok`.
    ///
    /// Nothing of another volume goes. An item on another volume than
    /// the sync root, and a folder that a disk is mounted in, fail
    /// with [`fs_ops::OnAnotherVolume`] and stay where they are. Every
    /// step after the look works on the volume of the item as it was
    /// looked at: a disk mounted since at the path, or at a folder
    /// above it, puts an item of the disk at the path, and that item
    /// stays. The mounts are read again after the move: a disk that
    /// was mounted in the folder meanwhile went with it, and the folder
    /// is put back. A path that a link on the way takes out of the sync
    /// root names no item of the root, and fails with `NotFound`. Runs
    /// on a worker: a folder is walked.
    ///
    /// The sync root can be another folder by the time a worker runs:
    /// a disk that left, and another one mounted at the same path. A
    /// device number does not tell the two apart. `root_is_there` says
    /// whether the root is the folder that the profile adopted. It is
    /// asked before the first look at the item, and again right before
    /// each step that moves or removes by path: the call of the user
    /// trash, the rename into an entry, the removal when the trash is
    /// off, and the removal of the original after a copy. On a no,
    /// nothing moves, and the error is the one of
    /// [`crate::root_identity::not_the_adopted_root`]. The time from a
    /// yes to the system call that follows it stays open: the trash of
    /// the user takes a path, so no open folder can pin the item.
    pub fn discard(
        &self,
        path: &Path,
        reason: &str,
        now: SystemTime,
        root_is_there: &dyn Fn() -> bool,
    ) -> io::Result<Disposition> {
        self.discard_as(path, path, reason, now, true, root_is_there)
    }

    /// [`Self::discard`] for an item that stands at `path` for a moment
    /// only: the entry records it as the item at `recorded`, so a list
    /// shows it under that name and a restore puts it back there. The
    /// trash of the user names an item by the path it has, so such an
    /// item goes to an entry of this trash, also with `useSystem` on:
    /// a Put Back from the trash of the user would make a file whose
    /// name says another version.
    pub fn discard_recorded_as(
        &self,
        path: &Path,
        recorded: &Path,
        reason: &str,
        now: SystemTime,
        root_is_there: &dyn Fn() -> bool,
    ) -> io::Result<Disposition> {
        self.discard_as(path, recorded, reason, now, true, root_is_there)
    }

    /// [`Self::discard`] for the tick thread, which reads no file
    /// content and walks no folder: a folder, and an item that only a
    /// copy can move (the volume of the item refuses a trash folder,
    /// so the item has to go to the runtime directory on another
    /// volume), are not moved, and the error is `CrossesDevices`. The
    /// caller then runs [`Self::discard`] on a worker. The tick thread
    /// looks at the sync root itself, right before this call.
    pub fn discard_without_copy(
        &self,
        path: &Path,
        reason: &str,
        now: SystemTime,
    ) -> io::Result<Disposition> {
        self.discard_as(path, path, reason, now, false, &|| true)
    }

    fn discard_as(
        &self,
        path: &Path,
        recorded: &Path,
        reason: &str,
        now: SystemTime,
        on_worker: bool,
        root_is_there: &dyn Fn() -> bool,
    ) -> io::Result<Disposition> {
        // Before the first look at the item: in another root the item
        // is missing, and "missing" would read as "gone already".
        let still_the_root = || {
            if root_is_there() {
                Ok(())
            } else {
                Err(crate::root_identity::not_the_adopted_root())
            }
        };
        still_the_root()?;
        let metadata = fs::symlink_metadata(path)?;
        if self.leaves_the_root(path)? {
            return Err(through_a_link(path));
        }
        let volume = self.volume_of_the_item(path, &metadata)?;
        if metadata.is_dir() && !on_worker {
            return Err(io::Error::new(
                io::ErrorKind::CrossesDevices,
                "a folder goes to the trash on a worker",
            ));
        }
        // The folder in the spelling of the mounts, read before it
        // moves: after the move its path names nothing. A folder that
        // holds a disk stays whole, also when the trash is off.
        let folder = if metadata.is_dir() {
            Some(self.look_before_the_move(path)?)
        } else {
            None
        };
        if !self.settings.enabled {
            still_the_root()?;
            fs_ops::remove_on_volume(path, &volume)?;
            return Ok(Disposition::Removed);
        }
        let size_bytes = if metadata.is_dir() {
            tree_size(path)
        } else {
            metadata.len()
        };
        if self.settings.use_system && recorded == path {
            self.run_before_move();
            still_the_root()?;
            match self.system.trash(path) {
                Ok(landed) => {
                    return match self.look_after_the_move(path, &volume, folder.as_deref(), &landed)
                    {
                        AfterTheMove::Clear => Ok(Disposition::System(landed)),
                        AfterTheMove::PutBack => Err(fs_ops::on_another_volume(path)),
                        // The trash of the user guards no disk: the
                        // item moves on to an entry of this trash,
                        // whose purge never enters one.
                        AfterTheMove::StaysWithTheDisk => Ok(self.take_from_the_user_trash(
                            path,
                            self.new_entry(
                                path,
                                recorded,
                                metadata.is_dir(),
                                size_bytes,
                                reason,
                                now,
                            ),
                            landed,
                        )),
                    };
                }
                Err(error) => crate::logging::debug(
                    "The user trash refused the item; keeping it in the managed trash",
                    &[
                        ("path", path.display().to_string()),
                        ("error", error.to_string()),
                    ],
                ),
            }
        }
        let (id, entry_dir, destination, _filling) =
            self.new_entry(path, recorded, metadata.is_dir(), size_bytes, reason, now)?;
        self.run_before_move();
        let renamed = still_the_root().and_then(|()| self.rename_into_entry(path, &destination));
        let moved = match renamed {
            Ok(()) => {
                match self.look_after_the_move(path, &volume, folder.as_deref(), &destination) {
                    AfterTheMove::Clear | AfterTheMove::StaysWithTheDisk => Ok(()),
                    AfterTheMove::PutBack => {
                        Err(MoveError::NothingMoved(fs_ops::on_another_volume(path)))
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices && on_worker => self
                .copy_then_remove(
                    path,
                    &destination,
                    &volume,
                    folder.as_deref(),
                    root_is_there,
                ),
            Err(error) => Err(MoveError::NothingMoved(error)),
        };
        match moved {
            Ok(()) => Ok(Disposition::Managed(id)),
            Err(MoveError::NothingMoved(error)) => {
                // The item is whole at its path: the entry describes
                // nothing.
                let _ = fs_ops::remove_on_one_volume(&entry_dir);
                Err(error)
            }
            Err(MoveError::CopiedNotRemoved(error)) => {
                // The entry holds the whole item, and a part of the
                // original may be gone. The entry stays: it is the only
                // complete copy. The discard still failed, so the
                // caller tries again and what is left goes to an entry
                // of its own.
                crate::logging::warning(
                    "Copied an item to the trash but could not remove the original; the copy stays in the trash",
                    &[
                        ("path", path.display().to_string()),
                        ("trash_entry", id),
                        ("error", error.to_string()),
                    ],
                );
                Err(error)
            }
        }
    }

    /// A new entry for the item at `path`, with its metadata in it.
    /// Returns its id, its directory, where the item goes, and the mark
    /// that the entry is filled until the discard returns. The
    /// metadata goes in first: an entry cut off after this step is
    /// listed by nothing and purged like any other, and the reverse
    /// order would leave an item that nothing names.
    fn new_entry(
        &self,
        path: &Path,
        recorded: &Path,
        is_dir: bool,
        size_bytes: u64,
        reason: &str,
        now: SystemTime,
    ) -> io::Result<(String, PathBuf, PathBuf, Filling)> {
        let file_name = recorded
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "item".to_string());
        let (id, entry_dir, filling) = self.new_entry_dir(&self.location_for(path), now)?;
        let entry = TrashEntry {
            id: id.clone(),
            profile_id: self.profile_id.clone(),
            original_path: recorded.to_path_buf(),
            file_name: file_name.clone(),
            kind: if is_dir { "directory" } else { "file" }.to_string(),
            reason: reason.to_string(),
            discarded_at_ms: millis(now),
            size_bytes,
        };
        let written = serde_json::to_vec_pretty(&entry)
            .map_err(io::Error::other)
            .and_then(|meta| {
                fs::write(
                    entry_dir.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME),
                    meta,
                )
            });
        if let Err(error) = written {
            let _ = fs_ops::remove_on_one_volume(&entry_dir);
            return Err(error);
        }
        let destination = payload_path(&entry_dir, &file_name);
        Ok((id, entry_dir, destination, filling))
    }

    /// Moves an item that went to the trash of the user with a disk in
    /// it, and could not go back, on to `entry`, made for it in this
    /// trash. When that fails too, it stays in the trash of the user.
    fn take_from_the_user_trash(
        &self,
        path: &Path,
        entry: io::Result<(String, PathBuf, PathBuf, Filling)>,
        landed: PathBuf,
    ) -> Disposition {
        let taken = entry.and_then(|(id, entry_dir, destination, _filling)| {
            fs::rename(&landed, &destination)
                .map(|()| id)
                .inspect_err(|_| {
                    let _ = fs_ops::remove_on_one_volume(&entry_dir);
                })
        });
        match taken {
            Ok(id) => Disposition::Managed(id),
            Err(error) => {
                crate::logging::warning(
                    "An item with a disk in it stays in the trash of the user; remove the disk before that trash is emptied",
                    &[
                        ("path", path.display().to_string()),
                        ("landed", landed.display().to_string()),
                        ("error", error.to_string()),
                    ],
                );
                Disposition::System(landed)
            }
        }
    }

    /// The volume that the discard of `path` works on: the one of the
    /// item, which must be the one of the sync root. An item on another
    /// volume (a file or a folder of a disk mounted inside the root) is
    /// refused.
    fn volume_of_the_item(
        &self,
        path: &Path,
        metadata: &fs::Metadata,
    ) -> io::Result<fs_ops::VolumeId> {
        let item = match fs_ops::volume_of_metadata(metadata) {
            Some(volume) => volume,
            None => fs_ops::volume_of(path)?,
        };
        let root = self
            .sync_root
            .as_ref()
            .and_then(|root| fs::metadata(root).ok())
            .and_then(|root| fs_ops::volume_of_metadata(&root));
        match root {
            Some(root) if root != item => Err(fs_ops::on_another_volume(path)),
            _ => Ok(item),
        }
    }

    /// Whether a link on the way takes `path` out of the sync root.
    /// Links are no part of the sync: with a link at `root/a`, the path
    /// `root/a/x` names an item of another folder, which no discard and
    /// no restore reaches. The nearest folder above the path that
    /// exists decides, as a folder that is missing is no link. A trash
    /// with no sync root, and a path that is not written in the root,
    /// take the path as it is.
    fn leaves_the_root(&self, path: &Path) -> io::Result<bool> {
        let Some(root) = self
            .sync_root
            .as_ref()
            .filter(|root| path.starts_with(root))
        else {
            return Ok(false);
        };
        vapor_shared::paths::leaves_through_a_link(root, path)
    }

    /// Makes the folder that a restored item goes in. In the sync root,
    /// a link on the way out of the root is refused, and so is a folder
    /// on the way that is on another volume than the root: an item put
    /// on a disk mounted under the root syncs in no direction and
    /// leaves with the disk. A root that is missing (a drive that is
    /// not plugged in) is not made again.
    fn make_the_folder_of(&self, target: &Path) -> io::Result<()> {
        let Some(parent) = target.parent() else {
            return Ok(());
        };
        let Some((root, relative)) = self
            .sync_root
            .as_deref()
            .and_then(|root| Some((root, parent.strip_prefix(root).ok()?)))
        else {
            return fs::create_dir_all(parent);
        };
        if self.leaves_the_root(target)? {
            return Err(through_a_link(target));
        }
        fs_ops::FolderOnOneVolume::open_or_make(root, relative).map(drop)
    }

    /// The folder `path` in the spelling of the mounts, when no disk is
    /// mounted in it.
    fn look_before_the_move(&self, path: &Path) -> io::Result<PathBuf> {
        let folder = vapor_shared::paths::canonicalize(path)?;
        let points = self.mounts.mount_points()?;
        if self.holds_a_disk(&points, &folder) {
            return Err(fs_ops::on_another_volume(path));
        }
        Ok(folder)
    }

    /// Whether a disk is mounted at `folder` or in it, at any depth, by
    /// the list of the mounts `points`: no folder is read. A host whose
    /// list misses volumes (a btrfs subvolume on Linux has no mount
    /// point) also gets a walk of the folder.
    fn holds_a_disk(&self, points: &[PathBuf], folder: &Path) -> bool {
        mounts::holds_a_mount(points, folder, names_at(folder))
            || (!self.mounts.covers_every_volume() && holds_another_device(folder))
    }

    /// [`Self::holds_a_disk`] with the mounts of this moment. A list that
    /// cannot be read says nothing, and the answer is yes.
    fn holds_a_disk_now(&self, folder: &Path) -> bool {
        self.mounts
            .mount_points()
            .map_or(true, |points| self.holds_a_disk(&points, folder))
    }

    /// Looks again after the item at `path` moved to `landed`. An item
    /// of another volume than `volume` moved: a disk was mounted at the
    /// path, or at a folder above it, since the look. A disk was mounted
    /// in the folder between the look before and the move, and went
    /// with it. Either way the item is put back. When another item took
    /// the old path meanwhile, the item stays in the trash with the
    /// disk, which no removal of the trash enters.
    fn look_after_the_move(
        &self,
        path: &Path,
        volume: &fs_ops::VolumeId,
        folder: Option<&Path>,
        landed: &Path,
    ) -> AfterTheMove {
        #[cfg(test)]
        if let Some(hook) = &self.after_move {
            hook();
        }
        let of_another_volume = fs::symlink_metadata(landed)
            .ok()
            .and_then(|metadata| fs_ops::volume_of_metadata(&metadata))
            .is_some_and(|landed| landed != *volume);
        // The mounts follow a folder that moves: a disk in it is listed
        // under the new path.
        let held = of_another_volume
            || folder.is_some() && {
                let landed_folder = vapor_shared::paths::canonicalize(landed)
                    .unwrap_or_else(|_| landed.to_path_buf());
                self.holds_a_disk_now(&landed_folder)
            };
        if !held {
            return AfterTheMove::Clear;
        }
        match fs_ops::atomic_noclobber_rename(landed, path) {
            Ok(()) => AfterTheMove::PutBack,
            Err(error) => {
                crate::logging::warning(
                    "A disk was mounted at or inside an item while the item went to the trash, and the item could not go back; the disk stays in the trash, and no purge removes a file of it",
                    &[
                        ("path", path.display().to_string()),
                        ("landed", landed.display().to_string()),
                        ("error", error.to_string()),
                    ],
                );
                AfterTheMove::StaysWithTheDisk
            }
        }
    }

    fn run_before_move(&self) {
        #[cfg(test)]
        if let Some(hook) = &self.before_move {
            hook();
        }
    }

    /// Moves `path` to `destination` on another volume: a copy, a look
    /// at the mounts and at the sync root, then the removal of the
    /// original.
    fn copy_then_remove(
        &self,
        path: &Path,
        destination: &Path,
        volume: &fs_ops::VolumeId,
        folder: Option<&Path>,
        root_is_there: &dyn Fn() -> bool,
    ) -> Result<(), MoveError> {
        copy_then_remove(path, destination, volume, || {
            // The copy took time, and the removal goes by path: in
            // another root it would take another item.
            if !root_is_there() {
                return Some(crate::root_identity::not_the_adopted_root());
            }
            // A disk mounted in the folder while it was copied: the
            // copy did not read it, and the removal would stop at it.
            // The copy goes, and the folder stays whole.
            folder
                .is_some_and(|folder| self.holds_a_disk_now(folder))
                .then(|| fs_ops::on_another_volume(path))
        })
    }

    fn rename_into_entry(&self, path: &Path, destination: &Path) -> io::Result<()> {
        #[cfg(test)]
        if self.rename_crosses_devices {
            return Err(io::Error::new(
                io::ErrorKind::CrossesDevices,
                "the trash is on another volume",
            ));
        }
        fs::rename(path, destination)
    }

    /// Makes the directory of a new entry in `location` and returns its
    /// id. The id is the time and a counter that starts at zero in each
    /// process, so two processes (or one that restarts within a
    /// millisecond's reach) can draw the same one: the directory is
    /// made with a call that fails when it exists, and the next id is
    /// tried.
    fn new_entry_dir(
        &self,
        location: &Path,
        now: SystemTime,
    ) -> io::Result<(String, PathBuf, Filling)> {
        // Made when it is missing. A location that is there keeps the
        // mode it has: one that its owner made read-only refuses the
        // entry, and the discard fails with the item still in place.
        if !location.is_dir() {
            vapor_shared::runtime_paths::ensure_private_directory(location)?;
        }
        loop {
            let id = format!(
                "{}-{:04}",
                millis(now),
                self.sequence.fetch_add(1, Ordering::Relaxed) % 10_000
            );
            let entry_dir = location.join(&id);
            let filling = Filling::of(&entry_dir);
            match fs::create_dir(&entry_dir) {
                Ok(()) => {
                    vapor_shared::runtime_paths::ensure_private_directory(&entry_dir)?;
                    return Ok((id, entry_dir, filling));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Every entry in every location, newest first. An entry directory
    /// without a readable `meta.json`, or without its payload, is not
    /// listed.
    pub fn list(&self) -> Vec<TrashEntry> {
        let mut found: Vec<TrashEntry> = self
            .locations()
            .iter()
            .filter_map(|location| fs::read_dir(location).ok())
            .flat_map(|entries| entries.flatten().collect::<Vec<_>>())
            .filter_map(|entry| self.read_entry(&entry.path()))
            .collect();
        found.sort_by(|a, b| {
            b.discarded_at_ms
                .cmp(&a.discarded_at_ms)
                .then(b.id.cmp(&a.id))
        });
        found
    }

    pub fn entry(&self, id: &str) -> Option<TrashEntry> {
        self.entry_dir(id)
            .and_then(|entry_dir| self.read_entry(&entry_dir))
    }

    /// The directory holding entry `id`, in whichever location has it.
    fn entry_dir(&self, id: &str) -> Option<PathBuf> {
        if id.is_empty() || id.contains(std::path::MAIN_SEPARATOR) || id.contains('/') {
            return None;
        }
        self.locations()
            .into_iter()
            .map(|location| location.join(id))
            .find(|entry_dir| {
                entry_dir
                    .join(constants::runtime::TRASH_ENTRY_META_FILE_NAME)
                    .is_file()
            })
    }

    fn read_entry(&self, entry_dir: &Path) -> Option<TrashEntry> {
        read_entry(entry_dir).filter(|entry| has_payload(entry_dir, entry))
    }

    /// Puts an entry back at its original path, or next to it under
    /// `<stem>~restored-<id><ext>` when that path is taken. Returns
    /// where it landed.
    pub fn restore(&self, id: &str) -> io::Result<PathBuf> {
        let entry_dir = self.entry_dir(id).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("no trash entry {id}"))
        })?;
        let entry = self.read_entry(&entry_dir).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("no trash entry {id}"))
        })?;
        let payload = payload_path(&entry_dir, &entry.file_name);
        if fs::symlink_metadata(&payload).is_err() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("trash entry {id} has no payload"),
            ));
        }
        let mut target = entry.original_path.clone();
        if fs::symlink_metadata(&target).is_ok() {
            target = restored_beside(&entry.original_path, &entry.id);
        }
        self.make_the_folder_of(&target)?;
        match fs::rename(&payload, &target) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
                let volume = fs_ops::volume_of(&payload)?;
                copy_then_remove(&payload, &target, &volume, || None)
                    .map_err(MoveError::into_error)?;
            }
            Err(error) => return Err(error),
        }
        let _ = fs_ops::remove_on_one_volume(&entry_dir);
        Ok(target)
    }

    /// Removes the entries discarded before `now - retention`. Returns
    /// how many were purged.
    pub fn purge_expired(&self, now: SystemTime) -> usize {
        self.purge_job(now)()
    }

    /// [`Self::purge_expired`] as a job that owns what it needs, so the
    /// daemon runs it on a worker: removing a discarded tree is disk
    /// work that grows with the tree.
    pub fn purge_job(&self, now: SystemTime) -> impl FnOnce() -> usize + Send + 'static {
        let locations = self.locations();
        let retention = self.settings.retention;
        move || {
            locations
                .iter()
                .map(|location| purge_location(location, retention, now))
                .sum()
        }
    }

    /// Removes every entry. Returns how many were removed.
    pub fn empty(&self) -> usize {
        self.list()
            .iter()
            .filter(|entry| self.remove_entry(&entry.id))
            .count()
    }

    fn remove_entry(&self, id: &str) -> bool {
        self.entry_dir(id)
            .is_some_and(|entry_dir| remove_entry_dir(&entry_dir).is_ok())
    }
}

/// The folder of the trash on the volume of `path`, which holds a
/// folder for each profile: `<volume root>/.vapor/trash`. `None` when
/// `path` is on the volume of `home`, the trash folder of the runtime
/// directory, or when the volume cannot be told.
fn volume_trash_folder(path: &Path, home: &Path) -> Option<PathBuf> {
    if fs_ops::same_volume(path, home).ok()? {
        return None;
    }
    let top = fs_ops::volume_root_of(path).ok()?;
    Some(
        top.join(constants::runtime::VAPOR_DIRECTORY_NAME)
            .join(constants::runtime::TRASH_DIRECTORY_NAME),
    )
}

/// The trash folder of each profile: every one in `home`, the trash
/// folder of the runtime directory, and the one of each of `profiles`
/// in the trash folder on the volume of each of `local_roots` that is
/// on another volume. The trash folder of a volume can hold the folders
/// of another install, so a name that is not one of `profiles` is left
/// alone there. A link is no folder of a profile, and is not followed.
fn profile_trash_folders(
    home: &Path,
    local_roots: &[PathBuf],
    profiles: &[String],
) -> Vec<PathBuf> {
    let mut on_volumes: Vec<PathBuf> = Vec::new();
    for root in local_roots {
        if let Some(folder) = volume_trash_folder(root, home)
            && !on_volumes.contains(&folder)
        {
            on_volumes.push(folder);
        }
    }
    profile_folders_in(home, &on_volumes, profiles)
}

fn profile_folders_in(home: &Path, on_volumes: &[PathBuf], profiles: &[String]) -> Vec<PathBuf> {
    let is_a_folder = |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    let mut folders: Vec<PathBuf> = fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_a_folder(path))
        .collect();
    for on_volume in on_volumes {
        folders.extend(
            profiles
                .iter()
                .map(|id| on_volume.join(id))
                .filter(|path| is_a_folder(path)),
        );
    }
    folders
}

/// A purge of the trash of every profile that is not in `running`, as
/// a job that owns what it needs: in the trash folder of the runtime
/// directory (`trash_root`), and in the one on the volume of each of
/// `local_roots` for each of `profiles`, the profiles of `vapor.json`.
/// A profile that is disabled, or that left `vapor.json`, has no
/// runtime to purge its trash; without this its discarded files would
/// stay for ever. The retention is the same one, counted from each
/// discard.
pub fn purge_other_profiles_job(
    trash_root: PathBuf,
    local_roots: Vec<PathBuf>,
    profiles: Vec<String>,
    running: Vec<String>,
    retention: Duration,
    now: SystemTime,
) -> impl FnOnce() -> usize + Send + 'static {
    move || {
        purge_profiles_that_do_not_run(
            &profile_trash_folders(&trash_root, &local_roots, &profiles),
            &running,
            retention,
            now,
        )
    }
}

/// Purges each of the trash folders `folders` of a profile that is not
/// in `running`.
fn purge_profiles_that_do_not_run(
    folders: &[PathBuf],
    running: &[String],
    retention: Duration,
    now: SystemTime,
) -> usize {
    folders
        .iter()
        .filter(|folder| {
            folder
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| !running.iter().any(|id| id == name))
        })
        .map(|folder| purge_location(folder, retention, now))
        .sum()
}

/// One UTC day of Vapor's trash on one volume: what every profile
/// discarded that day, and the bytes that it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashDay {
    /// Days since 1970-01-01, UTC.
    pub day: u64,
    pub bytes: u64,
    entries: Vec<PathBuf>,
}

/// The days of Vapor's trash on `volume`, oldest first: every entry of
/// every profile in `home`, the trash folder of the runtime directory,
/// and of each of `profiles` in the trash folder on the volume of
/// `path` ([`profile_trash_folders`]). An entry on another volume
/// counts for nothing. An entry counts on the day of its discard, and
/// with no item or no readable metadata on the day that its folder last
/// changed. Such an entry counts only once its folder has not changed
/// for `ENTRY_WITHOUT_PAYLOAD_SECONDS` at `now`: before that, it can be
/// a discard that runs, which makes the folder, writes the metadata,
/// and then moves the item in.
pub fn days_on_volume(
    home: &Path,
    path: &Path,
    volume: &fs_ops::VolumeId,
    profiles: &[String],
    now: SystemTime,
) -> Vec<TrashDay> {
    days_in(
        &profile_trash_folders(home, &[path.to_path_buf()], profiles),
        volume,
        now,
    )
}

fn days_in(folders: &[PathBuf], volume: &fs_ops::VolumeId, now: SystemTime) -> Vec<TrashDay> {
    const DAY_MS: u64 = 24 * 60 * 60 * 1_000;
    let running = |since: SystemTime| {
        now.duration_since(since).unwrap_or_default()
            <= Duration::from_secs(constants::trash::ENTRY_WITHOUT_PAYLOAD_SECONDS)
    };
    let mut days: std::collections::BTreeMap<u64, TrashDay> = std::collections::BTreeMap::new();
    let entries = folders
        .iter()
        .filter_map(|folder| fs::read_dir(folder).ok())
        .flat_map(|entries| entries.flatten());
    for entry_dir in entries.map(|entry| entry.path()) {
        if !entry_dir.file_name().is_some_and(is_an_entry_id) || is_filling(&entry_dir) {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(&entry_dir) else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let on_volume = fs_ops::volume_of_metadata(&metadata)
            .or_else(|| fs_ops::volume_of(&entry_dir).ok())
            .is_some_and(|of_entry| of_entry == *volume);
        if !on_volume {
            continue;
        }
        let changed = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let (discarded_at_ms, bytes) = match read_entry(&entry_dir) {
            Some(entry) if has_payload(&entry_dir, &entry) => {
                (entry.discarded_at_ms, entry.size_bytes)
            }
            _ if running(changed) => continue,
            _ => (millis(changed), tree_size(&entry_dir)),
        };
        let day = discarded_at_ms / DAY_MS;
        let slot = days.entry(day).or_insert_with(|| TrashDay {
            day,
            bytes: 0,
            entries: Vec::new(),
        });
        slot.bytes = slot.bytes.saturating_add(bytes);
        slot.entries.push(entry_dir);
    }
    days.into_values().collect()
}

/// The oldest of `days` that together hold `need` bytes: the fewest
/// days, oldest first, whose sum reaches it. `None` when all of them
/// together hold less, so that a file that cannot fit takes nothing.
pub fn days_that_give(days: &[TrashDay], need: u64) -> Option<&[TrashDay]> {
    if need == 0 {
        return Some(&days[..0]);
    }
    let mut sum = 0u64;
    for (index, day) in days.iter().enumerate() {
        sum = sum.saturating_add(day.bytes);
        if sum >= need {
            return Some(&days[..=index]);
        }
    }
    None
}

/// Removes every entry of `days`. Returns how many of the days gave an
/// entry, and the bytes of the entries that went. An entry whose item
/// left after the walk (a restore took it) counts the size of its
/// folder, not the size of the item.
pub fn remove_days(days: &[TrashDay]) -> (usize, u64) {
    days.iter().fold((0, 0), |(gave, bytes), day| {
        let removed = day
            .entries
            .iter()
            .filter_map(|entry_dir| {
                let bytes = match read_entry(entry_dir) {
                    Some(entry) if has_payload(entry_dir, &entry) => entry.size_bytes,
                    _ => tree_size(entry_dir),
                };
                remove_entry_dir(entry_dir).ok().map(|()| bytes)
            })
            .reduce(u64::saturating_add);
        match removed {
            Some(removed) => (gave + 1, bytes.saturating_add(removed)),
            None => (gave, bytes),
        }
    })
}

fn read_entry(entry_dir: &Path) -> Option<TrashEntry> {
    let meta = fs::read(entry_dir.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME)).ok()?;
    serde_json::from_slice(&meta).ok()
}

fn has_payload(entry_dir: &Path, entry: &TrashEntry) -> bool {
    fs::symlink_metadata(payload_path(entry_dir, &entry.file_name)).is_ok()
}

/// Where an entry keeps the item it holds: under the item's own name,
/// next to the metadata file. An item that has the metadata file's name
/// (in any spelling the volume folds onto it) would replace that file,
/// so it is kept under a name that no metadata file has.
fn payload_path(entry_dir: &Path, file_name: &str) -> PathBuf {
    let meta = constants::runtime::TRASH_ENTRY_META_FILE_NAME;
    if vapor_shared::paths::fold_name(file_name) == vapor_shared::paths::fold_name(meta) {
        entry_dir.join(format!("{file_name}~payload"))
    } else {
        entry_dir.join(file_name)
    }
}

/// How a move into the trash failed.
enum MoveError {
    /// The item is whole at its original path.
    NothingMoved(io::Error),
    /// The entry holds a complete copy, and the original could not be
    /// removed, or only a part of it was.
    CopiedNotRemoved(io::Error),
}

impl MoveError {
    fn into_error(self) -> io::Error {
        match self {
            Self::NothingMoved(error) | Self::CopiedNotRemoved(error) => error,
        }
    }
}

/// Moves `path` to `destination` on another volume: a copy, then the
/// removal of the original. Both take only what is on `volume`, the
/// volume of `path` as it was looked at. A copy that fails leaves the
/// original untouched, and so does a copy after which `stays` names a
/// reason: a disk was mounted in the folder while it was copied, or
/// the sync root is another folder now.
fn copy_then_remove(
    path: &Path,
    destination: &Path,
    volume: &fs_ops::VolumeId,
    stays: impl FnOnce() -> Option<io::Error>,
) -> Result<(), MoveError> {
    fs_ops::copy_on_volume(path, destination, volume).map_err(MoveError::NothingMoved)?;
    if let Some(reason) = stays() {
        return Err(MoveError::NothingMoved(reason));
    }
    fs_ops::remove_on_volume(path, volume).map_err(MoveError::CopiedNotRemoved)
}

/// Whether a folder under `folder`, at any depth, is on another device
/// than `folder`: one `readdir` for each folder. A folder that cannot be
/// read is passed over.
fn holds_another_device(folder: &Path) -> bool {
    let Some(device) = fs::symlink_metadata(folder)
        .ok()
        .and_then(|metadata| fs_ops::volume_of_metadata(&metadata))
    else {
        return false;
    };
    let mut pending = vec![folder.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            // A link is no folder of the tree.
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if fs_ops::volume_of_metadata(&metadata).as_ref() != Some(&device) {
                return true;
            }
            pending.push(path);
        }
    }
    false
}

/// Removes what has expired in one trash location. An entry expires by
/// the time in its `meta.json`. A directory with no readable metadata
/// expires by its own modification time, so it does not stay for ever.
/// An entry that never got its payload goes after a short wait. Only a
/// folder with the name of an entry is one: a folder with another name
/// (one of a disk mounted at the location, or one that someone put
/// there) stays.
fn purge_location(location: &Path, retention: Duration, now: SystemTime) -> usize {
    let Ok(entries) = fs::read_dir(location) else {
        return 0;
    };
    let age = |since: SystemTime| now.duration_since(since).unwrap_or_default();
    let without_payload = Duration::from_secs(constants::trash::ENTRY_WITHOUT_PAYLOAD_SECONDS);
    let mut purged = 0;
    for entry_dir in entries.flatten().map(|entry| entry.path()) {
        // With `retentionDays` at 0, an entry that a discard fills is
        // past the retention at once.
        if !entry_dir.file_name().is_some_and(is_an_entry_id) || is_filling(&entry_dir) {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(&entry_dir) else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let expired = match read_entry(&entry_dir) {
            Some(entry) if has_payload(&entry_dir, &entry) => age(entry.discarded_at()) > retention,
            Some(entry) => age(entry.discarded_at()) > without_payload.min(retention),
            None => metadata
                .modified()
                .is_ok_and(|modified| age(modified) > retention),
        };
        if expired && remove_entry_dir(&entry_dir).is_ok() {
            purged += 1;
        }
    }
    purged
}

/// The entry folders that a discard of this process fills now, each
/// with a count. A copy into the trash writes the metadata and then the
/// item, which can take minutes, so the metadata and a part of the item
/// are there while the item is not whole. The room of the device reads
/// the trash folder of the runtime directory under the same path as the
/// trash of each profile.
static FILLING: std::sync::Mutex<std::collections::BTreeMap<PathBuf, usize>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// The mark of an entry that a discard fills, from before its folder
/// exists until the discard returns. A take for room and a purge pass
/// such an entry over.
struct Filling(PathBuf);

impl Filling {
    fn of(entry_dir: &Path) -> Self {
        *filling_entries()
            .entry(entry_dir.to_path_buf())
            .or_default() += 1;
        Self(entry_dir.to_path_buf())
    }
}

impl Drop for Filling {
    fn drop(&mut self) {
        let mut filling = filling_entries();
        if let Some(count) = filling.get_mut(&self.0) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                filling.remove(&self.0);
            }
        }
    }
}

fn filling_entries() -> std::sync::MutexGuard<'static, std::collections::BTreeMap<PathBuf, usize>> {
    FILLING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn is_filling(entry_dir: &Path) -> bool {
    filling_entries().contains_key(entry_dir)
}

/// Whether `name` is the name that [`LocalTrash::new_entry_dir`] gives
/// an entry: the time in milliseconds, a dash, and a counter of four
/// digits.
fn is_an_entry_id(name: &std::ffi::OsStr) -> bool {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    name.to_str()
        .and_then(|name| name.split_once('-'))
        .is_some_and(|(time, counter)| digits(time) && counter.len() == 4 && digits(counter))
}

/// The answer for a path that a link takes out of the sync root: it
/// names no item of the tree, so it reads as an item that is gone.
fn through_a_link(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{} leaves the sync root through a link", path.display()),
    )
}

fn restored_beside(original: &Path, id: &str) -> PathBuf {
    let file_name = original
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (stem, extension) = match file_name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_string(), format!(".{extension}")),
        _ => (file_name, String::new()),
    };
    original.with_file_name(format!("{stem}~restored-{id}{extension}"))
}

/// Removes one entry of the trash. The item goes first and the
/// metadata last: an item that holds a disk (one that was mounted in a
/// folder as the folder moved, and could not go back) stays with its
/// metadata, listed and restorable, and nothing of the disk is
/// removed.
fn remove_entry_dir(entry_dir: &Path) -> io::Result<()> {
    if let Some(entry) = read_entry(entry_dir) {
        let payload = payload_path(entry_dir, &entry.file_name);
        match fs_ops::remove_on_one_volume(&payload) {
            // The warning came when the item moved; a purge runs each
            // half hour and says it again only to a debug log.
            Err(error) if fs_ops::is_on_another_volume(&error) => {
                crate::logging::debug(
                    "Kept an item in the trash that holds a disk mounted inside it; nothing of the disk is removed",
                    &[("trash_entry", entry.id), ("error", error.to_string())],
                );
                return Err(error);
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    fs_ops::remove_on_one_volume(entry_dir)
}

/// How the look after the move of an item ended.
enum AfterTheMove {
    /// No disk went with the item.
    Clear,
    /// A disk went with the item, and the item is back at its path.
    PutBack,
    /// A disk went with the item, and the item could not go back.
    StaysWithTheDisk,
}

/// The rule for names on the volume of `folder`.
fn names_at(folder: &Path) -> NameRule {
    if crate::name_collision::folds_case_at(folder.parent().unwrap_or(folder)) {
        NameRule::Folded
    } else {
        NameRule::Exact
    }
}

fn tree_size(root: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(root) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(metadata) if metadata.is_dir() => tree_size(&entry.path()),
            Ok(metadata) => metadata.len(),
            Err(_) => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn managed(temp: &TempDir) -> LocalTrash {
        LocalTrash::new(
            "default",
            temp.path().join("trash/default"),
            TrashSettings {
                enabled: true,
                retention: Duration::from_secs(3_600),
                use_system: false,
            },
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        )
    }

    #[test]
    fn a_discard_that_needs_a_copy_moves_nothing_unless_a_copy_is_allowed() {
        let temp = TempDir::new().expect("temp");
        let mut trash = managed(&temp);
        trash.rename_crosses_devices = true;
        let file = temp.path().join("on-another-volume.txt");
        fs::write(&file, b"payload").expect("seed");

        // The tick thread asks: no copy, no entry, the file stays.
        let refused = trash
            .discard_without_copy(&file, "cloud-delete", at(100))
            .expect_err("only a copy can move it");
        assert_eq!(refused.kind(), io::ErrorKind::CrossesDevices);
        assert_eq!(fs::read(&file).expect("the file stays"), b"payload");
        assert!(
            trash.list().is_empty(),
            "no entry for an item that did not move"
        );

        // A worker asks: the copy is made and the original goes.
        trash
            .discard(&file, "cloud-delete", at(100), &|| true)
            .expect("the copy moves it");
        assert!(!file.exists());
        assert_eq!(trash.list().len(), 1);
    }

    #[test]
    fn a_discarded_file_is_listed_and_restored_to_its_original_path() {
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        let file = temp.path().join("root/notes.txt");
        fs::create_dir_all(file.parent().unwrap()).expect("root");
        fs::write(&file, b"keep me").expect("seed");

        let disposition = trash
            .discard(
                &file,
                constants::trash::REASON_CLOUD_DELETE,
                at(100),
                &|| true,
            )
            .expect("discard");
        let Disposition::Managed(id) = disposition else {
            panic!("expected the managed trash, got {disposition:?}");
        };
        assert!(!file.exists());
        let listed = trash.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert_eq!(listed[0].original_path, file);
        assert_eq!(listed[0].kind, "file");
        assert_eq!(listed[0].size_bytes, 7);
        assert_eq!(listed[0].reason, constants::trash::REASON_CLOUD_DELETE);

        let landed = trash.restore(&id).expect("restore");
        assert_eq!(landed, file);
        assert_eq!(fs::read(&file).expect("restored"), b"keep me");
        assert!(trash.list().is_empty(), "a restored entry leaves the trash");
    }

    /// The version that an answer to a conflict replaced stands for a
    /// moment under the name of the kept copy. Its entry names the file
    /// it was, so a restore never makes a copy with a false label.
    #[test]
    fn an_item_discarded_from_a_passing_name_is_listed_and_restored_under_the_name_it_had() {
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let had = root.join("report.md");
        let passing = root.join("report~conflict-other-mac-1750000000456.md");
        fs::write(&passing, b"the old report").expect("seed");

        let disposition = trash
            .discard_recorded_as(
                &passing,
                &had,
                constants::trash::REASON_CONFLICT,
                at(100),
                &|| true,
            )
            .expect("discard");
        let Disposition::Managed(id) = disposition else {
            panic!("expected the managed trash, got {disposition:?}");
        };
        assert!(!passing.exists());
        let listed = trash.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].original_path, had);
        assert_eq!(listed[0].file_name, "report.md");

        // The kept version holds the name: the restore goes beside it.
        fs::write(&had, b"the kept report").expect("kept");
        let landed = trash.restore(&id).expect("restore");
        assert_eq!(landed, restored_beside(&had, &id));
        assert_eq!(fs::read(&landed).expect("restored"), b"the old report");
        assert_eq!(fs::read(&had).expect("kept"), b"the kept report");
    }

    #[test]
    fn an_item_recorded_under_another_name_skips_the_user_trash() {
        let temp = TempDir::new().expect("temp");
        let bin = Arc::new(vapor_platform::InMemoryTrashBin::new(
            temp.path().join("bin"),
        ));
        let settings = TrashSettings {
            enabled: true,
            retention: Duration::from_secs(60),
            use_system: true,
        };
        let trash = LocalTrash::new("default", temp.path().join("trash"), settings, bin.clone());
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let had = root.join("report.md");
        let passing = root.join("report~conflict-other-mac-1750000000456.md");
        fs::write(&passing, b"the old report").expect("seed");

        let disposition = trash
            .discard_recorded_as(
                &passing,
                &had,
                constants::trash::REASON_CONFLICT,
                at(100),
                &|| true,
            )
            .expect("discard");

        assert!(
            matches!(disposition, Disposition::Managed(_)),
            "{disposition:?}"
        );
        assert!(bin.moved().is_empty());
        assert!(!passing.exists());
        let listed = trash.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].original_path, had);
    }

    /// A link at a folder of the root (one that the user made, or one
    /// on a disk mounted in the root) puts the paths under it in
    /// another folder. No item there goes to the trash, and no restore
    /// writes there.
    #[cfg(unix)]
    #[test]
    fn a_path_through_a_link_out_of_the_root_is_neither_discarded_nor_restored_to() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let outside = temp.path().join("outside");
        fs::create_dir_all(outside.join("folder")).expect("outside");
        fs::write(outside.join("notes.txt"), b"not synced").expect("outside");
        fs::create_dir_all(root.join("kept")).expect("root");
        fs::write(root.join("kept/notes.txt"), b"synced").expect("root");
        std::os::unix::fs::symlink(&outside, root.join("link")).expect("link");
        let trash = managed(&temp).with_sync_root(Some(root.clone()));

        for path in [root.join("link/notes.txt"), root.join("link/folder")] {
            for on_worker in [false, true] {
                let error = trash
                    .discard_as(&path, &path, "cloud-delete", at(100), on_worker, &|| true)
                    .expect_err("an item outside the root");
                assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
            }
        }
        assert_eq!(
            fs::read(outside.join("notes.txt")).expect("stays"),
            b"not synced"
        );
        assert!(outside.join("folder").is_dir());
        assert!(trash.list().is_empty());

        // The folder of an entry is now a link out of the root.
        let Disposition::Managed(id) = trash
            .discard(
                &root.join("kept/notes.txt"),
                "cloud-delete",
                at(100),
                &|| true,
            )
            .expect("a file of the root")
        else {
            panic!("managed");
        };
        fs::remove_dir(root.join("kept")).expect("the folder goes");
        std::os::unix::fs::symlink(&outside, root.join("kept")).expect("link");
        let error = trash.restore(&id).expect_err("a folder out of the root");
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        assert_eq!(
            fs::read_dir(&outside).expect("outside").count(),
            2,
            "nothing is written outside the root"
        );
        assert_eq!(
            fs::read(outside.join("notes.txt")).expect("stays"),
            b"not synced"
        );
        assert!(trash.entry(&id).is_some(), "the entry stays");

        // A root that is missing is not made again.
        let moved = temp.path().join("unplugged");
        fs::rename(&root, &moved).expect("the root leaves");
        trash.restore(&id).expect_err("no root");
        assert!(!root.exists());

        fs::rename(&moved, &root).expect("the root is back");
        fs::remove_file(root.join("kept")).expect("the link goes");
        assert_eq!(
            trash.restore(&id).expect("restored"),
            root.join("kept/notes.txt")
        );
        assert_eq!(
            fs::read(root.join("kept/notes.txt")).expect("back"),
            b"synced"
        );
    }

    /// The purge takes the folders that the trash made, and nothing
    /// else that is in a location: a disk mounted there keeps its
    /// folders.
    #[test]
    fn the_purge_removes_only_folders_with_the_name_of_an_entry() {
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        let cut_off = trash.root().join("1700000000000-0001");
        let foreign = trash.root().join("Photos");
        fs::create_dir_all(&cut_off).expect("an entry with no metadata");
        fs::create_dir_all(&foreign).expect("a folder of something else");
        fs::write(foreign.join("photo.jpg"), b"photo").expect("photo");

        let later = SystemTime::now() + Duration::from_secs(2 * 3_600);
        assert_eq!(trash.purge_expired(later), 1);
        assert!(!cut_off.exists());
        assert_eq!(
            fs::read(foreign.join("photo.jpg")).expect("stays"),
            b"photo"
        );
    }

    #[test]
    fn two_discards_with_one_id_never_share_an_entry() {
        let temp = TempDir::new().expect("temp");
        // Two processes over one trash: each counts from zero, and the
        // clock gives both the same millisecond.
        let first = managed(&temp);
        let second = managed(&temp);
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("a")).expect("root");
        fs::create_dir_all(root.join("b")).expect("root");
        fs::write(root.join("a/notes.txt"), b"from a").expect("seed");
        fs::write(root.join("b/notes.txt"), b"from b").expect("seed");

        let Disposition::Managed(one) = first
            .discard(&root.join("a/notes.txt"), "cloud-delete", at(100), &|| true)
            .expect("discard")
        else {
            panic!("managed");
        };
        let Disposition::Managed(two) = second
            .discard(&root.join("b/notes.txt"), "cloud-delete", at(100), &|| true)
            .expect("discard")
        else {
            panic!("managed");
        };
        assert_ne!(one, two, "the second discard took the next id");
        let listed = first.list();
        assert_eq!(listed.len(), 2, "{listed:?}");
        first.restore(&one).expect("restore");
        first.restore(&two).expect("restore");
        assert_eq!(fs::read(root.join("a/notes.txt")).expect("a"), b"from a");
        assert_eq!(fs::read(root.join("b/notes.txt")).expect("b"), b"from b");
    }

    fn day(day: u64, bytes: u64) -> TrashDay {
        TrashDay {
            day,
            bytes,
            entries: Vec::new(),
        }
    }

    #[test]
    fn the_fewest_oldest_days_that_make_a_file_fit_go_and_none_when_all_do_not() {
        let days = [day(1, 100), day(2, 50), day(3, 200)];
        assert_eq!(days_that_give(&days, 100), Some(&days[..1]));
        assert_eq!(days_that_give(&days, 120), Some(&days[..2]));
        assert_eq!(days_that_give(&days, 350), Some(&days[..]));
        assert_eq!(
            days_that_give(&days, 351),
            None,
            "all of them do not make it fit"
        );
        assert_eq!(days_that_give(&days, 0), Some(&days[..0]));
        assert_eq!(days_that_give(&[], 1), None);
    }

    #[test]
    fn the_days_of_the_trash_of_every_profile_on_a_volume_go_oldest_first() {
        const DAY: u64 = 24 * 60 * 60;
        let temp = TempDir::new().expect("temp");
        let home = temp.path().join("trash");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let discard = |profile: &str, name: &str, bytes: usize, at_seconds: u64| {
            let file = root.join(name);
            fs::write(&file, vec![1u8; bytes]).expect("seed");
            LocalTrash::new(
                profile,
                home.join(profile),
                TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            )
            .discard(&file, "cloud-delete", at(at_seconds), &|| true)
            .expect("discard");
        };
        discard("a", "old.txt", 3, 10 * DAY + 100);
        discard("b", "newer.txt", 5, 11 * DAY + 5);
        discard("a", "newest.txt", 7, 11 * DAY + 10);

        let volume = fs_ops::volume_of(&root).expect("volume");
        let days = days_on_volume(&home, &root, &volume, &[], at(12 * DAY));
        assert_eq!(
            days.iter()
                .map(|day| (day.day, day.bytes, day.entries.len()))
                .collect::<Vec<_>>(),
            vec![(10, 3, 1), (11, 12, 2)]
        );

        assert_eq!(remove_days(&days[..1]), (1, 3));
        let left = days_on_volume(&home, &root, &volume, &[], at(12 * DAY));
        assert_eq!(left.iter().map(|day| day.day).collect::<Vec<_>>(), vec![11]);
        let listed = |profile: &str| {
            LocalTrash::open(profile, home.join(profile))
                .list()
                .into_iter()
                .map(|entry| entry.file_name)
                .collect::<Vec<_>>()
        };
        assert_eq!(listed("a"), vec!["newest.txt"]);
        assert_eq!(listed("b"), vec!["newer.txt"]);
    }

    #[test]
    fn the_purge_of_profiles_that_do_not_run_reaches_each_trash_folder() {
        let temp = TempDir::new().expect("temp");
        let home = temp.path().join("trash");
        let on_volume = temp.path().join("volume/.vapor/trash");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let retention = Duration::from_secs(3_600);
        let discard = |folder: &Path, profile: &str, name: &str| {
            let file = root.join(name);
            fs::write(&file, b"x").expect("seed");
            LocalTrash::new(
                profile,
                folder.join(profile),
                TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            )
            .discard(&file, "cloud-delete", at(100), &|| true)
            .expect("discard");
        };
        discard(&home, "off", "home.txt");
        discard(&on_volume, "off", "volume.txt");
        discard(&on_volume, "running", "kept.txt");

        // A folder on the volume whose name is no profile of this
        // install can be the trash of another install.
        discard(&on_volume, "stranger", "theirs.txt");

        let purged = purge_profiles_that_do_not_run(
            &profile_folders_in(
                &home,
                std::slice::from_ref(&on_volume),
                &["off".to_string(), "running".to_string()],
            ),
            &["running".to_string()],
            retention,
            at(100 + 3_601),
        );
        assert_eq!(purged, 2, "both folders of the profile that does not run");
        assert_eq!(
            LocalTrash::open("running", on_volume.join("running"))
                .list()
                .len(),
            1
        );
        assert_eq!(
            LocalTrash::open("stranger", on_volume.join("stranger"))
                .list()
                .len(),
            1,
            "the trash of another install keeps its files"
        );
    }

    #[test]
    fn a_take_counts_no_running_discard_no_link_and_no_folder_of_another_install() {
        let temp = TempDir::new().expect("temp");
        let home = temp.path().join("trash");
        let on_volume = temp.path().join("volume/.vapor/trash");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let now = SystemTime::now();
        let long_ago = now - Duration::from_secs(10 * 24 * 60 * 60);
        let discard = |folder: &Path, profile: &str, name: &str, at: SystemTime| {
            let file = root.join(name);
            fs::write(&file, vec![1u8; 10]).expect("seed");
            let trash = LocalTrash::new(
                profile,
                folder.join(profile),
                TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            );
            let Disposition::Managed(id) = trash
                .discard(&file, "cloud-delete", at, &|| true)
                .expect("discard")
            else {
                panic!("the managed trash holds it");
            };
            folder.join(profile).join(id)
        };
        discard(&home, "mine", "old.txt", long_ago);
        discard(&on_volume, "mine", "on-volume.txt", long_ago);
        discard(&on_volume, "stranger", "theirs.txt", long_ago);
        // A discard that runs: the folder and the metadata are there,
        // and the item is not yet.
        let running = discard(&home, "mine", "moving.txt", now);
        fs::remove_file(running.join("moving.txt")).expect("the item is not moved in yet");
        // One step before: the folder alone.
        fs::create_dir(home.join("mine").join("9999999999999-0001")).expect("a new entry");
        #[cfg(unix)]
        {
            // A link where a folder of a profile would be, to a folder
            // that holds an old folder named like an entry.
            let photos = temp.path().join("photos");
            fs::create_dir_all(photos.join("2019-0704")).expect("photos");
            fs::File::open(photos.join("2019-0704"))
                .and_then(|folder| folder.set_modified(long_ago))
                .expect("an old folder");
            std::os::unix::fs::symlink(&photos, home.join("linked")).expect("link");
        }

        let volume = fs_ops::volume_of(&root).expect("volume");
        let folders = profile_folders_in(
            &home,
            std::slice::from_ref(&on_volume),
            &["mine".to_string()],
        );
        let days = days_in(&folders, &volume, now);
        let counted: Vec<&PathBuf> = days.iter().flat_map(|day| day.entries.iter()).collect();
        assert_eq!(counted.len(), 2, "{counted:?}");
        assert!(
            counted
                .iter()
                .all(|entry| !entry.starts_with(on_volume.join("stranger")))
        );
        assert_eq!(remove_days(&days).1, 20);
        assert!(running.is_dir(), "the discard that runs keeps its entry");
        #[cfg(unix)]
        assert!(temp.path().join("photos/2019-0704").is_dir());
        assert_eq!(
            LocalTrash::open("stranger", on_volume.join("stranger"))
                .list()
                .len(),
            1
        );
    }

    #[test]
    fn a_take_passes_over_an_entry_that_a_discard_fills() {
        let temp = TempDir::new().expect("temp");
        let home = temp.path().join("trash");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let now = SystemTime::now();
        let volume = fs_ops::volume_of(&root).expect("volume");
        let counted = |home: &Path| -> usize {
            days_in(&profile_folders_in(home, &[], &[]), &volume, now)
                .iter()
                .map(|day| day.entries.len())
                .sum()
        };

        // Each entry is marked from before its folder exists until the
        // discard returns.
        let marked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut watched = LocalTrash::new(
            "p",
            home.join("p"),
            TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        let (seen, folder) = (marked.clone(), home.join("p"));
        watched.before_move = Some(Arc::new(move || {
            let entries: Vec<bool> = fs::read_dir(&folder)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| is_filling(&entry.path()))
                .collect();
            seen.lock().expect("not poisoned").extend(entries);
        }));
        fs::write(root.join("a.txt"), b"a").expect("seed");
        let Disposition::Managed(id) = watched
            .discard(&root.join("a.txt"), "cloud-delete", now, &|| true)
            .expect("discard")
        else {
            panic!("the managed trash holds it");
        };
        assert_eq!(*marked.lock().expect("not poisoned"), vec![true]);
        assert!(!is_filling(&home.join("p").join(&id)));

        // An entry whose item is still copied in: its metadata and a
        // part of the item are there.
        let copying = home.join("p").join("1000000000000-0001");
        let mark = Filling::of(&copying);
        fs::create_dir_all(&copying).expect("entry");
        let entry = TrashEntry {
            id: "1000000000000-0001".to_string(),
            profile_id: "p".to_string(),
            original_path: root.join("big.bin"),
            file_name: "big.bin".to_string(),
            kind: "file".to_string(),
            reason: "cloud-delete".to_string(),
            discarded_at_ms: 1_000_000_000_000,
            size_bytes: 1_000_000,
        };
        fs::write(
            copying.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME),
            serde_json::to_vec(&entry).expect("meta"),
        )
        .expect("meta");
        fs::write(copying.join("big.bin"), vec![0u8; 10]).expect("a part of the item");
        assert_eq!(
            counted(&home),
            1,
            "a take counts an entry that a discard fills"
        );
        // A purge with no retention keeps it too.
        let later = now + Duration::from_secs(1);
        assert_eq!(purge_location(&home.join("p"), Duration::ZERO, later), 1);
        assert!(
            copying.join("big.bin").is_file(),
            "the purge removed an entry that a discard fills"
        );
        drop(mark);
        assert_eq!(counted(&home), 1);
    }

    #[test]
    fn the_trash_of_a_profile_that_does_not_run_is_purged_by_the_same_retention() {
        let temp = TempDir::new().expect("temp");
        let trash_root = temp.path().join("trash");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let retention = Duration::from_secs(3_600);
        let discard = |profile: &str, name: &str, at_seconds: u64| {
            let file = root.join(name);
            fs::write(&file, b"x").expect("seed");
            LocalTrash::new(
                profile,
                trash_root.join(profile),
                TrashSettings {
                    enabled: true,
                    retention,
                    use_system: false,
                },
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            )
            .discard(&file, "cloud-delete", at(at_seconds), &|| true)
            .expect("discard");
        };
        discard("running", "a.txt", 100);
        discard("removed", "old.txt", 100);
        discard("removed", "recent.txt", 100 + 3_000);

        let purge = purge_other_profiles_job(
            trash_root.clone(),
            Vec::new(),
            Vec::new(),
            vec!["running".to_string()],
            retention,
            at(100 + 3_601),
        );
        assert_eq!(purge(), 1, "only what is past the retention goes");
        let left = |profile: &str| {
            fs::read_dir(trash_root.join(profile))
                .map(|entries| entries.count())
                .unwrap_or(0)
        };
        assert_eq!(left("removed"), 1, "the recent entry stays");
        assert_eq!(left("running"), 1, "a running profile purges its own trash");
    }

    #[test]
    fn a_file_named_like_the_metadata_file_is_listed_and_restored() {
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        for name in ["meta.json", "META.JSON"] {
            let file = root.join(name);
            fs::write(&file, b"the user's own file").expect("seed");
            let Disposition::Managed(id) = trash
                .discard(&file, "cloud-delete", at(100), &|| true)
                .expect("discard")
            else {
                panic!("the managed trash holds it");
            };
            let listed = trash.list();
            assert_eq!(listed.len(), 1, "{name}: the entry reads as an entry");
            assert_eq!(listed[0].file_name, name);
            assert_eq!(trash.restore(&id).expect("restore"), file);
            assert_eq!(fs::read(&file).expect("read"), b"the user's own file");
            fs::remove_file(&file).expect("reset");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_whose_original_cannot_be_removed_keeps_the_copy() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let folder = temp.path().join("root/album");
        fs::create_dir_all(folder.join("locked")).expect("dirs");
        fs::write(folder.join("a.jpg"), b"a").expect("seed");
        fs::write(folder.join("locked/b.jpg"), b"b").expect("seed");
        // The folder can be read, so the copy is whole. Nothing can be
        // removed from `locked`, so the removal stops part way.
        fs::set_permissions(folder.join("locked"), fs::Permissions::from_mode(0o555))
            .expect("lock");
        let destination = temp.path().join("entry/album");
        fs::create_dir_all(destination.parent().unwrap()).expect("entry");

        let volume = fs_ops::volume_of(&folder).expect("volume");
        let moved = copy_then_remove(&folder, &destination, &volume, || None);
        fs::set_permissions(folder.join("locked"), fs::Permissions::from_mode(0o755)).ok();
        if moved.is_ok() {
            // Running as a user that permissions do not stop.
            return;
        }
        assert!(matches!(moved, Err(MoveError::CopiedNotRemoved(_))));
        assert_eq!(fs::read(destination.join("a.jpg")).expect("copy"), b"a");
        assert_eq!(
            fs::read(destination.join("locked/b.jpg")).expect("copy"),
            b"b",
            "the copy is whole, whatever is left of the original"
        );
    }

    #[test]
    fn a_discard_that_cannot_move_the_item_leaves_no_entry() {
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        // Nothing is at the path any more when the move runs.
        let gone = temp.path().join("root/gone.txt");
        assert!(
            trash
                .discard(&gone, "cloud-delete", at(100), &|| true)
                .is_err()
        );
        assert!(trash.list().is_empty());
        let leftovers = fs::read_dir(trash.root())
            .map(|entries| entries.count())
            .unwrap_or(0);
        assert_eq!(leftovers, 0, "no entry directory stays behind");
    }

    #[test]
    fn what_a_cut_off_discard_leaves_is_not_listed_and_does_not_stay_for_ever() {
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        let file = temp.path().join("root/kept.txt");
        fs::create_dir_all(file.parent().unwrap()).expect("root");
        fs::write(&file, b"kept").expect("seed");
        let Disposition::Managed(kept) = trash
            .discard(&file, "cloud-delete", at(10_000), &|| true)
            .expect("discard")
        else {
            panic!("managed");
        };

        // The metadata of a discard that was cut off before its move.
        let cut_off = trash.root().join("10000000-9999");
        fs::create_dir_all(&cut_off).expect("entry");
        let meta = TrashEntry {
            id: "10000000-9999".to_string(),
            profile_id: "default".to_string(),
            original_path: temp.path().join("root/never-moved.txt"),
            file_name: "never-moved.txt".to_string(),
            kind: "file".to_string(),
            reason: "cloud-delete".to_string(),
            discarded_at_ms: 10_000_000,
            size_bytes: 3,
        };
        fs::write(
            cut_off.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME),
            serde_json::to_vec(&meta).expect("meta"),
        )
        .expect("write meta");

        let ids: Vec<String> = trash.list().into_iter().map(|entry| entry.id).collect();
        assert_eq!(
            ids,
            vec![kept.clone()],
            "an entry with no payload is not listed"
        );
        // A discard in flight looks the same for a moment: it is left
        // alone until it is old enough.
        assert_eq!(trash.purge_expired(at(10_000 + 60)), 0);
        assert!(cut_off.exists());
        let later = at(10_000 + constants::trash::ENTRY_WITHOUT_PAYLOAD_SECONDS + 1);
        assert_eq!(trash.purge_expired(later), 2, "retention is one hour here");
        assert!(!cut_off.exists());
    }

    #[test]
    fn the_sync_roots_volume_holds_its_own_location_and_both_are_listed_purged_and_emptied() {
        let temp = TempDir::new().expect("temp");
        let mut trash = managed(&temp);
        // A second location stands in for the sync root's volume.
        let volume = temp.path().join("volume/.vapor/trash/default");
        trash.pinned_volume = Some(volume.clone());
        let on_volume = temp.path().join("volume/Vapor/a.txt");
        fs::create_dir_all(on_volume.parent().unwrap()).expect("root");
        fs::write(&on_volume, b"on the volume").expect("seed");

        let Disposition::Managed(id) = trash
            .discard(
                &on_volume,
                constants::trash::REASON_CLOUD_DELETE,
                at(100),
                &|| true,
            )
            .expect("discard")
        else {
            panic!("expected the managed trash");
        };
        assert!(
            volume.join(&id).join("a.txt").is_file(),
            "the entry lands on the sync root's volume"
        );
        assert!(
            !trash.root().join(&id).exists(),
            "nothing is written to the home location"
        );

        // An older entry in the home location, as if from before the
        // volume was in use.
        let home_entry = trash.root().join("1000-0000");
        fs::create_dir_all(&home_entry).expect("home entry");
        fs::write(home_entry.join("old.txt"), b"old").expect("payload");
        let meta = TrashEntry {
            id: "1000-0000".into(),
            profile_id: "default".into(),
            original_path: temp.path().join("volume/Vapor/old.txt"),
            file_name: "old.txt".into(),
            kind: "file".into(),
            reason: constants::trash::REASON_CLOUD_DELETE.into(),
            discarded_at_ms: 1_000,
            size_bytes: 3,
        };
        fs::write(
            home_entry.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME),
            serde_json::to_vec(&meta).expect("meta"),
        )
        .expect("write meta");

        let ids: Vec<String> = trash.list().into_iter().map(|entry| entry.id).collect();
        assert_eq!(ids, vec![id.clone(), "1000-0000".to_string()]);
        assert!(trash.entry("1000-0000").is_some() && trash.entry(&id).is_some());

        let landed = trash.restore(&id).expect("restore from the volume");
        assert_eq!(landed, on_volume);
        assert_eq!(fs::read(&on_volume).expect("restored"), b"on the volume");

        // The old home entry is past retention (3_600 s); the fresh
        // one on the volume is not.
        fs::write(&on_volume, b"again").expect("seed again");
        trash
            .discard(
                &on_volume,
                constants::trash::REASON_CLOUD_DELETE,
                at(5_000),
                &|| true,
            )
            .expect("discard again");
        assert_eq!(trash.purge_expired(at(5_000)), 1);
        assert_eq!(trash.list().len(), 1);
        assert_eq!(trash.empty(), 1);
        assert!(trash.list().is_empty());
    }

    #[test]
    fn restoring_onto_an_occupied_path_lands_beside_it() {
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        let file = temp.path().join("root/report.pdf");
        fs::create_dir_all(file.parent().unwrap()).expect("root");
        fs::write(&file, b"old").expect("seed");
        let Disposition::Managed(id) = trash
            .discard(
                &file,
                constants::trash::REASON_CLOUD_DELETE,
                at(100),
                &|| true,
            )
            .expect("discard")
        else {
            panic!("managed");
        };
        fs::write(&file, b"new").expect("a new file took the name");
        let landed = trash.restore(&id).expect("restore");
        assert_eq!(
            landed,
            file.with_file_name(format!("report~restored-{id}.pdf"))
        );
        assert_eq!(fs::read(&landed).expect("restored"), b"old");
        assert_eq!(fs::read(&file).expect("kept"), b"new");
    }

    #[test]
    fn a_directory_is_discarded_whole_and_purged_after_retention() {
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        let dir = temp.path().join("root/project");
        fs::create_dir_all(dir.join("src")).expect("dir");
        fs::write(dir.join("src/main.rs"), b"fn main() {}").expect("file");
        let Disposition::Managed(id) = trash
            .discard(
                &dir,
                constants::trash::REASON_MIRROR_DELETE,
                at(100),
                &|| true,
            )
            .expect("discard")
        else {
            panic!("managed");
        };
        assert!(!dir.exists());
        let entry = trash.entry(&id).expect("entry");
        assert_eq!(entry.kind, "directory");
        assert_eq!(entry.size_bytes, 12);
        assert!(trash.root().join(&id).join("project/src/main.rs").is_file());

        assert_eq!(trash.purge_expired(at(100 + 3_599)), 0, "inside retention");
        assert_eq!(trash.purge_expired(at(100 + 3_601)), 1, "past retention");
        assert!(trash.list().is_empty());
    }

    #[test]
    fn the_user_trash_is_tried_first_and_the_managed_trash_catches_its_refusal() {
        let temp = TempDir::new().expect("temp");
        let bin = Arc::new(vapor_platform::InMemoryTrashBin::new(
            temp.path().join("bin"),
        ));
        let settings = TrashSettings {
            enabled: true,
            retention: Duration::from_secs(60),
            use_system: true,
        };
        let trash = LocalTrash::new("default", temp.path().join("trash"), settings, bin.clone());
        let file = temp.path().join("a.txt");
        fs::write(&file, b"a").expect("seed");
        let disposition = trash
            .discard(&file, "test", at(1), &|| true)
            .expect("discard");
        assert!(
            matches!(disposition, Disposition::System(_)),
            "{disposition:?}"
        );
        assert_eq!(bin.moved().len(), 1);
        assert!(trash.list().is_empty());

        let refusing = LocalTrash::new(
            "default",
            temp.path().join("trash"),
            settings,
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        let other = temp.path().join("b.txt");
        fs::write(&other, b"b").expect("seed");
        let disposition = refusing
            .discard(&other, "test", at(2), &|| true)
            .expect("discard");
        assert!(
            matches!(disposition, Disposition::Managed(_)),
            "{disposition:?}"
        );
        assert_eq!(refusing.list().len(), 1);
    }

    #[test]
    fn a_disabled_trash_unlinks() {
        let temp = TempDir::new().expect("temp");
        let mut trash = managed(&temp);
        trash.configure(TrashSettings {
            enabled: false,
            ..TrashSettings::default()
        });
        let file = temp.path().join("gone.txt");
        fs::write(&file, b"x").expect("seed");
        assert_eq!(
            trash
                .discard(&file, "test", at(1), &|| true)
                .expect("discard"),
            Disposition::Removed
        );
        assert!(!file.exists());
        assert!(trash.list().is_empty());
    }

    #[test]
    fn a_sync_root_that_is_another_folder_stops_the_discard_at_each_step() {
        // Each way to discard, with the number of times that it asks
        // for the sync root: before its first look at the item, and
        // right before each step that moves or removes the item.
        type Make = fn(&TempDir) -> LocalTrash;
        let ways: [(&str, Make, usize); 4] = [
            ("the managed trash", |temp| managed(temp), 2),
            (
                "the trash is off",
                |temp| {
                    let mut trash = managed(temp);
                    trash.configure(TrashSettings {
                        enabled: false,
                        ..TrashSettings::default()
                    });
                    trash
                },
                2,
            ),
            (
                "the user trash",
                |temp| {
                    LocalTrash::new(
                        "default",
                        temp.path().join("trash"),
                        TrashSettings {
                            enabled: true,
                            retention: Duration::from_secs(60),
                            use_system: true,
                        },
                        Arc::new(vapor_platform::InMemoryTrashBin::new(
                            temp.path().join("bin"),
                        )),
                    )
                },
                2,
            ),
            (
                "a copy to another volume",
                |temp| {
                    let mut trash = managed(temp);
                    trash.rename_crosses_devices = true;
                    trash
                },
                3,
            ),
        ];
        for (way, make, questions) in ways {
            // The root is the adopted folder for `yes` questions, and
            // another folder from then on.
            for yes in 0..=questions {
                let temp = TempDir::new().expect("temp");
                let trash = make(&temp);
                let file = temp.path().join("root/a.txt");
                fs::create_dir_all(file.parent().unwrap()).expect("root");
                fs::write(&file, b"a").expect("seed");
                let asked = std::cell::Cell::new(0);
                let root_is_there = || {
                    asked.set(asked.get() + 1);
                    asked.get() <= yes
                };

                let result = trash.discard(&file, "test", at(1), &root_is_there);

                let case = format!("{way}, the root left after {yes} of {questions} looks");
                if yes == questions {
                    result.expect("the root stayed: the item goes");
                    assert_eq!(asked.get(), questions, "{case}");
                    assert!(!file.exists(), "{case}");
                    continue;
                }
                let error = result.expect_err("the root left");
                assert!(
                    crate::root_identity::is_not_the_adopted_root(&error),
                    "{case}: {error}"
                );
                assert_eq!(asked.get(), yes + 1, "{case}: a step ran after the no");
                assert_eq!(fs::read(&file).expect("the item stays"), b"a", "{case}");
                assert!(trash.list().is_empty(), "{case}: an entry for no item");
            }
        }
    }

    /// A trash over a folder of `temp` as its sync root, with a list of
    /// mounts that the test sets.
    fn guarded(temp: &TempDir) -> (LocalTrash, PathBuf, Arc<vapor_platform::InMemoryMountTable>) {
        let root = vapor_shared::paths::canonicalize(temp.path())
            .expect("temp")
            .join("root");
        fs::create_dir_all(root.join("folder/sub")).expect("folders");
        fs::write(root.join("folder/sub/synced.txt"), b"synced").expect("file");
        let mounts = Arc::new(vapor_platform::InMemoryMountTable::new([PathBuf::from(
            "/",
        )]));
        let trash = managed(temp)
            .with_sync_root(Some(root.clone()))
            .with_mounts(mounts.clone());
        (trash, root, mounts)
    }

    /// The folder that an entry of `trash` holds: where a folder lands.
    fn landed_folder(trash: &LocalTrash) -> PathBuf {
        let entry = fs::read_dir(trash.root())
            .expect("the trash")
            .flatten()
            .next()
            .expect("an entry");
        vapor_shared::paths::canonicalize(&entry.path().join("folder")).expect("landed")
    }

    #[test]
    fn a_folder_that_holds_a_disk_does_not_move() {
        let temp = TempDir::new().expect("temp");
        let (trash, root, mounts) = guarded(&temp);
        mounts.mount(root.join("folder/sub"));
        let error = trash
            .discard(
                &root.join("folder"),
                constants::trash::REASON_MIRROR_DELETE,
                at(100),
                &|| true,
            )
            .expect_err("a disk is inside");
        assert!(fs_ops::is_on_another_volume(&error), "{error}");
        assert!(root.join("folder/sub/synced.txt").is_file());
        assert!(trash.list().is_empty());
    }

    #[test]
    fn a_disk_mounted_as_the_folder_moves_goes_back_with_it() {
        let temp = TempDir::new().expect("temp");
        let (mut trash, root, mounts) = guarded(&temp);
        // The disk is mounted between the look and the move. It moves
        // with the folder, and the mounts list it under the new path.
        let home = trash.root().to_path_buf();
        let seen = mounts.clone();
        trash.after_move = Some(Arc::new(move || {
            let probe = LocalTrash::open("default", home.clone());
            seen.mount(landed_folder(&probe).join("sub"));
        }));
        let error = trash
            .discard(
                &root.join("folder"),
                constants::trash::REASON_MIRROR_DELETE,
                at(100),
                &|| true,
            )
            .expect_err("the disk went with the folder");
        assert!(fs_ops::is_on_another_volume(&error), "{error}");
        assert!(
            root.join("folder/sub/synced.txt").is_file(),
            "the folder is back with what it holds"
        );
        assert!(trash.list().is_empty(), "no entry stays");
        assert_eq!(
            fs::read_dir(trash.root()).expect("the trash").count(),
            0,
            "no entry directory stays"
        );
    }

    #[test]
    fn a_disk_mounted_while_the_folder_is_copied_keeps_the_folder_and_no_copy() {
        let temp = TempDir::new().expect("temp");
        let (mut trash, root, mounts) = guarded(&temp);
        trash.rename_crosses_devices = true;
        let disk = root.join("folder/sub");
        let seen = mounts.clone();
        trash.before_move = Some(Arc::new(move || seen.mount(disk.clone())));
        let error = trash
            .discard(
                &root.join("folder"),
                constants::trash::REASON_MIRROR_DELETE,
                at(100),
                &|| true,
            )
            .expect_err("a disk came during the copy");
        assert!(fs_ops::is_on_another_volume(&error), "{error}");
        assert!(
            root.join("folder/sub/synced.txt").is_file(),
            "nothing is removed"
        );
        assert_eq!(
            fs::read_dir(trash.root()).expect("the trash").count(),
            0,
            "the copy goes"
        );
    }

    #[test]
    fn a_folder_that_cannot_go_back_stays_listed_with_its_disk() {
        let temp = TempDir::new().expect("temp");
        let (mut trash, root, mounts) = guarded(&temp);
        let home = trash.root().to_path_buf();
        let seen = mounts.clone();
        let taken = root.join("folder");
        // As the folder moves, a disk is mounted in it, and another
        // folder takes its old path.
        trash.after_move = Some(Arc::new(move || {
            let probe = LocalTrash::open("default", home.clone());
            seen.mount(landed_folder(&probe).join("sub"));
            fs::create_dir(&taken).expect("another folder");
            fs::write(taken.join("new.txt"), b"new").expect("its file");
        }));
        let Disposition::Managed(id) = trash
            .discard(
                &root.join("folder"),
                constants::trash::REASON_MIRROR_DELETE,
                at(100),
                &|| true,
            )
            .expect("the folder moved, with the disk")
        else {
            panic!("managed");
        };
        assert_eq!(fs::read(root.join("folder/new.txt")).expect("kept"), b"new");
        let entry = trash.entry(&id).expect("the item is listed");
        assert_eq!(entry.original_path, root.join("folder"));

        // The disk left, and the other folder went. The item comes back.
        trash.after_move = None;
        fs::remove_dir_all(root.join("folder")).expect("the other folder goes");
        assert_eq!(trash.restore(&id).expect("restore"), root.join("folder"));
        assert!(root.join("folder/sub/synced.txt").is_file());
    }

    #[test]
    fn a_disabled_trash_takes_no_part_of_a_folder_that_holds_a_disk() {
        let temp = TempDir::new().expect("temp");
        let (mut trash, root, mounts) = guarded(&temp);
        fs::write(root.join("folder/a.txt"), b"a").expect("a file beside the disk");
        mounts.mount(root.join("folder/sub"));
        trash.configure(TrashSettings {
            enabled: false,
            ..TrashSettings::default()
        });
        let error = trash
            .discard(&root.join("folder"), "test", at(100), &|| true)
            .expect_err("a disk is inside");
        assert!(fs_ops::is_on_another_volume(&error), "{error}");
        assert!(
            root.join("folder/a.txt").is_file(),
            "the folder stays whole"
        );
        assert!(root.join("folder/sub/synced.txt").is_file());
    }

    #[test]
    fn a_folder_that_cannot_go_back_from_the_user_trash_moves_to_this_one() {
        let temp = TempDir::new().expect("temp");
        let (_unused, root, mounts) = guarded(&temp);
        let bin = temp.path().join("bin");
        let mut trash = LocalTrash::new(
            "default",
            temp.path().join("trash/default"),
            TrashSettings {
                enabled: true,
                retention: Duration::from_secs(3_600),
                use_system: true,
            },
            Arc::new(vapor_platform::InMemoryTrashBin::new(bin.clone())),
        )
        .with_sync_root(Some(root.clone()))
        .with_mounts(mounts.clone());
        let (seen, taken) = (mounts.clone(), root.join("folder"));
        // As the folder moves to the user trash, a disk is mounted in
        // it, and another folder takes its old path.
        trash.after_move = Some(Arc::new(move || {
            let landed = vapor_shared::paths::canonicalize(&bin.join("folder")).expect("landed");
            seen.mount(landed.join("sub"));
            fs::create_dir(&taken).expect("another folder");
            fs::write(taken.join("new.txt"), b"new").expect("its file");
        }));
        let Disposition::Managed(id) = trash
            .discard(
                &root.join("folder"),
                constants::trash::REASON_MIRROR_DELETE,
                at(100),
                &|| true,
            )
            .expect("the folder moved, with the disk")
        else {
            panic!("the trash that guards a disk holds it");
        };
        assert!(!temp.path().join("bin/folder").exists());
        let entry = trash.entry(&id).expect("the item is listed");
        assert_eq!(entry.original_path, root.join("folder"));
        assert!(
            landed_folder(&trash).join("sub/synced.txt").is_file(),
            "the folder is whole in this trash"
        );
        assert_eq!(fs::read(root.join("folder/new.txt")).expect("kept"), b"new");
    }

    /// A host whose list of the mounts misses volumes gets a walk of the
    /// folder, which finds no other volume in a plain folder.
    #[test]
    fn a_list_that_misses_volumes_moves_a_plain_folder() {
        let temp = TempDir::new().expect("temp");
        let (trash, root, mounts) = guarded(&temp);
        mounts.set_misses_volumes(true);
        assert!(matches!(
            trash.discard(&root.join("folder"), "test", at(100), &|| true),
            Ok(Disposition::Managed(_))
        ));
        assert!(!root.join("folder").exists());
    }

    #[test]
    fn a_folder_goes_to_the_trash_on_a_worker_only() {
        let temp = TempDir::new().expect("temp");
        let (mut trash, root, _mounts) = guarded(&temp);
        let error = trash
            .discard_without_copy(&root.join("folder"), "test", at(100))
            .expect_err("the tick thread walks no folder");
        assert_eq!(error.kind(), io::ErrorKind::CrossesDevices);
        assert!(root.join("folder/sub/synced.txt").is_file());

        trash.configure(TrashSettings {
            enabled: false,
            ..TrashSettings::default()
        });
        assert_eq!(
            trash
                .discard_without_copy(&root.join("folder"), "test", at(100))
                .expect_err("a removal walks the folder too")
                .kind(),
            io::ErrorKind::CrossesDevices
        );
        assert_eq!(
            trash
                .discard(&root.join("folder"), "test", at(100), &|| true)
                .expect("a worker removes it"),
            Disposition::Removed
        );
        assert!(!root.join("folder").exists());
    }

    /// `/dev` is on a device of its own: a sync root there makes every
    /// item of the test an item of another volume.
    #[cfg(unix)]
    #[test]
    fn an_item_on_another_volume_than_the_sync_root_stays() {
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp).with_sync_root(Some(PathBuf::from("/dev")));
        let file = temp.path().join("of-a-disk.txt");
        fs::write(&file, b"disk").expect("file");
        let error = trash
            .discard_without_copy(&file, "test", at(100))
            .expect_err("another volume");
        assert!(fs_ops::is_on_another_volume(&error), "{error}");
        assert!(file.is_file());
        assert!(trash.list().is_empty());
    }

    #[test]
    fn entry_ids_never_escape_the_trash_root() {
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        assert!(trash.entry("../../etc").is_none());
        assert!(trash.restore("../x").is_err());
    }

    /// Tests with real disk images. They make, attach, and detach
    /// images, which a contributor's Mac must not do: they run in a Tier
    /// VM guest (`tools/vm/workloads/disks.sh`), and refuse to run where
    /// the read-only share of a guest is missing.
    #[cfg(target_os = "macos")]
    mod in_a_guest {
        use super::*;
        use std::process::Command;
        use std::sync::Mutex;

        /// A disk image of 16 MB that a test attaches over a folder.
        struct RealDisk {
            image: PathBuf,
            device: Option<String>,
        }

        impl RealDisk {
            fn made(image: &Path) -> Self {
                assert!(
                    Path::new("/Volumes/My Shared Files/stage").is_dir(),
                    "attaches disk images: runs in a Tier VM guest only"
                );
                let made = Command::new("hdiutil")
                    .args(["create", "-quiet", "-size", "16m", "-fs", "APFS"])
                    .args(["-volname", "vapor-test"])
                    .arg(image)
                    .status()
                    .expect("hdiutil");
                assert!(made.success(), "hdiutil create");
                Self {
                    image: image.to_path_buf(),
                    device: None,
                }
            }

            /// Attaches the disk over the folder `at`, and writes a file
            /// on it.
            fn attach_at(&mut self, at: &Path) {
                let attached = Command::new("hdiutil")
                    .args(["attach", "-nobrowse", "-noautoopen", "-mountpoint"])
                    .arg(at)
                    .arg(&self.image)
                    .output()
                    .expect("hdiutil");
                assert!(
                    attached.status.success(),
                    "hdiutil attach: {}",
                    String::from_utf8_lossy(&attached.stderr)
                );
                self.device = String::from_utf8_lossy(&attached.stdout)
                    .lines()
                    .filter_map(|line| line.split_whitespace().next())
                    .find(|word| word.starts_with("/dev/disk"))
                    .map(str::to_owned);
                fs::write(at.join("of-the-disk.txt"), b"disk").expect("a file of the disk");
            }

            /// Detaches the disk by its device: its mount point can
            /// have moved with a folder.
            fn detach(&mut self) {
                let Some(device) = self.device.take() else {
                    return;
                };
                let detached = Command::new("hdiutil")
                    .args(["detach", "-quiet"])
                    .arg(&device)
                    .status()
                    .is_ok_and(|status| status.success());
                if !detached {
                    let _ = Command::new("hdiutil")
                        .args(["detach", "-quiet", "-force"])
                        .arg(&device)
                        .status();
                }
            }
        }

        impl Drop for RealDisk {
            fn drop(&mut self) {
                self.detach();
                let _ = fs::remove_file(&self.image);
            }
        }

        /// A sync root with `folder/sub/synced.txt` in it, under `temp`.
        fn root_in(temp: &TempDir) -> PathBuf {
            let root = vapor_shared::paths::canonicalize(temp.path())
                .expect("temp")
                .join("root");
            fs::create_dir_all(root.join("folder/sub")).expect("folders");
            fs::write(root.join("folder/sub/synced.txt"), b"synced").expect("file");
            root
        }

        /// A hook that attaches `disk` over `at` the first time it runs.
        fn attaches(disk: &Arc<Mutex<RealDisk>>, at: PathBuf) -> Arc<dyn Fn() + Send + Sync> {
            let disk = disk.clone();
            Arc::new(move || {
                let mut disk = disk.lock().expect("disk");
                if disk.device.is_none() {
                    disk.attach_at(&at);
                }
            })
        }

        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn a_disk_mounted_as_the_folder_moves_on_its_volume_goes_back_with_it() {
            let temp = TempDir::new().expect("temp");
            let root = root_in(&temp);
            let disk = Arc::new(Mutex::new(RealDisk::made(&temp.path().join("disk.dmg"))));
            let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
            assert_eq!(trash.location_for(&root.join("folder")), trash.root());
            // Between the look for a disk and the move.
            trash.before_move = Some(attaches(&disk, root.join("folder/sub")));

            let error = trash
                .discard(
                    &root.join("folder"),
                    constants::trash::REASON_MIRROR_DELETE,
                    at(100),
                    &|| true,
                )
                .expect_err("the disk went with the folder");
            assert!(fs_ops::is_on_another_volume(&error), "{error}");
            assert!(
                root.join("folder/sub/of-the-disk.txt").is_file(),
                "the folder is back, with the disk in it"
            );
            assert!(trash.list().is_empty());
            assert_eq!(fs::read_dir(trash.root()).expect("the trash").count(), 0);

            disk.lock().expect("disk").detach();
            assert!(root.join("folder/sub/synced.txt").is_file());
        }

        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn a_disk_mounted_before_a_copy_to_another_volume_keeps_the_folder_and_no_copy() {
            let temp = TempDir::new().expect("temp");
            let root = root_in(&temp);
            // The trash is on a volume of its own: the folder goes there
            // as a copy.
            let mut volume = RealDisk::made(&temp.path().join("trash.dmg"));
            let trash_volume = temp.path().join("trash-volume");
            fs::create_dir(&trash_volume).expect("mount point");
            volume.attach_at(&trash_volume);
            let disk = Arc::new(Mutex::new(RealDisk::made(&temp.path().join("disk.dmg"))));
            let mut trash = LocalTrash::new(
                "default",
                trash_volume.join("trash/default"),
                TrashSettings {
                    enabled: true,
                    retention: Duration::from_secs(3_600),
                    use_system: false,
                },
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            )
            .with_sync_root(Some(root.clone()));
            assert_eq!(
                trash.location_for(&root.join("folder")),
                trash.root(),
                "the volume of the root takes no trash folder, so the folder is copied"
            );
            trash.before_move = Some(attaches(&disk, root.join("folder/sub")));

            let error = trash
                .discard(
                    &root.join("folder"),
                    constants::trash::REASON_MIRROR_DELETE,
                    at(100),
                    &|| true,
                )
                .expect_err("a disk came before the copy");
            assert!(fs_ops::is_on_another_volume(&error), "{error}");
            assert!(root.join("folder/sub/of-the-disk.txt").is_file());
            assert!(trash.list().is_empty());
            assert_eq!(
                fs::read_dir(trash.root()).expect("the trash").count(),
                0,
                "the copy goes"
            );

            disk.lock().expect("disk").detach();
            assert!(root.join("folder/sub/synced.txt").is_file());
        }

        /// A disk that comes at the folder above an item, between the
        /// look at the item and its move, holds an item of the same
        /// name. That item is not the one that was looked at, and stays.
        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn a_disk_mounted_above_an_item_as_it_goes_keeps_its_own_item() {
            let temp = TempDir::new().expect("temp");
            let root = root_in(&temp);
            let item = root.join("folder/sub/synced.txt");
            let disk = Arc::new(Mutex::new(RealDisk::made(&temp.path().join("disk.dmg"))));
            let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
            let (hooked, above) = (disk.clone(), root.join("folder/sub"));
            trash.before_move = Some(Arc::new(move || {
                let mut disk = hooked.lock().expect("disk");
                if disk.device.is_none() {
                    disk.attach_at(&above);
                    fs::write(above.join("synced.txt"), b"of the disk").expect("its item");
                }
            }));

            let error = trash
                .discard(
                    &item,
                    constants::trash::REASON_MIRROR_DELETE,
                    at(100),
                    &|| true,
                )
                .expect_err("the item of the disk stays");
            assert!(fs_ops::is_on_another_volume(&error), "{error}");
            assert_eq!(
                fs::read(&item).expect("the item of the disk"),
                b"of the disk"
            );
            assert!(trash.list().is_empty());
            assert_eq!(fs::read_dir(trash.root()).expect("the trash").count(), 0);
            assert!(
                !root.join("folder/sub/.vapor").exists(),
                "no trash folder on the disk"
            );

            disk.lock().expect("disk").detach();
            assert_eq!(fs::read(&item).expect("the item"), b"synced");
        }

        /// A host whose list of the mounts misses a volume: the walk of
        /// the folder finds the disk.
        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn a_disk_that_the_list_misses_is_found_in_the_folder() {
            let temp = TempDir::new().expect("temp");
            let root = root_in(&temp);
            let mounts = Arc::new(vapor_platform::InMemoryMountTable::new([]));
            mounts.set_misses_volumes(true);
            let trash = managed(&temp)
                .with_sync_root(Some(root.clone()))
                .with_mounts(mounts);
            let mut disk = RealDisk::made(&temp.path().join("disk.dmg"));
            disk.attach_at(&root.join("folder/sub"));

            let error = trash
                .discard(&root.join("folder"), "test", at(100), &|| true)
                .expect_err("a disk is in the folder");
            assert!(fs_ops::is_on_another_volume(&error), "{error}");
            assert!(root.join("folder/sub/of-the-disk.txt").is_file());

            disk.detach();
            assert!(matches!(
                trash.discard(&root.join("folder"), "test", at(100), &|| true),
                Ok(Disposition::Managed(_))
            ));
        }

        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn a_restore_writes_nothing_on_a_disk_mounted_under_the_root() {
            let temp = TempDir::new().expect("temp");
            let root = root_in(&temp);
            let item = root.join("folder/sub/synced.txt");
            let trash = managed(&temp).with_sync_root(Some(root.clone()));
            let Disposition::Managed(id) = trash
                .discard(
                    &item,
                    constants::trash::REASON_CLOUD_DELETE,
                    at(100),
                    &|| true,
                )
                .expect("the file goes")
            else {
                panic!("managed");
            };
            let mut disk = RealDisk::made(&temp.path().join("disk.dmg"));
            disk.attach_at(&root.join("folder/sub"));

            let error = trash.restore(&id).expect_err("the folder is on a disk");
            assert!(fs_ops::is_on_another_volume(&error), "{error}");
            assert_eq!(
                fs::read_dir(root.join("folder/sub"))
                    .expect("the disk")
                    .flatten()
                    .map(|entry| entry.file_name())
                    .filter(|name| !name.to_string_lossy().starts_with('.'))
                    .collect::<Vec<_>>(),
                ["of-the-disk.txt"],
                "nothing is written on the disk"
            );
            assert!(trash.entry(&id).is_some(), "the entry stays");

            disk.detach();
            assert_eq!(trash.restore(&id).expect("restored"), item);
            assert_eq!(fs::read(&item).expect("back"), b"synced");
        }

        #[test]
        #[ignore = "attaches disk images: run it in a Tier VM guest (tools/vm/workloads/disks.sh)"]
        fn the_purge_takes_no_file_of_a_disk_mounted_in_an_item() {
            let temp = TempDir::new().expect("temp");
            let root = root_in(&temp);
            let trash = managed(&temp).with_sync_root(Some(root.clone()));
            let Disposition::Managed(id) = trash
                .discard(
                    &root.join("folder"),
                    constants::trash::REASON_MIRROR_DELETE,
                    at(100),
                    &|| true,
                )
                .expect("the folder goes")
            else {
                panic!("managed");
            };
            let landed = landed_folder(&trash);
            let mut disk = RealDisk::made(&temp.path().join("disk.dmg"));
            disk.attach_at(&landed.join("sub"));

            let expired = at(100 + 3_601);
            trash.purge_expired(expired);
            assert!(
                landed.join("sub/of-the-disk.txt").is_file(),
                "the file of the disk stays"
            );
            assert!(trash.entry(&id).is_some(), "the item stays listed");

            disk.detach();
            trash.purge_expired(expired);
            assert!(
                trash.entry(&id).is_none(),
                "the item goes when the disk left"
            );
            assert!(!landed.exists());
        }
    }
}
