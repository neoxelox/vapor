//! The managed trash: where a file goes when Vapor itself removes it
//! from this device, so a wrong deletion can be undone here without
//! the cloud's own trash (which the filesystem provider does not have).
//!
//! Layout: `vapor_dir/trash/<profile>/<entry id>/` holds the payload
//! under its original file name and a `meta.json` next to it with the
//! original path, when and why it was discarded. A sync root on
//! another volume (an external drive) gets a second location on that
//! volume, `<volume root>/.vapor/volume-trash/<install>/<profile>/`,
//! with the same layout, so a discard there is a rename on that drive
//! and never a copy onto this one; both locations are listed, restored
//! from, and purged together. `<install>` is a hash of the `deviceId`,
//! so two installs on one device never share an entry. Entries older
//! than the retention window are purged by the daemon. With
//! `trash.useSystem` the user's own trash is tried first (the Finder's
//! Trash on macOS) and the managed trash is the fallback, so a discard
//! never silently degrades to an unlink.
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
use sha2::{Digest, Sha256};
use vapor_platform::TrashBin;
use vapor_platform::fs_ops::{self, FirstFailure};
use vapor_platform::mounts::{self, MountTable, NameRule, NativeMountTable};
use vapor_platform::{Hold as HeldBy, OpenFiles};
use vapor_shared::constants;

use crate::files_aside::{FileAside, WaitingFiles};
use crate::trash_copies::{CopyOf, TrashCopies};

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
    /// Nowhere: it stays `at` this path. That is its own path, or the one
    /// of a conflict copy when another file took its name in the meantime.
    /// `why` is a part of a sentence that a user reads. With none, it is not
    /// the item that the caller judged ([`Takes`]).
    Kept { at: PathBuf, why: Option<String> },
}

/// The size and the modification time of a file, which tell whether it is
/// still the file that somebody looked at.
pub type SizeAndTime = (u64, Option<SystemTime>);

/// [`SizeAndTime`] of the file at `path`; `None` for a folder and for a
/// path with nothing at it.
pub fn size_and_time(path: &Path) -> Option<SizeAndTime> {
    let metadata = fs::symlink_metadata(path).ok()?;
    metadata
        .is_file()
        .then(|| (metadata.len(), metadata.modified().ok()))
}

/// What a discard may take. A program can save a file between the look
/// that decided for the discard and the move, which goes by path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    /// Whatever is at the path.
    WhatIsThere,
    /// The file that was judged. The discard compares after its move, and
    /// puts back another one.
    TheJudged(SizeAndTime),
    /// With the trash off, an item that did not change after this time, and
    /// in which nothing did. With the trash on, whatever is at the path: it
    /// can come back.
    UnchangedSince(SystemTime),
    /// With the trash off, a folder that holds only files that an OS wrote
    /// into it. With the trash on, whatever is at the path.
    OnlyFilesOfAnOs,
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
    /// The folder of this install in the trash of a volume
    /// ([`vapor_shared::runtime_paths::volume_trash_scope`]). `None`
    /// keeps no location on another volume.
    volume_scope: Option<String>,
    /// The device id of this install, for the name of a conflict copy.
    device_id: String,
    /// The copies that a person opened, of every profile.
    copies: Option<TrashCopies>,
    /// Tests stand in a second location without a second volume.
    #[cfg(test)]
    pub(crate) pinned_volume: Option<PathBuf>,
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
    /// Runs between the look at an item that is aside and its removal.
    #[cfg(test)]
    pub(crate) after_look: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Tests copy a tree in parts of this many entries.
    #[cfg(test)]
    pub(crate) copy_room: Option<usize>,
    /// Tests stand in a folder with a device of its own that no list of
    /// mounts holds (a btrfs subvolume), which the walk of a folder finds.
    #[cfg(test)]
    pub(crate) volume_with_no_mount_point: Arc<std::sync::Mutex<Option<PathBuf>>>,
    settings: TrashSettings,
    system: Arc<dyn TrashBin>,
    /// Who can say which program has a file open.
    programs: Arc<dyn OpenFiles>,
    /// Where a file that goes for good waits for the pass of the daemon
    /// that asks about all of them. With none, the trash asks itself.
    waiting: Option<Arc<WaitingFiles>>,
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
            .field("volume_scope", &self.volume_scope)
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
            copies: root.parent().and_then(TrashCopies::next_to),
            root,
            sync_root: None,
            volume_scope: None,
            device_id: String::new(),
            #[cfg(test)]
            pinned_volume: None,
            #[cfg(test)]
            rename_crosses_devices: false,
            #[cfg(test)]
            before_move: None,
            #[cfg(test)]
            after_move: None,
            #[cfg(test)]
            after_look: None,
            #[cfg(test)]
            copy_room: None,
            #[cfg(test)]
            volume_with_no_mount_point: Arc::default(),
            settings,
            system,
            programs: crate::files_aside::programs_of_this_device(),
            waiting: None,
            mounts: Arc::new(NativeMountTable::for_current_host()),
            sequence: AtomicU64::new(0),
        }
    }

    /// Hands the files that go for good to the passes of the daemon.
    pub fn with_waiting_files(mut self, waiting: Arc<WaitingFiles>) -> Self {
        self.waiting = Some(waiting);
        self
    }

    /// Other programs than the ones of the host.
    #[cfg(test)]
    pub(crate) fn with_programs(mut self, programs: Arc<dyn OpenFiles>) -> Self {
        self.programs = programs;
        self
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

    /// Names the copies that a person opened. The trash of another volume
    /// does not lie next to them.
    pub fn with_copies(mut self, copies: Option<TrashCopies>) -> Self {
        self.copies = copies;
        self
    }

    /// The local folder that syncs, when the trash knows it.
    pub fn sync_root(&self) -> Option<&Path> {
        self.sync_root.as_deref()
    }

    /// Names the device id of this install, from `vapor.json`. The
    /// trash folder of a volume keeps a folder for each install, named
    /// after its device id. With no device id the trash keeps no
    /// location on another volume: a discard there is copied to the
    /// trash of the runtime directory.
    pub fn with_device_id(mut self, device_id: &str) -> Self {
        self.volume_scope = vapor_shared::runtime_paths::volume_trash_scope(device_id);
        self.with_copies_named_after(device_id)
    }

    /// Names the device id that the name of a conflict copy holds, for a
    /// device whose id is not in `vapor.json` yet.
    pub fn with_copies_named_after(mut self, device_id: &str) -> Self {
        self.device_id = device_id.to_string();
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder of this install in the trash of a volume, when the
    /// trash keeps one.
    #[cfg(test)]
    pub(crate) fn volume_scope(&self) -> Option<&str> {
        self.volume_scope.as_deref()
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
        let scope = self.volume_scope.as_deref()?;
        volume_trash_folder(path, &self.root, scope)
            .ok()
            .flatten()
            .map(|folder| folder.join(&self.profile_id))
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
                    let fields = [
                        ("volume_trash", volume.display().to_string()),
                        ("error", error.to_string()),
                    ];
                    let message = "The sync root's volume refused a trash directory; the item is copied to the runtime directory's trash instead";
                    if first_refusal_on_the_volume_of(&volume, "copies") {
                        crate::logging::warning(message, &fields);
                    } else {
                        crate::logging::debug(message, &fields);
                    }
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
            volume_scope: self.volume_scope.clone(),
            device_id: self.device_id.clone(),
            copies: self.copies.clone(),
            #[cfg(test)]
            pinned_volume: self.pinned_volume.clone(),
            #[cfg(test)]
            rename_crosses_devices: self.rename_crosses_devices,
            #[cfg(test)]
            before_move: self.before_move.clone(),
            #[cfg(test)]
            after_move: self.after_move.clone(),
            #[cfg(test)]
            after_look: self.after_look.clone(),
            #[cfg(test)]
            copy_room: self.copy_room,
            #[cfg(test)]
            volume_with_no_mount_point: self.volume_with_no_mount_point.clone(),
            settings,
            system: self.system.clone(),
            programs: self.programs.clone(),
            waiting: self.waiting.clone(),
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
        self.discard_as(
            path,
            path,
            Takes::WhatIsThere,
            reason,
            now,
            None,
            true,
            root_is_there,
        )
    }

    /// [`Self::discard`] that takes only what `takes` says, and answers
    /// [`Disposition::Kept`] for another item.
    pub fn discard_only(
        &self,
        path: &Path,
        takes: Takes,
        reason: &str,
        now: SystemTime,
        root_is_there: &dyn Fn() -> bool,
    ) -> io::Result<Disposition> {
        self.discard_as(path, path, takes, reason, now, None, true, root_is_there)
    }

    /// [`Self::discard_only`] for an item that stands at `path` for a moment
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
        takes: Takes,
        reason: &str,
        now: SystemTime,
        root_is_there: &dyn Fn() -> bool,
    ) -> io::Result<Disposition> {
        self.discard_as(
            path,
            recorded,
            takes,
            reason,
            now,
            None,
            true,
            root_is_there,
        )
    }

    /// [`Self::discard_only`] for the tick thread, which reads no file
    /// content and walks no folder: a folder, and an item that only a
    /// copy can move (the volume of the item refuses a trash folder,
    /// so the item has to go to the runtime directory on another
    /// volume), are not moved, and the error is `CrossesDevices`. The
    /// caller then runs [`Self::discard`] on a worker. The tick thread
    /// looks at the sync root itself, right before this call.
    pub fn discard_without_copy(
        &self,
        path: &Path,
        takes: Takes,
        reason: &str,
        now: SystemTime,
    ) -> io::Result<Disposition> {
        self.discard_as(path, path, takes, reason, now, None, false, &|| true)
    }

    /// Takes the file at `aside`, which was at `recorded`, by a rename
    /// alone, and returns the id of its entry: a program that has it open
    /// writes on into the entry. After a copy it would write into the file
    /// that goes. `None` when no rename takes it, for a cause that stays: the
    /// volume refuses a folder for the trash, or that folder is on another
    /// file system of the same share. An error is a cause that can pass, such
    /// as a full disk. The file stays then.
    pub(crate) fn take_by_a_rename(
        &self,
        aside: &Path,
        recorded: &Path,
        reason: &str,
        now: SystemTime,
        root_is_there: &dyn Fn() -> bool,
    ) -> io::Result<Option<String>> {
        // The next step can make a folder on the volume that is there now.
        if !root_is_there() {
            return Err(crate::root_identity::not_the_adopted_root());
        }
        let on_the_volume = self.folder_on_the_volume()?;
        let is_on_the_volume = on_the_volume.is_some();
        let place = match on_the_volume {
            Some(volume) => match vapor_shared::runtime_paths::ensure_private_directory(&volume) {
                Ok(()) => volume,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::PermissionDenied
                            | io::ErrorKind::ReadOnlyFilesystem
                            | io::ErrorKind::Unsupported
                            | io::ErrorKind::NotADirectory
                    ) =>
                {
                    if first_refusal_on_the_volume_of(&volume, "old versions") {
                        crate::logging::warning(
                            "The sync root's volume refused a trash directory; an old version of a file goes for good there when nothing shows a change",
                            &[
                                ("volume_trash", volume.display().to_string()),
                                ("error", error.to_string()),
                            ],
                        );
                    }
                    return Ok(None);
                }
                Err(error) => return Err(error),
            },
            None => self.root.clone(),
        };
        // Into that folder and into no other one: the rename into another
        // volume would say nothing about this one.
        match self.discard_as(
            aside,
            recorded,
            Takes::WhatIsThere,
            reason,
            now,
            Some(&place),
            false,
            root_is_there,
        ) {
            Ok(Disposition::Managed(entry)) => Ok(Some(entry)),
            Ok(other) => Err(io::Error::other(format!(
                "the trash did not take it: {other:?}"
            ))),
            // From the folder of the volume itself. A rename into the runtime
            // directory crosses volumes only when the look at the volume was
            // wrong, or while this install has no name for the folder.
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices && is_on_the_volume => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// The folder of this trash on the volume of the local folder. `None` on
    /// the volume of the runtime directory, and with no name for the folder.
    fn folder_on_the_volume(&self) -> io::Result<Option<PathBuf>> {
        #[cfg(test)]
        if let Some(pinned) = &self.pinned_volume {
            return Ok(Some(pinned.clone()));
        }
        let (Some(root), Some(scope)) = (self.sync_root.as_deref(), self.volume_scope.as_deref())
        else {
            return Ok(None);
        };
        Ok(volume_trash_folder(root, &self.root, scope)?
            .map(|folder| folder.join(&self.profile_id)))
    }

    /// `place`: the one location that the entry can be in. With none, the
    /// volume of the item says it ([`Self::location_for`]).
    #[allow(clippy::too_many_arguments)]
    fn discard_as(
        &self,
        path: &Path,
        recorded: &Path,
        takes: Takes,
        reason: &str,
        now: SystemTime,
        place: Option<&Path>,
        on_worker: bool,
        root_is_there: &dyn Fn() -> bool,
    ) -> io::Result<Disposition> {
        // Before the first look at the item: in another root the item
        // is missing, and "missing" would read as "gone already". And
        // again right before each step that takes the item by its path:
        // the steps before it take time, and a folder above the item
        // can be a link since.
        let still_at_its_path = || {
            if !root_is_there() {
                return Err(crate::root_identity::not_the_adopted_root());
            }
            self.refuse_a_link_above(path)
        };
        still_at_its_path()?;
        let metadata = fs::symlink_metadata(path)?;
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
            if takes == Takes::WhatIsThere {
                self.run_before_move();
                still_at_its_path()?;
                fs_ops::remove_on_volume(path, &volume)?;
                return Ok(Disposition::Removed);
            }
            if matches!(takes, Takes::UnchangedSince(_)) && !on_worker {
                return Err(io::Error::new(
                    io::ErrorKind::CrossesDevices,
                    "the question who has an item open runs on a worker",
                ));
            }
            return self.remove_when_still_it(
                path,
                takes,
                reason,
                &volume,
                now,
                &still_at_its_path,
            );
        }
        let size_bytes = if metadata.is_dir() {
            tree_size(path)
        } else {
            metadata.len()
        };
        if self.settings.use_system && recorded == path {
            self.run_before_move();
            still_at_its_path()?;
            match self.system.trash(path) {
                Ok(landed) => {
                    return match self.look_after_the_move(
                        path,
                        &volume,
                        folder.as_deref(),
                        &landed,
                        takes,
                        now,
                    ) {
                        AfterTheMove::Clear => Ok(Disposition::System(landed)),
                        AfterTheMove::Kept(at) => Ok(Disposition::Kept { at, why: None }),
                        AfterTheMove::PutBack => Err(fs_ops::on_another_volume(path)),
                        // The trash of the user guards no disk: the
                        // item moves on to an entry of this trash,
                        // whose purge never enters one.
                        AfterTheMove::StaysWithTheDisk => Ok(self.take_from_the_user_trash(
                            path,
                            self.new_entry(
                                &self.location_for(path),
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
        let place = place.map_or_else(|| self.location_for(path), Path::to_path_buf);
        let (id, entry_dir, destination, _filling) =
            self.new_entry(&place, recorded, metadata.is_dir(), size_bytes, reason, now)?;
        self.run_before_move();
        let renamed = still_at_its_path().and_then(|()| {
            // The entry was made for this item, so nobody else takes its
            // name there.
            self.move_by(fs_ops::rename_to_a_name_of_vapor, path, &destination)
        });
        let moved = match renamed {
            Ok(()) => {
                match self.look_after_the_move(
                    path,
                    &volume,
                    folder.as_deref(),
                    &destination,
                    takes,
                    now,
                ) {
                    AfterTheMove::Clear | AfterTheMove::StaysWithTheDisk => Ok(()),
                    AfterTheMove::Kept(at) => {
                        let _ = remove_entry_dir(&entry_dir);
                        return Ok(Disposition::Kept { at, why: None });
                    }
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
                    takes,
                    reason,
                    now,
                    &still_at_its_path,
                ),
            Err(error) => Err(MoveError::NothingMoved(error)),
        };
        match moved {
            Ok(()) => Ok(Disposition::Managed(id)),
            Err(MoveError::Kept { at, why }) => {
                let _ = remove_entry_dir(&entry_dir);
                Ok(Disposition::Kept { at, why })
            }
            Err(MoveError::NothingMoved(error)) => {
                // The item is whole at its path: the entry describes
                // nothing.
                let _ = remove_entry_dir(&entry_dir);
                Err(error)
            }
            Err(MoveError::PartStays(error)) => {
                // The entry holds the only copy of the part that went.
                // The discard still failed, so the caller tries again,
                // and what stays goes to an entry of its own.
                crate::logging::info(
                    "Moved a part of an item to the trash; the rest stays at its path",
                    &[
                        ("path", path.display().to_string()),
                        ("trash_entry", id),
                        ("reason", error.to_string()),
                    ],
                );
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

    /// A new entry in `location` for an item, with its metadata in it.
    /// Returns its id, its directory, where the item goes, and the mark
    /// that the entry is filled until the discard returns. The
    /// metadata goes in first: an entry cut off after this step is
    /// listed by nothing and purged like any other, and the reverse
    /// order would leave an item that nothing names.
    fn new_entry(
        &self,
        location: &Path,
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
        let (id, entry_dir, filling) = self.new_entry_dir(location, now)?;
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
        if let Err(error) = write_entry(&entry_dir, &entry) {
            let _ = remove_entry_dir(&entry_dir);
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
            fs_ops::rename_to_a_name_of_vapor(&landed, &destination)
                .map(|()| id)
                .inspect_err(|_| {
                    let _ = remove_entry_dir(&entry_dir);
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

    /// Whether a folder on the way to `path` in the sync root is a
    /// link. Links are no part of the sync: with a link at `root/a`, the
    /// path `root/a/x` names an item of another folder, which no discard
    /// and no restore reaches. A trash with no sync root, and a path
    /// that is not written in the root, take the path as it is.
    fn goes_through_a_link(&self, path: &Path) -> io::Result<bool> {
        let Some(root) = self
            .sync_root
            .as_ref()
            .filter(|root| path.starts_with(root))
        else {
            return Ok(false);
        };
        vapor_shared::paths::link_above(root, path).map(|link| link.is_some())
    }

    /// Refuses `path` when a folder above it, in the sync root, is a
    /// link.
    fn refuse_a_link_above(&self, path: &Path) -> io::Result<()> {
        if self.goes_through_a_link(path)? {
            return Err(through_a_link(path));
        }
        Ok(())
    }

    /// Makes the folder that a restored item goes in. In the sync root,
    /// a link on the way is refused, and so is a folder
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
        self.refuse_a_link_above(target)?;
        fs_ops::FolderOnOneVolume::open_or_make(root, relative).map(drop)
    }

    /// The folder `path` in the spelling of the mounts, when no disk is
    /// mounted in it.
    fn look_before_the_move(&self, path: &Path) -> io::Result<PathBuf> {
        let folder = vapor_shared::paths::canonicalize(path)?;
        let points = self.mounts.mount_points()?;
        if self.holds_a_disk(&points, &folder) {
            return Err(fs_ops::holds_another_volume(path));
        }
        Ok(folder)
    }

    /// Whether a disk is mounted at `folder` or in it, at any depth, by
    /// the list of the mounts `points`: no folder is read. A host whose
    /// list misses volumes (a btrfs subvolume on Linux has no mount
    /// point) also gets a walk of the folder.
    fn holds_a_disk(&self, points: &[PathBuf], folder: &Path) -> bool {
        mounts::holds_a_mount(points, folder, names_at(folder))
            || (!self.mounts.covers_every_volume() && self.walk_finds_another_volume(folder))
    }

    fn walk_finds_another_volume(&self, folder: &Path) -> bool {
        #[cfg(test)]
        if let Some(volume) = &*self.volume_with_no_mount_point.lock().expect("volume")
            && volume.starts_with(folder)
        {
            return true;
        }
        holds_another_device(folder)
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
    /// disk, which no removal of the trash enters. A file that is not the
    /// one that was judged goes back too
    /// ([`crate::conflict::give_its_name_back`]).
    fn look_after_the_move(
        &self,
        path: &Path,
        volume: &fs_ops::VolumeId,
        folder: Option<&Path>,
        landed: &Path,
        takes: Takes,
        now: SystemTime,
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
            let found = landed.symlink_metadata();
            if !matches!(takes, Takes::TheJudged(judged) if is_another_file(&found, judged)) {
                return AfterTheMove::Clear;
            }
            let back = crate::conflict::give_its_name_back(landed, path, &self.device_id, now);
            return match back {
                Ok(at) => AfterTheMove::Kept(at),
                Err(error) => {
                    crate::logging::warning(
                        "A file that a program saved while its older version went to the trash could not go back; it is in the trash",
                        &[
                            ("path", path.display().to_string()),
                            ("landed", landed.display().to_string()),
                            ("error", error.to_string()),
                        ],
                    );
                    AfterTheMove::Clear
                }
            };
        }
        match fs_ops::noclobber_rename_on_this_device(landed, path) {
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

    /// Removes the item at `path` for good when it is what `takes` names. A
    /// removal goes by path and takes whatever is there. So the item gets
    /// a name of Vapor in its folder first, where no program saves into
    /// it by its path. A program that has a file of it open writes on into
    /// it under each name. So the system says who has one open, and then the
    /// item is looked at: a program that closed the file before the question
    /// shows in the look. The removal takes what that look read and nothing
    /// else. An item that is another one goes back
    /// ([`crate::conflict::give_its_name_back`]), and so does one that a
    /// program has open, one that cannot be removed, or what stays of it.
    ///
    /// A file that was judged has no question of its own in the daemon: it
    /// waits aside for the pass that asks about all of them
    /// ([`crate::files_aside`]).
    ///
    /// After a stop in between, the next walk gives the item its name back
    /// ([`crate::conflict::aside_path`]). Until then no scan and no event
    /// shows it.
    fn remove_when_still_it(
        &self,
        path: &Path,
        takes: Takes,
        reason: &str,
        volume: &fs_ops::VolumeId,
        now: SystemTime,
        still_at_its_path: &dyn Fn() -> io::Result<()>,
    ) -> io::Result<Disposition> {
        // The rename sets the change time of the item, so this look comes
        // before it.
        let before = fs::symlink_metadata(path)?;
        if let Takes::UnchangedSince(time) = takes {
            if !fs_ops::volume_keeps_change_times(path) {
                // Nobody can say what changed after that time.
                still_at_its_path()?;
                let at = crate::conflict::rename_to_a_copy(path, path, &self.device_id, now, None)?;
                return Ok(Disposition::Kept { at, why: None });
            }
            if fs_ops::change_time(&before).is_none_or(|changed| changed > time) {
                return Ok(Disposition::Kept {
                    at: path.to_path_buf(),
                    why: None,
                });
            }
        }
        let aside = Self::name_aside(path);
        let _in_work = InRemoval::of(&aside);
        self.run_before_move();
        still_at_its_path()?;
        fs_ops::rename_to_a_name_of_vapor(path, &aside)?;
        self.run_after_move();
        let stopped = match self.remove_the_same(&aside, path, &before, takes, reason, volume) {
            Ok(Fate::Gone) => return Ok(Disposition::Removed),
            Ok(Fate::Stays(why)) => Ok(why),
            // The user answered for this item. A new try would find that this
            // one changed it, and ask with no reason.
            Err(error)
                if matches!(takes, Takes::UnchangedSince(_))
                    && error.kind() != io::ErrorKind::NotFound
                    && !fs_ops::is_on_another_volume(&error) =>
            {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let error = error.to_string().replace(&*aside.to_string_lossy(), &name);
                Ok(Some(format!("Vapor {error}")))
            }
            Err(error) => Err(error),
        };
        let at = self.back_from(&aside, path, now)?;
        match stopped {
            Ok(why) => Ok(Disposition::Kept { at, why }),
            // For a caller this kind says that the item itself is gone.
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(io::Error::other(
                format!("cannot read what is in it: {error}"),
            )),
            Err(error) => Err(error),
        }
    }

    /// A name of Vapor for the item at `path`, in its folder.
    fn name_aside(path: &Path) -> PathBuf {
        // One count for all profiles: a file that waits is known by its name.
        static REMOVALS: AtomicU64 = AtomicU64::new(0);
        crate::conflict::aside_path(
            path,
            &format!(
                "removal-{}-{}",
                std::process::id(),
                REMOVALS.fetch_add(1, Ordering::Relaxed)
            ),
        )
    }

    fn back_from(&self, aside: &Path, path: &Path, now: SystemTime) -> io::Result<PathBuf> {
        crate::conflict::give_its_name_back(aside, path, &self.device_id, now).map_err(|error| {
            io::Error::other(format!(
                "cannot give {} its name back: {error}; it is under the name {} until the next scan",
                path.display(),
                aside.display()
            ))
        })
    }

    /// Removes the item at `aside`, which was at `path`, when it is the one
    /// that `before` was read from, `takes` names it, and no program can
    /// write into it any more.
    fn remove_the_same(
        &self,
        aside: &Path,
        path: &Path,
        before: &fs::Metadata,
        takes: Takes,
        reason: &str,
        volume: &fs_ops::VolumeId,
    ) -> io::Result<Fate> {
        let there = fs::symlink_metadata(aside)?;
        // exFAT and FAT32 make the number of an item up, and can give it
        // another one with its new name.
        if fs_ops::volume_keeps_change_times(aside)
            && fs_ops::node_of_metadata(&there) != fs_ops::node_of_metadata(before)
        {
            return Ok(Fate::Stays(None));
        }
        let file = FileAside::at(aside, path, reason)?;
        if let Takes::TheJudged(judged) = takes {
            match &file {
                Some(file) if file.size_and_time() == judged => {}
                _ => return Ok(Fate::Stays(None)),
            }
            if let (Some(waiting), Some(file)) = (&self.waiting, &file) {
                waiting.add(file.clone());
                return Ok(Fate::Gone);
            }
        }
        if takes != Takes::OnlyFilesOfAnOs
            && let Some(why) = self.who_can_write_into(aside, path)?
        {
            return Ok(Fate::Stays(Some(why)));
        }
        let look = fs_ops::look_at_the_tree(aside, volume)?;
        let is_the_same = match takes {
            Takes::WhatIsThere => true,
            Takes::TheJudged(_) => file.is_some_and(|file| file.is_as_it_was()),
            Takes::UnchangedSince(time) => {
                let as_before = there.is_dir()
                    || (there.len(), there.modified().ok())
                        == (before.len(), before.modified().ok());
                as_before && look.newest_change.is_none_or(|changed| changed <= time)
            }
            Takes::OnlyFilesOfAnOs => crate::executor::holds_nothing_of_the_user(aside, None),
        };
        if !is_the_same {
            return Ok(Fate::Stays(None));
        }
        #[cfg(test)]
        if let Some(hook) = &self.after_look {
            hook();
        }
        // The look at a folder takes its time, and a program that works in
        // the folder opens files by a relative path.
        if there.is_dir()
            && takes != Takes::OnlyFilesOfAnOs
            && let Some(why) = self.who_can_write_into(aside, path)?
        {
            return Ok(Fate::Stays(Some(why)));
        }
        match fs_ops::remove_as_copied(aside, volume, &look.record)? {
            fs_ops::Removal::All => Ok(Fate::Gone),
            _ => Ok(Fate::Stays(None)),
        }
    }

    /// Asks which program can still write into the item at `aside`, or into
    /// a file of the folder there. Returns a part of a sentence that names
    /// the first one, with the name that the item had at `path`. A walk of
    /// the folder: run it on a worker.
    fn who_can_write_into(&self, aside: &Path, path: &Path) -> io::Result<Option<String>> {
        let mut folders = Vec::new();
        let mut files = Vec::new();
        let item = fs::symlink_metadata(aside)?;
        if item.is_dir() {
            folders.push(aside.to_path_buf());
        } else if item.is_file() {
            files.push(aside.to_path_buf());
        }
        loop {
            // One question costs the same for all files that fit in it.
            while files.len() < constants::files_aside::MOST_FILES_OF_A_QUESTION
                && let Some(folder) = folders.pop()
            {
                let entries = match fs::read_dir(&folder) {
                    Ok(entries) => entries,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(io::Error::new(
                            error.kind(),
                            format!("cannot read {}: {error}", folder.display()),
                        ));
                    }
                };
                for entry in entries {
                    let entry = entry?;
                    let kind = entry.file_type()?;
                    if kind.is_dir() {
                        folders.push(entry.path());
                    } else if kind.is_file() {
                        files.push(entry.path());
                    }
                }
            }
            if files.is_empty() {
                return Ok(None);
            }
            let paths: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
            let holds = self.programs.holds(&paths);
            for (file, hold) in files.iter().zip(holds) {
                let mut shown = PathBuf::from(path.file_name().unwrap_or_default());
                if let Ok(below) = file.strip_prefix(aside)
                    && !below.as_os_str().is_empty()
                {
                    shown.push(below);
                }
                let shown = shown.display();
                match hold {
                    HeldBy::Program(Some(program)) => {
                        return Ok(Some(format!("{program} has {shown} open")));
                    }
                    HeldBy::Program(None) => {
                        return Ok(Some(format!("a program has {shown} open")));
                    }
                    HeldBy::Unknown if file.symlink_metadata().is_ok() => {
                        return Ok(Some(format!(
                            "this device did not say whether a program has {shown} open"
                        )));
                    }
                    // Nobody has it, it is gone, or no question gets an
                    // answer there: the look that follows decides.
                    HeldBy::Unknown | HeldBy::Nobody | HeldBy::CannotAsk => {}
                }
            }
            files.clear();
        }
    }

    fn run_after_move(&self) {
        #[cfg(test)]
        if let Some(hook) = &self.after_move {
            hook();
        }
    }

    fn run_before_move(&self) {
        #[cfg(test)]
        if let Some(hook) = &self.before_move {
            hook();
        }
    }

    /// Moves `path` to `destination` on another volume: a copy, a look
    /// at the mounts and at the sync root, then the removal of what the
    /// copy read. What stays at the path makes the move fail with
    /// [`StaysAtItsPath`]. A program can have the item open, and a write
    /// after the copy is not in the entry. So the item goes as
    /// [`Self::remove_when_still_it`] takes one, but for a mirror, whose
    /// other side decides.
    #[allow(clippy::too_many_arguments)]
    fn copy_then_remove(
        &self,
        path: &Path,
        destination: &Path,
        volume: &fs_ops::VolumeId,
        folder: Option<&Path>,
        takes: Takes,
        reason: &str,
        now: SystemTime,
        still_at_its_path: &dyn Fn() -> io::Result<()>,
    ) -> Result<(), MoveError> {
        // The item gets its name in the entry only when it is whole, so
        // a restore never copies a part of it, also with no hold.
        let filling = filling_path(destination);
        let copy = |from: &Path, to: &Path, volume: &fs_ops::VolumeId| {
            #[cfg(test)]
            if let Some(room) = self.copy_room {
                return fs_ops::copy_on_volume_with_room(from, to, volume, room);
            }
            fs_ops::copy_on_volume(from, to, volume)
        };
        let stays = |record: &fs_ops::CopyRecord| {
            // A disk mounted in the folder while it was copied: the
            // copy did not read it, and the removal would stop at it.
            // The copy goes, and the folder stays whole.
            if folder.is_some_and(|folder| self.holds_a_disk_now(folder)) {
                return Some(fs_ops::on_another_volume(path));
            }
            // The removal takes only what is as the copy read it. So a
            // file that is the judged one here is the one in the copy.
            if matches!(takes, Takes::TheJudged(judged) if size_and_time(path) != Some(judged)) {
                return Some(stays_at_its_path(path, Stays::Changed));
            }
            // The entry holds what the copy wrote, which is less than the
            // look counted when a part of the item stays. Written while
            // the item is still whole: a write that stops part way then
            // loses nothing.
            destination
                .parent()
                .map_or(Ok(()), |entry| set_entry_size(entry, record.copied_bytes()))
                .and_then(|()| fs_ops::rename_to_a_name_of_vapor(&filling, destination))
                // The copy took time, and the removal goes by path: in
                // another root, or through a link, it would take an item
                // that is no part of the sync. So this look is the last
                // step before it.
                .and_then(|()| still_at_its_path())
                .err()
        };
        let remove = |record: &fs_ops::CopyRecord| {
            if takes == Takes::WhatIsThere {
                fs_ops::remove_as_copied(path, volume, record).map_err(MoveError::CopiedNotRemoved)
            } else {
                self.remove_the_copied(path, record, reason, volume, now)
            }
        };
        let (removal, record) = copy_then_remove(path, &filling, volume, copy, stays, remove)?;
        let kept_an_entry = record.kept_an_entry().is_some();
        match removal {
            fs_ops::Removal::All => Ok(()),
            // The entry copies an item that is still whole at its path.
            fs_ops::Removal::Nothing => Err(MoveError::NothingMoved(stays_at_its_path(
                path,
                if kept_an_entry {
                    Stays::EntryKept
                } else {
                    Stays::Changed
                },
            ))),
            fs_ops::Removal::Part => Err(MoveError::PartStays(stays_at_its_path(
                path,
                if !record.is_whole() {
                    Stays::TooMany
                } else if kept_an_entry {
                    Stays::EntryKept
                } else {
                    Stays::Changed
                },
            ))),
        }
    }

    /// Removes the item at `path` after the copy that made `record`, when no
    /// program can write into it any more. What stays has its name again.
    fn remove_the_copied(
        &self,
        path: &Path,
        record: &fs_ops::CopyRecord,
        reason: &str,
        volume: &fs_ops::VolumeId,
        now: SystemTime,
    ) -> Result<fs_ops::Removal, MoveError> {
        let nothing_moved = MoveError::NothingMoved;
        let before = fs::symlink_metadata(path).map_err(nothing_moved)?;
        // The rename sets the change time of a file, so the comparison with
        // the copy comes before it.
        if !before.is_dir() && !fs_ops::is_as_copied(path, record).map_err(nothing_moved)? {
            return Ok(fs_ops::Removal::Nothing);
        }
        let aside = Self::name_aside(path);
        let _in_work = InRemoval::of(&aside);
        fs_ops::rename_to_a_name_of_vapor(path, &aside).map_err(nothing_moved)?;
        self.run_after_move();
        let taken = self.remove_the_copied_aside(&aside, path, &before, record, reason, volume);
        if matches!(taken, Ok(Ok(fs_ops::Removal::All))) {
            return Ok(fs_ops::Removal::All);
        }
        let at = self
            .back_from(&aside, path, now)
            .map_err(MoveError::CopiedNotRemoved)?;
        match taken.map_err(MoveError::CopiedNotRemoved)? {
            Err(why) => Err(MoveError::Kept { at, why: Some(why) }),
            // The caller knows the item by its old path only.
            Ok(fs_ops::Removal::Nothing) if at != path => Err(MoveError::Kept { at, why: None }),
            Ok(removal) => Ok(removal),
        }
    }

    /// The part of [`Self::remove_the_copied`] that works on the item under
    /// the name `aside`. The inner error says who has it open.
    fn remove_the_copied_aside(
        &self,
        aside: &Path,
        path: &Path,
        before: &fs::Metadata,
        record: &fs_ops::CopyRecord,
        reason: &str,
        volume: &fs_ops::VolumeId,
    ) -> io::Result<Result<fs_ops::Removal, String>> {
        let Some(file) = FileAside::at(aside, path, reason)? else {
            return Ok(match self.who_can_write_into(aside, path)? {
                Some(why) => Err(why),
                None => Ok(fs_ops::remove_as_copied(aside, volume, record)?),
            });
        };
        if file.size_and_time() != (before.len(), before.modified().ok()) {
            return Ok(Ok(fs_ops::Removal::Nothing));
        }
        if let Some(waiting) = &self.waiting {
            waiting.add(file.with_a_copy_in_the_trash());
            return Ok(Ok(fs_ops::Removal::All));
        }
        if let Some(why) = self.who_can_write_into(aside, path)? {
            return Ok(Err(why));
        }
        if !file.is_as_it_was() {
            return Ok(Ok(fs_ops::Removal::Nothing));
        }
        fs::remove_file(aside)?;
        Ok(Ok(fs_ops::Removal::All))
    }

    /// The move of an item into an entry, or out of one, by `rename`.
    fn move_by(
        &self,
        rename: fn(&Path, &Path) -> io::Result<()>,
        from: &Path,
        to: &Path,
    ) -> io::Result<()> {
        #[cfg(test)]
        if self.rename_crosses_devices {
            return Err(io::Error::new(
                io::ErrorKind::CrossesDevices,
                "the trash is on another volume",
            ));
        }
        rename(from, to)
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
            // Held before the folder exists, so no other process acts
            // on an entry that this discard fills.
            let Some(hold) = Hold::new_entry(&entry_dir)? else {
                continue;
            };
            let filling = Filling::of(&entry_dir).holding(hold);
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
    /// listed, and neither is a folder that a removal claimed.
    pub fn list(&self) -> Vec<TrashEntry> {
        self.list_or_why_not(&mut FirstFailure::default())
    }

    /// [`Self::list`]. `failure` gets the cause when a location, or an
    /// entry in it, is there and cannot be read.
    pub fn list_or_why_not(&self, failure: &mut FirstFailure) -> Vec<TrashEntry> {
        let mut found: Vec<TrashEntry> = Vec::new();
        for location in self.locations() {
            for entry in failure.entries(&location) {
                if is_an_entry_id(&entry.file_name()) {
                    found.extend(read_whole_entry(&entry.path(), failure));
                }
            }
        }
        found.sort_by(|a, b| {
            b.discarded_at_ms
                .cmp(&a.discarded_at_ms)
                .then(b.id.cmp(&a.id))
        });
        found
    }

    pub fn entry(&self, id: &str) -> Option<TrashEntry> {
        self.entry_dir(id)
            .and_then(|entry_dir| read_whole_entry(&entry_dir, &mut FirstFailure::default()))
    }

    /// The directory holding entry `id`, in whichever location has it.
    fn entry_dir(&self, id: &str) -> Option<PathBuf> {
        if !is_an_entry_id(std::ffi::OsStr::new(id)) {
            return None;
        }
        self.locations()
            .into_iter()
            .map(|location| location.join(id))
            .find(|entry_dir| {
                is_a_folder(entry_dir)
                    && entry_dir
                        .join(constants::runtime::TRASH_ENTRY_META_FILE_NAME)
                        .is_file()
            })
    }

    /// Where the entry `id` is now: the file or the folder that a restore
    /// moves back.
    pub fn stored_at(&self, id: &str) -> Option<PathBuf> {
        let entry_dir = self.entry_dir(id)?;
        let entry = read_whole_entry(&entry_dir, &mut FirstFailure::default())?;
        Some(payload_path(&entry_dir, &entry.file_name))
    }

    /// The copies that a person opened, of every profile.
    pub(crate) fn copies(&self) -> Option<TrashCopies> {
        self.copies.clone()
    }

    fn remove_the_copies_of(&self, id: &str) {
        if let Some(copies) = &self.copies {
            copies.remove_of(CopyOf {
                profile_id: &self.profile_id,
                place: constants::trash::PLACE_DEVICE,
                id,
            });
        }
    }

    /// Puts an entry back at its original path, or next to it under
    /// `<stem>~restored-<id><ext>` when that path is taken. Returns
    /// where it landed. Nothing is replaced: an item that takes the
    /// path at the same moment stays, and the entry goes next to it.
    /// An entry that another restore, an empty, a purge, or a take for
    /// room holds, in this process or another, fails with
    /// [`io::ErrorKind::ResourceBusy`] and stays as it is.
    pub fn restore(&self, id: &str) -> io::Result<PathBuf> {
        let no_entry = || RestoreRefusal::Gone.of(format!("no trash entry {id}"));
        let entry_dir = self.entry_dir(id).ok_or_else(no_entry)?;
        let _hold = Hold::take(&entry_dir)
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => no_entry(),
                _ => error,
            })?
            .ok_or_else(|| {
                RestoreRefusal::InUse
                    .of(format!("trash entry {id} is in use; try again in a moment"))
            })?;
        let entry =
            read_whole_entry(&entry_dir, &mut FirstFailure::default()).ok_or_else(no_entry)?;
        let payload = payload_path(&entry_dir, &entry.file_name);
        if fs::symlink_metadata(&payload).is_err() {
            return Err(RestoreRefusal::Gone.of(format!("trash entry {id} has no payload")));
        }
        let original = entry.original_path.clone();
        let beside = restored_beside(&original, &entry.id);
        self.make_the_folder_of(&original)?;
        self.run_before_move();
        let names = [original.clone(), beside];
        // Both names are in one folder. It can be a link since it was
        // made.
        let still_in_the_root = || self.refuse_a_link_above(&original);
        let renamed = still_in_the_root().and_then(|()| {
            to_a_free_name(&payload, &names, |from, to| {
                self.move_by(fs_ops::noclobber_rename_on_this_device, from, to)
            })
        });
        let target = match renamed {
            Ok(target) => target,
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
                copy_back(&payload, &names, &entry.id, &entry.id, &still_in_the_root)?
            }
            Err(error) => return Err(error),
        };
        let _ = remove_entry_dir(&entry_dir);
        self.remove_the_copies_of(id);
        Ok(target)
    }

    /// Copies `file`, the item `id` of the trash of a cloud folder that
    /// went there on `day`, to `target` in the sync root, or next to it
    /// when that path is taken. Returns where the copy is. Nothing is
    /// replaced, and `file` stays for the caller to remove.
    pub fn bring_in(&self, file: &Path, target: &Path, id: &str, day: &str) -> io::Result<PathBuf> {
        self.make_the_folder_of(target)?;
        let names: Vec<PathBuf> = std::iter::once(target.to_path_buf())
            .chain(
                (1..=constants::provider::CLOUD_TRASH_PLACE_ATTEMPTS).map(|attempt| {
                    let label = match attempt {
                        1 => day.to_string(),
                        _ => format!("{day}-{attempt}"),
                    };
                    restored_beside(target, &label)
                }),
            )
            .collect();
        copy_back(file, &names, id, day, &|| self.refuse_a_link_above(target))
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
        let copies = self.copies();
        move || {
            let purged = locations
                .iter()
                .map(|location| purge_location(location, retention, now))
                .sum();
            forget_copies(copies.as_ref(), purged, now);
            purged
        }
    }

    /// Removes the entries in `listed`, as [`Self::list`] gave them, and
    /// what a removal that stopped part way left an hour ago or more. An
    /// entry that came after the list stays: nobody saw it. Returns how
    /// many entries were removed.
    pub fn empty(&self, listed: &[TrashEntry]) -> usize {
        let removed = listed
            .iter()
            .filter(|entry| self.remove_entry(&entry.id))
            .count();
        let now = SystemTime::now();
        for location in self.locations() {
            for claimed in fs::read_dir(&location).into_iter().flatten().flatten() {
                let claimed = claimed.path();
                if let Some((entry_dir, claimed_at)) = claim_of(&claimed) {
                    remove_a_stopped_claim(&claimed, &entry_dir, claimed_at, now);
                }
            }
        }
        removed
    }

    /// Removes the entry `id`, unless another restore, empty, purge, or
    /// take for room holds it.
    fn remove_entry(&self, id: &str) -> bool {
        let Some(entry_dir) = self.entry_dir(id) else {
            return false;
        };
        let Ok(Some(_hold)) = Hold::take(&entry_dir) else {
            return false;
        };
        let is_gone = remove_entry_dir(&entry_dir).is_ok();
        self.remove_the_copies_of(id);
        is_gone
    }
}

/// After a purge of `purged` items: no copy of an item that is gone for good
/// stays, and none of the day before.
pub(crate) fn forget_copies(copies: Option<&TrashCopies>, purged: usize, now: SystemTime) {
    let Some(copies) = copies else {
        return;
    };
    if purged > 0 {
        copies.remove_all();
    } else {
        copies.remove_old(now);
    }
}

/// The folder of the install `scope` in the trash on the volume of
/// `path`, which holds a folder for each profile of the install:
/// `<volume root>/.vapor/volume-trash/<scope>`. `None` when `path` is on
/// the volume of `home`, the trash folder of the runtime directory, and
/// an error when the volume cannot be told. The trash folder of the
/// runtime directory is never in it, also where the runtime directory is
/// `<volume root>/.vapor`.
fn volume_trash_folder(path: &Path, home: &Path, scope: &str) -> io::Result<Option<PathBuf>> {
    #[cfg(test)]
    let pinned = pinned_volumes::top_of(path);
    #[cfg(not(test))]
    let pinned = None;
    let top = match pinned {
        Some(top) => top,
        None => {
            if fs_ops::same_volume(path, home)? {
                return Ok(None);
            }
            fs_ops::volume_root_of(path)?
        }
    };
    Ok(Some(
        top.join(constants::runtime::VAPOR_DIRECTORY_NAME)
            .join(constants::runtime::VOLUME_TRASH_DIRECTORY_NAME)
            .join(scope),
    ))
}

/// The trash folders of the profiles of this install, as one read found
/// them ([`look_at_trash_folders`]).
#[derive(Debug, Default)]
pub struct TrashFolders {
    /// Each with the id of its profile.
    pub folders: Vec<(String, PathBuf)>,
    /// Each place that could not be read: the local folder whose volume
    /// it is on, or `None` for the runtime directory, and the cause.
    pub unread: Vec<(Option<PathBuf>, String)>,
}

/// The trash folder of each profile of this install, with the id of the
/// profile: every one in `home`, the trash folder of the runtime
/// directory, and every one in the folder of this install (the scope of
/// `device_id`) in the trash on the volume of each of `local_roots`
/// that is on another volume. The folders of other installs on that
/// volume are never read. A link is no folder of a profile, and is not
/// followed, and a folder whose name is no profile id is of no profile.
/// The purge reads these folders, and `vapor trash` lists, restores,
/// and empties the same ones.
pub fn profile_trash_folders(
    home: &Path,
    local_roots: &[PathBuf],
    device_id: &str,
) -> Vec<(String, PathBuf)> {
    look_at_trash_folders(home, local_roots, device_id).folders
}

/// [`profile_trash_folders`], with each place that could not be read.
pub fn look_at_trash_folders(
    home: &Path,
    local_roots: &[PathBuf],
    device_id: &str,
) -> TrashFolders {
    let mut found = TrashFolders::default();
    // Each folder of this install on a volume, with the local folders
    // that are on that volume.
    let mut on_volumes: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    if let Some(scope) = vapor_shared::runtime_paths::volume_trash_scope(device_id) {
        for root in local_roots {
            let folder = match volume_trash_folder(root, home, &scope) {
                Ok(Some(folder)) => folder,
                Ok(None) => continue,
                // Windows, with the drive of the folder away.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    found.unread.push((
                        Some(root.clone()),
                        format!("cannot tell the volume of {}: {error}", root.display()),
                    ));
                    continue;
                }
            };
            match on_volumes.iter_mut().find(|(known, _)| *known == folder) {
                Some((_, roots)) => roots.push(root.clone()),
                None => on_volumes.push((folder, vec![root.clone()])),
            }
        }
    }
    let at_home = (home.to_path_buf(), Vec::new());
    for (folder, roots) in std::iter::once(at_home).chain(on_volumes) {
        let mut failure = FirstFailure::default();
        for profile_folder in folders_in(&folder, &mut failure) {
            if let Some(profile_id) = profile_folder.file_name().and_then(|name| name.to_str())
                && crate::profiles::is_valid_profile_id(profile_id)
            {
                found
                    .folders
                    .push((profile_id.to_string(), profile_folder.clone()));
            }
        }
        if let Some(cause) = failure.into_text() {
            if roots.is_empty() {
                found.unread.push((None, cause));
            } else {
                found
                    .unread
                    .extend(roots.into_iter().map(|root| (Some(root), cause.clone())));
            }
        }
    }
    found
}

/// The folders in `folder`, with no link.
fn folders_in(folder: &Path, failure: &mut FirstFailure) -> Vec<PathBuf> {
    failure
        .entries(folder)
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| {
            failure
                .note(path, fs::symlink_metadata(path))
                .is_some_and(|meta| meta.is_dir())
        })
        .collect()
}

/// A purge of each trash folder of this install that no runtime
/// purges, as a job that owns what it needs: in the trash folder of the
/// runtime directory (`trash_root`), and in the folder of this install
/// (`device_id`) in the trash on the volume of each of `local_roots`.
/// A profile that is disabled, or that left `vapor.json`, has no
/// runtime to purge its trash; without this its discarded files would
/// stay for ever. A profile in `running`, with its local folder, purges
/// its own folder at home and on the volume of that local folder, and
/// nothing else: its folder on a volume that its local folder left is
/// purged here. The retention is the same one, counted from each
/// discard.
pub fn purge_other_profiles_job(
    trash_root: PathBuf,
    local_roots: Vec<PathBuf>,
    device_id: String,
    running: Vec<(String, Option<PathBuf>)>,
    retention: Duration,
    now: SystemTime,
) -> impl FnOnce() -> usize + Send + 'static {
    move || {
        let scope = vapor_shared::runtime_paths::volume_trash_scope(&device_id);
        let purged_by_a_runtime: Vec<PathBuf> = running
            .iter()
            .flat_map(|(id, local_root)| {
                let on_its_volume = scope
                    .as_deref()
                    .zip(local_root.as_deref())
                    .and_then(|(scope, local_root)| {
                        volume_trash_folder(local_root, &trash_root, scope)
                            .ok()
                            .flatten()
                    })
                    .map(|folder| folder.join(id));
                std::iter::once(trash_root.join(id)).chain(on_its_volume)
            })
            .collect();
        let purged = profile_trash_folders(&trash_root, &local_roots, &device_id)
            .into_iter()
            .filter(|(_, folder)| !purged_by_a_runtime.contains(folder))
            .map(|(_, folder)| purge_location(&folder, retention, now))
            .sum();
        forget_copies(TrashCopies::next_to(&trash_root).as_ref(), purged, now);
        purged
    }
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

/// The days of the trash of this install on `volume`, oldest first:
/// every entry of every profile in `home`, the trash folder of the
/// runtime directory, and in the folder of this install (`device_id`)
/// in the trash on the volume of `path` ([`profile_trash_folders`]). An entry on another volume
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
    device_id: &str,
    now: SystemTime,
) -> Vec<TrashDay> {
    let folders: Vec<PathBuf> = profile_trash_folders(home, &[path.to_path_buf()], device_id)
        .into_iter()
        .map(|(_, folder)| folder)
        .collect();
    days_in(&folders, volume, now)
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
/// entry, and the bytes of the entries that went. An entry that a
/// restore holds stays. An entry whose item left after the walk (a
/// restore took it) counts the size of its folder, not the size of the
/// item.
pub fn remove_days(days: &[TrashDay]) -> (usize, u64) {
    days.iter().fold((0, 0), |(gave, bytes), day| {
        let removed = day
            .entries
            .iter()
            .filter_map(|entry_dir| {
                let Ok(Some(_hold)) = Hold::take(entry_dir) else {
                    return None;
                };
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

/// The metadata of the entry at `entry_dir`. A link at the place of an
/// entry is no entry, and a metadata file whose item name is not one
/// name (a path, `..`) names no item: both read as an entry with no
/// metadata, so nothing out of the trash is moved or removed for them.
fn read_entry(entry_dir: &Path) -> Option<TrashEntry> {
    read_entry_or_why_not(entry_dir, &mut FirstFailure::default())
}

/// [`read_entry`]. `failure` gets the cause when the system refuses the
/// read. A metadata file that does not parse is no failure: a discard in
/// another process can write it at this moment.
fn read_entry_or_why_not(entry_dir: &Path, failure: &mut FirstFailure) -> Option<TrashEntry> {
    let metadata = failure.note(entry_dir, fs::symlink_metadata(entry_dir))?;
    if !metadata.is_dir() {
        return None;
    }
    let meta = entry_dir.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME);
    let meta = failure.note(&meta, fs::read(&meta))?;
    serde_json::from_slice::<TrashEntry>(&meta)
        .ok()
        .filter(|entry| is_one_name(&entry.file_name))
}

/// [`read_entry_or_why_not`], for an entry whose item is there too.
fn read_whole_entry(entry_dir: &Path, failure: &mut FirstFailure) -> Option<TrashEntry> {
    let entry = read_entry_or_why_not(entry_dir, failure)?;
    let payload = payload_path(entry_dir, &entry.file_name);
    failure.note(&payload, fs::symlink_metadata(&payload))?;
    Some(entry)
}

/// Whether `path` is a folder, and not a link to one.
fn is_a_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Whether `name` is one name in a folder, and no path.
fn is_one_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(part)), None) if part == std::ffi::OsStr::new(name)
    )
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

/// Why a restore put nothing back, where the trash itself knows it:
/// [`restore_refusal`] reads it from the error. Any other failure of a
/// restore is one of the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreRefusal {
    /// Another restore, an empty, a purge, or a take for room holds the
    /// entry.
    InUse,
    /// The trash does not hold the entry, or not its item.
    Gone,
}

#[derive(Debug)]
struct RefusedRestore {
    why: RestoreRefusal,
    message: String,
}

impl std::fmt::Display for RefusedRestore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RefusedRestore {}

impl RestoreRefusal {
    fn of(self, message: String) -> io::Error {
        let kind = match self {
            Self::InUse => io::ErrorKind::ResourceBusy,
            Self::Gone => io::ErrorKind::NotFound,
        };
        io::Error::new(kind, RefusedRestore { why: self, message })
    }
}

/// Why [`LocalTrash::restore`] gave `error`, when the trash itself
/// refused. The kind of the error is not enough: the system gives the
/// same kinds for causes of its own.
pub fn restore_refusal(error: &io::Error) -> Option<RestoreRefusal> {
    error
        .get_ref()?
        .downcast_ref::<RefusedRestore>()
        .map(|refused| refused.why)
}

/// A mark for the set of items that `keys` name, each with a key of its
/// own: the same for the same keys in any order, and another one when a
/// key comes or goes.
pub fn mark_of(mut keys: Vec<Vec<u8>>) -> String {
    keys.sort();
    let mut hasher = Sha256::new();
    for key in &keys {
        hasher.update((key.len() as u64).to_be_bytes());
        hasher.update(key);
    }
    hasher.finalize()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether a look at an item in the trash found another file than the one
/// that was `judged`. An OS can refuse a look into the trash of the user,
/// which says nothing of the file.
fn is_another_file(found: &io::Result<fs::Metadata>, judged: SizeAndTime) -> bool {
    found
        .as_ref()
        .is_ok_and(|found| !found.is_file() || (found.len(), found.modified().ok()) != judged)
}

/// How a removal of an item that is aside ended.
enum Fate {
    /// Nothing is at its path any more, or it waits for the question of the
    /// daemon.
    Gone,
    /// It is not the item that was judged, or it stays for this reason.
    Stays(Option<String>),
}

/// How a move into the trash failed.
#[derive(Debug)]
enum MoveError {
    /// The whole item is at this path ([`Disposition::Kept`]).
    Kept { at: PathBuf, why: Option<String> },
    /// The item is whole at its original path.
    NothingMoved(io::Error),
    /// The entry holds a complete copy, and the original could not be
    /// removed, or only a part of it was.
    CopiedNotRemoved(io::Error),
    /// The entry holds a copy of what the copy read, and a part of the
    /// item went from its path. The rest stays there: it came or
    /// changed while it was copied, or the copy did not read it.
    PartStays(io::Error),
}

/// Why a move by a copy left an item at its path, in whole or in part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stays {
    /// A part of it came or changed while it was copied.
    Changed,
    /// It holds more entries than one copy reads
    /// ([`fs_ops::CopyRecord::MOST_ENTRIES`]): the rest goes in the
    /// next move.
    TooMany,
    /// It holds an entry that the trash could not make, which stays at
    /// its path: a link (Windows with no right to make links), or a
    /// name that folds to one the trash has from the same item. The
    /// name goes in the next move.
    EntryKept,
}

#[derive(Debug)]
struct StaysAtItsPath {
    path: PathBuf,
    why: Stays,
}

impl std::fmt::Display for StaysAtItsPath {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.why {
            Stays::Changed => write!(
                formatter,
                "{} stays at its path: a part of it came or changed while it was copied to the trash",
                self.path.display()
            ),
            Stays::TooMany => write!(
                formatter,
                "{} stays at its path in part: one move to a trash on another volume copies at most {} files and folders",
                self.path.display(),
                fs_ops::CopyRecord::MOST_ENTRIES
            ),
            Stays::EntryKept => write!(
                formatter,
                "{} stays at its path in part: a link or a name in it cannot be made in the trash on another volume",
                self.path.display()
            ),
        }
    }
}

impl std::error::Error for StaysAtItsPath {}

fn stays_at_its_path(path: &Path, why: Stays) -> io::Error {
    io::Error::other(StaysAtItsPath {
        path: path.to_path_buf(),
        why,
    })
}

/// Writes `size_bytes` into the metadata of the entry at `entry_dir`,
/// when it holds another size. The entry is still filled, so no reader
/// sees the file while it is written. A write that fails leaves an entry
/// that nothing lists, so the caller must not need the entry then.
fn set_entry_size(entry_dir: &Path, size_bytes: u64) -> io::Result<()> {
    let mut entry = read_entry(entry_dir).ok_or_else(|| {
        io::Error::other(format!(
            "the trash entry {} has no metadata",
            entry_dir.display()
        ))
    })?;
    if entry.size_bytes == size_bytes {
        return Ok(());
    }
    entry.size_bytes = size_bytes;
    write_entry(entry_dir, &entry)
}

/// Writes the metadata file of the entry at `entry_dir`.
fn write_entry(entry_dir: &Path, entry: &TrashEntry) -> io::Result<()> {
    let meta = serde_json::to_vec_pretty(entry).map_err(io::Error::other)?;
    fs::write(
        entry_dir.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME),
        meta,
    )
}

/// Whether the trash folder of a volume that refused a location,
/// `location` in it, is the first of its volume to refuse in this run
/// for `what`: the WARNING says it one time for each volume.
fn first_refusal_on_the_volume_of(location: &Path, what: &'static str) -> bool {
    type Refused = std::collections::BTreeSet<(PathBuf, &'static str)>;
    static REFUSED: std::sync::OnceLock<std::sync::Mutex<Refused>> = std::sync::OnceLock::new();
    // `<volume root>/.vapor/volume-trash`, above the install and the
    // profile.
    let volume = location.ancestors().nth(2).unwrap_or(location);
    REFUSED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert((volume.to_path_buf(), what))
}

/// Why a discard left its item at its path, when that is the reason it
/// failed.
pub(crate) fn why_it_stays(error: &io::Error) -> Option<Stays> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<StaysAtItsPath>())
        .map(|stays| stays.why)
}

/// Moves `path` to `destination` on another volume: a copy, then the
/// removal of what the copy read. Both take only what is on `volume`,
/// the volume of `path` as it was looked at. A copy that fails leaves
/// the original untouched, and so does a copy after which `stays` names
/// a reason: a disk was mounted in the folder while it was copied, or
/// the sync root is another folder now. The removal takes an entry only
/// while it is as the copy read it, and a folder only once it is empty,
/// so what came or changed during the copy stays at its path. The
/// answer says how much of the item went.
fn copy_then_remove(
    path: &Path,
    destination: &Path,
    volume: &fs_ops::VolumeId,
    copy: impl FnOnce(&Path, &Path, &fs_ops::VolumeId) -> io::Result<fs_ops::CopyRecord>,
    stays: impl FnOnce(&fs_ops::CopyRecord) -> Option<io::Error>,
    remove: impl FnOnce(&fs_ops::CopyRecord) -> Result<fs_ops::Removal, MoveError>,
) -> Result<(fs_ops::Removal, fs_ops::CopyRecord), MoveError> {
    let record = copy(path, destination, volume).map_err(MoveError::NothingMoved)?;
    if let Some(why) = record.kept_an_entry() {
        crate::logging::info(
            "A link or a name in an item that goes to the trash on another volume cannot be made there; it stays at its path",
            &[
                ("path", path.display().to_string()),
                ("error", why.to_string()),
            ],
        );
        // The item is that link: the copy made nothing, and the item
        // stays whole.
        if fs::symlink_metadata(destination).is_err() {
            return Err(MoveError::NothingMoved(stays_at_its_path(
                path,
                Stays::EntryKept,
            )));
        }
    }
    if let Some(reason) = stays(&record) {
        return Err(MoveError::NothingMoved(reason));
    }
    remove(&record).map(|removal| (removal, record))
}

/// Copies the item `payload` of the entry `id` from a trash on another
/// volume back to the first of `names` that is free, and returns where
/// it landed. The caller removes the entry after. The copy goes to a
/// name next to `names` that sync passes over, made of `label`, and
/// takes a name only when it is whole and durable, and the name is
/// still free. That name is durable too when the copy returns, so the
/// entry can go then, also when the power goes off; on Windows only
/// the content is. An item that left its place during the copy fails
/// the restore: a removal of the trash of this device claims its entry
/// before it removes anything in it, and a file of the trash of a cloud
/// folder is gone or is another file. An item that is still there is
/// placed as the entry holds it, also when a removal with no hold took
/// a part of it and gave the entry its name back. A copy that fails
/// part way leaves nothing in the folder, and an item that took a name
/// in the meantime stays as it is. Each restore stages under a name of
/// its own: with no lock, two restores of one entry can copy at the
/// same time. The copy takes time, and `still_in_the_root` looks again
/// before the copy gets its name: when the folder is a link by then,
/// nothing more happens where the link leads, and the copy stays there
/// under the name that sync passes over.
fn copy_back(
    payload: &Path,
    names: &[PathBuf],
    id: &str,
    label: &str,
    still_in_the_root: &dyn Fn() -> io::Result<()>,
) -> io::Result<PathBuf> {
    let volume = fs_ops::volume_of(payload)?;
    let node = || {
        fs::symlink_metadata(payload)
            .ok()
            .map(|metadata| fs_ops::node_of_metadata(&metadata))
    };
    let before = node();
    let staging = staging_path(&names[0], label);
    let landed = fs_ops::copy_on_volume(payload, &staging, &volume).and_then(|record| {
        // A restore puts the whole item back, or nothing of it.
        if let Some(why) = record.kept_an_entry() {
            return Err(io::Error::other(format!(
                "trash entry {id} holds a link or a name that cannot be made at its path ({why}); copy {} by hand",
                payload.display()
            )));
        }
        if !record.is_whole() {
            return Err(io::Error::other(format!(
                "trash entry {id} holds more than {} files and folders, the most that one restore to another volume copies; copy {} by hand",
                fs_ops::CopyRecord::MOST_ENTRIES,
                payload.display()
            )));
        }
        if before.is_none() || node() != before {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("trash entry {id} was removed while it was copied back"),
            ));
        }
        fs_ops::make_tree_durable(&staging)?;
        still_in_the_root()?;
        let name = to_a_free_name(&staging, names, fs_ops::noclobber_rename_on_this_device)?;
        fs_ops::make_name_durable(&name).map_err(|error| {
            io::Error::other(format!(
                "trash entry {id} is back at {}, but its name is not durable ({error}); \
                 it stays in the trash too",
                name.display()
            ))
        })?;
        Ok(name)
    });
    if landed.is_err() && still_in_the_root().is_ok() {
        let _ = remove_staging(&staging);
    }
    landed
}

/// Moves `from` to the first of `names` that is free with `rename`, a
/// rename that never replaces, and returns the name it took.
fn to_a_free_name(
    from: &Path,
    names: &[PathBuf],
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    for name in names {
        match rename(from, name) {
            Ok(()) => return Ok(name.clone()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name is left next to its path",
    ))
}

/// A name next to `path` for the staging copy of a restore, made of
/// `label`, which no other restore uses. A name that a restore which
/// stopped part way left is passed over; the reconcile walk removes
/// that folder once it is stale.
fn staging_path(path: &Path, label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let staging = path.with_file_name(format!(
            "{}restore-{label}-{}-{}",
            constants::provider::TEMP_FILE_PREFIX,
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        if fs::symlink_metadata(&staging).is_err() {
            return staging;
        }
    }
}

/// Removes the staging copy of a restore, if one is there.
fn remove_staging(staging: &Path) -> io::Result<()> {
    match fs_ops::remove_on_one_volume(staging) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Whether a folder under `folder`, at any depth, is on another device
/// than `folder`: one `readdir` for each folder. A folder that cannot be
/// read is passed over: a mirror that waited for it would wait for good,
/// and the user that cannot read the folder cannot empty it from the
/// trash either.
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
/// An entry that never got its payload goes after a short wait, and so
/// does what a removal that stopped part way left
/// ([`remove_a_stopped_claim`]). Only a folder with the name of an
/// entry is one: a folder with another name (one of a disk mounted at
/// the location, or one that someone put there) stays.
fn purge_location(location: &Path, retention: Duration, now: SystemTime) -> usize {
    let Ok(entries) = fs::read_dir(location) else {
        return 0;
    };
    let age = |since: SystemTime| now.duration_since(since).unwrap_or_default();
    let without_payload = Duration::from_secs(constants::trash::ENTRY_WITHOUT_PAYLOAD_SECONDS);
    let mut purged = 0;
    for entry_dir in entries.flatten().map(|entry| entry.path()) {
        let old = || {
            fs::symlink_metadata(&entry_dir)
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|modified| age(modified) > without_payload)
        };
        if let Some(of) = entry_of_lock_file(&entry_dir) {
            // Left by a process that stopped right after its entry went.
            if old() {
                let _ = Hold::take(&of);
            }
            continue;
        }
        if let Some((of, claimed_at)) = claim_of(&entry_dir) {
            remove_a_stopped_claim(&entry_dir, &of, claimed_at, now);
            continue;
        }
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
        if !expired {
            continue;
        }
        let Ok(Some(_hold)) = Hold::take(&entry_dir) else {
            continue;
        };
        if remove_entry_dir(&entry_dir).is_ok() {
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
struct Filling(PathBuf, Option<Hold>);

impl Filling {
    fn of(entry_dir: &Path) -> Self {
        *filling_entries()
            .entry(entry_dir.to_path_buf())
            .or_default() += 1;
        Self(entry_dir.to_path_buf(), None)
    }

    /// The mark with the hold of the entry, which ends with it.
    fn holding(mut self, hold: Hold) -> Self {
        self.1 = Some(hold);
        self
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

/// The hold of one entry of the trash: an OS lock on `<id>.lock`, next
/// to the entry folder. A discard holds the entry while it fills it,
/// and a restore, an empty, a purge, and a take for room each hold it
/// while they act on it, so at most one of them acts on an entry at a
/// time, in this process or in another. A removal holds it until its
/// walk ends, also when the walk stops and gives the entry its name
/// back. The OS frees the lock of a process that ends, so a stop leaves
/// no hold behind. The lock file goes with its entry. On a volume that
/// takes no file lock, and for an entry with no
/// lock file on a full volume, the action goes on with no hold. Then
/// the claim of a removal ([`remove_entry_dir`]) and an item that a
/// discard names only when it is whole keep the actions apart.
struct Hold {
    entry_dir: PathBuf,
    lock: Option<fs::File>,
}

impl Hold {
    /// Holds the entry at `entry_dir`. `Ok(None)` when another holds
    /// it, and `NotFound` when it is gone.
    fn take(entry_dir: &Path) -> io::Result<Option<Self>> {
        let Some(hold) = Self::lock(entry_dir, false)? else {
            return Ok(None);
        };
        match fs::symlink_metadata(entry_dir) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(error),
            _ => Ok(Some(hold)),
        }
    }

    /// Holds the entry that a discard makes at `entry_dir`, before its
    /// folder exists. `Ok(None)` when another holds that id. A volume
    /// too full for the lock file fails the discard: it has no room for
    /// the metadata either, and the item stays at its path.
    fn new_entry(entry_dir: &Path) -> io::Result<Option<Self>> {
        Self::lock(entry_dir, true)
    }

    /// A volume that takes no lock gives a hold with no lock, and so
    /// does a full volume that cannot make the lock file of an entry
    /// that is there: the take of room must free that volume. Any other
    /// failure to open or lock the lock file (no permission, too many
    /// open files) is an error, and nothing acts on the entry.
    fn lock(entry_dir: &Path, new: bool) -> io::Result<Option<Self>> {
        let path = lock_path(entry_dir);
        let no_hold = |why: &str, error: &io::Error| -> io::Result<Option<Self>> {
            crate::logging::debug(
                "Acting on a trash entry with no lock",
                &[
                    ("trash_entry", entry_dir.display().to_string()),
                    ("why", why.to_string()),
                    ("error", error.to_string()),
                ],
            );
            Ok(Some(Self {
                entry_dir: entry_dir.to_path_buf(),
                lock: None,
            }))
        };
        let cannot_lock = |error: io::Error| {
            io::Error::new(
                error.kind(),
                format!(
                    "cannot lock the trash entry {}: {error}",
                    entry_dir.display()
                ),
            )
        };
        let file = match open_lock_file(&path) {
            Ok(file) => file,
            Err(error)
                if !new
                    && matches!(
                        error.kind(),
                        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
                    ) =>
            {
                return no_hold("its volume has no room for the lock file", &error);
            }
            Err(error) if fs_ops::takes_no_lock(&error) => {
                return no_hold("its volume takes no lock", &error);
            }
            Err(error) => return Err(cannot_lock(error)),
        };
        match file.try_lock() {
            Ok(()) => Ok(Some(Self {
                entry_dir: entry_dir.to_path_buf(),
                lock: Some(file),
            })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) if fs_ops::takes_no_lock(&error) => {
                no_hold("its volume takes no lock", &error)
            }
            Err(fs::TryLockError::Error(error)) => Err(cannot_lock(error)),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The kind of error that the open of a lock file gives in a test.
    static LOCK_FILE_OPEN_FAILS: std::cell::Cell<Option<io::ErrorKind>> =
        const { std::cell::Cell::new(None) };
}

/// Opens the lock file at `path`, and makes it when it is missing.
fn open_lock_file(path: &Path) -> io::Result<fs::File> {
    #[cfg(test)]
    if let Some(kind) = LOCK_FILE_OPEN_FAILS.with(std::cell::Cell::get) {
        return Err(io::Error::from(kind));
    }
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

impl Drop for Hold {
    /// Removes the lock file once the entry is gone, also with no lock,
    /// then lets go of the lock. Ids are never used again, so a lock file
    /// that another process opened just before guards no entry. What a
    /// stopped removal left needs no lock file: its age and one rename
    /// decide which walk takes it ([`remove_a_stopped_claim`]).
    fn drop(&mut self) {
        let gone = matches!(
            fs::symlink_metadata(&self.entry_dir),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        );
        if gone {
            let _ = fs::remove_file(lock_path(&self.entry_dir));
        }
        // A child that this process starts holds a copy of the open file
        // until its exec, so only an explicit unlock frees the lock at once.
        if let Some(file) = &self.lock {
            let _ = file.unlock();
        }
    }
}

/// `<id>.lock`, next to the entry folder `<id>`.
fn lock_path(entry_dir: &Path) -> PathBuf {
    let mut name = entry_dir.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    entry_dir.with_file_name(name)
}

/// The entry folder of the lock file `path`, when `path` is one.
fn entry_of_lock_file(path: &Path) -> Option<PathBuf> {
    let stem = path.file_name()?.to_str()?.strip_suffix(".lock")?;
    is_an_entry_id(std::ffi::OsStr::new(stem)).then(|| path.with_file_name(stem))
}

/// The name that a removal gives the entry folder `entry_dir` when it
/// claims it at `at`: `<id>.removing-<ms>`, next to the entry. The name
/// carries the time of the claim, so a claim is new from the rename on,
/// whatever times the volume keeps.
fn claim_path(entry_dir: &Path, at: SystemTime) -> PathBuf {
    let ms = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut name = entry_dir.file_name().unwrap_or_default().to_os_string();
    name.push(format!("{CLAIM_SUFFIX}{ms}"));
    entry_dir.with_file_name(name)
}

/// The entry folder that the claimed folder `path` was, and the time of
/// the claim, when `path` is one.
fn claim_of(path: &Path) -> Option<(PathBuf, SystemTime)> {
    let (stem, ms) = path.file_name()?.to_str()?.split_once(CLAIM_SUFFIX)?;
    if ms.is_empty() || !ms.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let at = SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(ms.parse().ok()?))?;
    is_an_entry_id(std::ffi::OsStr::new(stem)).then(|| (path.with_file_name(stem), at))
}

const CLAIM_SUFFIX: &str = ".removing-";

/// Where a discard copies an item into the entry whose item goes to
/// `payload`, before the item gets its name: a name in the entry that
/// is neither the item's nor the metadata's.
fn filling_path(payload: &Path) -> PathBuf {
    let item = payload
        .file_name()
        .map(|name| vapor_shared::paths::fold_name(&name.to_string_lossy()));
    let meta = constants::runtime::TRASH_ENTRY_META_FILE_NAME;
    let name = [format!("{meta}~filling"), format!("{meta}~filling-2")]
        .into_iter()
        .find(|name| Some(vapor_shared::paths::fold_name(name)) != item)
        .unwrap_or_default();
    payload.with_file_name(name)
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
        format!("a folder on the way to {} is a link", path.display()),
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

/// Removes one entry of the trash, for a caller that holds it. The
/// removal first claims the entry ([`claim`]), and only then is
/// anything in it removed. A restore that took the item out before the
/// claim is past it, and a restore after the claim finds no entry, so
/// the removal never reaches an item that a restore put back. A claim
/// that fails leaves the entry as it is; `NotFound` says that a restore
/// or another removal took the entry first.
fn remove_entry_dir(entry_dir: &Path) -> io::Result<()> {
    let claimed = claim(entry_dir, entry_dir, SystemTime::now())?;
    remove_claimed(&claimed, entry_dir)
}

/// Claims the entry `entry_dir` for one walk: one rename of `from`, the
/// entry folder or a claim of it that a removal left, to a claim made
/// `at`. Only the walk that made a claim walks it. A rename that fails
/// leaves `from` as it is. It also fails on Linux, and not on macOS,
/// when `from` already has that name, so a claim of an older one needs
/// another time.
fn claim(from: &Path, entry_dir: &Path, at: SystemTime) -> io::Result<PathBuf> {
    let claimed = claim_path(entry_dir, at);
    if let Err(error) = rename_to_a_claim(from, &claimed) {
        if error.kind() != io::ErrorKind::NotFound {
            crate::logging::warning(
                "Kept an entry of the trash that cannot be claimed for its removal; it is tried again later",
                &[
                    ("trash_entry", entry_dir.display().to_string()),
                    ("error", error.to_string()),
                ],
            );
        }
        return Err(error);
    }
    #[cfg(test)]
    AFTER_A_CLAIM.with(|hook| {
        if let Some(hook) = hook
            .try_borrow_mut()
            .ok()
            .as_deref_mut()
            .and_then(Option::as_mut)
        {
            hook(entry_dir);
        }
    });
    Ok(claimed)
}

#[cfg(test)]
thread_local! {
    /// The kind of error that the rename of a claim gives in a test.
    static CLAIM_FAILS: std::cell::Cell<Option<io::ErrorKind>> =
        const { std::cell::Cell::new(None) };
}

fn rename_to_a_claim(from: &Path, claimed: &Path) -> io::Result<()> {
    #[cfg(test)]
    if let Some(kind) = CLAIM_FAILS.with(std::cell::Cell::get) {
        return Err(io::Error::from(kind));
    }
    fs_ops::rename_to_a_name_of_vapor(from, claimed)
}

/// Removes the entry folder `claimed`, which a removal claimed from
/// `entry_dir`. The item goes first and the metadata last: an item that
/// holds a disk (one that was mounted in a folder as the folder moved,
/// and could not go back), or that cannot be removed whole, stays, and
/// the entry gets its name back, listed and restorable. Nothing of the
/// disk is removed.
fn remove_claimed(claimed: &Path, entry_dir: &Path) -> io::Result<()> {
    if let Some(entry) = read_entry(claimed) {
        let payload = payload_path(claimed, &entry.file_name);
        match fs_ops::remove_on_one_volume(&payload) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                // A purge runs each half hour, so it says this only to a
                // debug log. For an item that holds a disk, the warning
                // came when the item moved.
                let kept = if fs_ops::is_on_another_volume(&error) {
                    "Kept an item in the trash that holds a disk mounted inside it; nothing of the disk is removed"
                } else {
                    "Kept an item in the trash that could not be removed whole; a later removal tries again"
                };
                crate::logging::debug(
                    kept,
                    &[("trash_entry", entry.id), ("error", error.to_string())],
                );
                let _ = fs_ops::rename_to_a_name_of_vapor(claimed, entry_dir);
                return Err(error);
            }
            _ => {}
        }
    }
    fs_ops::remove_on_one_volume(claimed)
}

/// Removes the folder `claimed` that a removal of the entry
/// `entry_dir` claimed at `claimed_at` and left when it stopped part
/// way. It goes only once the claim is older than
/// `ENTRY_WITHOUT_PAYLOAD_SECONDS` at `now`, and while no removal holds
/// the entry: a walk that still runs is younger, or holds the entry.
/// The walk then claims the folder again with one rename, and walks
/// only its own claim: another cleaner finds that claim new, and its
/// rename of the old one fails, so one walk at a time runs in the
/// folder. The hold stays until the walk ends. A claim left for later
/// gets one INFO line with its entry and its age.
fn remove_a_stopped_claim(
    claimed: &Path,
    entry_dir: &Path,
    claimed_at: SystemTime,
    now: SystemTime,
) {
    let wait = Duration::from_secs(constants::trash::ENTRY_WITHOUT_PAYLOAD_SECONDS);
    let age = now.duration_since(claimed_at).unwrap_or_default();
    let left = |why: String| {
        crate::logging::info(
            "Left a claimed trash entry for a later removal",
            &[
                (
                    "trash_entry",
                    entry_dir
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                ),
                ("claim_age_seconds", age.as_secs().to_string()),
                ("why", why),
            ],
        );
    };
    if age <= wait {
        left(format!(
            "its removal can still run until the claim is {} seconds old",
            wait.as_secs()
        ));
        return;
    }
    let hold = match Hold::lock(entry_dir, false) {
        Ok(Some(hold)) => hold,
        Ok(None) => {
            left("a removal holds the entry".to_string());
            return;
        }
        Err(error) => {
            left(error.to_string());
            return;
        }
    };
    // `now` is the start of a purge, which can be long: a claim with that
    // time alone would look older than it is. The clock alone can have
    // gone back to the time of the old claim. The later one is always
    // past the wait, so the new name is never the old one.
    if let Ok(taken) = claim(claimed, entry_dir, now.max(SystemTime::now())) {
        let _ = remove_claimed(&taken, entry_dir);
    }
    drop(hold);
}

#[cfg(test)]
type ClaimHook = Box<dyn FnMut(&Path)>;

#[cfg(test)]
thread_local! {
    /// Runs in a test between the claim of an entry and its removal,
    /// with the path that the entry had.
    static AFTER_A_CLAIM: std::cell::RefCell<Option<ClaimHook>> =
        const { std::cell::RefCell::new(None) };
}

/// How the look after the move of an item ended.
enum AfterTheMove {
    /// No disk went with the item.
    Clear,
    /// A disk went with the item, and the item is back at its path.
    PutBack,
    /// A disk went with the item, and the item could not go back.
    StaysWithTheDisk,
    /// The item is not the file that was judged, and it is at this path
    /// again.
    Kept(PathBuf),
}

/// An item that this process has set aside to remove it, until this drops.
/// A walk that meets it leaves it alone.
pub(crate) struct InRemoval(PathBuf);

impl InRemoval {
    pub(crate) fn of(aside: &Path) -> Self {
        items_in_removal().insert(aside.to_path_buf());
        Self(aside.to_path_buf())
    }
}

impl Drop for InRemoval {
    fn drop(&mut self) {
        items_in_removal().remove(&self.0);
    }
}

fn items_in_removal() -> std::sync::MutexGuard<'static, std::collections::BTreeSet<PathBuf>> {
    static ITEMS: std::sync::Mutex<std::collections::BTreeSet<PathBuf>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    ITEMS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether a removal of this process works on `aside` at this moment.
pub(crate) fn is_in_removal(aside: &Path) -> bool {
    items_in_removal().contains(aside)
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

/// Tests stand in another volume for a folder without a second disk.
#[cfg(test)]
pub(crate) mod pinned_volumes {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    thread_local! {
        static TOPS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    }

    /// Puts each path under `top` on a volume of its own whose top is
    /// `top`, on this thread, until the guard drops.
    #[must_use]
    pub(crate) fn pin(top: &Path) -> Guard {
        TOPS.with(|tops| tops.borrow_mut().push(top.to_path_buf()));
        Guard(top.to_path_buf())
    }

    pub(crate) struct Guard(PathBuf);

    impl Drop for Guard {
        fn drop(&mut self) {
            TOPS.with(|tops| tops.borrow_mut().retain(|top| *top != self.0));
        }
    }

    /// The pinned top of the volume of `path`.
    pub(super) fn top_of(path: &Path) -> Option<PathBuf> {
        TOPS.with(|tops| {
            tops.borrow()
                .iter()
                .find(|top| path.starts_with(top))
                .cloned()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    /// The folders in `home` and in each of `on_volumes`, with no link.
    fn profile_folders_in(home: &Path, on_volumes: &[PathBuf]) -> Vec<PathBuf> {
        std::iter::once(home)
            .chain(on_volumes.iter().map(PathBuf::as_path))
            .flat_map(|folder| folders_in(folder, &mut FirstFailure::default()))
            .collect()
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

    /// The copies lie next to the trash of the runtime directory, also those of
    /// an item in the trash of another volume.
    #[test]
    fn the_copies_of_an_item_go_with_a_restore_and_with_a_purge() {
        let temp = TempDir::new().expect("temp");
        let copies = TrashCopies::next_to(&temp.path().join("trash")).expect("copies");
        let on_a_disk =
            LocalTrash::open("default", temp.path().join("disk/volume-trash/x/default"))
                .with_copies(Some(copies.clone()));
        for (trash, is_restored) in [(on_a_disk, true), (managed(&temp), false)] {
            let file = temp.path().join("a.txt");
            fs::write(&file, b"a").expect("file");
            let Disposition::Managed(id) = trash
                .discard(&file, "cloud-delete", at(100), &|| true)
                .expect("discard")
            else {
                panic!("managed trash expected");
            };
            let of = CopyOf {
                profile_id: "default",
                place: constants::trash::PLACE_DEVICE,
                id: &id,
            };
            let stored = trash.stored_at(&id).expect("the item");
            let space = vapor_platform::NativeVolumeSpace;
            let name = std::ffi::OsStr::new("a.txt");
            let copy = copies
                .make(of, &stored, name, &space, at(200))
                .expect("a copy");
            assert!(copy.exists());
            if is_restored {
                trash.restore(&id).expect("restore");
            } else {
                assert_eq!(trash.purge_job(at(100 + 3_601))(), 1);
            }
            assert!(!copy.exists(), "restored: {is_restored}");
        }
    }

    #[test]
    fn a_mark_is_the_one_of_its_keys_in_any_order() {
        let mark = |keys: &[&str]| mark_of(keys.iter().map(|key| key.as_bytes().into()).collect());
        assert_eq!(mark(&["a", "bc"]), mark(&["bc", "a"]));
        assert_ne!(mark(&["a", "bc"]), mark(&["ab", "c"]));
        assert_ne!(mark(&["a"]), mark(&["a", "a"]));
        assert_eq!(mark(&["a"]).len(), 16);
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
            .discard_without_copy(&file, Takes::WhatIsThere, "cloud-delete", at(100))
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
                Takes::WhatIsThere,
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
                Takes::WhatIsThere,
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

    /// A restore from a trash on another volume copies the item back.
    /// A copy that stops part way leaves nothing in the sync root, and
    /// the entry stays whole for the next try.
    #[cfg(unix)]
    #[test]
    fn a_restore_across_volumes_that_stops_part_way_leaves_nothing_in_the_root() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("docs");
        fs::create_dir_all(folder.join("inner")).expect("folder");
        fs::write(folder.join("a.txt"), b"a").expect("a");
        fs::write(folder.join("inner/b.txt"), b"b").expect("b");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        let Disposition::Managed(id) = trash
            .discard(&folder, "cloud-delete", at(100), &|| true)
            .expect("discard")
        else {
            panic!("managed trash expected");
        };
        trash.rename_crosses_devices = true;
        let entry_dir = trash.entry_dir(&id).expect("the entry");
        let unreadable = payload_path(&entry_dir, "docs").join("inner/b.txt");
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).expect("lock");
        if fs::read(&unreadable).is_ok() {
            // A user that reads every file (root) cannot stop the copy.
            return;
        }

        let stopped = trash.restore(&id).expect_err("the copy stops");
        assert_eq!(stopped.kind(), io::ErrorKind::PermissionDenied, "{stopped}");
        let in_root: Vec<_> = fs::read_dir(&root)
            .expect("root")
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert!(in_root.is_empty(), "left in the root: {in_root:?}");
        assert_eq!(trash.list().len(), 1);

        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644)).expect("unlock");
        assert_eq!(trash.restore(&id).expect("restore"), folder);
        assert_eq!(fs::read(folder.join("inner/b.txt")).expect("b"), b"b");
        let in_root: Vec<_> = fs::read_dir(&root)
            .expect("root")
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(in_root, vec![std::ffi::OsString::from("docs")]);
        assert!(trash.list().is_empty());
    }

    /// A lock file that cannot be opened is an error, not a volume that
    /// takes no lock: a discard, a restore, and an empty leave the item
    /// and the entry as they are. A folder at the name of the lock file
    /// cannot be opened to write.
    #[test]
    fn an_entry_whose_lock_cannot_be_taken_stays() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let file = root.join("a.txt");
        fs::write(&file, b"a").expect("file");
        let trash = managed(&temp).with_sync_root(Some(root.clone()));
        fs::create_dir_all(trash.root().join("100000-0000.lock")).expect("no lock");

        let error = trash
            .discard(&file, "cloud-delete", at(100), &|| true)
            .expect_err("no lock for the new entry");
        assert!(error.to_string().contains("cannot lock"), "{error}");
        assert!(file.is_file());

        let Disposition::Managed(id) = trash
            .discard(&file, "cloud-delete", at(200), &|| true)
            .expect("discard")
        else {
            panic!("managed trash expected");
        };
        let lock = lock_path(&trash.entry_dir(&id).expect("the entry"));
        fs::remove_file(&lock).expect("the lock file");
        fs::create_dir(&lock).expect("a folder in the way");

        let error = trash.restore(&id).expect_err("no lock");
        assert!(error.to_string().contains("cannot lock"), "{error}");
        assert_eq!(trash.empty(&trash.list()), 0);
        assert_eq!(trash.list().len(), 1);
        assert!(!file.exists(), "the item came back with no lock");
    }

    /// A full volume cannot make the lock file of an entry that has
    /// none. No other party holds such an entry, and the take of room
    /// must free that volume, so the entry goes with no hold. Any other
    /// failure to make the lock file keeps the entry.
    #[test]
    fn an_entry_with_no_lock_file_goes_on_a_full_volume() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let trash = managed(&temp).with_sync_root(Some(root.clone()));
        let discard = |name: &str, when: SystemTime| {
            fs::write(root.join(name), name).expect("file");
            match trash
                .discard(&root.join(name), "cloud-delete", when, &|| true)
                .expect("discard")
            {
                Disposition::Managed(id) => id,
                other => panic!("managed trash expected, got {other:?}"),
            }
        };
        let early = discard("early.txt", at(100));
        let late = discard("late.txt", at(100 + 2 * 24 * 3_600));
        for id in [&early, &late] {
            let lock = lock_path(&trash.entry_dir(id).expect("the entry"));
            fs::remove_file(lock).expect("no lock file");
        }
        let open_fails = |kind| LOCK_FILE_OPEN_FAILS.with(|fails| fails.set(kind));
        let volume = fs_ops::volume_of(trash.root()).expect("volume");
        let days = || days_in(&[trash.root().to_path_buf()], &volume, at(100));

        open_fails(Some(io::ErrorKind::PermissionDenied));
        assert_eq!(remove_days(&days()[..1]), (0, 0));
        assert_eq!(trash.empty(&trash.list()), 0);
        assert_eq!(trash.list().len(), 2);

        open_fails(Some(io::ErrorKind::StorageFull));
        assert_eq!(remove_days(&days()[..1]).0, 1);
        assert_eq!(
            trash
                .list()
                .into_iter()
                .map(|entry| entry.id)
                .collect::<Vec<_>>(),
            vec![late]
        );
        assert_eq!(trash.empty(&trash.list()), 1);
        open_fails(None);
        assert!(names_in(trash.root()).is_empty());
    }

    /// Sets the hook that runs between the claim of an entry and its
    /// removal, and takes it away when the guard drops.
    fn after_a_claim(hook: impl FnMut(&Path) + 'static) -> impl Drop {
        struct Taken;
        impl Drop for Taken {
            fn drop(&mut self) {
                AFTER_A_CLAIM.with(|hook| hook.borrow_mut().take());
            }
        }
        AFTER_A_CLAIM.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        Taken
    }

    /// With no hold at all, a removal claims its entry with one rename
    /// before it removes anything in it. A restore after the claim finds
    /// no entry, and the sync root stays as it is. A restore before the
    /// claim took the item out: the removal takes only what is left, and
    /// a file saved in the restored folder stays.
    #[test]
    fn a_removal_claims_its_entry_before_it_removes_anything() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let trash = std::rc::Rc::new(managed(&temp).with_sync_root(Some(root.clone())));
        let discard = |name: &str| {
            let folder = root.join(name);
            fs::create_dir_all(folder.join("inner")).expect("folder");
            fs::write(folder.join("inner/a.txt"), b"a").expect("a");
            match trash
                .discard(&folder, "cloud-delete", at(100), &|| true)
                .expect("discard")
            {
                Disposition::Managed(id) => id,
                other => panic!("managed trash expected, got {other:?}"),
            }
        };
        let first = discard("first");
        let second = discard("second");
        LOCK_FILE_OPEN_FAILS.with(|fails| fails.set(Some(io::ErrorKind::Unsupported)));

        // The claim first: the restore that comes after it fails.
        let restored = std::rc::Rc::new(std::cell::RefCell::new(None));
        let hook = after_a_claim({
            let (trash, first, restored) = (trash.clone(), first.clone(), restored.clone());
            move |_| {
                restored
                    .borrow_mut()
                    .get_or_insert_with(|| trash.restore(&first));
            }
        });
        assert!(trash.remove_entry(&first));
        drop(hook);
        let refused = restored
            .take()
            .expect("the restore ran")
            .expect_err("claimed");
        assert_eq!(refused.kind(), io::ErrorKind::NotFound, "{refused}");
        assert!(
            !root.join("first").exists(),
            "a restore put back an item that a removal claimed"
        );

        // The restore first: its item is back before the claim of its
        // own removal of the entry, and a removal then finds no entry.
        let emptied = std::rc::Rc::new(std::cell::Cell::new(None));
        let hook = after_a_claim({
            let (trash, emptied, saved) =
                (trash.clone(), emptied.clone(), root.join("second/new.txt"));
            move |_| {
                if emptied.get().is_none() {
                    fs::write(&saved, b"new").expect("a file saved in the restored folder");
                    emptied.set(Some(trash.empty(&trash.list())));
                }
            }
        });
        assert_eq!(
            trash.restore(&second).expect("restore"),
            root.join("second")
        );
        drop(hook);
        LOCK_FILE_OPEN_FAILS.with(|fails| fails.set(None));
        assert_eq!(emptied.get(), Some(0));
        assert_eq!(fs::read(root.join("second/inner/a.txt")).expect("a"), b"a");
        assert_eq!(fs::read(root.join("second/new.txt")).expect("new"), b"new");
        assert!(trash.list().is_empty());
        // The lock files go with their entries, also with no hold.
        assert!(names_in(trash.root()).is_empty());
    }

    /// A restore that copies an item from another volume checks after
    /// the copy that the item is still in its entry. A removal with no
    /// hold that claimed the entry during the copy, and removed a part
    /// of the item, fails the restore: nothing is at the place of the
    /// item. Windows refuses to rename a folder while a handle under it
    /// is open, and the copy holds the folder of the item open, so there
    /// a removal cannot claim the entry during the copy.
    #[cfg(unix)]
    #[test]
    fn a_restore_by_copy_fails_when_a_removal_claimed_its_entry_during_the_copy() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("docs");
        fs::create_dir_all(folder.join("inner")).expect("folder");
        fs::write(folder.join("a.txt"), b"a").expect("a");
        fs::write(folder.join("inner/b.txt"), b"b").expect("b");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        let Disposition::Managed(id) = trash
            .discard(&folder, "cloud-delete", at(100), &|| true)
            .expect("discard")
        else {
            panic!("managed trash expected");
        };
        trash.rename_crosses_devices = true;
        let _hook = {
            let (root, id, entry_dir) = (
                root.clone(),
                id.clone(),
                trash.entry_dir(&id).expect("the entry"),
            );
            fs_ops::copy_hook::set(move |destination| {
                if staging_holding(destination, &root, &id, "a.txt").is_some() {
                    let claimed = claim_path(&entry_dir, SystemTime::now());
                    fs::rename(&entry_dir, &claimed).expect("the claim of a removal");
                    let _ = fs::remove_file(claimed.join("docs/inner/b.txt"));
                }
            })
        };

        let error = trash.restore(&id).expect_err("claimed during the copy");
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        assert!(!folder.exists(), "a part of the item is at its place");
        assert!(stagings(&root, &id).is_empty());
    }

    /// A discard that copies an item into the trash names it in its
    /// entry only when the copy is whole. A restore with no hold during
    /// the copy finds no item, and the item comes back whole after.
    #[test]
    fn a_restore_with_no_hold_finds_no_item_while_a_discard_copies_it() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("docs");
        fs::create_dir_all(folder.join("inner")).expect("folder");
        fs::write(folder.join("a.txt"), b"a").expect("a");
        fs::write(folder.join("inner/b.txt"), b"b").expect("b");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        trash.rename_crosses_devices = true;
        let other = managed(&temp).with_sync_root(Some(root.clone()));
        let location = trash.root().to_path_buf();
        let restored = std::rc::Rc::new(std::cell::RefCell::new(None));
        let _hook = {
            let restored = restored.clone();
            fs_ops::copy_hook::set(move |destination| {
                if destination.ends_with("a.txt") && restored.borrow().is_none() {
                    let id = names_in(&location)
                        .into_iter()
                        .find(|name| is_an_entry_id(std::ffi::OsStr::new(name)))
                        .expect("the entry that the discard fills");
                    *restored.borrow_mut() = Some(other.restore(&id));
                }
            })
        };
        LOCK_FILE_OPEN_FAILS.with(|fails| fails.set(Some(io::ErrorKind::Unsupported)));

        let discarded = trash.discard(&folder, "cloud-delete", at(100), &|| true);
        LOCK_FILE_OPEN_FAILS.with(|fails| fails.set(None));

        let Disposition::Managed(id) = discarded.expect("discard") else {
            panic!("managed trash expected");
        };
        let refused = restored
            .take()
            .expect("the restore ran")
            .expect_err("no item yet");
        assert_eq!(refused.kind(), io::ErrorKind::NotFound, "{refused}");
        assert!(!folder.exists());
        trash.rename_crosses_devices = false;
        assert_eq!(trash.restore(&id).expect("restore"), folder);
        assert_eq!(fs::read(folder.join("a.txt")).expect("a"), b"a");
        assert_eq!(fs::read(folder.join("inner/b.txt")).expect("b"), b"b");
    }

    /// A removal whose claim fails for another cause than a missing
    /// entry leaves the entry whole and listed, and the next removal
    /// takes it.
    #[test]
    fn an_entry_whose_claim_fails_stays_for_the_next_removal() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let file = root.join("a.txt");
        fs::write(&file, b"a").expect("file");
        let trash = managed(&temp).with_sync_root(Some(root.clone()));
        let Disposition::Managed(id) = trash
            .discard(&file, "cloud-delete", at(100), &|| true)
            .expect("discard")
        else {
            panic!("managed trash expected");
        };
        let entry_dir = trash.entry_dir(&id).expect("the entry");
        CLAIM_FAILS.with(|fails| fails.set(Some(io::ErrorKind::PermissionDenied)));

        let error = remove_entry_dir(&entry_dir).expect_err("the claim fails");
        assert_eq!(trash.empty(&trash.list()), 0);
        CLAIM_FAILS.with(|fails| fails.set(None));
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(trash.list().len(), 1);
        assert_eq!(fs::read(entry_dir.join("a.txt")).expect("the item"), b"a");
        assert_eq!(trash.empty(&trash.list()), 1);
        assert!(names_in(trash.root()).is_empty());
    }

    /// What a removal that stopped part way left is listed by nothing.
    /// The purge and an empty take it once its claim is an hour old,
    /// with a lock or with none, and leave it while another holds the
    /// entry.
    #[test]
    fn what_a_stopped_removal_left_goes_with_the_purge_and_with_an_empty() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let trash = managed(&temp).with_sync_root(Some(root.clone()));
        let two_hours_ago = SystemTime::now() - Duration::from_secs(2 * 3_600);
        let claimed = |name: &str, at: SystemTime| {
            let file = root.join(name);
            fs::write(&file, name).expect("file");
            let Disposition::Managed(id) = trash
                .discard(&file, "cloud-delete", SystemTime::now(), &|| true)
                .expect("discard")
            else {
                panic!("managed trash expected");
            };
            let entry_dir = trash.entry_dir(&id).expect("the entry");
            let claimed = claim_path(&entry_dir, at);
            fs::rename(&entry_dir, &claimed).expect("a claim");
            (entry_dir, claimed)
        };

        let (_, new) = claimed("new.txt", SystemTime::now());
        assert!(trash.list().is_empty());
        trash.purge_expired(SystemTime::now());
        assert_eq!(trash.empty(&trash.list()), 0);
        assert!(new.exists(), "a claim that can still run went");
        trash.purge_expired(SystemTime::now() + Duration::from_secs(2 * 3_600));
        assert!(!new.exists());
        let (_, old) = claimed("old.txt", two_hours_ago);
        assert_eq!(trash.empty(&trash.list()), 0);
        assert!(!old.exists());

        let (entry_dir, held) = claimed("held.txt", two_hours_ago);
        let hold = Hold::lock(&entry_dir, false).expect("lock").expect("free");
        trash.purge_expired(SystemTime::now());
        assert_eq!(trash.empty(&trash.list()), 0);
        assert!(held.exists(), "a claim whose entry is held went");
        drop(hold);
        assert_eq!(trash.empty(&trash.list()), 0);
        assert!(!held.exists());

        LOCK_FILE_OPEN_FAILS.with(|fails| fails.set(Some(io::ErrorKind::Unsupported)));
        let (_, unlocked) = claimed("unlocked.txt", two_hours_ago);
        assert_eq!(trash.empty(&trash.list()), 0);
        LOCK_FILE_OPEN_FAILS.with(|fails| fails.set(None));
        assert!(!unlocked.exists());
        assert!(names_in(trash.root()).is_empty());
    }

    /// The lock of an entry, as a removal meets it.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Lock {
        Taken,
        /// The volume takes no lock.
        None,
        /// The volume is full and the entry has no lock file: the
        /// removal goes with no lock, and a cleaner that comes once it
        /// freed room makes the lock file and takes the lock.
        Full,
    }

    /// A removal holds its entry until its walk ends, and the name of its
    /// claim carries the time of the claim. An empty or a purge that
    /// runs during the walk leaves the claimed folder to it, with a lock,
    /// with none, and with a lock that only the cleaner gets.
    #[test]
    fn a_claim_that_a_removal_walks_is_left_to_it() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let trash = std::rc::Rc::new(managed(&temp).with_sync_root(Some(root.clone())));
        let lock = std::rc::Rc::new(std::cell::Cell::new(Lock::Taken));
        let walked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _hook = after_a_claim({
            let (trash, lock, walked) = (trash.clone(), lock.clone(), walked.clone());
            move |_| {
                if lock.get() == Lock::Taken {
                    // The hold, not the age, keeps a cleaner out.
                    trash.purge_expired(SystemTime::now() + Duration::from_secs(2 * 3_600));
                }
                LOCK_FILE_OPEN_FAILS.with(|fails| {
                    if lock.get() == Lock::Full {
                        fails.set(None);
                    }
                });
                trash.purge_expired(SystemTime::now());
                assert_eq!(trash.empty(&trash.list()), 0);
                let claimed = names_in(trash.root())
                    .into_iter()
                    .find(|name| name.contains(CLAIM_SUFFIX))
                    .expect("the claim");
                assert!(
                    trash.root().join(claimed).join("docs/inner/a.txt").exists(),
                    "a cleaner walked a claim that a removal walks"
                );
                walked.borrow_mut().push(lock.get());
            }
        });

        for case in [Lock::Taken, Lock::None, Lock::Full] {
            let folder = root.join("docs");
            fs::create_dir_all(folder.join("inner")).expect("folder");
            fs::write(folder.join("inner/a.txt"), b"a").expect("a");
            let Disposition::Managed(id) = trash
                .discard(&folder, "cloud-delete", at(100), &|| true)
                .expect("discard")
            else {
                panic!("managed trash expected");
            };
            lock.set(case);
            let fails = match case {
                Lock::Taken => None,
                Lock::None => Some(io::ErrorKind::Unsupported),
                Lock::Full => {
                    let entry_dir = trash.entry_dir(&id).expect("the entry");
                    fs::remove_file(lock_path(&entry_dir)).expect("no lock file");
                    Some(io::ErrorKind::StorageFull)
                }
            };
            LOCK_FILE_OPEN_FAILS.with(|open| open.set(fails));
            assert!(trash.remove_entry(&id));
            LOCK_FILE_OPEN_FAILS.with(|open| open.set(None));
            assert!(names_in(trash.root()).is_empty());
        }
        assert_eq!(*walked.borrow(), [Lock::Taken, Lock::None, Lock::Full]);
    }

    /// Two cleaners that find one old claim, with no lock: the first
    /// claims it again with one rename and walks only its own claim. The
    /// second finds that claim new and the old one gone, and walks
    /// nothing. A second cleaner that read the old name before the
    /// rename fails to rename it, and walks nothing either.
    #[test]
    fn two_cleaners_never_walk_one_claim() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("docs");
        fs::create_dir_all(folder.join("inner")).expect("folder");
        fs::write(folder.join("inner/a.txt"), b"a").expect("a");
        let trash = std::rc::Rc::new(managed(&temp).with_sync_root(Some(root.clone())));
        let Disposition::Managed(id) = trash
            .discard(&folder, "cloud-delete", at(100), &|| true)
            .expect("discard")
        else {
            panic!("managed trash expected");
        };
        let entry_dir = trash.entry_dir(&id).expect("the entry");
        let stopped_at = SystemTime::now() - Duration::from_secs(2 * 3_600);
        let stopped = claim_path(&entry_dir, stopped_at);
        fs::rename(&entry_dir, &stopped).expect("a claim that stopped");
        let second = std::rc::Rc::new(std::cell::Cell::new(false));
        let _hook = after_a_claim({
            let (trash, second, stopped) = (trash.clone(), second.clone(), stopped.clone());
            move |entry_dir| {
                remove_a_stopped_claim(&stopped, entry_dir, stopped_at, SystemTime::now());
                assert_eq!(trash.empty(&trash.list()), 0);
                trash.purge_expired(SystemTime::now());
                let claimed = names_in(trash.root())
                    .into_iter()
                    .find(|name| name.contains(CLAIM_SUFFIX))
                    .expect("the claim");
                assert_ne!(trash.root().join(&claimed), stopped);
                assert!(
                    trash.root().join(claimed).join("docs/inner/a.txt").exists(),
                    "a second cleaner walked the claim"
                );
                second.set(true);
            }
        });
        LOCK_FILE_OPEN_FAILS.with(|fails| fails.set(Some(io::ErrorKind::Unsupported)));

        trash.purge_expired(SystemTime::now());
        LOCK_FILE_OPEN_FAILS.with(|fails| fails.set(None));

        assert!(second.get());
        assert!(names_in(trash.root()).is_empty());
    }

    /// The new claim of what a stopped removal left has the time of its
    /// purge at least, also where the clock shows an earlier time. With
    /// the time of that clock it can get the name of the old claim, and
    /// Linux refuses the rename of a folder to its own name.
    #[test]
    fn a_new_claim_of_a_stopped_removal_never_has_the_name_of_the_old_one() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let file = root.join("a.txt");
        fs::write(&file, b"a").expect("file");
        let trash = managed(&temp).with_sync_root(Some(root.clone()));
        let Disposition::Managed(id) = trash
            .discard(&file, "cloud-delete", at(100), &|| true)
            .expect("discard")
        else {
            panic!("managed trash expected");
        };
        let entry_dir = trash.entry_dir(&id).expect("the entry");
        // The clock of the device is at the time of the old claim.
        let stopped_at = SystemTime::now();
        let stopped = claim_path(&entry_dir, stopped_at);
        fs::rename(&entry_dir, &stopped).expect("a claim that stopped");
        let purge_at = stopped_at + Duration::from_secs(2 * 3_600);
        let claims = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _hook = after_a_claim({
            let (location, claims) = (trash.root().to_path_buf(), claims.clone());
            move |_| claims.borrow_mut().extend(names_in(&location))
        });

        trash.purge_expired(purge_at);

        let expected = claim_path(&entry_dir, purge_at);
        assert!(
            claims
                .borrow()
                .iter()
                .any(|name| trash.root().join(name) == expected),
            "{:?}",
            claims.borrow()
        );
        assert!(names_in(trash.root()).is_empty());
    }

    /// A link at the place of an entry is no entry: it is not listed,
    /// a restore finds nothing, and an empty and the purge never reach
    /// what it points at.
    #[cfg(unix)]
    #[test]
    fn a_link_in_the_trash_reaches_nothing_out_of_it() {
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).expect("elsewhere");
        fs::write(elsewhere.join("victim.txt"), b"keep").expect("victim");
        let meta = TrashEntry {
            id: "100-0000".to_string(),
            profile_id: "default".to_string(),
            original_path: temp.path().join("restored.txt"),
            file_name: "victim.txt".to_string(),
            kind: "file".to_string(),
            reason: "cloud-delete".to_string(),
            discarded_at_ms: 100_000,
            size_bytes: 4,
        };
        fs::write(
            elsewhere.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME),
            serde_json::to_vec(&meta).expect("meta"),
        )
        .expect("write meta");
        fs::create_dir_all(trash.root()).expect("location");
        std::os::unix::fs::symlink(&elsewhere, trash.root().join("100-0000")).expect("a link");

        assert!(trash.list().is_empty());
        let error = trash.restore("100-0000").expect_err("no entry");
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        assert_eq!(trash.empty(&trash.list()), 0);
        trash.purge_expired(SystemTime::now() + Duration::from_secs(30 * 24 * 3_600));
        assert_eq!(
            fs::read(elsewhere.join("victim.txt")).expect("victim"),
            b"keep"
        );
        assert!(!temp.path().join("restored.txt").exists());
    }

    /// A metadata file whose item name is a path names no item. The
    /// entry is not listed and cannot be restored, and the purge removes
    /// the entry folder and never the path that the name points at.
    #[test]
    fn an_item_name_that_is_a_path_reaches_nothing_out_of_its_entry() {
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        let outside = temp.path().join("outside.txt");
        fs::write(&outside, b"keep").expect("outside");
        let names = [
            "../../../outside.txt".to_string(),
            outside.to_string_lossy().into_owned(),
        ];
        for (index, name) in names.iter().enumerate() {
            let id = format!("100-000{index}");
            let entry_dir = trash.root().join(&id);
            fs::create_dir_all(&entry_dir).expect("entry");
            let meta = TrashEntry {
                id: id.clone(),
                profile_id: "default".to_string(),
                original_path: temp.path().join("restored.txt"),
                file_name: name.clone(),
                kind: "file".to_string(),
                reason: "cloud-delete".to_string(),
                discarded_at_ms: 100_000,
                size_bytes: 4,
            };
            fs::write(
                entry_dir.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME),
                serde_json::to_vec(&meta).expect("meta"),
            )
            .expect("write meta");
            let error = trash.restore(&id).expect_err("no item");
            assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        }
        assert!(trash.list().is_empty());

        let past_the_retention = SystemTime::now() + Duration::from_secs(2 * 3_600);
        assert_eq!(trash.purge_expired(past_the_retention), 2);
        assert_eq!(fs::read(&outside).expect("outside stays"), b"keep");
        assert!(!temp.path().join("restored.txt").exists());
        assert!(names_in(trash.root()).is_empty());
    }

    /// The reap of stale staging folders moves a staging folder aside
    /// for a moment, also one that a restore copies into. The copy then
    /// stops: the restore fails, the item stays whole in the trash, and
    /// nothing is at its place.
    #[test]
    fn a_restore_whose_staging_folder_goes_away_during_the_copy_keeps_its_item() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("docs");
        fs::create_dir_all(folder.join("inner")).expect("folder");
        fs::write(folder.join("a.txt"), b"a").expect("a");
        fs::write(folder.join("inner/b.txt"), b"b").expect("b");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        let Disposition::Managed(id) = trash
            .discard(&folder, "cloud-delete", at(100), &|| true)
            .expect("discard")
        else {
            panic!("managed trash expected");
        };
        trash.rename_crosses_devices = true;
        let _hook = {
            let (root, id, aside) = (root.clone(), id.clone(), root.join("aside"));
            fs_ops::copy_hook::set(move |destination| {
                if let Some(staging) = staging_holding(destination, &root, &id, "inner") {
                    fs::rename(&staging, &aside).expect("the staging folder moves aside");
                }
            })
        };

        let stopped = trash.restore(&id).expect_err("the copy stops");
        assert_eq!(stopped.kind(), io::ErrorKind::NotFound, "{stopped}");
        assert!(!folder.exists(), "nothing is at the place of the item");
        assert!(
            stagings(&root, &id).is_empty(),
            "the staging folder is not made again"
        );
        assert_eq!(trash.list().len(), 1);
        let payload = payload_path(&trash.entry_dir(&id).expect("the entry"), "docs");
        assert_eq!(fs::read(payload.join("a.txt")).expect("a"), b"a");
        assert_eq!(fs::read(payload.join("inner/b.txt")).expect("b"), b"b");
    }

    /// A discard into a trash on another volume copies a link as a link
    /// with the same target text, and never follows it: a link in a
    /// folder, and a link that is the whole discard. The link leaves its
    /// path only once its copy is in the entry, and the discard is done.
    /// A restore by a copy brings it back the same way.
    #[cfg(unix)]
    #[test]
    fn a_discard_by_a_copy_moves_a_link_as_a_link() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("project");
        fs::create_dir_all(&folder).expect("folder");
        fs::write(folder.join("a.txt"), b"a").expect("file");
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).expect("the target");
        fs::write(elsewhere.join("kept.txt"), b"kept").expect("a file of the target");
        std::os::unix::fs::symlink(&elsewhere, folder.join("linked")).expect("a link");
        let top = root.join("shortcut");
        std::os::unix::fs::symlink("no/such/target", &top).expect("a link at the top");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        trash.rename_crosses_devices = true;

        for (item, name, link, target) in [
            (&folder, "project", "linked", elsewhere.as_path()),
            (&top, "shortcut", "", Path::new("no/such/target")),
        ] {
            let Disposition::Managed(id) = trash
                .discard(item, "cloud-delete", at(100), &|| true)
                .expect("the discard is done")
            else {
                panic!("managed trash expected");
            };
            assert!(
                fs::symlink_metadata(item).is_err(),
                "{name}: the item left its path"
            );
            let payload = payload_path(&trash.entry_dir(&id).expect("the entry"), name);
            let copied = if link.is_empty() {
                payload
            } else {
                assert_eq!(fs::read(payload.join("a.txt")).expect("a"), b"a");
                payload.join(link)
            };
            assert!(
                fs::symlink_metadata(&copied)
                    .expect("the copy of the link")
                    .file_type()
                    .is_symlink(),
                "{name}: a link is never followed"
            );
            assert_eq!(
                fs::read_link(&copied).expect("its target"),
                target,
                "{name}"
            );

            // The restore is a copy too, and brings the link back.
            assert_eq!(trash.restore(&id).expect("the restore"), *item);
            // No trailing separator, which would follow the link.
            let back = if link.is_empty() {
                item.clone()
            } else {
                item.join(link)
            };
            assert_eq!(
                fs::read_link(back).expect("the link is back"),
                target,
                "{name}"
            );
            assert!(trash.entry(&id).is_none(), "{name}: the entry is gone");
        }
        assert_eq!(
            fs::read(elsewhere.join("kept.txt")).expect("the target stays"),
            b"kept"
        );
    }

    /// A discard into a trash on another volume copies the folder. While
    /// it copies, a program saves a file of the folder by a rename over
    /// it, appends to another, and makes a new one. Those three stay at
    /// their path, the entry holds what the copy read, and the discard
    /// says that the folder stays. The next discard moves the rest.
    #[test]
    fn a_discard_by_a_copy_leaves_what_came_or_changed_during_the_copy() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("album");
        fs::create_dir_all(folder.join("inner")).expect("folder");
        for name in ["a.jpg", "b.jpg", "c.jpg", "d.jpg"] {
            fs::write(folder.join(name), name).expect("file");
        }
        fs::write(folder.join("inner/e.jpg"), b"e").expect("file");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        trash.rename_crosses_devices = true;
        let changed = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let hook = {
            let (folder, changed) = (folder.clone(), changed.clone());
            let saved = temp.path().join("saved.tmp");
            fs_ops::copy_hook::set(move |destination| {
                // The copy fills the entry under a name of its own.
                let Some(copy) = destination.ancestors().find(|ancestor| {
                    ancestor
                        .parent()
                        .map(|entry| filling_path(&entry.join("album")))
                        == Some(ancestor.to_path_buf())
                }) else {
                    return;
                };
                let mut copied: Vec<_> = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"]
                    .into_iter()
                    .filter(|name| copy.join(name).is_file())
                    .collect();
                copied.sort_unstable();
                if !changed.borrow().is_empty() || copied.len() < 2 {
                    return;
                }
                fs::write(&saved, b"saved during the copy").expect("save");
                fs::rename(&saved, folder.join(copied[0])).expect("an atomic save");
                let mut grown = fs::OpenOptions::new()
                    .append(true)
                    .open(folder.join(copied[1]))
                    .expect("open to append");
                io::Write::write_all(&mut grown, b" and more").expect("grow");
                fs::write(folder.join("new.jpg"), b"new").expect("a new file");
                changed.borrow_mut().extend([copied[0], copied[1]]);
            })
        };

        let stays = trash
            .discard(&folder, "cloud-delete", at(100), &|| true)
            .expect_err("a part stays");
        drop(hook);
        assert_eq!(why_it_stays(&stays), Some(Stays::Changed), "{stays}");
        let changed = changed.borrow().clone();
        assert_eq!(changed.len(), 2, "the program wrote during the copy");
        let mut left: Vec<_> = fs::read_dir(&folder)
            .expect("the folder stays")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        let mut expected = vec![changed[0].to_string(), changed[1].to_string()];
        expected.push("new.jpg".to_string());
        expected.sort();
        assert_eq!(
            left, expected,
            "what came or changed stays, and nothing else"
        );
        assert_eq!(
            fs::read(folder.join(changed[0])).expect("saved"),
            b"saved during the copy"
        );
        let entries = trash.list();
        assert_eq!(entries.len(), 1, "the entry holds the part that went");
        let payload = payload_path(&trash.entry_dir(&entries[0].id).expect("entry"), "album");
        for name in ["a.jpg", "b.jpg", "c.jpg", "d.jpg"] {
            assert_eq!(fs::read(payload.join(name)).expect("copy"), name.as_bytes());
        }
        assert_eq!(fs::read(payload.join("inner/e.jpg")).expect("copy"), b"e");

        trash
            .discard(&folder, "cloud-delete", at(101), &|| true)
            .expect("the rest goes");
        assert!(!folder.exists());
        assert_eq!(trash.list().len(), 2);
    }

    /// A discard that moves a part of a folder by a copy (the folder
    /// holds more entries than one copy reads) gives the entry the size
    /// of what it holds, and not the size of the whole folder.
    #[test]
    fn the_entry_of_a_part_has_the_size_of_what_it_holds() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("album");
        fs::create_dir_all(&folder).expect("folder");
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            fs::write(folder.join(name), b"12345").expect("file");
        }
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        trash.rename_crosses_devices = true;
        // The folder and one file in each copy.
        trash.copy_room = Some(2);

        let stays = trash
            .discard(&folder, "cloud-delete", at(100), &|| true)
            .expect_err("a part stays");
        assert_eq!(why_it_stays(&stays), Some(Stays::TooMany), "{stays}");
        let entries = trash.list();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].size_bytes, 5,
            "the one file that the entry holds"
        );
    }

    /// The size of the entry is written while the item is still whole. A
    /// write that fails then leaves the item at its path, and never an
    /// entry that nothing lists with the one copy of what went.
    #[test]
    fn an_entry_whose_size_cannot_be_written_leaves_the_item_whole() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("album");
        fs::create_dir_all(&folder).expect("folder");
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            fs::write(folder.join(name), b"12345").expect("file");
        }
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        trash.rename_crosses_devices = true;
        trash.copy_room = Some(2);
        // The metadata of the entry is lost after the copy starts.
        let hook = fs_ops::copy_hook::set(|destination| {
            if let Some(entry_dir) = destination.parent() {
                let _ =
                    fs::remove_file(entry_dir.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME));
            }
        });

        trash
            .discard(&folder, "cloud-delete", at(100), &|| true)
            .expect_err("the size cannot be written");
        drop(hook);
        let mut left = names_in(&folder);
        left.sort();
        assert_eq!(left, vec!["a.jpg", "b.jpg", "c.jpg"], "nothing went");
        assert!(names_in(trash.root()).is_empty(), "no entry stays");
    }

    /// A folder of a volume that tells case apart holds two names that
    /// the trash has one name for. The first one goes, the second one
    /// stays and goes with the next discard, and each is in the trash
    /// with its own content.
    #[cfg(unix)]
    #[test]
    fn two_names_that_the_trash_folds_to_one_both_reach_the_trash() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("album");
        fs::create_dir_all(&folder).expect("folder");
        fs::write(folder.join("notes"), b"the second one").expect("file");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        trash.rename_crosses_devices = true;
        let hook = fs_ops::copy_hook::set(|destination| {
            if destination.ends_with("notes") {
                fs::write(destination, b"the first one").expect("the first one");
            }
        });

        let stays = trash
            .discard(&folder, "cloud-delete", at(100), &|| true)
            .expect_err("the second one stays");
        drop(hook);
        assert_eq!(why_it_stays(&stays), Some(Stays::EntryKept), "{stays}");
        assert_eq!(
            fs::read(folder.join("notes")).expect("stays"),
            b"the second one"
        );
        trash
            .discard(&folder, "cloud-delete", at(101), &|| true)
            .expect("the rest goes");
        assert!(!folder.exists());

        // A restore that finds its name taken puts nothing back.
        let id = trash.list()[0].id.clone();
        let hook = fs_ops::copy_hook::set(|destination| {
            if destination.ends_with("notes") {
                fs::write(destination, b"in the way").expect("a file in the way");
            }
        });
        let error = trash.restore(&id).expect_err("a part cannot be made");
        drop(hook);
        assert!(error.to_string().contains("by hand"), "{error}");
        assert!(names_in(&root).is_empty(), "a part of it was put back");
        assert_eq!(trash.restore(&id).expect("restored"), folder);
        assert_eq!(
            fs::read(folder.join("notes")).expect("back"),
            b"the second one"
        );
    }

    /// A file that a program saves by a rename over it after the copy
    /// read it is another file: it stays at its path, the discard says
    /// so, and no entry describes it.
    #[test]
    fn a_file_saved_after_its_copy_stays_and_leaves_no_entry() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let file = root.join("notes.txt");
        fs::write(&file, b"read by the copy").expect("file");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        trash.rename_crosses_devices = true;
        let saved = std::cell::Cell::new(false);
        // The look at the root after the copy, before the removal.
        let root_is_there = || {
            let copied = fs::read_dir(trash.root())
                .into_iter()
                .flatten()
                .flatten()
                .any(|entry| payload_path(&entry.path(), "notes.txt").is_file());
            if copied && !saved.replace(true) {
                let saving = temp.path().join("saving.tmp");
                fs::write(&saving, b"saved after it").expect("save");
                fs::rename(&saving, &file).expect("an atomic save");
            }
            true
        };

        let stays = trash
            .discard(&file, "cloud-delete", at(100), &root_is_there)
            .expect_err("the file stays");
        assert!(saved.get(), "the save came after the copy");
        assert_eq!(why_it_stays(&stays), Some(Stays::Changed), "{stays}");
        assert_eq!(fs::read(&file).expect("stays"), b"saved after it");
        assert!(trash.list().is_empty());
        assert!(
            names_in(trash.root()).is_empty(),
            "no entry stays: {:?}",
            names_in(trash.root())
        );
    }

    /// The names in a trash folder: the entry folders and their lock
    /// files.
    fn names_in(location: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(location)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The staging folders of the restores of the entry `id` in `root`.
    fn stagings(root: &Path, id: &str) -> Vec<PathBuf> {
        let prefix = format!("{}restore-{id}-", constants::provider::TEMP_FILE_PREFIX);
        names_in(root)
            .into_iter()
            .filter(|name| name.starts_with(&prefix))
            .map(|name| root.join(name))
            .collect()
    }

    /// The staging folder in `root` of a restore of the entry `id`,
    /// when `destination` is its entry `name`.
    fn staging_holding(destination: &Path, root: &Path, id: &str, name: &str) -> Option<PathBuf> {
        let staging = destination.parent()?;
        let prefix = format!("{}restore-{id}-", constants::provider::TEMP_FILE_PREFIX);
        (destination.file_name()? == name
            && staging.parent()? == root
            && staging.file_name()?.to_str()?.starts_with(&prefix))
        .then(|| staging.to_path_buf())
    }

    /// Two restores of one entry, as from the daemon and from
    /// `vapor trash restore`: the second one finds the entry held while
    /// the first one copies it, fails, and changes nothing. The first
    /// one ends whole.
    #[test]
    fn a_second_restore_of_a_held_entry_fails_and_changes_nothing() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("docs");
        fs::create_dir_all(folder.join("inner")).expect("folder");
        fs::write(folder.join("a.txt"), b"a").expect("a");
        fs::write(folder.join("inner/b.txt"), b"b").expect("b");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        let Disposition::Managed(id) = trash
            .discard(&folder, "cloud-delete", at(100), &|| true)
            .expect("discard")
        else {
            panic!("managed trash expected");
        };
        trash.rename_crosses_devices = true;
        let mut other = managed(&temp).with_sync_root(Some(root.clone()));
        other.rename_crosses_devices = true;
        let payload = payload_path(&trash.entry_dir(&id).expect("the entry"), "docs");
        let second = std::rc::Rc::new(std::cell::RefCell::new(None));
        let _hook = {
            let (root, id, payload, second) =
                (root.clone(), id.clone(), payload.clone(), second.clone());
            fs_ops::copy_hook::set(move |destination| {
                if let Some(staging) = staging_holding(destination, &root, &id, "inner") {
                    let refused = other.restore(&id).map_err(|error| error.kind());
                    let whole = staging.is_dir()
                        && fs::read(payload.join("a.txt")).is_ok_and(|a| a == b"a")
                        && fs::read(payload.join("inner/b.txt")).is_ok_and(|b| b == b"b");
                    *second.borrow_mut() = Some((refused, whole));
                }
            })
        };

        assert_eq!(trash.restore(&id).expect("the first restore"), folder);
        assert_eq!(
            *second.borrow(),
            Some((Err(io::ErrorKind::ResourceBusy), true)),
            "the second restore is refused, and the staging folder and the item stay"
        );
        assert_eq!(fs::read(folder.join("a.txt")).expect("a"), b"a");
        assert_eq!(fs::read(folder.join("inner/b.txt")).expect("b"), b"b");
        assert!(trash.list().is_empty());
        assert!(names_in(trash.root()).is_empty(), "no lock file stays");
    }

    /// Two restores by copy of one entry with no lock, the second during
    /// the copy of the first, each stage under a name of their own. The
    /// removal of the entry after the second restore fails, so the first
    /// copy goes on: both copies land whole, one at the place of the item
    /// and one next to it, and the entry goes with the first restore.
    #[test]
    fn two_restores_by_copy_of_one_entry_with_no_lock_both_land_whole() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("docs");
        fs::create_dir_all(folder.join("inner")).expect("folder");
        fs::write(folder.join("a.txt"), b"a").expect("a");
        fs::write(folder.join("inner/b.txt"), b"b").expect("b");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        let Disposition::Managed(id) = trash
            .discard(&folder, "cloud-delete", at(100), &|| true)
            .expect("discard")
        else {
            panic!("managed trash expected");
        };
        trash.rename_crosses_devices = true;
        let mut other = managed(&temp).with_sync_root(Some(root.clone()));
        other.rename_crosses_devices = true;
        let second = std::rc::Rc::new(std::cell::RefCell::new(None));
        let _hook = {
            let (root, id, second) = (root.clone(), id.clone(), second.clone());
            fs_ops::copy_hook::set(move |destination| {
                if staging_holding(destination, &root, &id, "inner").is_some() {
                    CLAIM_FAILS.with(|fails| fails.set(Some(io::ErrorKind::PermissionDenied)));
                    *second.borrow_mut() = Some(other.restore(&id).map_err(|error| error.kind()));
                    CLAIM_FAILS.with(|fails| fails.set(None));
                }
            })
        };
        LOCK_FILE_OPEN_FAILS.with(|fails| fails.set(Some(io::ErrorKind::Unsupported)));

        let first = trash.restore(&id);
        LOCK_FILE_OPEN_FAILS.with(|fails| fails.set(None));

        assert_eq!(*second.borrow(), Some(Ok(folder.clone())));
        let beside = restored_beside(&folder, &id);
        assert_eq!(first.expect("the first restore"), beside);
        for copy in [&folder, &beside] {
            assert_eq!(fs::read(copy.join("a.txt")).expect("a"), b"a");
            assert_eq!(fs::read(copy.join("inner/b.txt")).expect("b"), b"b");
        }
        assert!(trash.list().is_empty());
        assert!(names_in(trash.root()).is_empty());
        assert!(stagings(&root, &id).is_empty());
    }

    /// A cleaner whose walk cannot remove the item gives the entry its
    /// name back: it is listed and can be restored whole.
    #[cfg(unix)]
    #[test]
    fn a_cleaner_whose_walk_fails_gives_the_entry_back() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("docs");
        fs::create_dir_all(folder.join("locked")).expect("folder");
        fs::write(folder.join("locked/a.txt"), b"a").expect("a");
        let trash = managed(&temp).with_sync_root(Some(root.clone()));
        let Disposition::Managed(id) = trash
            .discard(&folder, "cloud-delete", at(100), &|| true)
            .expect("discard")
        else {
            panic!("managed trash expected");
        };
        let entry_dir = trash.entry_dir(&id).expect("the entry");
        let locked = payload_path(&entry_dir, "docs").join("locked");
        // Nothing can be removed from `locked`, so the walk stops.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).expect("lock");
        if fs::write(locked.join("probe"), b"").is_ok() {
            // Running as a user that permissions do not stop.
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("unlock");
            return;
        }
        let stopped = claim_path(
            &entry_dir,
            SystemTime::now() - Duration::from_secs(2 * 3_600),
        );
        fs::rename(&entry_dir, &stopped).expect("a claim that stopped");

        trash.purge_expired(SystemTime::now());
        let listed = trash.list();
        let held = |entry: &Path| entry.join("docs/locked");
        for kept in [held(&entry_dir), held(&stopped)] {
            if kept.exists() {
                fs::set_permissions(&kept, fs::Permissions::from_mode(0o755)).expect("unlock");
            }
        }
        assert_eq!(listed.len(), 1, "the entry got its name back");
        assert_eq!(listed[0].id, id);
        assert!(!stopped.exists());
        assert_eq!(trash.restore(&id).expect("restore"), folder);
        assert_eq!(fs::read(folder.join("locked/a.txt")).expect("a"), b"a");
    }

    /// An entry that another process holds (a restore that copies it) is
    /// passed over by an empty, a purge, and a take for room, and a
    /// restore of it fails. Once the hold ends, each acts on it.
    #[test]
    fn an_empty_a_purge_and_a_take_pass_over_an_entry_that_another_process_holds() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let trash = managed(&temp).with_sync_root(Some(root.clone()));
        let discard = |name: &str| {
            fs::write(root.join(name), name.as_bytes()).expect("seed");
            match trash
                .discard(&root.join(name), "cloud-delete", at(100), &|| true)
                .expect("discard")
            {
                Disposition::Managed(id) => id,
                other => panic!("managed trash expected, got {other:?}"),
            }
        };
        let held = discard("held.txt");
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .open(trash.root().join(format!("{held}.lock")))
            .expect("the lock file of the entry");
        lock.try_lock().expect("the other process holds the entry");
        let later = at(100 + 7 * 24 * 3_600);
        let volume = fs_ops::volume_of(trash.root()).expect("volume");

        assert_eq!(
            trash.restore(&held).expect_err("held").kind(),
            io::ErrorKind::ResourceBusy
        );
        assert_eq!(trash.empty(&trash.list()), 0);
        assert_eq!(trash.purge_expired(later), 0);
        assert_eq!(
            remove_days(&days_in(&[trash.root().to_path_buf()], &volume, later)),
            (0, 0)
        );
        assert_eq!(trash.list().len(), 1, "the held entry stays");

        lock.unlock().expect("the other process lets go");
        drop(lock);
        assert_eq!(trash.empty(&trash.list()), 1);
        assert!(names_in(trash.root()).is_empty(), "no lock file stays");
    }

    /// A child that the daemon starts holds a copy of each open file
    /// until its exec. A hold that ends while such a copy is open
    /// leaves its entry free all the same.
    #[test]
    fn a_hold_that_ends_frees_its_entry_while_a_copy_of_its_lock_file_is_open() {
        let temp = TempDir::new().expect("temp");
        let entry_dir = temp.path().join("100000-0000");
        fs::create_dir(&entry_dir).expect("entry");
        let hold = Hold::take(&entry_dir).expect("lock").expect("free");
        let copy = hold
            .lock
            .as_ref()
            .expect("this volume takes a lock")
            .try_clone()
            .expect("a copy of the open lock file");

        drop(hold);

        assert!(
            Hold::take(&entry_dir).expect("lock").is_some(),
            "the entry is free while the copy is open"
        );
        drop(copy);
    }

    /// Each entry has one lock file next to it, which goes with the
    /// entry. A lock file that a stopped process left with no entry goes
    /// with the purge once it is old. An entry from before the lock
    /// files gets one from its first holder.
    #[test]
    fn a_lock_file_lives_as_long_as_its_entry() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        fs::create_dir_all(&root).expect("root");
        let trash = managed(&temp).with_sync_root(Some(root.clone()));
        let discard = |name: &str| {
            fs::write(root.join(name), name.as_bytes()).expect("seed");
            match trash
                .discard(&root.join(name), "cloud-delete", at(100), &|| true)
                .expect("discard")
            {
                Disposition::Managed(id) => id,
                other => panic!("managed trash expected, got {other:?}"),
            }
        };
        let (first, second) = (discard("first.txt"), discard("second.txt"));
        let mut expected = vec![
            first.clone(),
            format!("{first}.lock"),
            second.clone(),
            format!("{second}.lock"),
        ];
        expected.sort();
        assert_eq!(names_in(trash.root()), expected);

        trash.restore(&first).expect("restore");
        assert_eq!(
            names_in(trash.root()),
            vec![second.clone(), format!("{second}.lock")]
        );

        fs::remove_file(trash.root().join(format!("{second}.lock"))).expect("an older entry");
        assert_eq!(trash.empty(&trash.list()), 1);
        assert!(names_in(trash.root()).is_empty());

        let left = trash.root().join("100000-0042.lock");
        fs::write(&left, b"").expect("left by a stop");
        fs::File::options()
            .write(true)
            .open(&left)
            .and_then(|file| file.set_modified(at(100)))
            .expect("time");
        let wait = constants::trash::ENTRY_WITHOUT_PAYLOAD_SECONDS;
        trash.purge_expired(at(100 + wait - 1));
        assert!(left.exists(), "a young one can be a discard that starts");
        trash.purge_expired(at(100 + wait + 1));
        assert!(!left.exists(), "an old one goes");
    }

    /// An item that takes the path of an entry at the moment of its
    /// restore stays as it is: the entry goes next to it, on one volume
    /// and from another one.
    #[test]
    fn a_restore_never_replaces_an_item_that_takes_its_path_at_that_moment() {
        for crosses_devices in [false, true] {
            let temp = TempDir::new().expect("temp");
            let root = temp.path().join("root");
            fs::create_dir_all(&root).expect("root");
            let file = root.join("notes.txt");
            let folder = root.join("album");
            fs::write(&file, b"old").expect("seed");
            fs::create_dir_all(folder.join("inner")).expect("seed");
            fs::write(folder.join("inner/photo.jpg"), b"old").expect("seed");
            let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
            let discard = |path: &Path| match trash
                .discard(path, "cloud-delete", at(100), &|| true)
                .expect("discard")
            {
                Disposition::Managed(id) => id,
                other => panic!("managed trash expected, got {other:?}"),
            };
            let (file_id, folder_id) = (discard(&file), discard(&folder));
            trash.rename_crosses_devices = crosses_devices;

            let taken = file.clone();
            trash.before_move = Some(Arc::new(move || {
                fs::write(&taken, b"new").expect("a download takes the path");
            }));
            let landed = trash.restore(&file_id).expect("restore");
            assert_eq!(landed, restored_beside(&file, &file_id));
            assert_eq!(fs::read(&file).expect("kept"), b"new");
            assert_eq!(fs::read(&landed).expect("restored"), b"old");

            let taken = folder.clone();
            trash.before_move = Some(Arc::new(move || {
                fs::create_dir(&taken).expect("an empty folder takes the path");
            }));
            let landed = trash.restore(&folder_id).expect("restore");
            assert_eq!(landed, restored_beside(&folder, &folder_id));
            assert!(fs::read_dir(&folder).expect("kept").next().is_none());
            assert_eq!(
                fs::read(landed.join("inner/photo.jpg")).expect("restored"),
                b"old"
            );
            assert!(
                trash.list().is_empty(),
                "crosses devices: {crosses_devices}"
            );
        }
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
                    .discard_as(
                        &path,
                        &path,
                        Takes::WhatIsThere,
                        "cloud-delete",
                        at(100),
                        None,
                        on_worker,
                        &|| true,
                    )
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
        fs_ops::remove_empty_folder(&root.join("kept")).expect("the folder goes");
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

    /// The user moves the folder `Docs` out of `root` and leaves a link
    /// to it: the paths under `Docs` name the same items as before.
    #[cfg(unix)]
    fn a_link_takes_the_place_of_docs(root: &Path) {
        let outside = root.with_file_name("outside");
        fs::rename(root.join("Docs"), &outside).expect("the folder leaves");
        std::os::unix::fs::symlink(&outside, root.join("Docs")).expect("a link");
    }

    #[cfg(unix)]
    fn a_root_with_docs(temp: &TempDir) -> PathBuf {
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("Docs/inner")).expect("folder");
        fs::write(root.join("Docs/a.txt"), b"a").expect("file");
        fs::write(root.join("Docs/inner/b.txt"), b"b").expect("file");
        root
    }

    /// A folder above the item can become a link after the first look:
    /// the walk of a large folder and the copy to another volume take
    /// time. Each way that an item goes looks again right before it
    /// takes the item.
    #[cfg(unix)]
    #[test]
    fn a_link_that_comes_during_a_discard_keeps_the_item() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Way {
            Removal,
            TrashOfTheUser,
            Rename,
            Copy,
        }
        for way in [Way::Removal, Way::TrashOfTheUser, Way::Rename, Way::Copy] {
            for item in ["a.txt", "inner"] {
                for link_comes in [false, true] {
                    let temp = TempDir::new().expect("temp");
                    let root = a_root_with_docs(&temp);
                    let mut trash = LocalTrash::new(
                        "default",
                        temp.path().join("trash/default"),
                        TrashSettings {
                            enabled: way != Way::Removal,
                            retention: Duration::from_secs(3_600),
                            use_system: way == Way::TrashOfTheUser,
                        },
                        Arc::new(vapor_platform::InMemoryTrashBin::new(
                            temp.path().join("user-trash"),
                        )),
                    )
                    .with_sync_root(Some(root.clone()));
                    trash.rename_crosses_devices = way == Way::Copy;
                    // The first look is before everything, the second one
                    // before the item moves, and a copy has a third one
                    // before it removes the item.
                    let last_look = if way == Way::Copy { 3 } else { 2 };
                    let looks = std::cell::Cell::new(0);
                    let done = trash.discard(
                        &root.join("Docs").join(item),
                        "cloud-delete",
                        at(100),
                        &|| {
                            looks.set(looks.get() + 1);
                            if link_comes && looks.get() == last_look {
                                a_link_takes_the_place_of_docs(&root);
                            }
                            true
                        },
                    );
                    let case = format!("{way:?} {item}, a link comes: {link_comes}");
                    assert_eq!(looks.get(), last_look, "{case}");
                    if !link_comes {
                        done.expect(&case);
                        assert!(!root.join("Docs").join(item).exists(), "{case}");
                        continue;
                    }
                    let error = done.expect_err(&case);
                    assert_eq!(error.kind(), io::ErrorKind::NotFound, "{case}");
                    let outside = root.with_file_name("outside");
                    assert_eq!(fs::read(outside.join("a.txt")).expect(&case), b"a");
                    assert_eq!(fs::read(outside.join("inner/b.txt")).expect(&case), b"b");
                    assert!(trash.list().is_empty(), "{case}");
                }
            }
        }
    }

    /// The look at the link is the last step before a copied item is
    /// removed: the read of the mounts before it takes time too.
    #[cfg(unix)]
    #[test]
    fn a_link_that_comes_while_the_mounts_are_read_after_a_copy_keeps_the_item() {
        struct SwapsAtTheSecondRead {
            root: Option<PathBuf>,
            reads: std::sync::atomic::AtomicUsize,
        }
        impl MountTable for SwapsAtTheSecondRead {
            fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
                if self.reads.fetch_add(1, Ordering::SeqCst) == 1
                    && let Some(root) = &self.root
                {
                    a_link_takes_the_place_of_docs(root);
                }
                Ok(Vec::new())
            }

            fn covers_every_volume(&self) -> bool {
                true
            }
        }
        for link_comes in [false, true] {
            let temp = TempDir::new().expect("temp");
            let root = a_root_with_docs(&temp);
            let mounts = Arc::new(SwapsAtTheSecondRead {
                root: link_comes.then(|| root.clone()),
                reads: Default::default(),
            });
            let mut trash = managed(&temp)
                .with_sync_root(Some(root.clone()))
                .with_mounts(mounts.clone());
            trash.rename_crosses_devices = true;
            let inner = root.join("Docs/inner");

            let done = trash.discard(&inner, "cloud-delete", at(100), &|| true);

            assert_eq!(mounts.reads.load(Ordering::SeqCst), 2);
            if link_comes {
                let error = done.expect_err("the folder is a link");
                assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
                assert_eq!(fs::read(inner.join("b.txt")).expect("stays"), b"b");
                assert!(trash.list().is_empty());
            } else {
                done.expect("discard");
                assert!(!inner.exists());
                assert_eq!(trash.list().len(), 1);
            }
        }
    }

    /// A restore to another volume copies first, and the folder of the
    /// item can become a link in that time: the item stays in the trash,
    /// and gets no name where the link leads.
    #[cfg(unix)]
    #[test]
    fn a_link_that_comes_during_a_restore_keeps_the_entry() {
        for crosses_devices in [false, true] {
            let temp = TempDir::new().expect("temp");
            let root = a_root_with_docs(&temp);
            let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
            let inner = root.join("Docs/inner");
            let Disposition::Managed(id) = trash
                .discard(&inner, "cloud-delete", at(100), &|| true)
                .expect("discard")
            else {
                panic!("managed");
            };
            trash.rename_crosses_devices = crosses_devices;
            let hook = if crosses_devices {
                let mut moved = false;
                let root = root.clone();
                Some(fs_ops::copy_hook::set(move |destination| {
                    if destination.ends_with("b.txt") && !std::mem::replace(&mut moved, true) {
                        a_link_takes_the_place_of_docs(&root);
                    }
                }))
            } else {
                let root = root.clone();
                trash.before_move = Some(Arc::new(move || {
                    a_link_takes_the_place_of_docs(&root);
                }));
                None
            };

            let error = trash.restore(&id).expect_err("the folder is a link");
            drop(hook);

            assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
            let outside = root.with_file_name("outside");
            assert!(!outside.join("inner").exists(), "copy: {crosses_devices}");
            // Nothing is removed behind the link, the copy included.
            assert_eq!(stagings(&outside, &id).len(), usize::from(crosses_devices));
            assert!(trash.entry(&id).is_some(), "copy: {crosses_devices}");

            trash.before_move = None;
            fs::remove_file(root.join("Docs")).expect("the link goes");
            fs::rename(&outside, root.join("Docs")).expect("the folder is back");
            assert_eq!(trash.restore(&id).expect("restored"), inner);
            assert_eq!(fs::read(inner.join("b.txt")).expect("back"), b"b");
        }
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
        let days = days_on_volume(&home, &root, &volume, "this-device", at(12 * DAY));
        assert_eq!(
            days.iter()
                .map(|day| (day.day, day.bytes, day.entries.len()))
                .collect::<Vec<_>>(),
            vec![(10, 3, 1), (11, 12, 2)]
        );

        assert_eq!(remove_days(&days[..1]), (1, 3));
        let left = days_on_volume(&home, &root, &volume, "this-device", at(12 * DAY));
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

    /// The folder of an install on a volume: `<volume>/.vapor/volume-trash/<scope>`.
    fn install_folder_on(disk: &Path, device_id: &str) -> PathBuf {
        disk.join(".vapor/volume-trash")
            .join(vapor_shared::runtime_paths::volume_trash_scope(device_id).expect("a scope"))
    }

    /// The trash folders of this install are its profile folders at home
    /// and in its folder on the volume of each local folder: never a
    /// folder of another install on that volume, a link, or a folder
    /// whose name is no profile id.
    #[test]
    fn the_trash_folders_of_this_install_are_at_home_and_in_its_folder_on_each_volume() {
        let temp = TempDir::new().expect("temp");
        let home = temp.path().join("trash");
        let disk = temp.path().join("disk");
        let _pin = pinned_volumes::pin(&disk);
        let ours = install_folder_on(&disk, "this-device");
        let theirs = install_folder_on(&disk, "other-device");
        for folder in [
            home.join("a"),
            home.join("removed"),
            home.join("Not A Profile"),
            ours.join("a"),
            ours.join("gone"),
            theirs.join("a"),
            temp.path().join("elsewhere"),
        ] {
            fs::create_dir_all(folder).expect("folder");
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.path().join("elsewhere"), ours.join("linked"))
            .expect("a link");

        // Two local folders on one volume read its folder one time.
        let mut found = profile_trash_folders(
            &home,
            &[disk.join("sync"), disk.join("other-sync")],
            "this-device",
        );
        found.sort();
        let mut expected = vec![
            ("a".to_string(), home.join("a")),
            ("a".to_string(), ours.join("a")),
            ("gone".to_string(), ours.join("gone")),
            ("removed".to_string(), home.join("removed")),
        ];
        expected.sort();
        assert_eq!(found, expected);
    }

    /// The purge reads the folder of this install on the volume of each
    /// local folder, and never the folder of another install. A profile
    /// that runs keeps its folder at home and on the volume of its local
    /// folder; its folder on a volume that its local folder left is
    /// purged as the folder of a profile with no runtime.
    #[test]
    fn the_purge_of_profiles_that_do_not_run_reaches_each_trash_folder() {
        let temp = TempDir::new().expect("temp");
        let home = temp.path().join("trash");
        let (old_disk, new_disk) = (temp.path().join("old-disk"), temp.path().join("new-disk"));
        let _pins = (
            pinned_volumes::pin(&old_disk),
            pinned_volumes::pin(&new_disk),
        );
        let on_old = install_folder_on(&old_disk, "this-device");
        let on_new = install_folder_on(&new_disk, "this-device");
        // Another install on the same volume, with a profile of the
        // same id.
        let theirs = install_folder_on(&old_disk, "other-device");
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
        discard(&on_old, "off", "volume.txt");
        discard(&home, "running", "kept-at-home.txt");
        discard(&on_new, "running", "kept.txt");
        // The local folder of the running profile was on the old disk.
        discard(&on_old, "running", "left-behind.txt");
        // A profile that left vapor.json.
        discard(&on_old, "gone", "left.txt");
        discard(&theirs, "off", "theirs.txt");

        let purged = purge_other_profiles_job(
            home.clone(),
            vec![old_disk.join("sync"), new_disk.join("sync")],
            "this-device".to_string(),
            vec![("running".to_string(), Some(new_disk.join("sync")))],
            retention,
            at(100 + 3_601),
        )();
        assert_eq!(
            purged, 4,
            "both folders of the profile that does not run, the one of the profile that left, and the one that the running profile left"
        );
        let left = |folder: PathBuf| LocalTrash::open("any", folder).list().len();
        assert_eq!(left(home.join("running")), 1);
        assert_eq!(left(on_new.join("running")), 1);
        assert_eq!(left(on_old.join("running")), 0);
        assert_eq!(
            left(theirs.join("off")),
            1,
            "the trash of another install keeps its files"
        );
    }

    #[test]
    fn a_take_counts_no_running_discard_no_link_and_no_folder_of_another_install() {
        let temp = TempDir::new().expect("temp");
        let home = temp.path().join("trash");
        let volume_trash = temp.path().join("volume/.vapor/volume-trash");
        let scope = |device_id: &str| {
            vapor_shared::runtime_paths::volume_trash_scope(device_id).expect("a scope")
        };
        let on_volume = volume_trash.join(scope("this-device"));
        let theirs = volume_trash.join(scope("other-device"));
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
        discard(&theirs, "mine", "theirs.txt", long_ago);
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
        let folders = profile_folders_in(&home, std::slice::from_ref(&on_volume));
        let days = days_in(&folders, &volume, now);
        let counted: Vec<&PathBuf> = days.iter().flat_map(|day| day.entries.iter()).collect();
        assert_eq!(counted.len(), 2, "{counted:?}");
        assert!(counted.iter().all(|entry| !entry.starts_with(&theirs)));
        assert_eq!(remove_days(&days).1, 20);
        assert!(running.is_dir(), "the discard that runs keeps its entry");
        #[cfg(unix)]
        assert!(temp.path().join("photos/2019-0704").is_dir());
        assert_eq!(
            LocalTrash::open("mine", theirs.join("mine")).list().len(),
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
            days_in(&profile_folders_in(home, &[]), &volume, now)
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
                .filter(|entry| is_an_entry_id(&entry.file_name()))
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
            "this-device".to_string(),
            vec![("running".to_string(), None)],
            retention,
            at(100 + 3_601),
        );
        assert_eq!(purge(), 1, "only what is past the retention goes");
        let left = |profile: &str| {
            fs::read_dir(trash_root.join(profile))
                .map(|entries| {
                    entries
                        .flatten()
                        .filter(|entry| is_an_entry_id(&entry.file_name()))
                        .count()
                })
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
        let moved = copy_then_remove(
            &folder,
            &destination,
            &volume,
            fs_ops::copy_on_volume,
            |_| None,
            |record| {
                fs_ops::remove_as_copied(&folder, &volume, record)
                    .map_err(MoveError::CopiedNotRemoved)
            },
        );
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
        let volume = temp
            .path()
            .join("volume/.vapor/volume-trash/0123456789abcdef/default");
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
        assert_eq!(trash.empty(&trash.list()), 1);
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

    fn stays_with_no_reason(path: &Path) -> Disposition {
        Disposition::Kept {
            at: path.to_path_buf(),
            why: None,
        }
    }

    /// A trash that is off, and a folder with a file in a folder in it.
    fn no_trash_and_a_folder(temp: &TempDir) -> (LocalTrash, PathBuf) {
        let folder = temp.path().join("notes");
        fs::create_dir_all(folder.join("sub")).expect("folders");
        fs::write(folder.join("sub/inner.txt"), b"inner").expect("a file");
        let mut trash = managed(temp).with_copies_named_after("this-mac");
        trash.settings.enabled = false;
        (trash, folder)
    }

    fn names_in_folder(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .expect("list")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_look_into_the_trash_that_is_refused_says_nothing_of_the_file() {
        let temp = TempDir::new().expect("temp");
        let file = temp.path().join("plan.md");
        fs::write(&file, b"plan").expect("a file");
        let judged = size_and_time(&file).expect("a look");
        let refused = Err(io::Error::from(io::ErrorKind::PermissionDenied));

        assert!(!is_another_file(&refused, judged));
        assert!(!is_another_file(&fs::symlink_metadata(&file), judged));
        fs::write(&file, b"another plan").expect("a file");
        assert!(is_another_file(&fs::symlink_metadata(&file), judged));
        assert!(is_another_file(&fs::symlink_metadata(temp.path()), judged));
    }

    /// The trash of a folder on a share is on the share too. A Mac has no
    /// rename there that refuses a taken name.
    #[test]
    fn the_trash_works_on_a_share() {
        fs_ops::a_share::pretend();
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        let file = temp.path().join("plan.md");
        fs::write(&file, b"plan").expect("a file");
        let discard = |body: &[u8]| {
            fs::write(&file, body).expect("a file");
            let judged = Takes::TheJudged(size_and_time(&file).expect("a look"));
            match trash.discard_only(&file, judged, "test", at(100), &|| true) {
                Ok(Disposition::Managed(id)) => id,
                done => panic!("{done:?}"),
            }
        };

        let first = discard(b"plan");
        assert!(!file.exists());
        assert_eq!(trash.restore(&first).expect("a restore"), file);
        assert_eq!(fs::read(&file).expect("restored"), b"plan");

        // A file that has the name stays, and an entry goes for good.
        let second = discard(b"another plan");
        fs::write(&file, b"saved since").expect("a file");
        let beside = trash.restore(&second).expect("a restore");
        assert_ne!(beside, file);
        assert_eq!(fs::read(&file).expect("it stays"), b"saved since");
        assert_eq!(fs::read(beside).expect("restored"), b"another plan");
        discard(b"a last plan");
        assert_eq!(trash.empty(&trash.list()), 1);
        assert!(trash.list().is_empty());
    }

    /// Another device saves a file on the share under the name that an item
    /// had, and this device still remembers that the name is free.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_restore_on_a_share_replaces_no_file_that_another_device_just_saved() {
        fs_ops::a_share::pretend();
        let temp = TempDir::new().expect("temp");
        let trash = managed(&temp);
        let file = temp.path().join("plan.md");
        fs::write(&file, b"plan").expect("a file");
        let judged = Takes::TheJudged(size_and_time(&file).expect("a look"));
        let Ok(Disposition::Managed(id)) =
            trash.discard_only(&file, judged, "test", at(100), &|| true)
        else {
            panic!("the trash takes it");
        };
        fs_ops::a_share::another_device_saves(&file, b"saved on the share");

        let beside = trash.restore(&id).expect("a restore");

        assert_ne!(beside, file);
        assert_eq!(fs::read(beside).expect("restored"), b"plan");
        assert_eq!(fs::read(&file).expect("it stays"), b"saved on the share");
    }

    /// Programs that have the files whose names end with `name` open.
    fn an_editor_has(name: &'static str) -> Arc<dyn OpenFiles> {
        Arc::new(vapor_platform::InMemoryOpenFiles::answering(move |path| {
            if path.to_string_lossy().ends_with(name) {
                HeldBy::Program(Some("an editor".to_string()))
            } else {
                HeldBy::Nobody
            }
        }))
    }

    fn in_a_minute() -> Takes {
        Takes::UnchangedSince(SystemTime::now() + Duration::from_secs(60))
    }

    #[test]
    fn a_folder_comes_back_whole_when_a_program_has_a_file_in_it_open() {
        for the_trash_is_on_another_volume in [false, true] {
            let case = format!("a copy: {the_trash_is_on_another_volume}");
            let temp = TempDir::new().expect("temp");
            let (trash, folder) = no_trash_and_a_folder(&temp);
            let mut trash = trash.with_programs(an_editor_has("inner.txt"));
            trash.settings.enabled = the_trash_is_on_another_volume;
            trash.rename_crosses_devices = the_trash_is_on_another_volume;

            let done = trash
                .discard_only(&folder, in_a_minute(), "test", at(100), &|| true)
                .expect("a discard");

            if cfg!(windows) && !the_trash_is_on_another_volume {
                // It gives no change time, and has no app yet.
                return;
            }
            let Disposition::Kept { at, why } = done else {
                panic!("{case}: {done:?}");
            };
            assert_eq!(at, folder, "{case}");
            let inner = Path::new("notes").join("sub").join("inner.txt");
            assert_eq!(
                why,
                Some(format!("an editor has {} open", inner.display())),
                "{case}"
            );
            assert_eq!(
                fs::read(folder.join("sub/inner.txt")).expect("whole"),
                b"inner"
            );
            assert_eq!(names_in_folder(temp.path()).len(), 1 + trash_folders(&temp));
            assert!(trash.list().is_empty(), "{case}: the entry goes");
        }
    }

    fn trash_folders(temp: &TempDir) -> usize {
        usize::from(temp.path().join("trash").exists())
    }

    /// The command line has no pass to wait for: it asks itself.
    #[test]
    fn with_no_pass_a_judged_file_that_a_program_has_open_stays() {
        for the_trash_is_on_another_volume in [false, true] {
            let case = format!("a copy: {the_trash_is_on_another_volume}");
            let temp = TempDir::new().expect("temp");
            let mut trash = managed(&temp).with_programs(an_editor_has("plan.md"));
            trash.settings.enabled = the_trash_is_on_another_volume;
            trash.rename_crosses_devices = the_trash_is_on_another_volume;
            let file = temp.path().join("plan.md");
            fs::write(&file, b"plan").expect("a file");
            let judged = Takes::TheJudged(size_and_time(&file).expect("a look"));
            let discard = |trash: &LocalTrash| {
                trash
                    .discard_only(&file, judged, "test", at(100), &|| true)
                    .expect("a discard")
            };

            assert_eq!(
                discard(&trash),
                Disposition::Kept {
                    at: file.clone(),
                    why: Some("an editor has plan.md open".to_string()),
                },
                "{case}"
            );
            assert!(trash.list().is_empty(), "{case}");

            let trash = trash.with_programs(an_editor_has("another.md"));
            let done = discard(&trash);
            assert!(!file.exists(), "{case}");
            if the_trash_is_on_another_volume {
                assert!(matches!(done, Disposition::Managed(_)), "{case}");
            } else {
                assert_eq!(done, Disposition::Removed, "{case}");
            }
            assert_eq!(names_in_folder(temp.path()).len(), trash_folders(&temp));
        }
    }

    /// In the daemon a file waits for the pass that asks about all of them.
    #[test]
    fn a_judged_file_waits_aside_after_its_removal_and_after_a_copy() {
        for the_trash_is_on_another_volume in [false, true] {
            let case = format!("a copy: {the_trash_is_on_another_volume}");
            let temp = TempDir::new().expect("temp");
            let waiting = Arc::new(WaitingFiles::default());
            let mut trash = managed(&temp)
                .with_programs(an_editor_has("plan.md"))
                .with_waiting_files(waiting.clone());
            trash.settings.enabled = the_trash_is_on_another_volume;
            trash.rename_crosses_devices = the_trash_is_on_another_volume;
            let file = temp.path().join("plan.md");
            fs::write(&file, b"plan").expect("a file");
            let judged = Takes::TheJudged(size_and_time(&file).expect("a look"));

            trash
                .discard_only(&file, judged, "test", at(100), &|| true)
                .expect("a discard");

            assert!(!file.exists(), "{case}");
            assert!(!waiting.is_empty(), "{case}");
            let aside = names_in_folder(temp.path())
                .into_iter()
                .find(|name| {
                    crate::conflict::set_aside_original_name(name) == Some(Some("plan.md"))
                })
                .expect("the file is aside");
            assert!(
                crate::files_aside::waits(&temp.path().join(aside)),
                "{case}"
            );
            assert!(
                !crate::conflict::waits_aside(&file),
                "{case}: nobody needs it"
            );
            assert_eq!(
                trash.list().len(),
                usize::from(the_trash_is_on_another_volume),
                "{case}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_answer_that_meets_an_entry_it_cannot_remove_names_it() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = TempDir::new().expect("temp");
        let (trash, folder) = no_trash_and_a_folder(&temp);
        let locked = folder.join("sub");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).expect("lock");

        let done = trash.discard_only(&folder, in_a_minute(), "test", at(100), &|| true);

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).ok();
        let done = done.expect("a discard");
        if done == Disposition::Removed {
            // Running as a user that permissions do not stop.
            return;
        }
        let Disposition::Kept { at, why: Some(why) } = done else {
            panic!("{done:?}");
        };
        assert_eq!(at, folder);
        assert!(
            why.starts_with("Vapor cannot remove notes/sub/inner.txt: "),
            "{why}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_answer_that_meets_a_folder_it_cannot_read_names_it() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = TempDir::new().expect("temp");
        let (trash, folder) = no_trash_and_a_folder(&temp);
        let closed = folder.join("sub");
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).expect("close");

        let done = trash.discard_only(&folder, in_a_minute(), "test", at(100), &|| true);

        fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).ok();
        let done = done.expect("a discard");
        if done == Disposition::Removed {
            // Running as a user that permissions do not stop.
            return;
        }
        let Disposition::Kept { at, why: Some(why) } = done else {
            panic!("{done:?}");
        };
        assert_eq!(at, folder);
        assert!(why.starts_with("Vapor cannot read notes/sub: "), "{why}");
    }

    /// A program works in the folder. It opens a file by a relative path
    /// after the question, and writes later.
    #[test]
    fn a_program_that_opens_a_file_during_the_look_keeps_its_folder() {
        use std::sync::atomic::AtomicBool;
        let temp = TempDir::new().expect("temp");
        let (trash, folder) = no_trash_and_a_folder(&temp);
        let opened = Arc::new(AtomicBool::new(false));
        let mut trash =
            trash.with_programs(Arc::new(vapor_platform::InMemoryOpenFiles::answering({
                let opened = opened.clone();
                move |_| {
                    if opened.load(Ordering::Relaxed) {
                        HeldBy::Program(Some("an editor".to_string()))
                    } else {
                        HeldBy::Nobody
                    }
                }
            })));
        trash.after_look = Some(Arc::new(move || opened.store(true, Ordering::Relaxed)));

        let done = trash.discard_only(&folder, in_a_minute(), "test", at(100), &|| true);

        if cfg!(windows) {
            // It gives no change time, and has no app yet.
            return;
        }
        assert!(
            matches!(
                done.expect("a discard"),
                Disposition::Kept { why: Some(why), .. } if why.starts_with("an editor has ")
            ),
            "the folder stays"
        );
        assert!(folder.join("sub/inner.txt").exists());
    }

    /// A card keeps no change times, so each old version goes to its trash.
    #[test]
    fn an_old_version_goes_to_the_trash_of_its_own_volume_by_a_rename() {
        let temp = TempDir::new().expect("temp");
        let volume = temp.path().join("card");
        let root = volume.join("synced");
        fs::create_dir_all(&root).expect("a card");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        trash.pinned_volume = Some(volume.join(".vapor/volume-trash/0123456789abcdef/default"));
        let aside = crate::conflict::aside_path(&root.join("notes.txt"), "on-a-card-1");
        fs::write(&aside, b"old").expect("an old version");
        let file = fs::symlink_metadata(&aside).expect("a look");

        let done = trash
            .take_by_a_rename(
                &aside,
                &root.join("notes.txt"),
                "replaced",
                at(100),
                &|| true,
            )
            .expect("a move");

        let id = done.expect("the volume has a place");
        let entry = trash.entry_dir(&id).expect("an entry");
        assert!(entry.starts_with(&volume), "{}", entry.display());
        let payload = fs::symlink_metadata(entry.join("notes.txt")).expect("the old version");
        assert_eq!(
            fs_ops::node_of_metadata(&payload),
            fs_ops::node_of_metadata(&file)
        );
        assert_eq!(names_in_folder(&root), Vec::<String>::new());
    }

    /// The share fails between the two steps. The runtime directory is on
    /// another volume, and a rename to it says nothing about the share.
    #[test]
    fn an_old_version_goes_to_the_trash_of_its_volume_or_to_none() {
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("share/synced");
        fs::create_dir_all(&root).expect("a share");
        let place = temp.path().join("share/the-trash");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        trash.pinned_volume = Some(place.clone());
        trash.rename_crosses_devices = true;
        let aside = crate::conflict::aside_path(&root.join("notes.txt"), "on-a-share-1");
        fs::write(&aside, b"old").expect("an old version");
        let looks = std::cell::Cell::new(0);

        let done = trash.take_by_a_rename(
            &aside,
            &root.join("notes.txt"),
            "replaced",
            at(100),
            &|| {
                looks.set(looks.get() + 1);
                if looks.get() == 2 {
                    fs_ops::remove_empty_folder(&place).expect("the place of the first step");
                    fs::write(&place, b"in its place").expect("a refusal");
                }
                true
            },
        );

        assert!(done.is_err(), "{done:?}");
        assert!(aside.exists());
    }

    /// Another disk is at the path: it gets no trash folder.
    #[test]
    fn an_old_version_makes_no_trash_folder_on_another_disk() {
        let temp = TempDir::new().expect("temp");
        let volume = temp.path().join("another-card");
        let root = volume.join("synced");
        fs::create_dir_all(&root).expect("a card");
        let mut trash = managed(&temp).with_sync_root(Some(root.clone()));
        trash.pinned_volume = Some(volume.join(".vapor/volume-trash/0123456789abcdef/default"));
        let aside = crate::conflict::aside_path(&root.join("notes.txt"), "on-another-card-1");
        fs::write(&aside, b"old").expect("an old version");

        let done = trash.take_by_a_rename(
            &aside,
            &root.join("notes.txt"),
            "replaced",
            at(100),
            &|| false,
        );

        assert!(done.is_err(), "{done:?}");
        assert!(aside.exists() && !volume.join(".vapor").exists());
    }

    /// The removal of one name of a file sets the change time of the file
    /// under its other names.
    #[cfg(unix)]
    #[test]
    fn a_folder_goes_with_a_file_that_has_several_names_in_it() {
        let temp = TempDir::new().expect("temp");
        let (trash, folder) = no_trash_and_a_folder(&temp);
        for name in ["one.txt", "two.txt", "three.txt"] {
            fs::hard_link(folder.join("sub/inner.txt"), folder.join(name)).expect("a name");
        }

        let done = trash.discard_only(&folder, in_a_minute(), "test", at(100), &|| true);

        assert_eq!(done.expect("a discard"), Disposition::Removed);
        assert!(!folder.exists());
    }

    #[test]
    fn with_no_trash_a_folder_goes_when_nothing_in_it_changed_after_the_time() {
        let temp = TempDir::new().expect("temp");
        let (trash, folder) = no_trash_and_a_folder(&temp);
        // The discard renames the folder, which changes the time of the
        // folder and of nothing in it.
        let answered_at = SystemTime::now();
        let done = trash
            .discard_only(
                &folder,
                Takes::UnchangedSince(answered_at),
                "test",
                at(100),
                &|| true,
            )
            .expect("removed");
        assert_eq!(done, Disposition::Removed);
        assert!(names_in_folder(temp.path()).is_empty());
    }

    #[test]
    fn with_no_trash_a_folder_stays_when_something_in_it_changed_after_the_time() {
        for name_is_taken in [false, true] {
            let temp = TempDir::new().expect("temp");
            let (mut trash, folder) = no_trash_and_a_folder(&temp);
            if name_is_taken {
                let folder = folder.clone();
                trash.after_move = Some(Arc::new(move || {
                    fs::write(&folder, b"took the name").expect("a program saves");
                }));
            }
            let answered_at = SystemTime::now();
            let inner = folder.join("sub/inner.txt");
            // The clock of a volume can be a little behind.
            crate::test_wait::until("a save after the answer", || {
                fs::write(&inner, b"inner").expect("a program saves");
                let changed = fs_ops::change_time(&fs::symlink_metadata(&inner).expect("a look"));
                changed.is_some_and(|changed| changed > answered_at)
            });
            let Disposition::Kept { at: stays, .. } = trash
                .discard_only(
                    &folder,
                    Takes::UnchangedSince(answered_at),
                    "test",
                    at(100),
                    &|| true,
                )
                .expect("nothing is removed")
            else {
                panic!("the folder went");
            };
            assert_eq!(
                fs::read(stays.join("sub/inner.txt")).expect("whole"),
                b"inner"
            );
            assert_eq!(stays == folder, !name_is_taken);
            assert!(!crate::conflict::waits_aside(&folder));
            if name_is_taken {
                assert_eq!(fs::read(&folder).expect("the file"), b"took the name");
                let copy = stays.file_name().and_then(|name| name.to_str());
                assert!(
                    copy.is_some_and(|name| name.starts_with("notes~conflict-this-mac-")),
                    "{copy:?}"
                );
            }
        }
    }

    /// Another folder takes the name after the answer. A rename changes no
    /// time of what is in it.
    #[test]
    fn with_no_trash_a_folder_that_took_the_name_after_the_time_stays() {
        let temp = TempDir::new().expect("temp");
        let (trash, folder) = no_trash_and_a_folder(&temp);
        let other = temp.path().join("other");
        fs::create_dir(&other).expect("another folder");
        fs::write(other.join("mine.txt"), b"mine").expect("a file");
        let answered_at = SystemTime::now();
        fs::rename(&folder, temp.path().join("notes-old")).expect("away");
        // The clock of a volume can be a little behind.
        crate::test_wait::until("a rename after the answer", || {
            fs::rename(&other, &folder).expect("the name");
            let changed = fs_ops::change_time(&fs::symlink_metadata(&folder).expect("a look"));
            let is_later = changed.is_some_and(|changed| changed > answered_at);
            if !is_later {
                fs::rename(&folder, &other).expect("once more");
            }
            is_later || cfg!(windows)
        });

        let done = trash.discard_only(
            &folder,
            Takes::UnchangedSince(answered_at),
            "test",
            at(100),
            &|| true,
        );

        if cfg!(windows) {
            // It gives no change time, and has no app yet.
            return;
        }
        assert_eq!(done.expect("a look"), stays_with_no_reason(&folder));
        assert_eq!(fs::read(folder.join("mine.txt")).expect("whole"), b"mine");
    }

    /// A program works in the folder and saves a file by a relative path
    /// while the folder has another name.
    #[test]
    fn with_no_trash_a_file_that_comes_after_the_look_stays_with_its_folder() {
        let temp = TempDir::new().expect("temp");
        let (mut trash, folder) = no_trash_and_a_folder(&temp);
        let above = temp.path().to_path_buf();
        trash.after_look = Some(Arc::new(move || {
            let aside = names_in_folder(&above)
                .into_iter()
                .find(|name| crate::conflict::set_aside_original_name(name).is_some())
                .expect("the folder is aside");
            fs::write(above.join(aside).join("sub/new.txt"), b"new").expect("a program saves");
        }));

        let done = trash
            .discard_only(
                &folder,
                Takes::UnchangedSince(SystemTime::now() + Duration::from_secs(60)),
                "test",
                at(100),
                &|| true,
            )
            .expect("a removal");

        assert_eq!(done, stays_with_no_reason(&folder));
        assert_eq!(names_in_folder(&folder.join("sub")), ["new.txt"]);
    }

    /// On exFAT, on FAT32, and on a share nobody can say what changed after
    /// a time. Nothing goes, and the name is free.
    #[test]
    fn with_no_trash_an_item_on_a_volume_with_no_change_times_gets_a_name_of_its_own() {
        let temp = TempDir::new().expect("temp");
        let (trash, folder) = no_trash_and_a_folder(&temp);
        fs_ops::a_share::pretend();

        let done = trash.discard_only(
            &folder,
            Takes::UnchangedSince(SystemTime::now()),
            "test",
            at(100),
            &|| true,
        );

        let Ok(Disposition::Kept { at: copy, .. }) = done else {
            panic!("{done:?}");
        };
        assert!(!folder.exists());
        assert_eq!(
            fs::read(copy.join("sub/inner.txt")).expect("whole"),
            b"inner"
        );
    }

    /// The folder above can be read and not written, so the item keeps its
    /// name and nothing goes.
    #[cfg(unix)]
    #[test]
    fn with_no_trash_an_item_that_cannot_be_set_aside_stays() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let (trash, folder) = no_trash_and_a_folder(&temp);
        let sub = folder.join("sub");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).expect("read only");
        let refused = trash.discard_only(
            &sub,
            Takes::UnchangedSince(SystemTime::now()),
            "test",
            at(100),
            &|| true,
        );
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).expect("as before");
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(fs::read(sub.join("inner.txt")).expect("whole"), b"inner");
    }

    /// The folder that an entry of `trash` holds: where a folder lands.
    fn landed_folder(trash: &LocalTrash) -> PathBuf {
        let entry = fs::read_dir(trash.root())
            .expect("the trash")
            .flatten()
            .find(|entry| is_an_entry_id(&entry.file_name()))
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
        assert!(fs_ops::never_left_its_path(&error), "{error}");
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
        assert!(!fs_ops::never_left_its_path(&error), "it was away");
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
            .discard_without_copy(&root.join("folder"), Takes::WhatIsThere, "test", at(100))
            .expect_err("the tick thread walks no folder");
        assert_eq!(error.kind(), io::ErrorKind::CrossesDevices);
        assert!(root.join("folder/sub/synced.txt").is_file());

        trash.configure(TrashSettings {
            enabled: false,
            ..TrashSettings::default()
        });
        assert_eq!(
            trash
                .discard_without_copy(&root.join("folder"), Takes::WhatIsThere, "test", at(100))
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

    #[cfg(unix)]
    #[test]
    fn the_trash_on_another_volume_is_the_folder_of_this_install() {
        let temp = TempDir::new().expect("temp");
        // `/dev` is a volume of its own.
        let trash = managed(&temp).with_sync_root(Some(PathBuf::from("/dev")));
        assert_eq!(
            trash.volume_root(),
            None,
            "with no device id, no location on another volume"
        );
        let trash = trash.with_device_id("this-device");
        let scope = vapor_shared::runtime_paths::volume_trash_scope("this-device").expect("scope");
        assert_eq!(
            trash.volume_root(),
            Some(
                PathBuf::from("/dev/.vapor/volume-trash")
                    .join(scope)
                    .join("default")
            )
        );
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
            .discard_without_copy(&file, Takes::WhatIsThere, "test", at(100))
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
    /// VM guest (`tools/vm/workloads/disks.sh`), and refuse to run on a
    /// Mac that is not a virtual machine.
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
                assert_eq!(
                    vapor_virtual_mac::refusal(),
                    None,
                    "attaches disk images: runs in a virtual machine only"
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
