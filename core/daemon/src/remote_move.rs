//! A file or a folder that got another name or another place in the
//! cloud, applied on this device.
//!
//! The provider says that one object went from one path to another (a
//! feed change that names both, or a listing entry whose id the sync
//! index holds under another path). This module makes the same rename
//! on the device in one step: a folder keeps everything in it, ignored
//! files included, and no file is transferred. It also decides what
//! happens when both sides gave the entry another name, by the sync
//! mode and never by a time.
//!
//! The other direction starts here too: a folder that this device
//! renamed or moved is found from one file under its new name
//! ([`folder_renamed_on_this_device`]), and the cloud is owed one move
//! of the folder ([`owe_cloud_move`]).
//!
//! Everything here is a metadata operation: a stat, a rename, and
//! writes to the state database. No file content is read and no
//! provider is called, so it runs on the tick thread, where the
//! reconcile walk renames an entry whose spelling changed.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use vapor_providers::RemotePath;
use vapor_providers::tags::OpIdTagStore;
use vapor_shared::SyncMode;

use crate::event_intents::PendingIntentKind;
use crate::local_version::LocalVersion;
use crate::state_db::{DurableStateDb, NameCarry, StateDbError};

/// How many index rows of a folder say whether a local folder is the
/// one that the index holds under another path.
const TWIN_EVIDENCE_ROWS: usize = vapor_shared::constants::engine::SAME_FOLDER_EVIDENCE_ENTRIES;

/// The most entries of one folder that the look for a renamed entry
/// reads. A folder with more gets no pairing: the look runs on the
/// tick thread.
pub(crate) const TWIN_SEARCH_ENTRIES: usize = 4_096;

/// What became of a move that the cloud made.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CloudMove {
    /// This device has the entry under the cloud's path now.
    RenamedOnDevice,
    /// This device had the entry under the cloud's path already, with
    /// its index rows: the feed said what the device knows (a move
    /// that it made itself, most of the time). Or both sides gave one entry
    /// the same name, and a comparison of the two waits in the queue.
    AlreadyThere,
    /// The entry keeps the path it has on this device, and the cloud
    /// object is owed one move to that path.
    OwedToCloud(PathBuf),
    /// This device renames the folder when the work that runs under one
    /// of its paths ends. Nothing is changed yet.
    WaitsForWork,
    /// Nothing was paired. The caller works file by file; the text
    /// says why.
    FileByFile(String),
}

/// Why [`DeviceRenames::rename`] made no rename.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum NotRenamed {
    /// Work runs under a path of the folder. The rename can be made when
    /// it ends.
    WorkRuns,
    /// The rename cannot be made; the text says why.
    Refused(String),
}

/// What a rename on this device needs beyond the two paths.
pub(crate) struct DeviceRenames<'a> {
    pub state_db: &'a mut DurableStateDb,
    /// Gets the old and the new path of each rename that is made. The
    /// caller records them as the daemon's own, so the report of the
    /// watcher is not taken for a change of the user.
    pub renamed: &'a mut Vec<(PathBuf, PathBuf)>,
    /// The store of the op-id tags on this device. A tag that is a
    /// file next to its file has to follow a renamed file.
    pub tags: Option<&'a OpIdTagStore>,
    pub local_root: &'a Path,
    pub sync_mode: SyncMode,
    pub now: SystemTime,
    /// Which paths are on the volume of the local root. `None` in a
    /// fixture with no runtime around it.
    pub volumes: Option<&'a crate::volumes::VolumeBoundary>,
    /// The ignore rules of the profile. A name that they hide is no
    /// name that this device gave the entry.
    pub path_filter: Option<&'a crate::fs_events::SharedEventPathFilter>,
}

impl DeviceRenames<'_> {
    /// Settles a move of one cloud object from the mirror of `from` to
    /// the mirror of `to`, where the sync index holds the entry under
    /// `from`.
    ///
    /// - The cloud is owed a move of the entry from `from` already:
    ///   the move starts at `to` now.
    /// - The entry is still at `from` on this device: only the cloud
    ///   changed. `two-way` and `pull-only` rename it here. `push-only`
    ///   keeps the device's path and owes the cloud a move back. A new
    ///   folder can take the path of one that left
    ///   ([`is_the_synced_folder`]).
    /// - The entry is under another name in the folder of `from`, or
    ///   at a new path that the queue names: both sides changed.
    ///   `two-way` and `push-only` keep the device's name and owe the
    ///   cloud a move to it. `pull-only` renames the device's entry to
    ///   the cloud's name.
    /// - None of these: no pairing. The same holds for an entry that is
    ///   gone from `from` and whose rows an ignore rule hid: such a row says
    ///   nothing about what this device did to its file. Another file with
    ///   the size and the time of the row would take its cloud object.
    ///
    /// `id` is the id that the provider gives the object that moved.
    /// When the index holds another id where it holds the entry, the
    /// cloud moved another object (one that took the old path after the
    /// entry left it), and nothing pairs. Nothing pairs either when the
    /// index holds no id there to compare: a folder has one only after
    /// a scan saw it on both sides.
    pub(crate) fn settle(
        &mut self,
        from: &Path,
        to: &Path,
        is_folder: bool,
        id: Option<&str>,
    ) -> Result<CloudMove, StateDbError> {
        // A place on a disk that is mounted inside the root takes part
        // in no rename: nothing on the disk gets another name, and no
        // folder is made on it. The file-by-file path that follows
        // leaves such a path out.
        if let Some(volumes) = self.volumes {
            let look = volumes.look();
            if look.path_is_outside(from) || look.path_is_outside(to) {
                return Ok(CloudMove::FileByFile(
                    "a place of the entry is on another volume than the sync root".to_string(),
                ));
            }
        }
        // Nothing of this device is behind a link: an entry that the
        // looks below would find there is in another folder. A link on
        // the way to `to` does not end the pair: the cloud object can go
        // back to the place that this device has for the entry.
        let behind_a_link =
            |place| crate::executor::verify_within_local_root(self.local_root, place).err();
        if let Some(reason) = behind_a_link(from) {
            return Ok(CloudMove::FileByFile(reason));
        }
        let no_entry_at_to = behind_a_link(to);
        if from == to || (no_entry_at_to.is_none() && self.is_synced_at(to, from, is_folder)?) {
            return Ok(CloudMove::AlreadyThere);
        }
        if !crate::repository_order::can_be_a_rename(from, to) {
            return Ok(CloudMove::FileByFile(
                "the files of a git repository go one by one".to_string(),
            ));
        }
        // git can have the branch in use. The download asks git for itself then, and also who
        // began what is open: here the work of each device counts.
        let asker = crate::git_at_work::Asker {
            state_db: self.state_db,
            own_op_ids: "",
        };
        for place in [from, to] {
            if asker.at_work(place)?.is_some() {
                return Ok(CloudMove::FileByFile("git works there".to_string()));
            }
        }
        let count_again = self.rows_count_again(from, is_folder, id)?;
        let settled = self.settle_by_the_rows(from, to, is_folder, id, no_entry_at_to)?;
        // Nothing took the rows along. For their own path they say nothing.
        if count_again && matches!(settled, CloudMove::FileByFile(_)) {
            self.state_db
                .left_both_sides_all_the_same(from, is_folder, self.now)?;
        }
        Ok(settled)
    }

    /// [`Self::settle`] with rows under `from` that say what synced there.
    /// `no_entry_at_to` is why this device can have nothing at `to`.
    fn settle_by_the_rows(
        &mut self,
        from: &Path,
        to: &Path,
        is_folder: bool,
        id: Option<&str>,
        no_entry_at_to: Option<String>,
    ) -> Result<CloudMove, StateDbError> {
        let sync_mode = self.sync_mode;
        // This device moved the entry, and the move it owes the cloud
        // was to start at `from`, or the change names the object by the
        // path of its rows and the id that the index holds there. The
        // cloud object is at `to` now.
        let the_index_names_it = id.is_some() && self.index_id(from, is_folder)?.as_deref() == id;
        let carry = self.state_db.name_carries()?.into_iter().find(|carry| {
            (carry.cloud_at == from || (carry.rows_at == from && the_index_names_it))
                && carry.new != from
                // An object that goes back to the place of its rows is not at
                // that place on this device ([`place_in_the_cloud`]).
                && (is_at(&carry.new, is_folder) || carry.new == carry.rows_at)
        });
        let rows_at = carry.as_ref().map_or(from, |carry| carry.rows_at.as_path());
        if let Some(reason) = self.id_forbids_the_pair(rows_at, is_folder, id)? {
            return Ok(CloudMove::FileByFile(reason.to_string()));
        }
        if let Some(carry) = carry {
            if carry.new == to {
                if let Some(reason) = no_entry_at_to {
                    return Ok(CloudMove::FileByFile(reason));
                }
                // The cloud gave the entry the name of this device.
                self.state_db.remove_name_carry(&carry.new)?;
                return self.take_the_common_name(&carry.rows_at, to, is_folder);
            }
            let moved = NameCarry {
                new: place_in_the_cloud(&carry.new, &carry.rows_at, to),
                cloud_at: to.to_path_buf(),
                ..carry.clone()
            };
            let goes_elsewhere = moved.new != carry.new;
            if !owe_cloud_move(
                self.state_db,
                self.local_root,
                moved,
                Some(&carry),
                self.now,
            )? {
                return Ok(CloudMove::FileByFile(OWED_MOVE_IN_THE_WAY.to_string()));
            }
            if goes_elsewhere {
                self.state_db.remove_name_carry(&carry.new)?;
            }
            return Ok(CloudMove::OwedToCloud(carry.new));
        }
        if id.is_none() && self.the_index_followed_it(from, to, is_folder)? {
            return Ok(CloudMove::AlreadyThere);
        }
        let here = if is_at(from, is_folder)
            && match is_folder {
                true => is_the_synced_folder(self.state_db, from)?,
                false => !self.state_db.row_is_of_an_entry_elsewhere(from)?,
            } {
            Some(from.to_path_buf())
        } else if self.was_out_of_sight(from, is_folder)? {
            None
        } else if no_entry_at_to.is_none()
            && holds_what_the_index_describes(self.state_db, to, from, is_folder)?
        {
            // Both sides gave the entry the same name, or a rename of
            // an earlier run was made and its index write was lost.
            Some(to.to_path_buf())
        } else if let Some(renamed) = renamed_in_its_folder(
            self.state_db,
            self.volumes,
            self.local_root,
            from,
            is_folder,
        )? {
            Some(renamed)
        } else if sync_mode.allows_local_to_remote() {
            moved_on_this_device(
                self.state_db,
                self.volumes,
                self.local_root,
                from,
                is_folder,
            )?
        } else {
            // A `pull-only` profile has the work that undoes the move
            // of this device queued under the new place, and nothing is
            // renamed under queued work: the mirror goes file by file.
            None
        };
        let here = match here {
            None if is_folder
                && is_at(from, true)
                && self.state_db.is_the_folder_of_the_index(from)? != Some(false)
                && the_user_emptied_the_folder(
                    self.state_db,
                    self.volumes,
                    self.path_filter,
                    self.local_root,
                    from,
                )? =>
            {
                Some(from.to_path_buf())
            }
            here => here,
        };
        let Some(here) = here else {
            // The rows under `from` are those of the folder that left, and
            // the files of another folder there can look like them: a copy
            // from a backup does. Read as those files, they would follow
            // the folder in the cloud, out of the one that the user has.
            if is_folder
                && is_at(from, true)
                && self.state_db.is_the_folder_of_the_index(from)? == Some(false)
            {
                self.state_db
                    .remove_sync_index_tree_written_before(from, self.now, false)?;
            }
            return Ok(CloudMove::FileByFile(
                "no entry on this device is shown to be the one that the index holds: \
                 not at its path, not next to it under another name, and not new in \
                 the queue"
                    .to_string(),
            ));
        };
        // A name that an ignore rule hides never syncs, so a move to it
        // is a removal: the entry here keeps that name, and the one of
        // the cloud is a new entry.
        if self
            .path_filter
            .is_some_and(|filter| filter.should_ignore_kind(&here, is_folder))
        {
            return Ok(CloudMove::FileByFile(
                "an ignore rule hides the name that this device gave the entry".to_string(),
            ));
        }
        if sync_mode == SyncMode::PushOnly || (sync_mode == SyncMode::TwoWay && here != from) {
            if here == to {
                // The device's name is the cloud's name already. Rows
                // that an owed move is about to move stay where it
                // looks for them.
                if owed_moves_clash(self.state_db, &[from, to], None)? {
                    return Ok(CloudMove::FileByFile(OWED_MOVE_IN_THE_WAY.to_string()));
                }
                return self.take_the_common_name(from, to, is_folder);
            }
            let owed = NameCarry {
                new: place_in_the_cloud(&here, from, to),
                rows_at: from.to_path_buf(),
                cloud_at: to.to_path_buf(),
            };
            // The folder above can be owed its own move already, to the name
            // that this object has in the cloud. That one waits for the name.
            // The work under it finds it again when the name is free.
            let above = match owed.new == from && here != from {
                true => (self.state_db.name_carries()?.into_iter())
                    .find(|above| above.new == to && from.starts_with(&above.rows_at)),
                false => None,
            };
            if !owe_cloud_move(
                self.state_db,
                self.local_root,
                owed,
                above.as_ref(),
                self.now,
            )? {
                return Ok(CloudMove::FileByFile(OWED_MOVE_IN_THE_WAY.to_string()));
            }
            if let Some(above) = above {
                self.state_db.remove_name_carry(&above.new)?;
            }
            return Ok(CloudMove::OwedToCloud(here));
        }
        Ok(match self.rename(&here, to, from, is_folder)? {
            Ok(()) => CloudMove::RenamedOnDevice,
            Err(NotRenamed::WorkRuns) => CloudMove::WaitsForWork,
            Err(NotRenamed::Refused(reason)) => CloudMove::FileByFile(reason),
        })
    }

    /// The user removed the file at `gone` on this device, the index has no
    /// row there, and the cloud has the object `id` there. When the row of
    /// that object is at another path, the row comes to `gone`, and the
    /// answer is `true`. This device moved the file to `gone` and removed it
    /// before the index followed, or the user removed it at its old path
    /// while the cloud moved it here.
    ///
    /// The row says something only while it is the row of a file that is
    /// gone from its own path. So nothing comes when the old path cannot be
    /// looked at, is behind a link or on another disk, or when a rule or a
    /// disk hid the file. Rows that an owed move is about to take stay where
    /// that move looks for them. Work that runs at the old path can be what
    /// took the file away: Vapor itself can have removed it. A deletion there
    /// is the user's, and it says that this device has nothing there.
    pub(crate) fn take_the_row_of_a_removed_file(
        &mut self,
        gone: &Path,
        id: &str,
    ) -> Result<RowOfARemovedFile, StateDbError> {
        let Some(row_at) = row_of_a_file_that_left(self.state_db, self.local_root, gone, id)?
        else {
            return Ok(RowOfARemovedFile::None);
        };
        if self
            .state_db
            .work_runs_at(&row_at, PendingIntentKind::Delete)?
        {
            return Ok(RowOfARemovedFile::WorkRuns);
        }
        let on_another_disk = self.volumes.is_some_and(|volumes| {
            let look = volumes.look();
            look.path_is_outside(&row_at) || look.path_is_outside(gone)
        });
        let hidden_by_a_rule = self.path_filter.is_some_and(|filter| {
            filter.should_ignore_kind(&row_at, false)
                || filter.unknown_rules_above(&row_at).is_some()
        });
        if on_another_disk
            || hidden_by_a_rule
            || !self.says_what_synced(&row_at)?
            || owed_moves_clash(self.state_db, &[&row_at, gone], None)?
        {
            return Ok(RowOfARemovedFile::None);
        }
        // The file is not on this device, so there is no content to compare.
        self.move_rows(&row_at, gone, false, true)?;
        crate::logging::info(
            "A file was removed here at the path that the cloud has for it; its index row came to that path",
            &[
                ("path", gone.display().to_string()),
                ("row_at", row_at.display().to_string()),
            ],
        );
        Ok(RowOfARemovedFile::Taken)
    }

    /// Whether the index has the row of a synced file at `row_at`, where this
    /// device has nothing: one that a scan found on neither side too.
    fn says_what_synced(&self, row_at: &Path) -> Result<bool, StateDbError> {
        if let Some(row) = self.state_db.row_that_left_both_sides(row_at)? {
            return Ok(!self.state_db.is_row_of_a_look(&row)?);
        }
        Ok(self.state_db.synced_row(row_at)?.is_some() && !self.was_out_of_sight(row_at, false)?)
    }

    /// A scan can have found the entry at `rows_at` on neither side, and the
    /// cloud has it elsewhere, by its id. Then its rows count again, for that
    /// entry, and the answer is `true`. They do not when something is at
    /// `rows_at` on this device by now, or nobody can say.
    fn rows_count_again(
        &mut self,
        rows_at: &Path,
        is_folder: bool,
        id: Option<&str>,
    ) -> Result<bool, StateDbError> {
        let left = match is_folder {
            true => {
                self.state_db.rows_under_left_both_sides(rows_at)?
                    && !self.state_db.sync_index_has_unhidden_rows_under(rows_at)?
            }
            false => self.state_db.row_that_left_both_sides(rows_at)?.is_some(),
        };
        let (true, Some(id)) = (left, id) else {
            return Ok(false);
        };
        let count_again = self.state_db.path_of_remote_id(id)?
            == Some((rows_at.to_path_buf(), is_folder))
            && fs::symlink_metadata(rows_at)
                .is_err_and(|error| crate::path_filter::nothing_is_there(&error));
        if count_again {
            self.state_db
                .no_longer_left_both_sides(rows_at, is_folder)?;
        }
        Ok(count_again)
    }

    /// Whether an ignore rule hid the entry that the index holds at
    /// `rows_at`: every synced file of it, for a folder.
    fn was_out_of_sight(&self, rows_at: &Path, is_folder: bool) -> Result<bool, StateDbError> {
        if is_folder {
            let saw_one = self.state_db.sync_index_has_unhidden_rows_under(rows_at)?;
            return Ok(!saw_one);
        }
        self.state_db.sync_index_was_hidden(rows_at)
    }

    /// Why the object that the cloud moved does not pair with the entry
    /// that the index holds at `rows_at`, when the change gives its id:
    /// the index holds another id there, or none to compare it with. A
    /// provider that gives ids to folders gives one to each, and the same
    /// for files, so a change with no id says nothing.
    fn id_forbids_the_pair(
        &self,
        rows_at: &Path,
        is_folder: bool,
        id: Option<&str>,
    ) -> Result<Option<&'static str>, StateDbError> {
        let Some(id) = id else {
            return Ok(None);
        };
        Ok(match self.index_id(rows_at, is_folder)? {
            Some(known) if known == id => None,
            Some(_) => Some(
                "the object that the cloud moved is another one than the entry that the index \
                 holds",
            ),
            None => Some(
                "the index holds no id for the entry, so the object that the cloud moved cannot \
                 be compared with it",
            ),
        })
    }

    /// The id that the index holds for the entry at `rows_at`.
    fn index_id(&self, rows_at: &Path, is_folder: bool) -> Result<Option<String>, StateDbError> {
        Ok(if is_folder {
            self.state_db.synced_folder_id(rows_at)?
        } else {
            self.state_db
                .synced_row(rows_at)?
                .and_then(|row| row.remote_id)
        })
    }

    /// Whether the entry is on this device at `to` with its index rows
    /// there, and nothing of it is left at `from`, on the device or in
    /// the index.
    fn is_synced_at(&self, to: &Path, from: &Path, is_folder: bool) -> Result<bool, StateDbError> {
        if !is_at(to, is_folder) || fs::symlink_metadata(from).is_ok() {
            return Ok(false);
        }
        Ok(if is_folder {
            (self.state_db.sync_index_has_rows_under(to)?
                || self.state_db.synced_folder_id(to)?.is_some())
                && !self.state_db.sync_index_has_rows_under(from)?
        } else {
            self.state_db.sync_index(to)?.is_some() && self.state_db.sync_index(from)?.is_none()
        })
    }

    /// Whether the index holds the entry at `to` and nothing at `from`, while
    /// this device has nothing at `to` and an entry that never synced at `from`.
    /// The report is an old one then: this device had the entry go back to that
    /// place in the cloud ([`place_in_the_cloud`]), and has it somewhere else.
    /// What is at `from` here is another entry, and no rename follows. An id
    /// tells the two apart by itself.
    fn the_index_followed_it(
        &self,
        from: &Path,
        to: &Path,
        is_folder: bool,
    ) -> Result<bool, StateDbError> {
        if fs::symlink_metadata(to).is_ok() || !is_at(from, is_folder) {
            return Ok(false);
        }
        let known_at = |place: &Path| match is_folder {
            true => self.state_db.sync_index_has_rows_under(place),
            false => Ok(self.state_db.sync_index(place)?.is_some()),
        };
        Ok(known_at(to)? && !known_at(from)?)
    }

    /// Renames the file or the folder at `here` to `to`, and moves the
    /// index rows of `rows_at` to `to`. `Ok(Err(reason))` when the
    /// rename is not made: the entry and the index are as they were
    /// then. The folders above the new path can have been made; the
    /// cloud has them.
    ///
    /// The new path must be free at the moment of the rename. Nothing
    /// is ever replaced.
    ///
    /// A folder takes the work that waits under it along. Work that runs
    /// under one of its paths records its outcome by the old path, so
    /// the rename waits for it. For a file, and for a change of capitals
    /// only, any work in the queue refuses the rename: the caller then
    /// works file by file, or leaves the capitals to a walk. In `two-way` so
    /// does a file that is not as its row tells, when the row knows its time.
    pub(crate) fn rename(
        &mut self,
        here: &Path,
        to: &Path,
        rows_at: &Path,
        is_folder: bool,
    ) -> Result<Result<(), NotRenamed>, StateDbError> {
        let refused = |reason: &str| Ok(Err(NotRenamed::Refused(reason.to_string())));
        let was_at_its_place =
            here == rows_at || is_surely_the_entry(self.state_db, rows_at, here)?;
        if here == to {
            self.move_rows(rows_at, to, is_folder, was_at_its_place)?;
            return Ok(Ok(()));
        }
        let inside = |path: &Path| path != self.local_root && path.starts_with(self.local_root);
        if !inside(here) || !inside(to) || to.starts_with(here) {
            return refused("a path of the move is not a path of the local folder");
        }
        if !is_at(here, is_folder) {
            return refused("the old path is not on this device");
        }
        // It can hold an edit that a rule hides, and at its new place the
        // edit would go to the cloud. The last step asks, whatever paired
        // the two: a report of an ignore file can come in the middle of a
        // page of the feed.
        if let Some(filter) = self.path_filter
            && !filter.may_touch(here, PendingIntentKind::Upload)
        {
            // File by file, a mirror would remove the old folder with the
            // files that a rule hides. A read is over soon, so a folder
            // waits for it, as for work that runs under it.
            if is_folder && filter.unknown_rules_above(here).is_none() {
                return Ok(Err(NotRenamed::WorkRuns));
            }
            return refused("the ignore rules of its old folder are not known now");
        }
        // A change of capitals only, on a volume that folds them: the
        // new path resolves to the entry itself.
        let same_entry = crate::name_collision::colliding_local_path(to).as_deref() == Some(here);
        if !same_entry
            && (fs::symlink_metadata(to).is_ok()
                || crate::name_collision::colliding_local_path(to).is_some())
        {
            return refused("the new path is taken on this device");
        }
        // Asked for each folder on the way: the last ones may not be here
        // yet, and would be made in a folder that a rule hides as the disk
        // spells it.
        if let Some(folder) = to.parent() {
            let spelling = crate::name_collision::local_spelling(folder);
            let stored =
                crate::executor::spelled_as_on_the_disk(self.local_root, folder, || &spelling);
            if stored.is_some() {
                return refused(
                    "this device stores the folder above the new path under another spelling",
                );
            }
        }
        let takes_the_work_along = is_folder && !same_entry;
        // Two folders of one name were one folder here. Only the files of this one go.
        if takes_the_work_along && self.state_db.holds_files_with_no_path(rows_at)? {
            return refused("the folder here also holds files of another folder of its name");
        }
        if takes_the_work_along {
            for path in [here, rows_at, to] {
                if self
                    .state_db
                    .work_in_progress_since_at_or_under(path)?
                    .is_some()
                {
                    return Ok(Err(NotRenamed::WorkRuns));
                }
            }
        } else {
            // A removal that a scan queued under the old path and that
            // still waits is the same move, read file by file: it is
            // withdrawn below. Any other intent is work on a path that is
            // about to change, and so is a removal that is in work: its
            // file can be in the trash already while its index row is
            // still here, and that row must not move to the new path.
            for path in [here, rows_at] {
                if self
                    .state_db
                    .intents_in_the_way_at_or_under(path, &[PendingIntentKind::ApplyRemoteDelete])?
                    > 0
                {
                    return refused("work is queued under the old path");
                }
            }
            // A save of a moment ago, or of a time with no daemon, is work too, and the queue
            // does not have it yet. The object can be the backup of another program by now.
            // That one goes some seconds later, and the save would go with it. A row with no
            // time does not say whether the file changed, so it refuses nothing.
            if !same_entry
                && self.sync_mode == SyncMode::TwoWay
                && let Some(row) = self.state_db.synced_row(rows_at)?
                && row.local_modified_at.is_some()
                && fs::symlink_metadata(here).is_ok_and(|file| !row.is_the_file(&file))
            {
                return refused("the file here has a change that is not up yet");
            }
        }
        // The rename goes by path, and the poll that asks for it can
        // be seconds old. In a root that is another folder now (a disk
        // that left, and another one mounted at its path), the old path
        // names an entry of that folder.
        if !crate::root_identity::local_root_is_adopted(self.state_db, self.local_root) {
            return refused(crate::root_identity::LOCAL_ROOT_NOT_ADOPTED);
        }
        // Links are no part of the sync. With a link above the old
        // path, the path names an entry of another folder, and the
        // rename would take it from there.
        if let Err(reason) = crate::executor::verify_within_local_root(self.local_root, here) {
            return refused(&reason);
        }
        if let Some(folder) = to.parent() {
            if let Err(reason) = crate::executor::verify_within_local_root(self.local_root, to) {
                return refused(&reason);
            }
            if let Err(error) = fs::create_dir_all(folder) {
                return refused(&format!(
                    "cannot make the folder above the new path: {error}"
                ));
            }
        }
        let look = |path: &Path| {
            let metadata = fs::symlink_metadata(path).ok().filter(|_| !is_folder)?;
            LocalVersion::of(&metadata)
        };
        let before = look(here);
        let renamed = if same_entry {
            fs::rename(here, to)
        } else {
            vapor_platform::fs_ops::noclobber_rename_on_this_device(here, to)
        };
        if let Err(error) = renamed {
            return refused(&format!("the rename failed: {error}"));
        }
        // Right after the rename: what a program does to the file later is no
        // act of Vapor.
        let after = look(to);
        if is_folder && let Some(filter) = self.path_filter {
            filter.note_own_rename(here, to);
        }
        if !is_folder && let Some(tags) = self.tags {
            let _ = tags.relocate_side_file(here, to);
        }
        for path in [here, rows_at] {
            self.state_db
                .discard_queued_of_kind_under(path, PendingIntentKind::ApplyRemoteDelete)?;
            if takes_the_work_along
                && let (Some(remote_from), Some(remote_to)) = (
                    RemotePath::from_local(self.local_root, path),
                    RemotePath::from_local(self.local_root, to),
                )
            {
                self.state_db.move_waiting_work_under(
                    path,
                    to,
                    (remote_from.as_str(), remote_to.as_str()),
                    self.now,
                )?;
                self.state_db.rekey_name_carries_under(path, to)?;
            }
        }
        self.move_rows(rows_at, to, is_folder, was_at_its_place)?;
        if let Some((before, after)) = before.zip(after) {
            self.state_db.note_the_rename_of(to, before, after)?;
        }
        self.renamed.push((here.to_path_buf(), to.to_path_buf()));
        // The entry left its folder. A folder that holds nothing of
        // the user now may be gone from the cloud: it is asked about,
        // as after every change from the cloud that empties a folder.
        if here.parent() != to.parent() {
            crate::executor::ask_about_folder_that_lost(
                self.state_db,
                Some(self.local_root),
                self.sync_mode,
                self.path_filter,
                here,
                self.now,
            );
        }
        crate::logging::info(
            "Renamed on this device what got another name or place in the cloud",
            &[
                ("from", here.display().to_string()),
                ("to", to.display().to_string()),
                ("folder", is_folder.to_string()),
            ],
        );
        Ok(Ok(()))
    }

    /// Moves the index rows, the folder rows, and the name aliases of
    /// the entry at `from` to `to`, where the entry is on this device now.
    ///
    /// An entry that was at `from` until now (`was_at_its_place`) is the one
    /// of the rows, and so is a folder that the index knows. Any other one was
    /// found by names, sizes, and times: its content is compared one time.
    fn move_rows(
        &mut self,
        from: &Path,
        to: &Path,
        is_folder: bool,
        was_at_its_place: bool,
    ) -> Result<(), StateDbError> {
        if from == to {
            return Ok(());
        }
        let is_surely_the_entry = was_at_its_place
            || (is_folder && self.state_db.is_the_folder_of_the_rows_at(from, to)? == Some(true));
        if !is_folder {
            self.state_db.rekey_sync_index(from, to)?;
            self.state_db.no_longer_left_both_sides(to, false)?;
            crate::type_mismatch::after_rows_moved(self.state_db, from, to)?;
            self.state_db.touch_sync_index_tree(to, self.now)?;
            return self.compare_what_was_found(to, is_folder, is_surely_the_entry);
        }
        let some_went = self.state_db.forget_rows_older_than_their_folder(from)?;
        self.state_db.rekey_sync_index_under(from, to)?;
        crate::type_mismatch::after_rows_moved(self.state_db, from, to)?;
        // The rows are new at their path: a removal of a folder above
        // it that asked the cloud before the move asks again.
        self.state_db.touch_sync_index_tree(to, self.now)?;
        if let (Some(remote_from), Some(remote_to)) = (
            RemotePath::from_local(self.local_root, from),
            RemotePath::from_local(self.local_root, to),
        ) {
            self.state_db.rekey_name_aliases_under(
                from,
                to,
                remote_from.as_str(),
                remote_to.as_str(),
            )?;
        }
        self.compare_what_was_found(to, is_folder, is_surely_the_entry && !some_went)
    }

    /// The entry of the rows at `from` is at `to` in the cloud, and the one that
    /// a look found on this device is there too. A folder that the index knows
    /// takes the rows along, and so does an entry that only got other capitals.
    /// Any other entry can be another one with the same
    /// names, sizes, and times: the two sides are compared by content as a pair
    /// that never synced, which keeps both versions where they differ.
    fn take_the_common_name(
        &mut self,
        from: &Path,
        to: &Path,
        is_folder: bool,
    ) -> Result<CloudMove, StateDbError> {
        if is_surely_the_entry(self.state_db, from, to)? {
            self.move_rows(from, to, is_folder, true)?;
            return Ok(CloudMove::RenamedOnDevice);
        }
        self.state_db.remove_sync_index_tree(from)?;
        self.queue_a_comparison(to, is_folder)?;
        Ok(CloudMove::AlreadyThere)
    }

    /// The end of [`Self::move_rows`]: an entry that was found by a look is
    /// compared by its content, on a worker, before a time vouches for it.
    fn compare_what_was_found(
        &mut self,
        at: &Path,
        is_folder: bool,
        is_surely_the_entry: bool,
    ) -> Result<(), StateDbError> {
        if is_surely_the_entry {
            return Ok(());
        }
        self.state_db.compare_the_content_at_and_under(at)?;
        self.queue_a_comparison(at, is_folder)
    }

    /// Asks for the comparison of the entry at `at` with the cloud. The planner
    /// of an upload reads the file here, and sends nothing when the cloud holds
    /// the same content.
    fn queue_a_comparison(&mut self, at: &Path, is_folder: bool) -> Result<(), StateDbError> {
        let kind = if is_folder {
            PendingIntentKind::ReconcileSubtree
        } else if self.sync_mode.allows_local_to_remote() {
            PendingIntentKind::Upload
        } else {
            PendingIntentKind::Download
        };
        self.state_db.enqueue_intents_coalesced(
            &[(at.to_path_buf(), kind, self.now)],
            crate::safeguards::IntentSource::Fresh,
        )?;
        Ok(())
    }
}

/// Whether the entry at `at` is surely the one of the index rows at `rows_at`.
/// The number of a folder decides. Where none says it, the path can: it is the
/// same one, or the volume folds names and the entry only got other capitals.
pub(crate) fn is_surely_the_entry(
    state_db: &DurableStateDb,
    rows_at: &Path,
    at: &Path,
) -> Result<bool, StateDbError> {
    Ok(state_db
        .is_the_folder_of_the_rows_at(rows_at, at)?
        .unwrap_or_else(|| {
            rows_at == at
                || crate::name_collision::colliding_local_path(rows_at).as_deref() == Some(at)
        }))
}

/// What [`DeviceRenames::take_the_row_of_a_removed_file`] did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RowOfARemovedFile {
    /// The row is at the path of the removed file now.
    Taken,
    /// Work runs at the path of the row. Its end says what the row is worth.
    WorkRuns,
    /// No row says that this device had the file.
    None,
}

/// Where the index has the row of the cloud file `id`, which the cloud has at
/// `path`. `None` when the row is at `path`, or `path` has another row, or
/// this device has something at one of the two places. A place counts as
/// empty only when a look at it says so: a folder that cannot be read and a
/// link on the way say nothing.
pub(crate) fn row_of_a_file_that_left(
    state_db: &DurableStateDb,
    local_root: &Path,
    path: &Path,
    id: &str,
) -> Result<Option<PathBuf>, StateDbError> {
    let is_empty = |place: &Path| {
        matches!(vapor_shared::paths::link_above(local_root, place), Ok(None))
            && fs::symlink_metadata(place)
                .is_err_and(|error| crate::path_filter::nothing_is_there(&error))
    };
    let Some((row_at, false)) = state_db.path_of_remote_id(id)? else {
        return Ok(None);
    };
    let left = row_at != path
        && row_at.starts_with(local_root)
        && is_empty(&row_at)
        && is_empty(path)
        && state_db.sync_index(path)?.is_none();
    Ok(left.then_some(row_at))
}

/// The entry in the folder of `gone` that is the one the index holds
/// under `gone`, renamed on this device. `None` when `gone` is on this
/// device, when the index holds nothing for it, and when no entry or
/// more than one entry could be it.
///
/// On a volume that folds names, an entry of the right kind whose own
/// name is another spelling of `gone` is that entry: this device
/// changed the capitals of the name. No other entry is looked at, also
/// when the entry no longer holds what the index rows describe.
pub(crate) fn renamed_in_its_folder(
    state_db: &DurableStateDb,
    volumes: Option<&crate::volumes::VolumeBoundary>,
    local_root: &Path,
    gone: &Path,
    is_folder: bool,
) -> Result<Option<PathBuf>, StateDbError> {
    if crate::executor::entry_here(Some(local_root), gone).is_ok() {
        return Ok(crate::name_collision::colliding_local_path(gone)
            .filter(|respelled| is_at(respelled, is_folder)));
    }
    renamed_next_to(state_db, volumes, local_root, gone, is_folder)
}

/// The look of [`renamed_in_its_folder`] at the entries next to `gone`,
/// whatever has that name now: a file can take the name of a folder
/// that got another one.
pub(crate) fn renamed_next_to(
    state_db: &DurableStateDb,
    volumes: Option<&crate::volumes::VolumeBoundary>,
    local_root: &Path,
    gone: &Path,
    is_folder: bool,
) -> Result<Option<PathBuf>, StateDbError> {
    // With a link above, the folder is another one, and no entry of it
    // is the one that the index holds.
    if crate::executor::verify_within_local_root(local_root, gone).is_err() {
        return Ok(None);
    }
    let Some(folder) = gone.parent() else {
        return Ok(None);
    };
    // The index rows of a folder are read one time for the whole look,
    // and not again for each entry next to it.
    let rows = if is_folder {
        let rows = state_db.sync_index_first_rows_under(gone, TWIN_EVIDENCE_ROWS)?;
        if rows.is_empty() {
            return Ok(None);
        }
        rows
    } else {
        Vec::new()
    };
    let Ok(entries) = fs::read_dir(folder) else {
        return Ok(None);
    };
    let mut twin = None;
    let volumes = volumes.map(crate::volumes::VolumeBoundary::look);
    for (read, entry) in entries.flatten().enumerate() {
        if read >= TWIN_SEARCH_ENTRIES {
            return Ok(None);
        }
        let candidate = entry.path();
        // The listing says what kind an entry is: an entry of the other
        // kind, and a link, costs no further look.
        let right_kind = entry.file_type().is_ok_and(|kind| {
            if is_folder {
                kind.is_dir()
            } else {
                kind.is_file()
            }
        });
        if !right_kind
            || candidate == gone
            || entry
                .file_name()
                .to_str()
                .is_none_or(vapor_providers::filesystem::is_internal_file_name)
        {
            continue;
        }
        // A disk that is mounted next to the entry is no entry of
        // the root, also when it holds a copy of the same files.
        if volumes
            .as_ref()
            .is_some_and(|volumes| volumes.path_is_outside(&candidate))
        {
            continue;
        }
        let holds = if is_folder {
            folder_holds_the_rows(state_db, &candidate, gone, &rows)?
        } else {
            holds_what_the_index_describes(state_db, &candidate, gone, false)?
        };
        if holds {
            if twin.is_some() {
                // Two entries could be it: nothing says which.
                return Ok(None);
            }
            twin = Some(candidate);
        }
    }
    Ok(twin)
}

/// The entry that the index holds under `gone`, moved on this device
/// into another folder: one entry that is new to the index and holds
/// what the index rows of `gone` describe, as next to the old path
/// ([`renamed_in_its_folder`]). The look goes to the paths of the
/// queued uploads, renames, and scans, and for a folder to each folder
/// above them, since this device queues the new place of an entry that
/// it moved. `None` when `gone` is on this device under any spelling,
/// when the index holds nothing for it, and when no entry or more than
/// one entry could be it.
pub(crate) fn moved_on_this_device(
    state_db: &DurableStateDb,
    volumes: Option<&crate::volumes::VolumeBoundary>,
    local_root: &Path,
    gone: &Path,
    is_folder: bool,
) -> Result<Option<PathBuf>, StateDbError> {
    if fs::symlink_metadata(gone).is_ok() {
        return Ok(None);
    }
    let rows = if is_folder {
        let rows = state_db.sync_index_first_rows_under(gone, TWIN_EVIDENCE_ROWS)?;
        if rows.is_empty() {
            return Ok(None);
        }
        rows
    } else if state_db.sync_index(gone)?.is_none() {
        return Ok(None);
    } else {
        Vec::new()
    };
    let candidates = places_in_the_queue(state_db, local_root, gone, is_folder)?;
    let volumes = volumes.map(crate::volumes::VolumeBoundary::look);
    let mut twin = None;
    for (looked, candidate) in candidates.into_iter().enumerate() {
        if looked >= TWIN_SEARCH_ENTRIES {
            return Ok(None);
        }
        if volumes
            .as_ref()
            .is_some_and(|volumes| volumes.path_is_outside(&candidate))
            || crate::executor::verify_within_local_root(local_root, &candidate).is_err()
        {
            continue;
        }
        let holds = if is_folder {
            folder_holds_the_rows(state_db, &candidate, gone, &rows)?
        } else {
            holds_what_the_index_describes(state_db, &candidate, gone, false)?
        };
        if holds {
            if twin.is_some() {
                // Two entries could be it: nothing says which.
                return Ok(None);
            }
            twin = Some(candidate);
        }
    }
    Ok(twin)
}

/// The paths of the queued uploads, renames, and scans, and for a
/// folder also each folder above them. The entry at `gone`, what is in
/// it, and the folders that hold it are left out.
fn places_in_the_queue(
    state_db: &DurableStateDb,
    local_root: &Path,
    gone: &Path,
    is_folder: bool,
) -> Result<std::collections::BTreeSet<PathBuf>, StateDbError> {
    let mut candidates = std::collections::BTreeSet::new();
    for kind in [
        PendingIntentKind::Upload,
        PendingIntentKind::Rename,
        PendingIntentKind::ReconcileSubtree,
    ] {
        for queued in state_db.queued_paths_of_kind(kind)? {
            // A folder that holds `gone` is not the entry, and nor is
            // a folder above it.
            let mut at = Some(queued.as_path());
            while let Some(path) = at.filter(|path| {
                *path != local_root && path.starts_with(local_root) && !gone.starts_with(path)
            }) {
                if !path.starts_with(gone) {
                    candidates.insert(path.to_path_buf());
                }
                at = if is_folder { path.parent() } else { None };
            }
        }
    }
    Ok(candidates)
}

/// Where the cloud object at the mirror of `cloud_at` goes, for an entry
/// that this device has at `here` and the index at `rows_at`. That is the
/// mirror of `here`, with one exception: the cloud gave the entry a name
/// that another folder has on this device, and the entry is inside that
/// folder. In the cloud that would put it into itself, and the other folder
/// cannot get the name before it is free: each move would wait for the other
/// one. The object goes back to the place of its rows then. The name is free
/// after that, and the move of the folder above takes the entry along.
fn place_in_the_cloud(here: &Path, rows_at: &Path, cloud_at: &Path) -> PathBuf {
    let into_itself = here != cloud_at && here.starts_with(cloud_at);
    if into_itself && !rows_at.starts_with(cloud_at) {
        return rows_at.to_path_buf();
    }
    here.to_path_buf()
}

/// Why a move is not owed to the cloud: another one has a name in its
/// way.
const OWED_MOVE_IN_THE_WAY: &str =
    "another move that the cloud is owed has a name at, under, or above a name of this one";

/// Records that the cloud object at the mirror of `owed.cloud_at` goes
/// to the mirror of `owed.new`, the path of the entry on this device,
/// and queues the intent whose planning makes the move. The index holds
/// the rows of the entry under `owed.rows_at`. `replaces` is the record
/// of the same move that this one takes to another cloud place.
///
/// `false`, with nothing recorded, when a name of the three is one that
/// the cloud cannot hold (no intent could make the move, and every
/// intent under the old name would wait for it), or when another owed
/// move has a name at, under, or above one of them: a second move there
/// would be planned on rows that the first is about to move, or take
/// the cloud object that the first one owes.
pub(crate) fn owe_cloud_move(
    state_db: &mut DurableStateDb,
    local_root: &Path,
    owed: NameCarry,
    replaces: Option<&NameCarry>,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let names = [&owed.new, &owed.rows_at, &owed.cloud_at];
    if names
        .iter()
        .any(|name| RemotePath::from_local(local_root, name).is_none())
        || owed_moves_clash(
            state_db,
            &names.map(PathBuf::as_path),
            Some(replaces.unwrap_or(&owed)),
        )?
    {
        return Ok(false);
    }
    state_db.record_name_carry(&owed, now)?;
    state_db.enqueue_intents_coalesced(
        &[(owed.new.clone(), PendingIntentKind::Rename, now)],
        crate::safeguards::IntentSource::Fresh,
    )?;
    crate::logging::info(
        "The name on this device stays; the cloud object is moved to it",
        &[
            ("device", owed.new.display().to_string()),
            ("cloud", owed.cloud_at.display().to_string()),
        ],
    );
    Ok(true)
}

/// Whether a move that the cloud is owed, other than `except`, has a
/// name at, under, or above one of `paths`. A record of one name per
/// path on this device means that `except` is the one record of its
/// name.
fn owed_moves_clash(
    state_db: &DurableStateDb,
    paths: &[&Path],
    except: Option<&NameCarry>,
) -> Result<bool, StateDbError> {
    Ok(state_db
        .name_carries()?
        .iter()
        .filter(|carry| Some(*carry) != except)
        .any(|carry| {
            [&carry.new, &carry.rows_at, &carry.cloud_at]
                .into_iter()
                .any(|owed| {
                    paths
                        .iter()
                        .any(|path| path.starts_with(owed) || owed.starts_with(path))
                })
        }))
}

/// Whether the entry at `candidate` is new to the index and holds what
/// the index rows of `rows_at` describe. For a file that is its size
/// and its modification time. For a folder it is the first files of
/// those rows, each a file at the same place under the folder, and
/// most of them with the size and the time of their row
/// ([`unchanged_rows_needed`]).
pub(crate) fn holds_what_the_index_describes(
    state_db: &DurableStateDb,
    candidate: &Path,
    rows_at: &Path,
    is_folder: bool,
) -> Result<bool, StateDbError> {
    if is_folder {
        let rows = state_db.sync_index_first_rows_under(rows_at, TWIN_EVIDENCE_ROWS)?;
        return folder_holds_the_rows(state_db, candidate, rows_at, &rows);
    }
    if candidate == rows_at || !is_at(candidate, false) || state_db.sync_index(candidate)?.is_some()
    {
        return Ok(false);
    }
    Ok(state_db
        .sync_index(rows_at)?
        .is_some_and(|row| file_is_what_its_row_holds(candidate, &row)))
}

/// The first index rows under `folder`: the files that tell it from another.
pub(crate) fn rows_that_tell_a_folder(
    state_db: &DurableStateDb,
    folder: &Path,
) -> Result<Vec<crate::state_db::SyncIndexEntry>, StateDbError> {
    state_db.sync_index_first_rows_under(folder, TWIN_EVIDENCE_ROWS)
}

/// Whether the file at `path` is the one of `row`, by its size, its
/// modification time, and its number. A link is no file. A new name of the file
/// moves the time of its last change, so that time is no sign of another file.
pub(crate) fn file_is_what_its_row_holds(
    path: &Path,
    row: &crate::state_db::SyncIndexEntry,
) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| {
        let version = LocalVersion::of(&metadata);
        metadata.is_file() && row.is_the_same_file(metadata.len(), version)
    })
}

/// How many of `rows` index rows must be unchanged in a folder that is
/// the folder of those rows: the share that the engine asks of a full
/// set of evidence rows, rounded up.
pub(crate) fn unchanged_rows_needed(rows: usize) -> usize {
    (rows * vapor_shared::constants::engine::SAME_FOLDER_EVIDENCE_UNCHANGED)
        .div_ceil(TWIN_EVIDENCE_ROWS)
}

/// Whether `path` is a file, with any content. A link is no file.
fn is_a_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// The folder half of [`holds_what_the_index_describes`], for a caller
/// that has read `rows`, the first index rows under `rows_at`.
///
/// Names, sizes, and times can be the same in two folders with other
/// content: an archive and a package tool give each file one fixed time. So
/// where the volume tells folders apart, the folder of the rows is only the
/// one that the index knows ([`DurableStateDb::is_the_folder_of_the_rows_at`]).
///
/// The first row is looked at before anything else: a folder that does
/// not hold its file fails there, with one `stat`.
fn folder_holds_the_rows(
    state_db: &DurableStateDb,
    candidate: &Path,
    rows_at: &Path,
    rows: &[crate::state_db::SyncIndexEntry],
) -> Result<bool, StateDbError> {
    let at_the_same_place = |row: &crate::state_db::SyncIndexEntry| {
        row.path
            .strip_prefix(rows_at)
            .is_ok_and(|below| is_a_file(&candidate.join(below)))
    };
    if candidate == rows_at
        || !rows.first().is_some_and(at_the_same_place)
        || !is_at(candidate, true)
        || state_db.sync_index_has_rows_under(candidate)?
        || state_db.synced_folder_id(candidate)?.is_some()
        || is_respelled_on_a_folding_volume(state_db, candidate)?
    {
        return Ok(false);
    }
    let is_the_folder = state_db.is_the_folder_of_the_rows_at(rows_at, candidate)?;
    if is_the_folder == Some(false) {
        return Ok(false);
    }
    let mut unchanged = 0;
    let each_is_a_file = holds_the_files_of_the_rows(candidate, rows_at, rows, |file, row| {
        // A row that waits for its comparison says nothing against the folder
        // that the index knows.
        let waits = is_the_folder == Some(true) && row.local_modified_at.is_none();
        if waits || file_is_what_its_row_holds(file, row) {
            unchanged += 1;
            true
        } else {
            is_a_file(file)
        }
    });
    Ok(each_is_a_file && unchanged >= unchanged_rows_needed(rows.len()))
}

/// Whether the folder that this device has at `folder` is the one that the
/// index holds there, whatever the user did with the files in it. A folder
/// can take the path of one that left, while the rows and the id of that one
/// stay. Where the volume tells the two apart, the index knows it
/// ([`DurableStateDb::is_the_folder_of_the_index`]), and the files of another
/// one say nothing: it can be a copy that a backup put there. Elsewhere the
/// files are the evidence ([`folder_still_holds_its_rows`]).
pub(crate) fn is_the_synced_folder(
    state_db: &DurableStateDb,
    folder: &Path,
) -> Result<bool, StateDbError> {
    match state_db.is_the_folder_of_the_index(folder)? {
        Some(is_the_same) => Ok(is_the_same),
        None => folder_still_holds_its_rows(state_db, folder),
    }
}

/// Whether the folder at `folder`, where the index holds its rows, can
/// be the folder that they describe: one of its first indexed files is in it
/// as it synced, or each of them is at its place with any content, or the
/// index holds no file under it. An edit made here while the cloud renamed
/// the folder goes to the folder under its new name. A folder with a changed
/// file or two under the old names, and with none of the others, can be
/// another one as well.
fn folder_still_holds_its_rows(
    state_db: &DurableStateDb,
    folder: &Path,
) -> Result<bool, StateDbError> {
    let rows = state_db.sync_index_first_rows_under(folder, TWIN_EVIDENCE_ROWS)?;
    Ok(holds_a_file_of_the_rows(folder, folder, &rows)
        || holds_the_files_of_the_rows(folder, folder, &rows, |file, _| is_a_file(file)))
}

/// Whether the folder at `folder` is the one that the index holds there,
/// with its first files removed by the user: each indexed file up to the
/// first one that is at its place has its deletion in the queue, or a
/// folder above it has. This is the second look, after
/// [`folder_still_holds_its_rows`] found no file.
///
/// A folder that the user moved away has its deletions in the queue
/// too, and another one can be at its path by now. So none of this holds
/// when the deletion of the folder itself is queued, or when the folder
/// can be at another path on this device ([`can_be_at_another_place`]).
/// The user can also have removed the folder and made a new one with its
/// name. A changed file under an old name, or a new file with none of the
/// synced ones next to it, says that as well as that the user worked in the
/// emptied folder. Then the answer is no: the cloud folder comes down under
/// its new name, and nothing of either one is lost.
fn the_user_emptied_the_folder(
    state_db: &DurableStateDb,
    volumes: Option<&crate::volumes::VolumeBoundary>,
    path_filter: Option<&crate::fs_events::SharedEventPathFilter>,
    local_root: &Path,
    folder: &Path,
) -> Result<bool, StateDbError> {
    if state_db.deletion_is_queued(folder)? {
        return Ok(false);
    }
    let mut after: Option<PathBuf> = None;
    let mut removed_folder: Option<PathBuf> = None;
    let mut looked = 0;
    let mut holds_a_synced_file = false;
    'rows: while looked < REMOVED_ROWS_READ {
        let rows = state_db.synced_files_under(folder, after.as_deref(), REMOVED_ROWS_PAGE)?;
        let Some(last) = rows.last() else {
            break;
        };
        looked += rows.len();
        after = Some(last.clone());
        for row in &rows {
            if removed_folder
                .as_ref()
                .is_some_and(|removed| row.starts_with(removed))
            {
                continue;
            }
            if is_a_file_of_the_folder(folder, row) {
                // A changed one is a file of any folder.
                let row = state_db.sync_index(row)?;
                if !row.is_some_and(|row| file_is_what_its_row_holds(&row.path, &row)) {
                    return Ok(false);
                }
                holds_a_synced_file = true;
                break 'rows;
            }
            let mut removed = None;
            for path in row.ancestors().take_while(|path| *path != folder) {
                if state_db.deletion_is_queued(path)? {
                    removed = Some(path);
                    break;
                }
            }
            match removed {
                None => return Ok(false),
                Some(path) if path != row => removed_folder = Some(path.to_path_buf()),
                Some(_) => {}
            }
        }
    }
    Ok(
        (holds_a_synced_file || !holds_a_file_that_syncs(path_filter, folder))
            && !can_be_at_another_place(state_db, volumes, local_root, folder)?,
    )
}

/// Whether a file that syncs is in the folder at `folder` or in a folder
/// under it. The files that a rule hides stay in a folder that the user
/// emptied, and so do those that a system writes there. A folder that cannot
/// be read, or that holds very much, counts as one with such a file.
fn holds_a_file_that_syncs(
    path_filter: Option<&crate::fs_events::SharedEventPathFilter>,
    folder: &Path,
) -> bool {
    let mut folders = vec![folder.to_path_buf()];
    let mut read = 0;
    while let Some(next) = folders.pop() {
        let Ok(entries) = fs::read_dir(&next) else {
            return true;
        };
        for entry in entries {
            read += 1;
            let kind = entry.and_then(|entry| Ok((entry.file_type()?, entry)));
            let Ok((kind, entry)) = kind else {
                return true;
            };
            if read > TWIN_SEARCH_ENTRIES {
                return true;
            }
            let path = entry.path();
            let is_hidden =
                path_filter.is_some_and(|filter| filter.should_ignore_kind(&path, kind.is_dir()));
            if is_hidden {
                continue;
            }
            if kind.is_dir() {
                folders.push(path);
            } else if !entry.file_name().to_str().is_some_and(|name| {
                vapor_shared::constants::filtering::is_os_folder_file(name)
                    || vapor_providers::filesystem::is_internal_file_name(name)
            }) {
                return true;
            }
        }
    }
    false
}

/// Whether the folder that the index holds at `folder` can be at
/// another path on this device. One of its first files is enough: with
/// the size and the time of its row, at the same place under a folder
/// next to this one, under a place in the queue, or under a folder that
/// synced the same file. A copy answers `true` too, and so does a look
/// that could not read everything: only the clear "no" counts.
fn can_be_at_another_place(
    state_db: &DurableStateDb,
    volumes: Option<&crate::volumes::VolumeBoundary>,
    local_root: &Path,
    folder: &Path,
) -> Result<bool, StateDbError> {
    if crate::executor::verify_within_local_root(local_root, folder).is_err() {
        return Ok(true);
    }
    let Some(entries) = folder.parent().and_then(|parent| fs::read_dir(parent).ok()) else {
        return Ok(true);
    };
    let mut places = places_in_the_queue(state_db, local_root, folder, true)?;
    let rows = state_db.sync_index_first_rows_under(folder, TWIN_EVIDENCE_ROWS)?;
    for row in &rows {
        let Ok(below) = row.path.strip_prefix(folder) else {
            continue;
        };
        places.extend(
            state_db
                .sync_index_by_content_and_name(
                    &row.content_hash,
                    row.size_bytes,
                    below,
                    TWIN_SEARCH_ENTRIES,
                )?
                .iter()
                .filter_map(|path| path.ancestors().nth(below.components().count()))
                .map(Path::to_path_buf),
        );
    }
    for (read, entry) in entries.enumerate() {
        let Ok(entry) = entry else {
            return Ok(true);
        };
        if read >= TWIN_SEARCH_ENTRIES {
            return Ok(true);
        }
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            places.insert(entry.path());
        }
    }
    places.retain(|place| !place.starts_with(folder));
    if places.len() > TWIN_SEARCH_ENTRIES {
        return Ok(true);
    }
    let volumes = volumes.map(crate::volumes::VolumeBoundary::look);
    Ok(places.iter().any(|place| {
        !volumes
            .as_ref()
            .is_some_and(|volumes| volumes.path_is_outside(place))
            && crate::executor::verify_within_local_root(local_root, place).is_ok()
            && holds_a_file_of_the_rows(place, folder, &rows)
    }))
}

/// Whether one file of `rows`, index rows under `rows_at`, is at the
/// same place under `candidate`, with its size and its time.
fn holds_a_file_of_the_rows(
    candidate: &Path,
    rows_at: &Path,
    rows: &[crate::state_db::SyncIndexEntry],
) -> bool {
    let mut folders_on_the_way = std::collections::BTreeSet::new();
    rows.iter().any(|row| {
        row.path.strip_prefix(rows_at).is_ok_and(|below| {
            let file = candidate.join(below);
            is_reached_in(candidate, &file, &mut folders_on_the_way)
                && file_is_what_its_row_holds(&file, row)
        })
    })
}

/// How many index rows [`the_user_emptied_the_folder`] reads at most,
/// and how many at a time. A folder with more removed files than that
/// was emptied, so the rest is not read.
const REMOVED_ROWS_READ: usize = 4_096;
const REMOVED_ROWS_PAGE: usize = 256;

/// Whether the indexed file at `row` is a file at its place in `folder`.
fn is_a_file_of_the_folder(folder: &Path, row: &Path) -> bool {
    is_reached_in(folder, row, &mut std::collections::BTreeSet::new()) && is_a_file(row)
}

/// Whether each file of `rows`, index rows under `rows_at`, is at the
/// same place under `candidate` and passes `is_the_file`.
fn holds_the_files_of_the_rows(
    candidate: &Path,
    rows_at: &Path,
    rows: &[crate::state_db::SyncIndexEntry],
    mut is_the_file: impl FnMut(&Path, &crate::state_db::SyncIndexEntry) -> bool,
) -> bool {
    let mut folders_on_the_way = std::collections::BTreeSet::new();
    rows.iter().all(|row| {
        let Ok(below) = row.path.strip_prefix(rows_at) else {
            return false;
        };
        let file = candidate.join(below);
        is_reached_in(candidate, &file, &mut folders_on_the_way) && is_the_file(&file, row)
    })
}

/// Whether `file` is reached through folders of `candidate` itself. A
/// link on the way leads to another place, and a file behind it is no
/// file of this folder, whatever it holds. `folders` keeps the folders
/// that a look found, for the next file.
fn is_reached_in(
    candidate: &Path,
    file: &Path,
    folders: &mut std::collections::BTreeSet<PathBuf>,
) -> bool {
    for on_the_way in file
        .ancestors()
        .skip(1)
        .take_while(|folder| *folder != candidate)
    {
        if !folders.contains(on_the_way) {
            if !fs::symlink_metadata(on_the_way).is_ok_and(|metadata| metadata.is_dir()) {
                return false;
            }
            folders.insert(on_the_way.to_path_buf());
        }
    }
    true
}

/// What the look for a folder renamed on this device remembers from
/// one file of the folder to the next.
#[derive(Default)]
pub(crate) struct FolderPairs {
    /// The pairs (old folder, new folder) that the look read and found
    /// to be no renamed folder. The evidence reads up to sixteen files
    /// for a pair; with the answer kept, the next file of the folder
    /// costs index reads only. An answer goes when an intent under one
    /// of its two folders completes ([`Self::forget_answers_about`]):
    /// that is when the index rows of the pair can change.
    not_paired: std::collections::BTreeSet<(PathBuf, PathBuf)>,
    /// The folders that left this device and have no new name next to
    /// their old one, as the look found. An answer like the ones of
    /// `not_paired`. It goes when an intent completes in the folder
    /// that held the old name.
    no_new_name: std::collections::BTreeSet<PathBuf>,
    /// The pairs whose move in the cloud was refused or given up in
    /// this run of the daemon. Their files go one by one. A pair goes
    /// when the index can no longer pair it
    /// ([`Self::forget_answers_about`]).
    given_up: std::collections::BTreeSet<(PathBuf, PathBuf)>,
    /// For a content and a file name: the synced files with both whose
    /// folder is gone from this device, as the index and the device
    /// said in this tick ([`Self::forget_what_a_tick_read`]). The files
    /// of one folder that share a content and a name (empty files of
    /// one name in many folders) cost one read of the index together.
    gone_twins: std::collections::BTreeMap<(String, u64, std::ffi::OsString), Vec<PathBuf>>,
    /// The folders whose deletion is queued, that are gone from this
    /// device, and that the index still holds rows under, as the queue
    /// and the device said in this tick: where a folder that moved on
    /// this device can come from.
    queued_gone_folders: Option<Vec<PathBuf>>,
}

/// How many answers [`FolderPairs`] keeps before it starts again. The
/// answers are a cache: with none, a pair is read one more time.
const FOLDER_PAIR_ANSWERS_LIMIT: usize = 1_024;

/// How many synced files with one content and one name, each in a
/// folder that is gone, the look for a renamed folder takes as the
/// file it looks at under its old path.
const GONE_TWINS: usize = 16;

impl FolderPairs {
    /// Forgets the answers that an intent for `path` can have changed
    /// when it completed: the pairs with a folder that holds the path,
    /// and the folders that left from the folder that holds it.
    ///
    /// A pair whose move was given up goes when the index can no
    /// longer pair it: no row is under the old name, or a row is under
    /// the new one. Its files went their own way then, and a later
    /// rename of the folder to that name is a move again. A pair whose
    /// rows are still under the old name stays: the scan that follows
    /// a refusal completes above both names, and the move would be
    /// asked for and refused again.
    pub(crate) fn forget_answers_about(
        &mut self,
        state_db: &DurableStateDb,
        path: &Path,
    ) -> Result<(), StateDbError> {
        let holds_or_is_in = |folder: &Path| path.starts_with(folder) || folder.starts_with(path);
        self.not_paired
            .retain(|(old, new)| !holds_or_is_in(old) && !holds_or_is_in(new));
        self.no_new_name
            .retain(|gone| !gone.parent().is_some_and(holds_or_is_in));
        let touched: Vec<(PathBuf, PathBuf)> = self
            .given_up
            .iter()
            .filter(|(old, new)| holds_or_is_in(old) || holds_or_is_in(new))
            .cloned()
            .collect();
        for pair in touched {
            if !state_db.sync_index_has_rows_under(&pair.0)?
                || state_db.sync_index_has_rows_under(&pair.1)?
            {
                self.given_up.remove(&pair);
            }
        }
        Ok(())
    }

    /// Forgets what was read for one tick only: which folders are gone
    /// from this device can be different at the next one.
    pub(crate) fn forget_what_a_tick_read(&mut self) {
        self.gone_twins.clear();
        self.queued_gone_folders = None;
    }

    /// Whether the look found no new name next to `gone`, and nothing
    /// that could change the answer completed since.
    pub(crate) fn found_no_new_name_next_to(&self, gone: &Path) -> bool {
        self.no_new_name.contains(gone)
    }

    /// The synced files that hold `content_hash` in `size_bytes` bytes
    /// under the name `name`, each in a folder that is gone from this
    /// device: what a file under a new name can be the same file as.
    ///
    /// The index is read one time in a tick for one content and name,
    /// at most [`TWIN_SEARCH_ENTRIES`] rows of that content. A row
    /// whose folder is on this device is left out before the first
    /// [`GONE_TWINS`] are taken: with many folders that hold a file of
    /// one name and one content, the folder that left would else be
    /// one that the limit drops.
    fn gone_twins(
        &mut self,
        state_db: &DurableStateDb,
        content_hash: &str,
        size_bytes: u64,
        name: &std::ffi::OsStr,
    ) -> Result<&[PathBuf], StateDbError> {
        let key = (content_hash.to_string(), size_bytes, name.to_os_string());
        if !self.gone_twins.contains_key(&key) {
            let twins = state_db
                .sync_index_by_content_and_name(
                    content_hash,
                    size_bytes,
                    Path::new(name),
                    TWIN_SEARCH_ENTRIES,
                )?
                .into_iter()
                .filter(|twin| {
                    twin.parent()
                        .is_some_and(|folder| fs::symlink_metadata(folder).is_err())
                })
                .take(GONE_TWINS)
                .collect();
            self.gone_twins.insert(key.clone(), twins);
        }
        Ok(self.gone_twins.get(&key).map_or(&[], Vec::as_slice))
    }

    /// The folders whose deletion is queued and that are gone from
    /// this device with their index rows where they were: the topmost
    /// of them, read one time in a tick. With no folder deletion in
    /// the queue, nothing else is read.
    fn queued_gone_folders(
        &mut self,
        state_db: &DurableStateDb,
        local_root: &Path,
    ) -> Result<&[PathBuf], StateDbError> {
        if self.queued_gone_folders.is_none() {
            let mut gone = Vec::new();
            for folder in state_db.queued_folder_deletions()? {
                if folder != local_root
                    && folder.starts_with(local_root)
                    && fs::symlink_metadata(&folder).is_err()
                    && state_db.sync_index_has_unhidden_rows_under(&folder)?
                {
                    gone.push(folder);
                }
            }
            // A folder under another one that left is tried as part of
            // it, not on its own: the expansion of a folder deletion
            // queues its subfolders too. A subfolder that the user
            // moved out before the removal of its folder pairs nothing
            // here, and its files go one by one.
            let topmost = gone
                .iter()
                .filter(|folder| {
                    !gone
                        .iter()
                        .any(|other| other != *folder && folder.starts_with(other))
                })
                .cloned()
                .collect();
            self.queued_gone_folders = Some(topmost);
        }
        Ok(self.queued_gone_folders.as_deref().unwrap_or_default())
    }

    /// The folder next to `gone` that is `gone` under a new name: this
    /// device renamed the folder where it was. `None` for a folder
    /// that moved to another place; the look from one of its files
    /// finds that one ([`folder_renamed_on_this_device`]).
    pub(crate) fn new_name_next_to(
        &mut self,
        state_db: &DurableStateDb,
        volumes: Option<&crate::volumes::VolumeBoundary>,
        local_root: &Path,
        gone: &Path,
        left_out: &dyn Fn(&Path) -> bool,
    ) -> Result<Option<PathBuf>, StateDbError> {
        if self.found_no_new_name_next_to(gone) || left_out(gone) {
            return Ok(None);
        }
        let new = renamed_in_its_folder(state_db, volumes, local_root, gone, true)?.filter(|new| {
            !left_out(new) && !self.given_up.contains(&(gone.to_path_buf(), new.clone()))
        });
        if new.is_none() {
            if self.no_new_name.len() >= FOLDER_PAIR_ANSWERS_LIMIT {
                self.no_new_name.clear();
            }
            self.no_new_name.insert(gone.to_path_buf());
        }
        Ok(new)
    }

    fn remember_not_paired(&mut self, pair: (PathBuf, PathBuf)) {
        if self.not_paired.len() >= FOLDER_PAIR_ANSWERS_LIMIT {
            self.not_paired.clear();
        }
        self.not_paired.insert(pair);
    }

    pub(crate) fn give_up(&mut self, old: &Path, new: &Path) {
        // With the pairs forgotten, one of them can be asked for again:
        // that costs one request, and the answer is the same.
        if self.given_up.len() >= FOLDER_PAIR_ANSWERS_LIMIT {
            self.given_up.clear();
        }
        self.given_up.insert((old.to_path_buf(), new.to_path_buf()));
    }

    fn is_settled(&self, pair: &(PathBuf, PathBuf)) -> bool {
        self.not_paired.contains(pair) || self.given_up.contains(pair)
    }
}

/// The folder that this device renamed or moved, found from one file
/// under its new name: `file` has no index row, and holds
/// `content_hash` in `size_bytes` bytes. Returns the path that the
/// index holds the folder under, and the path it has on this device.
///
/// The index is asked for the same content under the same file name in
/// a folder that is gone from this device. The folders above `file`
/// are then tried from the top down, and only the ones that are new to
/// the index: a folder that the index knows holds a new file, and is
/// no new name. A folder is the old name of one of them when a file of
/// that content is at the same place under it, nothing is on this
/// device at its path, and the new folder holds what its index rows
/// describe ([`holds_what_the_index_describes`]). The place is part of
/// the evidence: a file that the user also gave another name pairs no
/// folder. Two folders that could each be the old name mean no
/// pairing, as two entries next to an old name do.
///
/// `left_out` says whether a folder is out of sync on this device (an
/// ignore rule, another volume): such a folder takes part in no move.
/// `pairs` holds the pairs that are settled: the files of a pair are
/// read one time, and not again for each file of the folder.
pub(crate) fn folder_renamed_on_this_device(
    state_db: &DurableStateDb,
    local_root: &Path,
    file: &Path,
    content_hash: &str,
    size_bytes: u64,
    left_out: &dyn Fn(&Path) -> bool,
    pairs: &mut FolderPairs,
) -> Result<Option<(PathBuf, PathBuf)>, StateDbError> {
    let (Ok(below_root), Some(name)) = (file.strip_prefix(local_root), file.file_name()) else {
        return Ok(None);
    };
    // A file that is new has no twin, and most files are new: nothing
    // more is read for them.
    let twins = pairs
        .gone_twins(state_db, content_hash, size_bytes, name)?
        .to_vec();
    if twins.is_empty() {
        return Ok(None);
    }
    let names: Vec<_> = below_root.components().collect();
    let mut new = local_root.to_path_buf();
    let mut new_to_the_index = false;
    for (depth, name) in names.iter().enumerate().take(names.len().saturating_sub(1)) {
        new.push(name);
        if !new_to_the_index {
            if state_db.sync_index_has_rows_under(&new)?
                || state_db.synced_folder_id(&new)?.is_some()
            {
                continue;
            }
            new_to_the_index = true;
        }
        if left_out(&new) {
            continue;
        }
        let below: PathBuf = names[depth + 1..].iter().collect();
        let mut renamed: Option<(PathBuf, PathBuf)> = None;
        for twin in twins.iter().filter(|twin| twin.ends_with(&below)) {
            // The folder that holds the twin at the place `below`.
            let Some(old) = twin.ancestors().nth(names.len() - depth - 1) else {
                continue;
            };
            let pair = (old.to_path_buf(), new.clone());
            // Nothing is at the old path, under any spelling: on a
            // volume that folds names, a folder that got other
            // capitals answers for its old spelling, and its rename is
            // the matter of the move by spelling.
            if old == local_root
                || !old.starts_with(local_root)
                || old.starts_with(&new)
                || new.starts_with(old)
                || fs::symlink_metadata(old).is_ok()
                || pairs.is_settled(&pair)
                || left_out(old)
            {
                continue;
            }
            if !holds_what_the_index_describes(state_db, &new, old, true)? {
                pairs.remember_not_paired(pair);
            } else if renamed.is_some() {
                // Two folders could be the old name: nothing says
                // which.
                return Ok(None);
            } else {
                renamed = Some(pair);
            }
        }
        if renamed.is_some() {
            return Ok(renamed);
        }
    }
    Ok(None)
}

/// The folder that this device moved, found from a file under its new
/// place that the look by content ([`folder_renamed_on_this_device`])
/// does not pair: a file that is new, or changed. The old place is a
/// folder whose deletion is queued and that is gone from this device.
/// The new place is a folder above `file` that is new to the index and
/// holds what the index rows of the old one describe
/// ([`holds_what_the_index_describes`]). Returns the pair as
/// [`folder_renamed_on_this_device`] does.
///
/// With no folder deletion in the queue, nothing more is read. The
/// queue is read one time in a tick, and the files of a pair one time
/// while the answer stands (`pairs`). Two folders that could each be
/// the old place mean no pairing. So does a row of the old folder that has
/// the size and the time of `file` and another hash than `content_hash`.
pub(crate) fn folder_moved_to_a_place_of_new_files(
    state_db: &DurableStateDb,
    local_root: &Path,
    file: &Path,
    content_hash: &str,
    left_out: &dyn Fn(&Path) -> bool,
    pairs: &mut FolderPairs,
) -> Result<Option<(PathBuf, PathBuf)>, StateDbError> {
    let Ok(below_root) = file.strip_prefix(local_root) else {
        return Ok(None);
    };
    let gone = pairs.queued_gone_folders(state_db, local_root)?.to_vec();
    if gone.is_empty() {
        return Ok(None);
    }
    let names: Vec<_> = below_root.components().collect();
    let mut new = local_root.to_path_buf();
    let mut new_to_the_index = false;
    for name in names.iter().take(names.len().saturating_sub(1)) {
        new.push(name);
        if !new_to_the_index {
            if state_db.sync_index_has_rows_under(&new)?
                || state_db.synced_folder_id(&new)?.is_some()
            {
                continue;
            }
            new_to_the_index = true;
        }
        if left_out(&new) {
            continue;
        }
        let mut moved: Option<(PathBuf, PathBuf)> = None;
        for old in &gone {
            let pair = (old.clone(), new.clone());
            if old.starts_with(&new)
                || new.starts_with(old)
                || pairs.is_settled(&pair)
                || left_out(old)
            {
                continue;
            }
            let has_another_content = match file.strip_prefix(&new) {
                Ok(below) => state_db.sync_index(&old.join(below))?.is_some_and(|row| {
                    row.content_hash != content_hash && file_is_what_its_row_holds(file, &row)
                }),
                Err(_) => false,
            };
            if has_another_content || !holds_what_the_index_describes(state_db, &new, old, true)? {
                pairs.remember_not_paired(pair);
            } else if moved.is_some() {
                return Ok(None);
            } else {
                moved = Some(pair);
            }
        }
        if moved.is_some() {
            return Ok(moved);
        }
    }
    Ok(None)
}

/// Whether the index holds `path` under another spelling, where the
/// volume folds names: the folder is a synced one with other capitals,
/// not one that is new to the index.
fn is_respelled_on_a_folding_volume(
    state_db: &DurableStateDb,
    path: &Path,
) -> Result<bool, StateDbError> {
    Ok(state_db.sync_index_row_spelled_otherwise(path)?.is_some()
        && path
            .parent()
            .is_some_and(crate::name_collision::folds_case_at))
}

/// Whether a file (or a folder, for `is_folder`) is on this device at
/// exactly `path`. A link is neither.
pub(crate) fn is_at(path: &Path, is_folder: bool) -> bool {
    crate::name_collision::exactly_present(path)
        && fs::symlink_metadata(path).is_ok_and(|metadata| {
            if is_folder {
                metadata.is_dir()
            } else {
                metadata.is_file()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        state_db: DurableStateDb,
        renamed: Vec<(PathBuf, PathBuf)>,
    }

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_750_000_000)
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let root = temp.path().join("local");
            fs::create_dir_all(&root).expect("root");
            let root = vapor_shared::paths::canonicalize(&root).expect("canonical root");
            Self {
                state_db: DurableStateDb::open(temp.path().join("state/vapor.sqlite"))
                    .expect("open state db"),
                _temp: temp,
                root,
                renamed: Vec::new(),
            }
        }

        /// A file on this device with its index row, as a sync left it.
        fn synced(&mut self, name: &str, body: &[u8]) -> PathBuf {
            let path = self.root.join(name);
            fs::create_dir_all(path.parent().expect("parent")).expect("folders");
            fs::write(&path, body).expect("seed");
            self.record(&path);
            path
        }

        /// The index row of the file at `path`, as a sync leaves it.
        fn record(&mut self, path: &Path) {
            let metadata = fs::metadata(path).expect("a file");
            self.state_db
                .set_sync_index(
                    path,
                    "hash",
                    metadata.len(),
                    metadata.modified().ok(),
                    None,
                    "op",
                    now(),
                )
                .expect("index");
        }

        fn queue(&mut self, path: &Path, kind: PendingIntentKind) {
            self.state_db
                .enqueue_intent(path, kind, now())
                .expect("queue");
        }

        fn renames(&mut self, sync_mode: SyncMode) -> DeviceRenames<'_> {
            DeviceRenames {
                state_db: &mut self.state_db,
                renamed: &mut self.renamed,
                tags: None,
                local_root: &self.root,
                sync_mode,
                now: now(),
                volumes: None,
                path_filter: None,
            }
        }

        fn has_row(&self, name: &str) -> bool {
            self.state_db
                .sync_index(&self.root.join(name))
                .expect("read")
                .is_some()
        }

        /// Owes the cloud the move of the object at `cloud_at` to
        /// `new`, with its rows at `rows_at`. `false` when it is not
        /// recorded.
        fn owe(&mut self, new: &Path, rows_at: &Path, cloud_at: &Path) -> bool {
            let owed = NameCarry {
                new: new.to_path_buf(),
                rows_at: rows_at.to_path_buf(),
                cloud_at: cloud_at.to_path_buf(),
            };
            owe_cloud_move(&mut self.state_db, &self.root, owed, None, now()).expect("owe")
        }
    }

    /// The user moved the synced folder and made another one at its
    /// path, and the cloud then renames the old one. The new folder is
    /// not the synced one, also while nothing proves where that one is:
    /// a file of it has synced there, or all of them, the user removed
    /// one of them, or it has a copy.
    #[test]
    fn a_new_folder_at_the_path_of_one_that_moved_here_is_not_the_synced_one() {
        #[derive(Clone, Copy, Debug)]
        enum Why {
            OneSynced,
            AllSyncedInAnotherFolder,
            OneRemoved,
            Copied,
        }
        for why in [
            Why::OneSynced,
            Why::AllSyncedInAnotherFolder,
            Why::OneRemoved,
            Why::Copied,
        ] {
            let mut fixture = Fixture::new();
            let root = fixture.root.clone();
            let names: Vec<String> = (0..20).map(|n| format!("{n:02}.txt")).collect();
            for name in &names {
                fixture.synced(&format!("docs/{name}"), name.as_bytes());
            }
            let docs = root.join("docs");
            let archive = match why {
                Why::AllSyncedInAnotherFolder => root.join("old").join("archive"),
                _ => root.join("archive"),
            };
            fs::create_dir_all(archive.parent().expect("parent")).expect("its folder");
            fs::rename(&docs, &archive).expect("another place");
            fs::create_dir(&docs).expect("a new folder");
            fs::write(docs.join("new.txt"), b"mine").expect("a new file");
            for name in &names {
                fixture.queue(&docs.join(name), PendingIntentKind::Delete);
                match why {
                    Why::AllSyncedInAnotherFolder => {
                        fixture.record(&archive.join(name));
                    }
                    _ => fixture.queue(&archive.join(name), PendingIntentKind::Upload),
                }
            }
            match why {
                Why::OneSynced => fixture.record(&archive.join("05.txt")),
                Why::AllSyncedInAnotherFolder => {}
                Why::OneRemoved => fs::remove_file(archive.join("05.txt")).expect("remove"),
                Why::Copied => {
                    let copy = root.join("copy");
                    fs::create_dir(&copy).expect("a copy");
                    for name in &names {
                        let modified = fs::metadata(archive.join(name))
                            .and_then(|metadata| metadata.modified())
                            .expect("time");
                        fs::copy(archive.join(name), copy.join(name)).expect("copy");
                        fs::File::options()
                            .write(true)
                            .open(copy.join(name))
                            .and_then(|file| file.set_modified(modified))
                            .expect("its time");
                    }
                }
            }

            let settled = fixture
                .renames(SyncMode::TwoWay)
                .settle(&docs, &root.join("papers"), true, None)
                .expect("settle");

            assert!(
                matches!(settled, CloudMove::FileByFile(_)),
                "{why:?}: {settled:?}"
            );
            assert!(docs.join("new.txt").is_file(), "{why:?}");
        }
    }

    /// Another device gives a branch another name. The new one comes and the old one goes, each
    /// in the order. Only the capitals change in one step, and not while git uses the branch.
    #[test]
    fn a_branch_gets_no_other_name_here_but_for_its_capitals() {
        for (name, in_use, is_renamed) in [
            ("Topic", None, true),
            ("Topic", Some("refs/heads/topic.lock"), false),
            ("Topic", Some("rebase-merge/done"), false),
            ("topic2", None, false),
        ] {
            let mut fixture = Fixture::new();
            let branch = fixture.synced("app/.git/refs/heads/topic", b"a commit");
            fixture.synced("app/.git/HEAD", b"ref: refs/heads/topic");
            let git_folder = fixture.root.join("app/.git");
            if let Some(name) = in_use {
                let sign = git_folder.join(name);
                fs::create_dir_all(sign.parent().expect("a folder")).expect("folder");
                fs::write(sign, "").expect("git works");
            }
            let to = git_folder.join("refs/heads").join(name);
            let settled = fixture
                .renames(SyncMode::TwoWay)
                .settle(&branch, &to, false, None);
            let settled = settled.expect("settle");
            match is_renamed {
                true => assert_eq!(settled, CloudMove::RenamedOnDevice),
                false => assert!(matches!(settled, CloudMove::FileByFile(_)), "{name}"),
            }
        }
        // The whole `.git` moves with its project.
        let mut fixture = Fixture::new();
        fixture.synced("app/.git/refs/heads/topic", b"a commit");
        let (app, project) = (fixture.root.join("app"), fixture.root.join("project"));
        let settled = fixture
            .renames(SyncMode::TwoWay)
            .settle(&app, &project, true, None);
        assert_eq!(settled.expect("settle"), CloudMove::RenamedOnDevice);
        assert!(project.join(".git/refs/heads/topic").is_file());
    }

    /// The first files of the folder are gone here, and the queue does
    /// not say that the user removed them in this folder.
    #[test]
    fn a_folder_whose_files_are_gone_with_no_deletion_of_each_is_not_the_synced_one() {
        for folder_is_queued in [false, true] {
            let mut fixture = Fixture::new();
            let docs = fixture.root.join("docs");
            for n in 0..20 {
                let path = fixture.synced(&format!("docs/{n:02}.txt"), b"page");
                fs::remove_file(&path).expect("remove");
                if folder_is_queued || n > 0 {
                    fixture.queue(&path, PendingIntentKind::Delete);
                }
            }
            fs::write(docs.join("new.txt"), b"mine").expect("a new file");
            if folder_is_queued {
                fixture.queue(&docs, PendingIntentKind::Delete);
            }
            let to = fixture.root.join("papers");
            let settled = fixture
                .renames(SyncMode::TwoWay)
                .settle(&docs, &to, true, None)
                .expect("settle");
            assert!(
                matches!(settled, CloudMove::FileByFile(_)),
                "{folder_is_queued}: {settled:?}"
            );
        }
    }

    #[test]
    fn a_folder_is_renamed_with_everything_in_it_and_the_rows_follow() {
        let mut fixture = Fixture::new();
        fixture.synced("Photos/a.jpg", b"aaa");
        fixture.synced("Photos/2026/b.jpg", b"bbbb");
        let root = fixture.root.clone();
        fs::write(root.join("Photos/.DS_Store"), b"view").expect("ignored file");
        fixture
            .state_db
            .record_synced_folder(&root.join("Photos"), "id-photos", now())
            .expect("folder row");

        let outcome = fixture
            .renames(SyncMode::TwoWay)
            .settle(
                &root.join("Photos"),
                &root.join("Archive/Pictures"),
                true,
                None,
            )
            .expect("settle");

        assert_eq!(outcome, CloudMove::RenamedOnDevice);
        assert_eq!(
            fixture.renamed,
            vec![(root.join("Photos"), root.join("Archive/Pictures"))],
            "the caller learns of the rename, for the echo of the watcher"
        );
        assert!(!root.join("Photos").exists());
        assert!(root.join("Archive/Pictures/.DS_Store").exists());
        assert!(root.join("Archive/Pictures/2026/b.jpg").exists());
        assert!(fixture.has_row("Archive/Pictures/a.jpg"));
        assert!(fixture.has_row("Archive/Pictures/2026/b.jpg"));
        assert!(!fixture.has_row("Photos/a.jpg"));
        assert_eq!(
            fixture
                .state_db
                .path_of_remote_id("id-photos")
                .expect("read"),
            Some((root.join("Archive/Pictures"), true))
        );
    }

    #[test]
    fn a_move_in_the_cloud_takes_no_file_along_by_the_row_of_a_look() {
        // The user kept the file `Top` of this device over a cloud
        // folder, and then put a folder with an `a.txt` at the name.
        // Another device moves the cloud file that the look of the
        // answer read. The file here never synced with it: it stays.
        let mut fixture = Fixture::new();
        let root = fixture.root.clone();
        let file = root.join("Top").join("a.txt");
        crate::type_mismatch::an_answer_kept_the_side_here(
            &mut fixture.state_db,
            &root.join("Top"),
            &[crate::type_mismatch::Read {
                path: file.clone(),
                body: b"cloud",
                id: Some("id-a"),
            }],
            now(),
        );
        fs::create_dir(root.join("Top")).expect("the folder of the user");
        fs::write(&file, b"here").expect("the file of the user");

        let outcome = fixture
            .renames(SyncMode::TwoWay)
            .settle(&file, &root.join("Else").join("a.txt"), false, Some("id-a"))
            .expect("settle");

        assert!(matches!(outcome, CloudMove::FileByFile(_)), "{outcome:?}");
        assert_eq!(fs::read(&file).expect("the file stays"), b"here");
        assert!(fixture.renamed.is_empty());
    }

    /// The cloud has the file of the row `pics/x.raw` at `in/x.raw`, and the
    /// user removed `in/x.raw` here. The row is evidence only while its own
    /// place is surely empty, and nothing else has a claim on it.
    #[test]
    fn a_removed_file_takes_its_row_only_from_a_place_that_is_surely_empty() {
        type Change = fn(&mut Fixture, &Path, &Path);
        let owe = |fixture: &mut Fixture, old: &Path, _: &Path| {
            let carry = NameCarry {
                new: fixture.root.join("mine"),
                rows_at: old.to_path_buf(),
                cloud_at: old.to_path_buf(),
            };
            fixture.state_db.record_name_carry(&carry, now()).unwrap();
        };
        let (taken, none) = (RowOfARemovedFile::Taken, RowOfARemovedFile::None);
        let cases: [(&str, RowOfARemovedFile, Option<&str>, Change); 14] = [
            ("nothing is there", taken, None, |_, _, _| {}),
            ("its folder left too", taken, None, |_, old, _| {
                vapor_platform::fs_ops::remove_empty_folder(old.parent().unwrap()).unwrap();
            }),
            ("a file is there again", none, None, |_, old, _| {
                fs::write(old, b"back").unwrap();
            }),
            ("a file is at the new place", none, None, |_, _, gone| {
                fs::create_dir(gone.parent().unwrap()).unwrap();
                fs::write(gone, b"new").unwrap();
            }),
            (
                "a disk covers the old place",
                none,
                Some("pics"),
                |_, _, _| {},
            ),
            (
                "a disk covers the new place",
                none,
                Some("in"),
                |_, _, _| {},
            ),
            ("a rule hid the file", none, None, |fixture, old, _| {
                fixture.state_db.mark_sync_index_hidden(old, now()).unwrap();
            }),
            ("the new place has a row", none, None, |fixture, _, gone| {
                let row = (gone, "other", 1, None, None, "op", now());
                fixture
                    .state_db
                    .set_sync_index(row.0, row.1, row.2, row.3, row.4, row.5, row.6)
                    .unwrap();
            }),
            ("the cloud is owed a move of it", none, None, owe),
            (
                "another object has the id",
                none,
                None,
                |fixture, old, _| {
                    fixture
                        .state_db
                        .set_sync_index_remote_id(old, "id-other")
                        .unwrap();
                },
            ),
            ("a rule hides the old place", none, None, |fixture, _, _| {
                fs::write(fixture.root.join(".gitignore"), "pics/\n").unwrap();
            }),
            (
                "an answer of the user wrote the row",
                none,
                None,
                |fixture, old, _| {
                    let db = &mut fixture.state_db;
                    let id = db
                        .create_decision(
                            crate::type_mismatch::DECISION_KIND,
                            crate::state_db::DecisionScope::Path,
                            Some(old),
                            "a file against a folder",
                            &crate::type_mismatch::options(false),
                            &serde_json::Value::Null,
                            now(),
                        )
                        .unwrap();
                    let answer = crate::type_mismatch::OPTION_PREFER_LOCAL;
                    db.resolve_decision(id, answer, now()).unwrap();
                    db.mark_decision_applied(id, now()).unwrap();
                    db.set_sync_index(old, "hash", 5, None, None, "op", now())
                        .unwrap();
                    db.set_sync_index_remote_id(old, "id-x").unwrap();
                },
            ),
            (
                "work runs at the old place",
                RowOfARemovedFile::WorkRuns,
                None,
                |fixture, old, _| {
                    let db = &mut fixture.state_db;
                    db.enqueue_intent(old, PendingIntentKind::ApplyRemoteDelete, now())
                        .unwrap();
                    db.lease_next_ready(now()).unwrap().unwrap();
                },
            ),
            (
                "a scan found the file on neither side",
                taken,
                None,
                |fixture, old, _| {
                    let later = now() + Duration::from_secs(60);
                    fixture
                        .state_db
                        .mark_rows_that_left_both_sides(old, later, false)
                        .unwrap();
                },
            ),
        ];
        for (case, wanted, disk, change) in cases {
            let mut fixture = Fixture::new();
            let old = fixture.synced("pics/x.raw", b"first");
            let gone = fixture.root.join("in/x.raw");
            fixture
                .state_db
                .set_sync_index_remote_id(&old, "id-x")
                .unwrap();
            fs::remove_file(&old).unwrap();
            change(&mut fixture, &old, &gone);
            let mut volumes = crate::volumes::VolumeBoundary::new(&fixture.root);
            if let Some(disk) = disk {
                volumes.pretend_outside(&fixture.root.join(disk));
            }

            let filter = crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
                &fixture.root,
                crate::path_filter::EventPathFilterOptions::default(),
            );
            let mut renames = fixture.renames(SyncMode::TwoWay);
            renames.volumes = Some(&volumes);
            renames.path_filter = Some(&filter);
            let answer = renames.take_the_row_of_a_removed_file(&gone, "id-x");

            assert_eq!(answer.expect("read"), wanted, "{case}");
            assert_eq!(fixture.has_row("pics/x.raw"), wanted != taken, "{case}");
            if wanted == taken {
                assert!(fixture.has_row("in/x.raw"), "{case}");
                // It is a full row again, for the deletion that asked.
                assert!(!fixture.state_db.sync_index_was_hidden(&gone).unwrap());
            }
        }
    }

    /// The same, where the look at the old place does not say that nothing is
    /// there: its folder cannot be read, or it is a link to another folder.
    #[cfg(unix)]
    #[test]
    fn a_removed_file_takes_no_row_from_a_place_that_nobody_can_look_at() {
        use std::os::unix::fs::PermissionsExt;
        for is_a_link in [false, true] {
            let mut fixture = Fixture::new();
            let old = fixture.synced("pics/deep/x.raw", b"first");
            fixture
                .state_db
                .set_sync_index_remote_id(&old, "id-x")
                .unwrap();
            fs::remove_file(&old).unwrap();
            // The one right above the file, and with it the one that holds it.
            let folder = fixture.root.join("pics/deep");
            if is_a_link {
                let elsewhere = fixture.root.with_file_name("elsewhere");
                fs::rename(&folder, &elsewhere).unwrap();
                std::os::unix::fs::symlink(&elsewhere, &folder).unwrap();
            } else {
                fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
            }
            // An administrator reads every folder.
            let can_look = fs::symlink_metadata(&old)
                .is_err_and(|error| crate::path_filter::nothing_is_there(&error));

            let gone = fixture.root.join("in/x.raw");
            let mut renames = fixture.renames(SyncMode::TwoWay);
            let taken = renames.take_the_row_of_a_removed_file(&gone, "id-x");

            if !is_a_link {
                fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
            }
            let wanted = match can_look && !is_a_link {
                true => RowOfARemovedFile::Taken,
                false => RowOfARemovedFile::None,
            };
            assert_eq!(taken.expect("read"), wanted, "{is_a_link}");
        }
    }

    #[test]
    fn a_place_on_another_volume_takes_part_in_no_rename() {
        let mut fixture = Fixture::new();
        fixture.synced("Photos/a.jpg", b"aaa");
        fixture.synced("disk/b.jpg", b"bbb");
        let root = fixture.root.clone();
        // A disk is mounted at `disk`.
        let mut volumes = crate::volumes::VolumeBoundary::new(&root);
        volumes.pretend_outside(&root.join("disk"));
        let mut settle = |from: &str, to: &str, is_folder: bool| {
            DeviceRenames {
                state_db: &mut fixture.state_db,
                renamed: &mut fixture.renamed,
                tags: None,
                local_root: &root,
                sync_mode: SyncMode::TwoWay,
                now: now(),
                volumes: Some(&volumes),
                path_filter: None,
            }
            .settle(&root.join(from), &root.join(to), is_folder, None)
            .expect("settle")
        };

        // The cloud moved a file onto the disk's folder, and gave a
        // file under it another name: neither is made on the device.
        let onto = settle("Photos/a.jpg", "disk/nested/a.jpg", false);
        let within = settle("disk/b.jpg", "disk/c.jpg", false);
        let out_of = settle("disk/b.jpg", "Photos/b.jpg", false);

        for outcome in [onto, within, out_of] {
            assert!(matches!(outcome, CloudMove::FileByFile(_)), "{outcome:?}");
        }
        assert!(root.join("Photos/a.jpg").exists());
        assert!(
            !root.join("disk/nested").exists(),
            "no folder is made on the disk"
        );
        assert!(root.join("disk/b.jpg").exists() && !root.join("disk/c.jpg").exists());
        assert!(fixture.renamed.is_empty());
    }

    #[test]
    fn a_disk_that_holds_a_copy_of_the_folder_is_not_the_folder_under_another_name() {
        let mut fixture = Fixture::new();
        let synced = fixture.synced("Photos/a.jpg", b"aaa");
        let root = fixture.root.clone();
        // The user copied the folder to a disk, with its times, mounted
        // the disk next to it, and removed the folder.
        let on_the_disk = root.join("MyDisk/a.jpg");
        fs::create_dir(root.join("MyDisk")).expect("the mount point");
        fs::copy(&synced, &on_the_disk).expect("copy");
        let modified = fs::metadata(&synced)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        fs::File::options()
            .write(true)
            .open(&on_the_disk)
            .and_then(|file| file.set_modified(modified))
            .expect("the time of the copy");
        fs::remove_dir_all(root.join("Photos")).expect("removed here");
        let mut volumes = crate::volumes::VolumeBoundary::new(&root);
        volumes.pretend_outside(&root.join("MyDisk"));

        // The cloud gives the folder another name. The disk is no
        // entry of the root: the name of the disk is owed to nobody.
        let outcome = DeviceRenames {
            state_db: &mut fixture.state_db,
            renamed: &mut fixture.renamed,
            tags: None,
            local_root: &root,
            sync_mode: SyncMode::TwoWay,
            now: now(),
            volumes: Some(&volumes),
            path_filter: None,
        }
        .settle(&root.join("Photos"), &root.join("Pictures"), true, None)
        .expect("settle");

        assert!(matches!(outcome, CloudMove::FileByFile(_)), "{outcome:?}");
        assert!(fixture.state_db.name_carries().expect("read").is_empty());
        assert!(on_the_disk.is_file() && fixture.renamed.is_empty());
    }

    #[test]
    fn a_root_that_is_another_folder_takes_part_in_no_rename() {
        let mut fixture = Fixture::new();
        let synced = fixture.synced("Photos/a.jpg", b"aaa");
        let root = fixture.root.clone();
        crate::root_identity::check_local_root(
            &mut fixture.state_db,
            &root,
            vapor_shared::SyncMode::TwoWay,
            "testdev",
            now(),
        )
        .expect("adopt");
        // The disk of the root leaves, and another disk comes at its
        // path with an older copy of the folder: the same file with the
        // same time, and no marker of the root.
        let parked = root.with_file_name("local-that-went-away");
        fs::rename(&root, &parked).expect("the root leaves");
        let copy = root.join("Photos/a.jpg");
        fs::create_dir_all(copy.parent().expect("parent")).expect("another folder at its path");
        fs::copy(parked.join("Photos/a.jpg"), &copy).expect("copy");
        let modified = fs::metadata(parked.join("Photos/a.jpg"))
            .and_then(|metadata| metadata.modified())
            .expect("time");
        fs::File::options()
            .write(true)
            .open(&copy)
            .and_then(|file| file.set_modified(modified))
            .expect("the time of the copy");
        assert_eq!(copy, synced, "the copy is at the path of the index row");

        // The cloud gives the folder another name.
        let outcome = fixture
            .renames(SyncMode::TwoWay)
            .settle(&root.join("Photos"), &root.join("Pictures"), true, None)
            .expect("settle");

        assert_eq!(
            outcome,
            CloudMove::FileByFile(crate::root_identity::LOCAL_ROOT_NOT_ADOPTED.to_string())
        );
        assert!(
            copy.is_file() && !root.join("Pictures").exists(),
            "a folder of another disk got another name"
        );
        assert!(fixture.renamed.is_empty());
        assert!(fixture.has_row("Photos/a.jpg") && !fixture.has_row("Pictures/a.jpg"));
    }

    #[cfg(unix)]
    #[test]
    fn an_old_path_behind_a_link_takes_part_in_no_rename() {
        let mut fixture = Fixture::new();
        fixture.synced("Albums/Photos/a.jpg", b"aaa");
        let root = fixture.root.clone();
        // The user moved the folder above out of the root, and left a
        // link to it.
        let outside = root.with_file_name("outside");
        fs::rename(root.join("Albums"), &outside).expect("out of the root");
        std::os::unix::fs::symlink(&outside, root.join("Albums")).expect("a link in its place");

        // The cloud moves the folder to a place with no link on the way.
        let outcome = fixture
            .renames(SyncMode::TwoWay)
            .settle(
                &root.join("Albums/Photos"),
                &root.join("Pictures"),
                true,
                None,
            )
            .expect("settle");

        assert!(matches!(outcome, CloudMove::FileByFile(_)), "{outcome:?}");
        assert!(
            outside.join("Photos/a.jpg").is_file() && !root.join("Pictures").exists(),
            "a folder outside the sync root was moved into it"
        );
        assert!(fixture.renamed.is_empty());
    }

    /// A synced file got another name in its folder, and the folder then
    /// moved out of the root, with a link in its place. The file is no
    /// entry of the sync there, so its new name pairs with nothing.
    #[cfg(unix)]
    #[test]
    fn a_renamed_file_behind_a_link_is_not_the_synced_one() {
        let mut fixture = Fixture::new();
        let gone = fixture.synced("Docs/a.txt", b"aaa");
        let root = fixture.root.clone();
        let renamed = root.join("Docs/b.txt");
        fs::rename(&gone, &renamed).expect("another name");
        let found = |fixture: &Fixture| {
            renamed_in_its_folder(&fixture.state_db, None, &root, &gone, false).expect("look")
        };
        assert_eq!(found(&fixture), Some(renamed));

        let outside = root.with_file_name("outside");
        fs::rename(root.join("Docs"), &outside).expect("out of the root");
        std::os::unix::fs::symlink(&outside, root.join("Docs")).expect("a link in its place");

        assert_eq!(found(&fixture), None);
        // Other capitals are another name of the file too, where the
        // volume folds case.
        fs::rename(outside.join("b.txt"), outside.join("A.txt")).expect("other capitals");
        assert_eq!(found(&fixture), None);
    }

    /// The index has rows at the new place and none at the old one, and this
    /// device has nothing at the new one. With another folder at the old place
    /// here, that is an old report of a move of this device. With none, it can be
    /// a new folder of the cloud, whose files are still to come down.
    #[test]
    fn a_report_is_old_only_when_another_entry_has_the_old_name_here() {
        for is_here in [true, false] {
            let mut fixture = Fixture::new();
            let root = fixture.root.clone();
            fixture.synced("pics/in/a.txt", b"synced");
            fs::rename(root.join("pics"), root.join("other")).expect("renamed here");
            if is_here {
                fs::create_dir(root.join("in")).expect("another folder");
                fs::write(root.join("in/new.txt"), b"new").expect("file");
            }

            let outcome = fixture
                .renames(SyncMode::TwoWay)
                .settle(&root.join("in"), &root.join("pics/in"), true, None)
                .expect("settle");

            let is_old = outcome == CloudMove::AlreadyThere;
            assert_eq!(is_old, is_here, "{outcome:?}");
            assert_eq!(root.join("in/new.txt").is_file(), is_here);
        }
    }

    #[test]
    fn a_new_path_that_is_taken_is_never_replaced() {
        let mut fixture = Fixture::new();
        fixture.synced("Photos/a.jpg", b"aaa");
        fixture.synced("report.txt", b"report");
        let root = fixture.root.clone();
        fs::create_dir(root.join("Pictures")).expect("a folder that is not synced");
        fs::write(root.join("Pictures/mine.txt"), b"mine").expect("content");
        fs::write(root.join("notes.txt"), b"not synced").expect("a file that is not synced");

        let folder = fixture
            .renames(SyncMode::TwoWay)
            .settle(&root.join("Photos"), &root.join("Pictures"), true, None)
            .expect("settle");
        let file = fixture
            .renames(SyncMode::TwoWay)
            .settle(
                &root.join("report.txt"),
                &root.join("notes.txt"),
                false,
                None,
            )
            .expect("settle");

        assert!(matches!(folder, CloudMove::FileByFile(_)), "{folder:?}");
        assert!(matches!(file, CloudMove::FileByFile(_)), "{file:?}");
        assert!(root.join("Photos/a.jpg").exists());
        assert_eq!(
            fs::read(root.join("Pictures/mine.txt")).expect("kept"),
            b"mine"
        );
        assert_eq!(
            fs::read(root.join("notes.txt")).expect("kept"),
            b"not synced"
        );
        assert_eq!(fs::read(root.join("report.txt")).expect("kept"), b"report");
        assert!(fixture.has_row("Photos/a.jpg") && fixture.has_row("report.txt"));
    }

    #[test]
    fn a_renamed_folder_takes_the_waiting_work_along_and_a_removal_is_withdrawn() {
        let mut fixture = Fixture::new();
        let root = fixture.root.clone();
        let (photos, pictures) = (root.join("Photos"), root.join("Pictures"));
        for name in ["a", "b", "c", "d"] {
            fixture.synced(&format!("Photos/{name}.jpg"), name.as_bytes());
        }
        let queue = |fixture: &mut Fixture, name: &str, kind, source| {
            fixture
                .state_db
                .enqueue_intents_coalesced(&[(photos.join(name), kind, now())], source)
                .expect("queue");
        };
        let fresh = crate::safeguards::IntentSource::Fresh;
        queue(&mut fixture, "a.jpg", PendingIntentKind::Upload, fresh);
        queue(&mut fixture, "b.jpg", PendingIntentKind::Delete, fresh);
        queue(&mut fixture, "new.jpg", PendingIntentKind::Download, fresh);
        // Work for the folder itself has nothing left to do.
        fixture
            .state_db
            .enqueue_intents_coalesced(&[(photos.clone(), PendingIntentKind::Rename, now())], fresh)
            .expect("queue");
        // A scan read the same move as a removal of each file.
        let scan = crate::safeguards::IntentSource::ReconcileBacklog;
        for name in ["c.jpg", "d.jpg"] {
            queue(
                &mut fixture,
                name,
                PendingIntentKind::ApplyRemoteDelete,
                scan,
            );
        }

        let renamed = fixture
            .renames(SyncMode::TwoWay)
            .settle(&photos, &pictures, true, None)
            .expect("settle");

        assert_eq!(renamed, CloudMove::RenamedOnDevice);
        assert!(pictures.join("a.jpg").exists() && !photos.exists());
        let mut left: Vec<_> = fixture
            .state_db
            .list_queue_intents(16)
            .expect("queue")
            .into_iter()
            .map(|intent| (intent.path, intent.kind))
            .collect();
        left.sort_by(|one, other| one.0.cmp(&other.0));
        assert_eq!(
            left,
            [
                (pictures.join("a.jpg"), PendingIntentKind::Upload),
                (pictures.join("b.jpg"), PendingIntentKind::Delete),
                (pictures.join("new.jpg"), PendingIntentKind::Download),
            ]
        );
    }

    #[test]
    fn a_move_that_the_cloud_is_owed_follows_the_folder_that_the_cloud_renamed() {
        // This device moved `Photos/a.jpg` out of the folder and renamed
        // `Photos/b.jpg` in it, and the cloud gives the folder another
        // name before either move went up.
        let mut fixture = Fixture::new();
        for name in ["a", "b", "c"] {
            fixture.synced(&format!("Photos/{name}.jpg"), name.as_bytes());
        }
        let root = fixture.root.clone();
        let (photos, pictures) = (root.join("Photos"), root.join("Pictures"));
        for (new, old) in [
            (root.join("a.jpg"), photos.join("a.jpg")),
            (photos.join("best.jpg"), photos.join("b.jpg")),
        ] {
            fs::rename(&old, &new).expect("local rename");
            let owed = NameCarry {
                new,
                rows_at: old.clone(),
                cloud_at: old,
            };
            assert!(owe_cloud_move(&mut fixture.state_db, &root, owed, None, now()).expect("owe"),);
        }

        let renamed = fixture
            .renames(SyncMode::TwoWay)
            .settle(&photos, &pictures, true, None)
            .expect("settle");

        assert_eq!(renamed, CloudMove::RenamedOnDevice);
        let mut owed = fixture.state_db.name_carries().expect("read");
        owed.sort_by(|one, other| one.new.cmp(&other.new));
        let carry = |new: PathBuf, old: &str| NameCarry {
            new,
            rows_at: pictures.join(old),
            cloud_at: pictures.join(old),
        };
        assert_eq!(
            owed,
            [
                carry(pictures.join("best.jpg"), "b.jpg"),
                carry(root.join("a.jpg"), "a.jpg"),
            ]
        );
    }

    /// A report of an ignore file comes between the start of a walk, or of
    /// a page of the feed, and the rename of a folder. File by file, a
    /// mirror would take the hidden files of the folder to the trash. The
    /// rename waits for the read, and is made after it.
    #[test]
    fn a_folder_that_the_cloud_renamed_waits_for_a_read_of_the_rules() {
        for sync_mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
            let mut fixture = Fixture::new();
            let root = fixture.root.clone();
            let (photos, pics) = (root.join("Photos"), root.join("Pics"));
            fs::create_dir(&photos).expect("folder");
            fs::write(photos.join("secret.env"), b"hidden").expect("file");
            let filter = crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
                &root,
                crate::path_filter::EventPathFilterOptions::default(),
            );
            let mut rename = || {
                DeviceRenames {
                    path_filter: Some(&filter),
                    ..fixture.renames(sync_mode)
                }
                .rename(&photos, &pics, &photos, true)
                .expect("no database error")
            };
            filter.request_reload();
            assert!(matches!(rename(), Err(NotRenamed::WorkRuns)));
            assert!(photos.join("secret.env").exists());

            assert!(filter.rebuild_if_requested());
            assert!(rename().is_ok(), "{sync_mode:?}");
            assert!(pics.join("secret.env").exists());
        }
    }

    #[test]
    fn a_rename_waits_for_a_removal_that_is_in_work_under_the_old_path() {
        // A scan read the move as a removal of each file, and a worker
        // has one of them: the file is in the trash already, and its
        // index row is still under the old path.
        let mut fixture = Fixture::new();
        let file = fixture.synced("Photos/a.jpg", b"aaa");
        fixture.synced("Photos/b.jpg", b"bbb");
        let root = fixture.root.clone();
        let (photos, pictures) = (root.join("Photos"), root.join("Pictures"));
        fixture
            .state_db
            .enqueue_intents_coalesced(
                &[(file.clone(), PendingIntentKind::ApplyRemoteDelete, now())],
                crate::safeguards::IntentSource::ReconcileBacklog,
            )
            .expect("a removal waits");
        fixture
            .state_db
            .lease_next_ready(now())
            .expect("lease")
            .expect("the removal is in work");
        fs::remove_file(&file).expect("the worker took the file");

        let settled = fixture
            .renames(SyncMode::TwoWay)
            .settle(&photos, &pictures, true, None)
            .expect("settle");

        assert_eq!(settled, CloudMove::WaitsForWork);
        assert!(
            photos.join("b.jpg").exists() && !pictures.exists(),
            "nothing is renamed"
        );
        // A row under the new path with no file there would read as a
        // file that this device deleted, and the cloud copy would go.
        assert!(fixture.has_row("Photos/a.jpg"));
        assert!(!fixture.has_row("Pictures/a.jpg"));
        assert_eq!(
            fixture.state_db.queue_depth().expect("depth"),
            1,
            "the removal in work keeps its row in the queue"
        );
    }

    #[test]
    fn a_name_that_both_sides_changed_stays_as_the_sync_mode_says() {
        for (mode, expected_on_device) in [
            (SyncMode::TwoWay, "Pics"),
            (SyncMode::PushOnly, "Pics"),
            (SyncMode::PullOnly, "Pictures"),
        ] {
            let mut fixture = Fixture::new();
            fixture.synced("Photos/a.jpg", b"aaa");
            fixture.synced("Photos/b.jpg", b"bbbb");
            let root = fixture.root.clone();
            // This device renamed the folder, and the cloud did too.
            fs::rename(root.join("Photos"), root.join("Pics")).expect("local rename");

            let outcome = fixture
                .renames(mode)
                .settle(&root.join("Photos"), &root.join("Pictures"), true, None)
                .expect("settle");

            assert!(
                root.join(expected_on_device).join("a.jpg").exists(),
                "{mode:?}"
            );
            if mode == SyncMode::PullOnly {
                assert_eq!(outcome, CloudMove::RenamedOnDevice);
                assert!(fixture.has_row("Pictures/a.jpg"));
                assert!(fixture.state_db.name_carries().expect("read").is_empty());
            } else {
                assert_eq!(outcome, CloudMove::OwedToCloud(root.join("Pics")));
                // The rows wait where they are for the move in the cloud.
                assert!(fixture.has_row("Photos/a.jpg"), "{mode:?}");
                assert_eq!(
                    fixture.state_db.name_carries().expect("read"),
                    vec![NameCarry {
                        new: root.join("Pics"),
                        rows_at: root.join("Photos"),
                        cloud_at: root.join("Pictures"),
                    }]
                );
                let intent = fixture
                    .state_db
                    .lease_next_ready(now())
                    .expect("lease")
                    .expect("the intent that makes the move");
                assert_eq!(intent.path, root.join("Pics"));
            }
        }
    }

    /// Both sides gave a folder another name, and an ignore rule hides
    /// the name of this device. A name that a rule hides never syncs: no
    /// mode takes the folder there or from there, and the move of the
    /// cloud goes file by file.
    #[test]
    fn a_name_of_this_device_that_a_rule_hides_is_no_name_of_the_entry() {
        for mode in [SyncMode::TwoWay, SyncMode::PushOnly, SyncMode::PullOnly] {
            let mut fixture = Fixture::new();
            fixture.synced("Photos/a.jpg", b"aaa");
            fixture.synced("Photos/b.jpg", b"bbbb");
            let root = fixture.root.clone();
            fs::rename(root.join("Photos"), root.join("Pics")).expect("local rename");
            let filter = crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
                &root,
                crate::path_filter::EventPathFilterOptions {
                    post_user_rules: vec!["Pics/".to_string()],
                    ..Default::default()
                },
            );

            let outcome = DeviceRenames {
                path_filter: Some(&filter),
                ..fixture.renames(mode)
            }
            .settle(&root.join("Photos"), &root.join("Pictures"), true, None)
            .expect("settle");

            assert!(
                matches!(outcome, CloudMove::FileByFile(_)),
                "{mode:?}: {outcome:?}"
            );
            assert!(fixture.state_db.name_carries().expect("read").is_empty());
            assert!(root.join("Pics/a.jpg").exists(), "{mode:?}");
            assert!(!root.join("Pictures").exists(), "{mode:?}");
            assert!(fixture.has_row("Photos/a.jpg"), "{mode:?}");
        }
    }

    /// A mirror of this device owes the cloud a move back to the name
    /// here, and `two-way` one to the place that this device gave the
    /// entry. Neither is a place behind a link: nothing of this device
    /// is there.
    #[cfg(unix)]
    #[test]
    fn no_move_is_owed_to_a_name_behind_a_link() {
        for sync_mode in [SyncMode::PushOnly, SyncMode::TwoWay] {
            for moved_here in [false, true] {
                for link_comes in [false, true] {
                    let mut fixture = Fixture::new();
                    let root = fixture.root.clone();
                    let from = fixture.synced("Albums/a.jpg", b"aaa");
                    let mut here = from.clone();
                    if moved_here {
                        here = root.join("Docs/a.jpg");
                        fs::create_dir(root.join("Docs")).expect("folder");
                        fs::rename(&from, &here).expect("moved here");
                        fixture
                            .state_db
                            .enqueue_intent(&here, PendingIntentKind::Upload, now())
                            .expect("its upload");
                    }
                    if link_comes {
                        let folder = here.parent().expect("folder");
                        let outside = root.with_file_name("outside");
                        fs::rename(folder, &outside).expect("out of the root");
                        std::os::unix::fs::symlink(&outside, folder).expect("a link");
                    }

                    let settled = fixture
                        .renames(sync_mode)
                        .settle(&from, &root.join("Other/a.jpg"), false, None)
                        .expect("settle");

                    let case = format!("{sync_mode:?}, moved: {moved_here}, link: {link_comes}");
                    let owes = !link_comes && (moved_here || sync_mode == SyncMode::PushOnly);
                    assert_eq!(
                        matches!(&settled, CloudMove::OwedToCloud(to) if *to == here),
                        owes,
                        "{case}: {settled:?}"
                    );
                    assert_eq!(
                        matches!(settled, CloudMove::FileByFile(_)),
                        link_comes,
                        "{case}: {settled:?}"
                    );
                    assert_eq!(
                        fixture.state_db.name_carries().expect("read").is_empty(),
                        !owes,
                        "{case}"
                    );
                }
            }
        }
    }

    /// The cloud moved an entry to a place that is behind a link here.
    /// Whatever the looks would find at that place is in another folder:
    /// the entry is not there, and no row gets the name.
    #[cfg(unix)]
    #[test]
    fn an_entry_behind_a_link_is_not_the_one_that_the_cloud_moved() {
        #[derive(Clone, Copy, Debug)]
        enum Looks {
            SyncedAtTheNewPlace,
            MovedToTheNewPlaceHereToo,
            OwedToTheNewPlace,
        }
        for looks in [
            Looks::SyncedAtTheNewPlace,
            Looks::MovedToTheNewPlaceHereToo,
            Looks::OwedToTheNewPlace,
        ] {
            for link in [false, true] {
                let mut fixture = Fixture::new();
                let root = fixture.root.clone();
                let (from, to) = (root.join("Albums/a.jpg"), root.join("Docs/a.jpg"));
                let rows_at = match looks {
                    Looks::SyncedAtTheNewPlace => &to,
                    _ => &from,
                };
                let name = rows_at.strip_prefix(&root).expect("in the root");
                fixture.synced(name.to_str().expect("name"), b"aaa");
                if *rows_at != to {
                    fs::create_dir(root.join("Docs")).expect("folder");
                    fs::rename(&from, &to).expect("moved here");
                }
                if matches!(looks, Looks::OwedToTheNewPlace) {
                    assert!(fixture.owe(&to, &from, &from));
                }
                if link {
                    let outside = root.with_file_name("outside");
                    fs::rename(root.join("Docs"), &outside).expect("out of the root");
                    std::os::unix::fs::symlink(&outside, root.join("Docs")).expect("a link");
                }

                let settled = fixture
                    .renames(SyncMode::PushOnly)
                    .settle(&from, &to, false, None)
                    .expect("settle");

                let case = format!("{looks:?}, link: {link}: {settled:?}");
                assert_eq!(matches!(settled, CloudMove::FileByFile(_)), link, "{case}");
                // Nothing but the size and the time says that it is the entry,
                // so the two sides are compared as a pair with no row.
                let is_synced = matches!(looks, Looks::SyncedAtTheNewPlace);
                assert_eq!(fixture.has_row("Docs/a.jpg"), is_synced, "{case}");
                let queued = fixture.state_db.queued_kinds_at(&to).expect("queue");
                assert!(link || is_synced || !queued.is_empty(), "{case}");
            }
        }
    }

    /// A synced folder (or file) that this device moved into another
    /// folder: its old path and its path on this device.
    fn moved_into_another_folder(fixture: &mut Fixture, is_folder: bool) -> (PathBuf, PathBuf) {
        let root = fixture.root.clone();
        let (old, moved) = if is_folder {
            fixture.synced("Photos/a.jpg", b"aaa");
            fixture.synced("Photos/2026/b.jpg", b"bbbb");
            (root.join("Photos"), root.join("Albums/Pics"))
        } else {
            fixture.synced("report.txt", b"the report");
            (root.join("report.txt"), root.join("Docs/final.txt"))
        };
        fs::create_dir_all(moved.parent().expect("folder")).expect("folder");
        fs::rename(&old, &moved).expect("moved on this device");
        (old, moved)
    }

    #[test]
    fn a_move_that_this_device_owes_starts_where_the_cloud_moved_the_entry() {
        for is_folder in [true, false] {
            for mode in [SyncMode::TwoWay, SyncMode::PushOnly] {
                let mut fixture = Fixture::new();
                let (old, moved) = moved_into_another_folder(&mut fixture, is_folder);
                // The upload gate found the move of this device, and
                // then the user edited the entry: it no longer holds
                // what the index rows describe.
                fixture.owe(&moved, &old, &old);
                let edited = if is_folder {
                    moved.join("a.jpg")
                } else {
                    moved.clone()
                };
                fs::write(&edited, b"edited after the move").expect("edit");
                // The cloud gave the entry another name before the move.
                let cloud = fixture.root.join("Pictures");

                let outcome = fixture
                    .renames(mode)
                    .settle(&old, &cloud, is_folder, None)
                    .expect("settle");

                assert_eq!(outcome, CloudMove::OwedToCloud(moved.clone()), "{mode:?}");
                assert_eq!(
                    fixture.state_db.name_carries().expect("read"),
                    vec![NameCarry {
                        new: moved.clone(),
                        rows_at: old.clone(),
                        cloud_at: cloud,
                    }],
                    "the move starts at the new cloud place"
                );
                assert!(fixture.renamed.is_empty(), "nothing moves on this device");
                assert!(moved.exists());
            }
        }

        // The cloud moved the entry to the name that this device gave it.
        for is_known in [true, false] {
            the_cloud_gave_the_name_of_this_device(is_known);
        }
    }

    /// `is_known`: the index has the number of the folder.
    fn the_cloud_gave_the_name_of_this_device(is_known: bool) {
        let mut fixture = Fixture::new();
        let root = fixture.root.clone();
        fixture.synced("Photos/a.jpg", b"aaa");
        let (old, new) = (root.join("Photos"), root.join("Pictures"));
        if is_known {
            fixture
                .state_db
                .record_synced_folder(&old, "id-photos", now())
                .expect("the folder");
        }
        fs::rename(&old, &new).expect("renamed here");
        fixture.owe(&new, &old, &old);
        let is_known = is_known && crate::root_identity::what_tells_a_folder_inside(&new).is_some();

        let outcome = fixture
            .renames(SyncMode::TwoWay)
            .settle(&old, &new, true, None)
            .expect("settle");

        let queued = fixture.state_db.queued_kinds_at(&new).expect("queue");
        if is_known {
            assert_eq!(outcome, CloudMove::RenamedOnDevice);
            assert!(fixture.has_row("Pictures/a.jpg"));
        } else {
            assert_eq!(outcome, CloudMove::AlreadyThere);
            assert!(!fixture.has_row("Pictures/a.jpg"));
            assert!(queued.contains(&PendingIntentKind::ReconcileSubtree));
        }
        assert!(
            fixture.state_db.name_carries().expect("read").is_empty(),
            "no move is owed: the cloud has the name"
        );
    }

    #[test]
    fn an_entry_that_this_device_moved_into_another_folder_is_found_among_the_queued_uploads() {
        for is_folder in [true, false] {
            for mode in [SyncMode::TwoWay, SyncMode::PushOnly, SyncMode::PullOnly] {
                let mut fixture = Fixture::new();
                let root = fixture.root.clone();
                let (old, moved) = moved_into_another_folder(&mut fixture, is_folder);
                // The watcher queued the files under the new place, and
                // a new file elsewhere that holds nothing of the entry.
                fs::create_dir_all(root.join("Notes")).expect("folder");
                fs::write(root.join("Notes/todo.txt"), b"a list").expect("new file");
                let mut queued = vec![root.join("Notes/todo.txt")];
                if is_folder {
                    queued.push(moved.join("a.jpg"));
                    queued.push(moved.join("2026/b.jpg"));
                } else {
                    queued.push(moved.clone());
                }
                let batch: Vec<_> = queued
                    .into_iter()
                    .map(|path| (path, PendingIntentKind::Upload, now()))
                    .collect();
                fixture
                    .state_db
                    .enqueue_intents_coalesced(&batch, crate::safeguards::IntentSource::Fresh)
                    .expect("queue");
                let cloud = root.join("Pictures");

                let outcome = fixture
                    .renames(mode)
                    .settle(&old, &cloud, is_folder, None)
                    .expect("settle");

                if mode == SyncMode::PullOnly {
                    // The queue undoes the move of this device.
                    assert!(matches!(outcome, CloudMove::FileByFile(_)), "{outcome:?}");
                    assert!(moved.exists() && !cloud.exists());
                    assert!(fixture.state_db.name_carries().expect("read").is_empty());
                } else {
                    assert_eq!(outcome, CloudMove::OwedToCloud(moved.clone()), "{mode:?}");
                    assert_eq!(
                        fixture.state_db.name_carries().expect("read"),
                        vec![NameCarry {
                            new: moved.clone(),
                            rows_at: old.clone(),
                            cloud_at: cloud,
                        }]
                    );
                }
            }
        }
    }

    /// A rule hid the entry, it left this device, and another device moved it
    /// in the cloud. What is here with the size and the time of its rows is
    /// not the entry, wherever it is: a move would give it the cloud object.
    #[test]
    fn an_entry_that_left_under_a_rule_is_no_other_one_with_its_size_and_time() {
        for is_folder in [true, false] {
            for new_place in [
                "next to it",
                "in another folder",
                "at the place in the cloud",
            ] {
                let mut fixture = Fixture::new();
                let root = fixture.root.clone();
                let (old, moved) = moved_into_another_folder(&mut fixture, is_folder);
                let cloud = root.join("Pictures");
                let other = match new_place {
                    "next to it" => old.with_file_name("other"),
                    "in another folder" => moved.clone(),
                    _ => cloud.clone(),
                };
                fs::rename(&moved, &other).expect("the other entry");
                fixture.queue(&other, PendingIntentKind::Upload);
                let settle = |fixture: &mut Fixture| {
                    fixture
                        .renames(SyncMode::TwoWay)
                        .settle(&old, &cloud, is_folder, None)
                        .expect("settle")
                };
                fixture
                    .state_db
                    .mark_sync_index_hidden(&old, now())
                    .expect("mark");

                let outcome = settle(&mut fixture);

                assert!(
                    matches!(outcome, CloudMove::FileByFile(_)),
                    "{new_place}, folder: {is_folder}: {outcome:?}"
                );
                assert!(fixture.state_db.name_carries().expect("read").is_empty());
            }
        }
    }

    #[test]
    fn two_queued_entries_that_could_be_the_moved_one_pair_none() {
        let mut fixture = Fixture::new();
        let root = fixture.root.clone();
        let (old, moved) = moved_into_another_folder(&mut fixture, true);
        // A copy of the folder that keeps the times of its files.
        let copy = root.join("Backup/Photos");
        let mut batch = Vec::new();
        for name in ["a.jpg", "2026/b.jpg"] {
            let file = copy.join(name);
            fs::create_dir_all(file.parent().expect("folder")).expect("folder");
            fs::copy(moved.join(name), &file).expect("copy");
            let modified = fs::metadata(moved.join(name))
                .and_then(|metadata| metadata.modified())
                .expect("time");
            fs::File::options()
                .write(true)
                .open(&file)
                .and_then(|file| file.set_modified(modified))
                .expect("time");
            batch.push((moved.join(name), PendingIntentKind::Upload, now()));
            batch.push((file, PendingIntentKind::Upload, now()));
        }
        fixture
            .state_db
            .enqueue_intents_coalesced(&batch, crate::safeguards::IntentSource::Fresh)
            .expect("queue");

        let outcome = fixture
            .renames(SyncMode::TwoWay)
            .settle(&old, &root.join("Pictures"), true, None)
            .expect("settle");

        assert!(matches!(outcome, CloudMove::FileByFile(_)), "{outcome:?}");
        assert!(fixture.state_db.name_carries().expect("read").is_empty());
    }

    #[test]
    fn a_name_that_this_device_gave_other_capitals_is_the_entry_and_a_copy_next_to_it_is_not() {
        for is_folder in [true, false] {
            for mode in [SyncMode::TwoWay, SyncMode::PushOnly, SyncMode::PullOnly] {
                let mut fixture = Fixture::new();
                if !crate::name_collision::folds_case_at(&fixture.root) {
                    return;
                }
                let root = fixture.root.clone();
                let synced_time = now() - Duration::from_secs(3_600);
                let (old, respelled, copy, cloud) = if is_folder {
                    synced_at(&mut fixture, "Photos/a.jpg", b"aaa", synced_time);
                    synced_at(&mut fixture, "Photos/b.jpg", b"bbbb", synced_time);
                    // A copy of the folder that keeps the times of its
                    // files: what the index rows describe.
                    for name in ["a.jpg", "b.jpg"] {
                        let file = root.join("Photos copy").join(name);
                        fs::create_dir_all(file.parent().expect("folder")).expect("folder");
                        fs::copy(root.join("Photos").join(name), &file).expect("copy");
                        fs::File::options()
                            .write(true)
                            .open(&file)
                            .and_then(|file| file.set_modified(synced_time))
                            .expect("time");
                    }
                    ("Photos", "photos", "Photos copy", "Pictures")
                } else {
                    synced_at(&mut fixture, "report.txt", b"the report", synced_time);
                    fs::copy(root.join("report.txt"), root.join("report copy.txt")).expect("copy");
                    fs::File::options()
                        .write(true)
                        .open(root.join("report copy.txt"))
                        .and_then(|file| file.set_modified(synced_time))
                        .expect("time");
                    ("report.txt", "REPORT.txt", "report copy.txt", "final.txt")
                };
                // This device changes the capitals and edits what is
                // under the new spelling, then the cloud renames it.
                fs::rename(root.join(old), root.join(respelled)).expect("other capitals");
                let edited = if is_folder {
                    root.join(respelled).join("a.jpg")
                } else {
                    root.join(respelled)
                };
                fs::write(&edited, b"edited here").expect("edit");

                let outcome = fixture
                    .renames(mode)
                    .settle(&root.join(old), &root.join(cloud), is_folder, None)
                    .expect("settle");

                assert!(root.join(copy).exists(), "{mode:?}: the copy stays");
                if mode == SyncMode::PullOnly {
                    assert_eq!(outcome, CloudMove::RenamedOnDevice, "{mode:?}");
                    assert_eq!(
                        fs::read(if is_folder {
                            root.join(cloud).join("a.jpg")
                        } else {
                            root.join(cloud)
                        })
                        .expect("read"),
                        b"edited here"
                    );
                } else {
                    assert_eq!(
                        outcome,
                        CloudMove::OwedToCloud(root.join(respelled)),
                        "{mode:?}"
                    );
                    assert_eq!(
                        fixture.state_db.name_carries().expect("read"),
                        vec![NameCarry {
                            new: root.join(respelled),
                            rows_at: root.join(old),
                            cloud_at: root.join(cloud),
                        }]
                    );
                }
            }
        }
    }

    #[test]
    fn push_only_owes_the_cloud_a_move_back_when_only_the_cloud_changed() {
        let mut fixture = Fixture::new();
        fixture.synced("Photos/a.jpg", b"aaa");
        let root = fixture.root.clone();

        let outcome = fixture
            .renames(SyncMode::PushOnly)
            .settle(&root.join("Photos"), &root.join("Pictures"), true, None)
            .expect("settle");

        assert_eq!(outcome, CloudMove::OwedToCloud(root.join("Photos")));
        assert!(root.join("Photos/a.jpg").exists(), "nothing moved here");
        assert_eq!(
            fixture.state_db.name_carries().expect("read"),
            vec![NameCarry {
                new: root.join("Photos"),
                rows_at: root.join("Photos"),
                cloud_at: root.join("Pictures"),
            }]
        );
    }

    #[test]
    fn an_entry_that_this_device_removed_or_that_two_entries_could_be_is_not_paired() {
        let mut fixture = Fixture::new();
        fixture.synced("report.txt", b"the report");
        let root = fixture.root.clone();
        // The file is gone from this device, and nothing took its place.
        fs::remove_file(root.join("report.txt")).expect("removed here");
        let removed = fixture
            .renames(SyncMode::TwoWay)
            .settle(
                &root.join("report.txt"),
                &root.join("final.txt"),
                false,
                None,
            )
            .expect("settle");
        assert!(matches!(removed, CloudMove::FileByFile(_)), "{removed:?}");
        assert!(fixture.has_row("report.txt"), "the row is not moved");

        // Two copies with the size and the time of the row.
        let mut fixture = Fixture::new();
        let original = fixture.synced("report.txt", b"the report");
        let root = fixture.root.clone();
        let modified = fs::metadata(&original)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        for name in ["one.txt", "two.txt"] {
            fs::write(root.join(name), b"the report").expect("copy");
            fs::File::options()
                .write(true)
                .open(root.join(name))
                .and_then(|file| file.set_modified(modified))
                .expect("same time");
        }
        fs::remove_file(&original).expect("removed here");
        let unclear = fixture
            .renames(SyncMode::TwoWay)
            .settle(&original, &root.join("final.txt"), false, None)
            .expect("settle");
        assert!(matches!(unclear, CloudMove::FileByFile(_)), "{unclear:?}");
        assert!(fixture.state_db.name_carries().expect("read").is_empty());
    }

    /// What the look for a renamed folder is asked with: nothing is
    /// out of sync.
    fn nothing_left_out(_folder: &Path) -> bool {
        false
    }

    /// The look for a renamed folder, from the file `name` that has no
    /// row and holds `body`.
    fn folder_of(
        fixture: &Fixture,
        pairs: &mut FolderPairs,
        name: &str,
    ) -> Option<(PathBuf, PathBuf)> {
        let file = fixture.root.join(name);
        let size = fs::metadata(&file).expect("the file").len();
        folder_renamed_on_this_device(
            &fixture.state_db,
            &fixture.root,
            &file,
            "hash",
            size,
            &nothing_left_out,
            pairs,
        )
        .expect("look")
    }

    #[test]
    fn a_folder_renamed_on_this_device_is_found_from_one_file_under_its_new_name() {
        let mut fixture = Fixture::new();
        fixture.synced("Photos/a.jpg", b"aaa");
        fixture.synced("Photos/2026/b.jpg", b"bbbb");
        fixture.synced("Other/a.jpg", b"aaa");
        let root = fixture.root.clone();
        fs::rename(root.join("Photos"), root.join("Pics")).expect("local rename");
        let renamed = Some((root.join("Photos"), root.join("Pics")));

        // A file at the top of the folder, and one in a folder of it:
        // both name the folder that was renamed, not one below it.
        let mut pairs = FolderPairs::default();
        assert_eq!(folder_of(&fixture, &mut pairs, "Pics/a.jpg"), renamed);
        assert_eq!(folder_of(&fixture, &mut pairs, "Pics/2026/b.jpg"), renamed);

        // A folder that moved into a new folder.
        fs::create_dir_all(root.join("Archive/2025")).expect("new folders");
        fs::rename(root.join("Pics"), root.join("Archive/2025/Photos")).expect("local move");
        assert_eq!(
            folder_of(&fixture, &mut pairs, "Archive/2025/Photos/2026/b.jpg"),
            Some((root.join("Photos"), root.join("Archive/2025/Photos")))
        );
    }

    #[test]
    fn a_file_that_is_no_file_of_a_renamed_folder_pairs_none() {
        let mut fixture = Fixture::new();
        fixture.synced("Photos/a.jpg", b"aaa");
        fixture.synced("Photos/b.jpg", b"bbbb");
        fixture.synced("Albums/c.jpg", b"ccccc");
        let root = fixture.root.clone();
        let mut pairs = FolderPairs::default();

        // The file moved into a folder that the index knows: a new
        // file of that folder, and no new name of a folder.
        fs::rename(root.join("Photos/a.jpg"), root.join("Albums/a.jpg")).expect("move");
        assert_eq!(folder_of(&fixture, &mut pairs, "Albums/a.jpg"), None);

        // The file got another name too: its place is not the place of
        // the index row, so nothing says which folder it came from.
        fs::create_dir(root.join("New")).expect("folder");
        fs::rename(root.join("Albums/a.jpg"), root.join("New/z.jpg")).expect("move");
        assert_eq!(folder_of(&fixture, &mut pairs, "New/z.jpg"), None);

        // A copy of the folder, with the folder still where it was.
        fs::rename(root.join("New/z.jpg"), root.join("Photos/a.jpg")).expect("back");
        fs::create_dir(root.join("Copy")).expect("folder");
        for name in ["a.jpg", "b.jpg"] {
            fs::copy(root.join("Photos").join(name), root.join("Copy").join(name)).expect("copy");
        }
        assert_eq!(folder_of(&fixture, &mut pairs, "Copy/a.jpg"), None);
    }

    #[test]
    fn a_folder_that_is_out_of_sync_takes_part_in_no_move() {
        let mut fixture = Fixture::new();
        fixture.synced("Photos/a.jpg", b"aaa");
        let root = fixture.root.clone();
        fs::rename(root.join("Photos"), root.join("Pics")).expect("local rename");
        let look = |fixture: &Fixture, left_out: &dyn Fn(&Path) -> bool| {
            folder_renamed_on_this_device(
                &fixture.state_db,
                &root,
                &root.join("Pics/a.jpg"),
                "hash",
                3,
                left_out,
                &mut FolderPairs::default(),
            )
            .expect("look")
        };

        // An ignore rule, or a disk, at the old name or at the new one.
        assert_eq!(look(&fixture, &|folder| folder.ends_with("Photos")), None);
        assert_eq!(look(&fixture, &|folder| folder.ends_with("Pics")), None);
        assert!(look(&fixture, &nothing_left_out).is_some());

        // The rows of the old name were out of sight: they say nothing
        // about what this device did to the files in that time.
        fixture
            .state_db
            .mark_sync_index_hidden(&root.join("Photos"), now())
            .expect("mark");
        assert_eq!(look(&fixture, &nothing_left_out), None);
    }

    #[test]
    fn the_answer_for_a_pair_of_folders_is_kept_until_it_is_forgotten() {
        let mut fixture = Fixture::new();
        let synced = fixture.synced("Photos/a.jpg", b"aaa");
        fixture.synced("Photos/b.jpg", b"bbbb");
        let root = fixture.root.clone();
        let modified = fs::metadata(&synced)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        fs::rename(root.join("Photos"), root.join("Pics")).expect("local rename");
        // A file of the folder changed: what is under the new name is
        // not what the index rows describe.
        fs::write(root.join("Pics/a.jpg"), b"edited").expect("edit");
        let mut pairs = FolderPairs::default();
        assert_eq!(folder_of(&fixture, &mut pairs, "Pics/b.jpg"), None);

        // The file is as the row holds it again. The files are not
        // read a second time for the pair: the answer stands.
        fs::write(root.join("Pics/a.jpg"), b"aaa").expect("as it was");
        fs::File::options()
            .write(true)
            .open(root.join("Pics/a.jpg"))
            .and_then(|file| file.set_modified(modified))
            .expect("the time it had");
        assert_eq!(folder_of(&fixture, &mut pairs, "Pics/b.jpg"), None);

        // An intent for a file of another folder completed: the
        // answer stands.
        forget(&fixture, &mut pairs, &root.join("Albums/c.jpg"));
        assert_eq!(folder_of(&fixture, &mut pairs, "Pics/b.jpg"), None);
        // An intent under one of the two folders completed: the index
        // rows of the pair can have changed.
        forget(&fixture, &mut pairs, &root.join("Pics/a.jpg"));
        let renamed = Some((root.join("Photos"), root.join("Pics")));
        assert_eq!(folder_of(&fixture, &mut pairs, "Pics/b.jpg"), renamed);

        // A pair whose move the cloud refused is not found again while
        // its index rows are under the old name, whatever completes.
        pairs.give_up(&root.join("Photos"), &root.join("Pics"));
        forget(&fixture, &mut pairs, &root.join("Pics/a.jpg"));
        forget(&fixture, &mut pairs, &root);
        assert_eq!(folder_of(&fixture, &mut pairs, "Pics/b.jpg"), None);

        // The files went one by one, and their rows are under the new
        // name. The user gives the folder its old name back, the rows
        // follow it, and then the new name again: that rename is found.
        fixture
            .state_db
            .rekey_sync_index_under(&root.join("Photos"), &root.join("Pics"))
            .expect("rows under the new name");
        forget(&fixture, &mut pairs, &root.join("Pics/b.jpg"));
        fs::rename(root.join("Pics"), root.join("Photos")).expect("the old name back");
        fixture
            .state_db
            .rekey_sync_index_under(&root.join("Pics"), &root.join("Photos"))
            .expect("rows under the old name");
        forget(&fixture, &mut pairs, &root.join("Photos/b.jpg"));
        fs::rename(root.join("Photos"), root.join("Pics")).expect("the new name again");
        assert_eq!(folder_of(&fixture, &mut pairs, "Pics/b.jpg"), renamed);
    }

    /// What a completed intent for `path` does to the answers.
    fn forget(fixture: &Fixture, pairs: &mut FolderPairs, path: &Path) {
        pairs
            .forget_answers_about(&fixture.state_db, path)
            .expect("forget");
    }

    #[test]
    fn a_folder_that_left_is_paired_with_the_one_folder_next_to_it_that_holds_its_files() {
        let mut fixture = Fixture::new();
        fixture.synced("Library/Photos/a.jpg", b"aaa");
        fixture.synced("Library/Photos/2026/b.jpg", b"bbbb");
        fixture.synced("Library/Albums/c.jpg", b"ccccc");
        let library = fixture.root.join("Library");
        fs::write(library.join("notes.txt"), b"a file next to it").expect("file");
        fs::create_dir(library.join("Empty")).expect("a folder that holds nothing");
        fs::rename(library.join("Photos"), library.join("Pics")).expect("local rename");
        let next_to = |fixture: &Fixture, pairs: &mut FolderPairs, gone: &str| {
            pairs
                .new_name_next_to(
                    &fixture.state_db,
                    None,
                    &fixture.root,
                    &library.join(gone),
                    &nothing_left_out,
                )
                .expect("look")
        };

        let mut pairs = FolderPairs::default();
        assert_eq!(
            next_to(&fixture, &mut pairs, "Photos"),
            Some(library.join("Pics"))
        );
        // A folder that is on this device left nothing.
        assert_eq!(next_to(&fixture, &mut pairs, "Albums"), None);

        // A folder that moved into another folder has no new name next
        // to the old one; one of its files finds it.
        fs::rename(library.join("Pics"), library.join("Empty/Pics")).expect("local move");
        let mut pairs = FolderPairs::default();
        assert_eq!(next_to(&fixture, &mut pairs, "Photos"), None);
        // The answer stands until an intent completes in the folder
        // that held the old name.
        fs::rename(library.join("Empty/Pics"), library.join("Pics")).expect("back next to it");
        assert_eq!(next_to(&fixture, &mut pairs, "Photos"), None);
        forget(&fixture, &mut pairs, &fixture.root.join("Elsewhere/d.jpg"));
        assert_eq!(next_to(&fixture, &mut pairs, "Photos"), None);
        forget(&fixture, &mut pairs, &library.join("Pics/a.jpg"));
        assert_eq!(
            next_to(&fixture, &mut pairs, "Photos"),
            Some(library.join("Pics"))
        );
    }

    /// A file on this device with an index row that holds the time
    /// `modified`, so that two files can be alike to the millisecond.
    fn synced_at(fixture: &mut Fixture, name: &str, body: &[u8], modified: SystemTime) {
        let path = fixture.root.join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("folders");
        fs::write(&path, body).expect("seed");
        fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(modified))
            .expect("time");
        fixture
            .state_db
            .set_sync_index(
                &path,
                "hash",
                body.len() as u64,
                Some(modified),
                None,
                "op",
                now(),
            )
            .expect("index");
    }

    #[test]
    fn two_folders_that_could_be_the_old_name_pair_none() {
        let mut fixture = Fixture::new();
        // Two folders from one template: the same files, to the
        // millisecond.
        for folder in ["ProjectA", "ProjectB"] {
            synced_at(
                &mut fixture,
                &format!("{folder}/main.txt"),
                b"template",
                now(),
            );
        }
        let root = fixture.root.clone();
        fs::create_dir(root.join("Elsewhere")).expect("folder");
        fs::rename(root.join("ProjectA"), root.join("Elsewhere/New")).expect("local move");
        fs::remove_dir_all(root.join("ProjectB")).expect("removed here");

        let mut pairs = FolderPairs::default();
        assert_eq!(
            folder_of(&fixture, &mut pairs, "Elsewhere/New/main.txt"),
            None
        );
        // With one of the two on this device, the other is the one.
        fs::create_dir(root.join("ProjectB")).expect("it is back");
        let mut pairs = FolderPairs::default();
        assert_eq!(
            folder_of(&fixture, &mut pairs, "Elsewhere/New/main.txt"),
            Some((root.join("ProjectA"), root.join("Elsewhere/New")))
        );
    }

    /// The look of the upload gate for the old place of a folder, from
    /// the new file `name`, in a tick of its own.
    fn gate(
        fixture: &Fixture,
        pairs: &mut FolderPairs,
        name: &str,
        left_out: &dyn Fn(&Path) -> bool,
    ) -> Option<(PathBuf, PathBuf)> {
        pairs.forget_what_a_tick_read();
        folder_moved_to_a_place_of_new_files(
            &fixture.state_db,
            &fixture.root,
            &fixture.root.join(name),
            "the hash of a new file",
            left_out,
            pairs,
        )
        .expect("look")
    }

    fn queue_deletion_of(fixture: &mut Fixture, name: &str) {
        fixture
            .state_db
            .enqueue_intents_coalesced(
                &[(fixture.root.join(name), PendingIntentKind::Delete, now())],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("queue");
    }

    #[test]
    fn a_new_file_pairs_a_queued_folder_deletion_only_on_clear_evidence() {
        let mut fixture = Fixture::new();
        for folder in ["Photos", "Copy"] {
            synced_at(&mut fixture, &format!("{folder}/a.jpg"), b"aaa", now());
            synced_at(
                &mut fixture,
                &format!("{folder}/2026/b.jpg"),
                b"bbbb",
                now(),
            );
        }
        let root = fixture.root.clone();
        fs::create_dir(root.join("Archive")).expect("new folder");
        fs::rename(root.join("Photos"), root.join("Archive/Photos")).expect("local move");
        fs::write(root.join("Archive/Photos/new.jpg"), b"new").expect("new file");
        let new_file = "Archive/Photos/new.jpg";
        let moved = Some((root.join("Photos"), root.join("Archive/Photos")));
        let mut pairs = FolderPairs::default();

        // With no folder deletion queued, the new file pairs nothing.
        assert_eq!(
            gate(&fixture, &mut pairs, new_file, &nothing_left_out),
            None
        );
        queue_deletion_of(&mut fixture, "Photos");
        assert_eq!(
            gate(&fixture, &mut pairs, new_file, &nothing_left_out),
            moved
        );

        // A file with the size and the time of its row and another content
        // is in another folder.
        let mut other_pairs = FolderPairs::default();
        let same_shape = "Archive/Photos/a.jpg";
        assert_eq!(
            gate(&fixture, &mut other_pairs, same_shape, &nothing_left_out),
            None
        );

        // A folder that is out of sync, at the old place or at the new
        // one, takes part in no move.
        let old = root.join("Photos");
        let new = root.join("Archive/Photos");
        assert_eq!(
            gate(&fixture, &mut pairs, new_file, &|folder| folder == old),
            None
        );
        assert_eq!(
            gate(&fixture, &mut pairs, new_file, &|folder| folder == new),
            None
        );

        // A folder that is back at the old place did not leave.
        fs::create_dir(root.join("Photos")).expect("back");
        assert_eq!(
            gate(&fixture, &mut pairs, new_file, &nothing_left_out),
            None
        );
        vapor_platform::fs_ops::remove_empty_folder(&root.join("Photos")).expect("gone again");
        assert_eq!(
            gate(&fixture, &mut pairs, new_file, &nothing_left_out),
            moved
        );

        // A move that was given up is not asked for again.
        pairs.give_up(&root.join("Photos"), &root.join("Archive/Photos"));
        assert_eq!(
            gate(&fixture, &mut pairs, new_file, &nothing_left_out),
            None
        );

        // Two folders that left could each be the old place: nothing
        // says which.
        let mut pairs = FolderPairs::default();
        fs::remove_dir_all(root.join("Copy")).expect("removed here");
        queue_deletion_of(&mut fixture, "Copy");
        assert_eq!(
            gate(&fixture, &mut pairs, new_file, &nothing_left_out),
            None
        );
        fs::create_dir(root.join("Copy")).expect("it is back");
        assert_eq!(
            gate(&fixture, &mut pairs, new_file, &nothing_left_out),
            moved
        );

        // A folder that the index knows holds a new file, and is no new
        // place of another folder.
        synced_at(&mut fixture, "Archive/Photos/old.jpg", b"old", now());
        let mut pairs = FolderPairs::default();
        assert_eq!(
            gate(&fixture, &mut pairs, new_file, &nothing_left_out),
            None
        );
    }

    #[test]
    fn a_folder_that_got_other_capitals_did_not_leave() {
        let mut fixture = Fixture::new();
        if !crate::name_collision::folds_case_at(&fixture.root) {
            return;
        }
        synced_at(&mut fixture, "Photos/main.txt", b"a photo", now());
        let root = fixture.root.clone();
        // The folder got other capitals, and its file went one folder
        // down. On this volume the old spelling still names the
        // folder, so nothing left: the new spelling is the matter of
        // the move by spelling, and the nested folder is a new one.
        fs::rename(root.join("Photos"), root.join("photos")).expect("other capitals");
        fs::create_dir(root.join("photos/Nested")).expect("folder");
        fs::rename(
            root.join("photos/main.txt"),
            root.join("photos/Nested/main.txt"),
        )
        .expect("local move");

        let mut pairs = FolderPairs::default();
        assert_eq!(
            folder_of(&fixture, &mut pairs, "photos/Nested/main.txt"),
            None
        );
    }

    #[test]
    fn a_folder_is_found_among_many_that_hold_a_file_of_one_name_and_content() {
        let mut fixture = Fixture::new();
        for number in 0..40 {
            synced_at(
                &mut fixture,
                &format!("pkg{number:02}/__init__.py"),
                b"",
                now(),
            );
        }
        let root = fixture.root.clone();
        fs::create_dir(root.join("archive")).expect("folder");
        fs::rename(root.join("pkg39"), root.join("archive/pkg39")).expect("local move");

        // Thirty-nine folders with that file are on this device. The
        // one that left is not lost among them.
        let mut pairs = FolderPairs::default();
        assert_eq!(
            folder_of(&fixture, &mut pairs, "archive/pkg39/__init__.py"),
            Some((root.join("pkg39"), root.join("archive/pkg39")))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_behind_a_link_is_no_file_of_the_folder() {
        let mut fixture = Fixture::new();
        fixture.synced("Photos/sub/a.jpg", b"aaa");
        let root = fixture.root.clone();
        // The folder left the synced folder, and a new folder holds a
        // link to a folder of it.
        let outside = root.parent().expect("temp").join("outside");
        fs::rename(root.join("Photos"), &outside).expect("moved out");
        fs::create_dir(root.join("Shortcut")).expect("folder");
        std::os::unix::fs::symlink(outside.join("sub"), root.join("Shortcut/sub")).expect("link");
        assert!(
            root.join("Shortcut/sub/a.jpg").exists(),
            "the link leads there"
        );

        assert!(
            !holds_what_the_index_describes(
                &fixture.state_db,
                &root.join("Shortcut"),
                &root.join("Photos"),
                true
            )
            .expect("look")
        );
        let mut pairs = FolderPairs::default();
        assert_eq!(
            pairs
                .new_name_next_to(
                    &fixture.state_db,
                    None,
                    &fixture.root,
                    &root.join("Photos"),
                    &nothing_left_out
                )
                .expect("look"),
            None
        );
    }

    #[test]
    fn a_move_that_is_owed_at_under_or_above_a_name_is_in_the_way() {
        let mut fixture = Fixture::new();
        let root = fixture.root.clone();
        let first = NameCarry {
            new: root.join("Pics"),
            rows_at: root.join("Photos"),
            cloud_at: root.join("Pictures"),
        };
        assert!(fixture.owe(&first.new, &first.rows_at, &first.cloud_at));
        let mut may_owe = |old: &str, new: &str| {
            let (old, new) = (root.join(old), root.join(new));
            fixture.owe(&new, &old, &old)
        };
        // The same rows, the same name, a folder in one of them, and
        // the place of the cloud object.
        assert!(!may_owe("Photos", "Other"));
        assert!(!may_owe("Albums", "Pics"));
        assert!(!may_owe("Photos/2026", "Old2026"));
        assert!(!may_owe("Albums", "Pictures/Albums"));
        // A name that starts with the same letters is another name.
        assert!(may_owe("Photos-old", "Pics-old"));
        assert!(may_owe("Albums", "Shots"));
        // The same move again is no other move, and nothing else is
        // replaced: the record of each move stays.
        assert!(fixture.owe(&first.new, &first.rows_at, &first.cloud_at));
        assert_eq!(fixture.state_db.name_carries().expect("read").len(), 3);
        // A name that the cloud cannot hold gets no record: no intent
        // could make the move.
        let outside = root.parent().expect("temp").join("elsewhere");
        assert!(!fixture.owe(&outside, &root.join("Docs"), &root.join("Docs")));
    }

    #[test]
    fn an_object_with_another_id_than_the_index_holds_pairs_nothing() {
        // This device renamed the entry. The cloud then moved an object
        // from the old path that is another one: the entry had left that
        // path, and a new object took it. Its id says so.
        for is_folder in [true, false] {
            for owed in [false, true] {
                let mut fixture = Fixture::new();
                let root = fixture.root.clone();
                let (old, new, id) = if is_folder {
                    fixture.synced("Photos/a.jpg", b"aaa");
                    fixture
                        .state_db
                        .record_synced_folder(&root.join("Photos"), "id-photos", now())
                        .expect("folder id");
                    (root.join("Photos"), root.join("Pics"), "id-photos")
                } else {
                    let file = fixture.synced("report.txt", b"the report");
                    fixture
                        .state_db
                        .set_sync_index_remote_id(&file, "id-report")
                        .expect("file id");
                    (file, root.join("mine.txt"), "id-report")
                };
                fs::rename(&old, &new).expect("renamed here");
                if owed {
                    assert!(fixture.owe(&new, &old, &old));
                }
                let owed_before = fixture.state_db.name_carries().expect("read");
                let case = format!("folder: {is_folder}, owed: {owed}");

                let other = fixture
                    .renames(SyncMode::TwoWay)
                    .settle(&old, &root.join("Taxes"), is_folder, Some("id-taxes"))
                    .expect("settle");

                assert!(
                    matches!(other, CloudMove::FileByFile(_)),
                    "{case}: {other:?}"
                );
                assert_eq!(
                    fixture.state_db.name_carries().expect("read"),
                    owed_before,
                    "{case}: the move that this device owes stays as it was"
                );
                assert!(fixture.renamed.is_empty() && new.exists(), "{case}");

                // The object of the index pairs.
                let same = fixture
                    .renames(SyncMode::TwoWay)
                    .settle(&old, &root.join("Pictures"), is_folder, Some(id))
                    .expect("settle");
                assert_eq!(same, CloudMove::OwedToCloud(new.clone()), "{case}");
            }
        }
    }

    /// On a volume that folds names, a folder with other capitals is the one of
    /// the rows. Another folder with that name is not, where the volume tells
    /// the two apart.
    #[test]
    fn another_folder_with_other_capitals_is_not_the_one_of_the_rows() {
        let mut fixture = Fixture::new();
        let root = fixture.root.clone();
        if !crate::name_collision::folds_case_at(&root) {
            return;
        }
        fixture.synced("Photos/a.jpg", b"aaa");
        let (rows_at, here) = (root.join("Photos"), root.join("photos"));
        fixture
            .state_db
            .record_synced_folder(&rows_at, "id-photos", now())
            .expect("folder id");
        let is_known = crate::root_identity::what_tells_a_folder_inside(&rows_at).is_some();
        fs::rename(&rows_at, &here).expect("other capitals");
        assert!(is_surely_the_entry(&fixture.state_db, &rows_at, &here).expect("look"));

        fs::rename(&here, root.join("old")).expect("away");
        fs::create_dir(&here).expect("another folder");
        let is_the_entry = is_surely_the_entry(&fixture.state_db, &rows_at, &here);
        assert_eq!(is_the_entry.expect("look"), !is_known);
    }

    #[test]
    fn a_move_from_the_path_of_the_rows_of_an_owed_move_takes_that_move_along() {
        // This device renamed `Photos` to `Pics`, and the cloud renamed
        // it to `Pictures`: a move is owed from `Pictures`. The cloud
        // renames it again, and the change names the path of the index
        // (a scan finds the folder by its id, or a feed that a restart
        // gave the ids of the index), with the id of the index.
        for second in ["Images", "Pics"] {
            let mut fixture = Fixture::new();
            let root = fixture.root.clone();
            fixture.synced("Photos/a.jpg", b"aaa");
            fixture
                .state_db
                .record_synced_folder(&root.join("Photos"), "id-photos", now())
                .expect("folder id");
            fs::rename(root.join("Photos"), root.join("Pics")).expect("renamed here");
            assert!(fixture.owe(
                &root.join("Pics"),
                &root.join("Photos"),
                &root.join("Pictures")
            ));

            let moved = fixture
                .renames(SyncMode::TwoWay)
                .settle(
                    &root.join("Photos"),
                    &root.join(second),
                    true,
                    Some("id-photos"),
                )
                .expect("settle");

            if second == "Pics" {
                // With no number of the folder, the two sides are compared as
                // a pair with no row.
                let is_known =
                    crate::root_identity::what_tells_a_folder_inside(&root.join("Pics")).is_some();
                let expected = match is_known {
                    true => CloudMove::RenamedOnDevice,
                    false => CloudMove::AlreadyThere,
                };
                assert_eq!(moved, expected);
                assert!(fixture.state_db.name_carries().expect("read").is_empty());
                assert_eq!(fixture.has_row("Pics/a.jpg"), is_known);
                assert!(!fixture.has_row("Photos/a.jpg"));
            } else {
                assert_eq!(moved, CloudMove::OwedToCloud(root.join("Pics")));
                assert_eq!(
                    fixture.state_db.name_carries().expect("read"),
                    vec![NameCarry {
                        new: root.join("Pics"),
                        rows_at: root.join("Photos"),
                        cloud_at: root.join("Images"),
                    }]
                );
            }
        }
    }

    #[test]
    fn a_new_folder_at_the_path_of_the_index_is_not_the_folder_that_the_cloud_moved() {
        // `Photos` left this device and the cloud, and its rows and its
        // id stayed. The user made a new `Photos`. The cloud moves the
        // old folder: the new one is not it, with the id of the change
        // or with none.
        for mode in [SyncMode::TwoWay, SyncMode::PullOnly, SyncMode::PushOnly] {
            for id in [Some("id-photos"), None] {
                for with_a_file in [false, true] {
                    let case = format!("{mode:?}, id: {id:?}, a file: {with_a_file}");
                    let mut fixture = Fixture::new();
                    let root = fixture.root.clone();
                    fixture.synced("Photos/a.jpg", b"aaa");
                    fixture
                        .state_db
                        .record_synced_folder(&root.join("Photos"), "id-photos", now())
                        .expect("folder id");
                    fs::remove_dir_all(root.join("Photos")).expect("removed here");
                    fs::create_dir(root.join("Photos")).expect("a new folder");
                    if with_a_file {
                        fs::write(root.join("Photos/new.txt"), b"new").expect("a new file");
                    }

                    let outcome = fixture
                        .renames(mode)
                        .settle(&root.join("Photos"), &root.join("Pictures"), true, id)
                        .expect("settle");

                    assert!(
                        matches!(outcome, CloudMove::FileByFile(_)),
                        "{case}: {outcome:?}"
                    );
                    assert!(fixture.renamed.is_empty(), "{case}");
                    assert!(fixture.state_db.name_carries().expect("read").is_empty());
                    assert!(root.join("Photos").is_dir(), "{case}");
                    assert!(!root.join("Pictures").exists(), "{case}");
                    assert_eq!(root.join("Photos/new.txt").is_file(), with_a_file, "{case}");
                    assert!(fixture.has_row("Photos/a.jpg"), "{case}: the rows stay");
                }
            }
        }
    }

    #[test]
    fn a_folder_at_the_path_of_the_index_with_no_indexed_file_is_renamed() {
        // A synced folder that the index holds no file of: its files
        // left both sides, or it holds folders only. Nothing shows that
        // it is the one, and nothing of it can go to a trash: it takes
        // the cloud's name, with what it holds.
        for inside in ["", "2026", "new.txt"] {
            let mut fixture = Fixture::new();
            let root = fixture.root.clone();
            fs::create_dir(root.join("Photos")).expect("folder");
            fixture
                .state_db
                .record_synced_folder(&root.join("Photos"), "id-photos", now())
                .expect("folder id");
            match inside {
                "" => {}
                "2026" => fs::create_dir(root.join("Photos/2026")).expect("a folder in it"),
                _ => fs::write(root.join("Photos").join(inside), b"new").expect("a file in it"),
            }

            let outcome = fixture
                .renames(SyncMode::TwoWay)
                .settle(
                    &root.join("Photos"),
                    &root.join("Pictures"),
                    true,
                    Some("id-photos"),
                )
                .expect("settle");

            assert_eq!(outcome, CloudMove::RenamedOnDevice, "{inside:?}");
            assert!(!root.join("Photos").exists(), "{inside:?}");
            assert!(root.join("Pictures").join(inside).exists(), "{inside:?}");
        }
    }

    #[test]
    fn a_rename_in_the_cloud_takes_no_entry_that_another_owed_move_holds() {
        // Two synced folders with the same files. This device moved the
        // first one and removed the second. The cloud renames the second:
        // the queue holds the move of the first, whose entry holds what
        // the rows of the second describe.
        let mut fixture = Fixture::new();
        let root = fixture.root.clone();
        let synced_time = now() - Duration::from_secs(3_600);
        for folder in ["FolderA", "FolderB"] {
            synced_at(
                &mut fixture,
                &format!("{folder}/a.jpg"),
                b"aaa",
                synced_time,
            );
        }
        fs::create_dir(root.join("Archive")).expect("folder");
        fs::rename(root.join("FolderA"), root.join("Archive/FolderA")).expect("moved here");
        fs::remove_dir_all(root.join("FolderB")).expect("removed here");
        assert!(fixture.owe(
            &root.join("Archive/FolderA"),
            &root.join("FolderA"),
            &root.join("FolderA")
        ));
        let owed_before = fixture.state_db.name_carries().expect("read");

        let outcome = fixture
            .renames(SyncMode::TwoWay)
            .settle(&root.join("FolderB"), &root.join("CloudB"), true, None)
            .expect("settle");

        assert!(matches!(outcome, CloudMove::FileByFile(_)), "{outcome:?}");
        assert_eq!(
            fixture.state_db.name_carries().expect("read"),
            owed_before,
            "the move of the first folder stays as it was"
        );
    }

    #[test]
    fn a_folder_above_the_old_path_that_this_device_gave_other_capitals_is_no_candidate() {
        let mut fixture = Fixture::new();
        if !crate::name_collision::folds_case_at(&fixture.root) {
            return;
        }
        let root = fixture.root.clone();
        let synced_time = now() - Duration::from_secs(3_600);
        synced_at(&mut fixture, "Albums/Photos/a.jpg", b"aaa", synced_time);
        synced_at(&mut fixture, "Albums/other.jpg", b"other", synced_time);
        // Other capitals for the folder above, and the file of the old
        // folder one level up, with its time.
        fs::rename(root.join("Albums"), root.join("albums")).expect("other capitals");
        fs::rename(root.join("albums/Photos/a.jpg"), root.join("albums/a.jpg")).expect("moved");
        vapor_platform::fs_ops::remove_empty_folder(&root.join("albums/Photos"))
            .expect("removed here");
        fixture
            .state_db
            .enqueue_intents_coalesced(
                &[(root.join("albums/a.jpg"), PendingIntentKind::Upload, now())],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("queue");

        let outcome = fixture
            .renames(SyncMode::TwoWay)
            .settle(
                &root.join("Albums/Photos"),
                &root.join("Pictures"),
                true,
                None,
            )
            .expect("settle");

        assert!(matches!(outcome, CloudMove::FileByFile(_)), "{outcome:?}");
        assert!(fixture.state_db.name_carries().expect("read").is_empty());
    }

    #[test]
    fn an_answer_goes_when_an_intent_for_a_folder_above_the_pair_completes() {
        let mut fixture = Fixture::new();
        let synced = fixture.synced("Library/Photos/a.jpg", b"aaa");
        fixture.synced("Library/Photos/b.jpg", b"bbbb");
        let library = fixture.root.join("Library");
        let modified = fs::metadata(&synced)
            .and_then(|metadata| metadata.modified())
            .expect("time");
        fs::rename(library.join("Photos"), library.join("Pics")).expect("local rename");
        fs::write(library.join("Pics/a.jpg"), b"edited").expect("edit");
        let mut pairs = FolderPairs::default();
        assert_eq!(folder_of(&fixture, &mut pairs, "Library/Pics/b.jpg"), None);
        fs::write(library.join("Pics/a.jpg"), b"aaa").expect("as it was");
        fs::File::options()
            .write(true)
            .open(library.join("Pics/a.jpg"))
            .and_then(|file| file.set_modified(modified))
            .expect("the time it had");
        assert_eq!(folder_of(&fixture, &mut pairs, "Library/Pics/b.jpg"), None);

        // The intent was for the folder that holds both names.
        forget(&fixture, &mut pairs, &library);
        assert_eq!(
            folder_of(&fixture, &mut pairs, "Library/Pics/b.jpg"),
            Some((library.join("Photos"), library.join("Pics")))
        );
    }
}
