//! A cloud root that two devices made at the same moment.
//!
//! The walk to the cloud root makes each folder of the path that is
//! missing. Two devices that start one profile at the same moment both
//! find the path free, both make it, and the path then stands for the
//! folders that Drive made first. A device reads the path again after
//! its create and takes what the path names, which is the folder made
//! first when Drive shows it by then. The device of the later folders
//! takes them out again:
//!
//! - It took the folder made first as its root: its own folders hold
//!   nothing, and the highest one goes to the trash of Drive with the
//!   mark of a later twin, after a listing showed what they hold.
//! - It took its own folder, because the read after its create did not
//!   show the other one yet: what it put there moves into the folder
//!   made first, the engine takes that folder as the cloud root, and
//!   the own folder goes to the trash. The engine holds the profile
//!   while that runs ([`crate::Provider::root_merge`]).
//!
//! Only a folder that Vapor made, and that Drive made at most
//! [`TWIN_GRACE`] before the folder of this device, is the first one of
//! two. Any other folder at the path is not merged into: the engine
//! asks the user about it.
//!
//! The walk leaves one record for the folders that it made. Its check
//! runs at the first poll after the create, and again when the feed
//! shows a folder at the place of one of them, for [`TWIN_GRACE`]. A
//! merge that such a check starts is in the record, and acts from the
//! next poll or call on: the daemon has the record by then, so a run
//! that a stop cut goes on with it. It has [`TWIN_GRACE`] more: the record
//! lives [`ROOT_RECORD_LIFE`]. A merge that has not ended by then is
//! over, and its folders stay as they are; a folder that it put in the
//! trash comes back out. Only a Drive that does not answer, or that refuses
//! a step a few times, makes a record live longer: that folder is never left
//! in the trash with something in it that moved nowhere.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::super::{
    API_BASE, FILE_FIELDS, FOLDER_MIME, GdFile, GoogleDriveProvider, MY_DRIVE,
    REPLACED_WORK_ATTEMPTS, is_google_native_non_folder, names_the_path_first,
};
use super::{
    Budget, JOINS_PROPERTY, MADE_PROPERTY, TWIN_GRACE, TWIN_PROPERTY, TwinState, created_at,
    new_token, property,
};
use crate::{FollowUpChange, ProviderError, RootMerge, logging};

/// How long the record of the folders that a walk to the cloud root
/// made lives: its check is armed for [`TWIN_GRACE`] after the create,
/// and a merge that such a check starts has [`TWIN_GRACE`] more. A
/// merge whose time is over ends at the next step that Drive answers.
pub(in crate::gdrive) const ROOT_RECORD_LIFE: Duration =
    Duration::from_secs(2 * TWIN_GRACE.as_secs());

/// The most requests that the merge of one walk spends in a changes
/// poll, or in one call of [`crate::Provider::root_merge`]. It is no
/// part of what a poll has for its other checks: one pass takes two
/// requests for each folder of the path, and a path of four new folders
/// would never end its merge. The end of a merge can take three more:
/// its folder comes back out of the trash, and its mark goes.
const ROOT_MERGE_REQUESTS: usize = 64;

/// The most folders above a cloud root that a read of the end of its
/// merge goes through.
const MAX_ROOT_DEPTH: usize = 64;

/// What the daemon stores for the folders that one walk to the cloud
/// root made ([`crate::Provider::take_follow_up_changes`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum RootRecord {
    NewRoot(NewRoot),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NewRoot {
    /// The folder that holds the highest folder that the walk made.
    parent_id: String,
    /// The names of the folders that the walk made, the highest first.
    /// The last one is the cloud root.
    names: Vec<String>,
    /// The value of [`MADE_PROPERTY`] on each of them.
    token: String,
    /// When the walk made the first of them, in milliseconds since the
    /// Unix epoch.
    made_at_ms: u64,
    /// The ids of those folders, the highest first, as far as answers
    /// and the check gave them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ids: Vec<String>,
    /// The merge that the check started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    joins: Option<Join>,
}

/// One folder of a walk that is the later one of two under its name,
/// and goes into the other one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Join {
    /// The level of the folder in the record.
    level: usize,
    /// The folder that Drive made first.
    into: String,
}

/// A record of a walk to the cloud root, with every field set.
#[cfg(test)]
pub(super) fn record_of_a_walk(made_at_ms: u64) -> String {
    NewRoot {
        parent_id: "root".to_string(),
        names: vec!["Vapor".to_string(), "Sync".to_string()],
        token: "walk-token".to_string(),
        made_at_ms,
        ids: vec!["folder-vapor".to_string(), "folder-sync".to_string()],
        joins: Some(Join {
            level: 0,
            into: "folder-first".to_string(),
        }),
    }
    .text()
}

impl NewRoot {
    fn text(&self) -> String {
        serde_json::to_string(&RootRecord::NewRoot(self.clone())).expect("a record serializes")
    }

    /// How far the time of the record is from `now`, either way: a time
    /// that is no time of this clock reads as old.
    fn age(&self, now: SystemTime) -> Duration {
        let Some(since) =
            SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(self.made_at_ms))
        else {
            return Duration::MAX;
        };
        match now.duration_since(since) {
            Ok(age) => age,
            Err(ahead) => ahead.duration(),
        }
    }

    /// The folder that holds the made folder at `level`.
    fn parent_at(&self, level: usize) -> Option<&str> {
        match level {
            0 => Some(&self.parent_id),
            level => self.ids.get(level - 1).map(String::as_str),
        }
    }

    /// Whether the time of the merge of the record is over.
    fn is_over(&self, now: SystemTime) -> bool {
        self.age(now) > ROOT_RECORD_LIFE
    }
}

/// The record of one walk whose check has not ended.
#[derive(Debug)]
pub(super) struct RootMade {
    record: NewRoot,
    /// From when on the check may run. `None` while the walk is on its
    /// way, and while the check waits for the feed.
    due: Option<Instant>,
    /// The folders that this run put in the trash with the highest one
    /// of the merge: no upload starts into them until they come back
    /// ([`TwinState::note_left`]).
    left: Vec<String>,
    /// How many times Drive refused a step of the merge.
    refused: u32,
    /// The time of the merge is over and its last step failed: the log
    /// says so one time.
    last_step_failed: bool,
}

impl RootMade {
    fn new(record: NewRoot, due: Option<Instant>) -> Self {
        Self {
            record,
            due,
            left: Vec::new(),
            refused: 0,
            last_step_failed: false,
        }
    }
}

/// The record of a walk to the cloud root, from before its first
/// create to its end. A walk that makes a folder holds one.
pub(in crate::gdrive) struct RootReport {
    twins: Arc<Mutex<TwinState>>,
    key: String,
    token: String,
    ids: Vec<String>,
    settled: bool,
}

impl RootReport {
    /// Reports the walk to the daemon before its first create goes
    /// out: `names` are the folders that it makes in `parent_id`, the
    /// highest first.
    pub(in crate::gdrive) fn begin(
        twins: &Arc<Mutex<TwinState>>,
        parent_id: &str,
        names: &[&str],
    ) -> Self {
        let mut state = twins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let record = NewRoot {
            parent_id: parent_id.to_string(),
            names: names.iter().map(|name| name.to_string()).collect(),
            token: new_token(),
            made_at_ms: state.next_made_at_ms(),
            ids: Vec::new(),
            joins: None,
        };
        let key = record.text();
        state.changes.push(FollowUpChange::Started(key.clone()));
        let token = record.token.clone();
        state.roots.insert(key.clone(), RootMade::new(record, None));
        Self {
            twins: twins.clone(),
            key,
            token,
            ids: Vec::new(),
            settled: false,
        }
    }

    /// The token that each folder of the walk carries.
    pub(in crate::gdrive) fn token(&self) -> &str {
        &self.token
    }

    /// A create of the walk made the folder `id`.
    pub(in crate::gdrive) fn made(&mut self, id: &str) {
        self.ids.push(id.to_string());
    }

    /// The walk ended: the check is owed from now on.
    pub(in crate::gdrive) fn landed(mut self) {
        self.settled = true;
        self.owe_the_check();
    }

    /// A create of the walk failed with `error`. A request with no
    /// answer can have made the folder, and so can a walk that made a
    /// folder before: the check is owed. Otherwise nothing was made.
    pub(in crate::gdrive) fn failed(mut self, error: &ProviderError) {
        self.settled = true;
        if self.ids.is_empty() && error.kind != vapor_shared::ProviderErrorKind::Transient {
            self.twins
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .end_root(&self.key);
            return;
        }
        self.owe_the_check();
    }

    fn owe_the_check(&self) {
        let mut state = self
            .twins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let due = crate::time::instant() + state.wait();
        let Some(made) = state.roots.get(&self.key) else {
            return;
        };
        let mut record = made.record.clone();
        record.ids.clone_from(&self.ids);
        let key = state.replace_root(&self.key, record);
        if let Some(made) = state.roots.get_mut(&key) {
            made.due = Some(due);
        }
    }
}

impl Drop for RootReport {
    /// A walk that ended in a panic can have made a folder.
    fn drop(&mut self) {
        if !self.settled {
            self.owe_the_check();
        }
    }
}

impl TwinState {
    /// Ends the record of a walk to the cloud root.
    pub(super) fn end_root(&mut self, key: &str) {
        if self.roots.remove(key).is_some() {
            self.changes.push(FollowUpChange::Finished(key.to_string()));
            self.forget_what_joins_moved();
        }
    }

    /// Whether a merge of two cloud roots is under way.
    pub(super) fn joins_a_root(&self) -> bool {
        self.roots.values().any(|made| made.record.joins.is_some())
    }

    /// Puts `record` in the place of the record `key`, as
    /// [`TwinState::replace`] does for a create. The answer is the new
    /// key.
    fn replace_root(&mut self, key: &str, record: NewRoot) -> String {
        let new_key = record.text();
        if new_key == key {
            return new_key;
        }
        let Some(mut made) = self.roots.remove(key) else {
            return key.to_string();
        };
        made.record = record;
        self.changes.push(FollowUpChange::Started(new_key.clone()));
        self.changes.push(FollowUpChange::Finished(key.to_string()));
        self.roots.insert(new_key.clone(), made);
        new_key
    }

    /// Puts the time of each record of a walk to the cloud root back
    /// by `by`, as if the walk ran that much earlier.
    #[cfg(test)]
    pub(in crate::gdrive) fn age_the_root_records(&mut self, by: Duration) {
        let by = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
        for made in self.roots.values_mut() {
            made.record.made_at_ms = made.record.made_at_ms.saturating_sub(by);
        }
    }

    /// Whether a create in the folder `parent_id` waits for the check
    /// of a walk to the cloud root: the folder is one that the walk
    /// made, or one whose id the walk does not know yet. A merge of
    /// such a folder takes the records of what it holds as the proof
    /// that this device sent it.
    pub(super) fn waits_for_a_root_check(&self, parent_id: &str, made_at_ms: u64) -> bool {
        self.roots.values().any(|root| {
            root.record.ids.iter().any(|id| id == parent_id)
                || (root.record.ids.len() < root.record.names.len()
                    && root.record.made_at_ms < made_at_ms)
        })
    }
}

/// What a pass over the folders of a merge found.
enum Pass {
    /// They hold only what goes to the trash with them. `levels` are
    /// the pairs of an own folder and the folder that it joins.
    Clean { levels: Vec<(String, String)> },
    /// These children move into the folder made first, as
    /// `(child, from, into)`: their names are free there.
    Moves {
        moves: Vec<(GdFile, String, String)>,
        levels: Vec<(String, String)>,
    },
    /// The budget ran out, an upload of this device is on its way
    /// there, or a listing is behind a move.
    Later,
    /// One child cannot go.
    Off(&'static str),
}

/// What the engine lets a step of a merge do.
#[derive(Clone, Copy)]
struct Leave<'a> {
    /// The root that the profile adopted, when the engine asks. After a
    /// start the provider works in no root until the path names the
    /// adopted one again.
    adopted: Option<&'a str>,
    /// The engine holds the profile for the merge, and no work of it
    /// runs.
    may_act: bool,
}

impl Leave<'_> {
    /// For a step of a changes poll, which no hold protects.
    const OF_A_POLL: Leave<'static> = Leave {
        adopted: None,
        may_act: false,
    };
}

/// Whether two devices made the folders `one` and `other` at the same
/// moment: Vapor made both of them, and Drive made them [`TWIN_GRACE`]
/// apart at most. Another folder under the name of a folder of this
/// device (one that a person made, or one that came there from another
/// place) is a folder of its own.
fn are_twins(one: &GdFile, other: &GdFile) -> bool {
    let made_by_vapor = |folder: &GdFile| {
        folder.mime_type == FOLDER_MIME && property(folder, MADE_PROPERTY).is_some()
    };
    let (Some(one_at), Some(other_at)) = (created_at(one), created_at(other)) else {
        return false;
    };
    made_by_vapor(one)
        && made_by_vapor(other)
        && one_at
            .max(other_at)
            .duration_since(one_at.min(other_at))
            .is_ok_and(|apart| apart <= TWIN_GRACE)
}

/// Whether the folder `id` is the cloud root: `working` is the folder
/// that the provider works in.
fn is_the_root(id: &str, working: Option<&str>, leave: Leave<'_>) -> bool {
    working == Some(id) || leave.adopted == Some(id)
}

/// What a step of a merge leaves.
enum RootStep {
    Later,
    /// The merge would change the cloud root that the provider works
    /// in, and the engine does not hold the profile for it.
    NeedsTheEngine,
    Done,
    Off,
}

impl GoogleDriveProvider {
    /// Takes back the record of a walk to the cloud root that an
    /// earlier run stored. `Err` when the text is no such record, or
    /// when the time for its check is over. A record whose merge runs
    /// comes back at any age: the merge can have put its folder in the
    /// trash, and only the record knows that it has to end.
    pub(super) fn resume_root_record(&self, record: String) -> Result<(), String> {
        let Ok(RootRecord::NewRoot(parsed)) = serde_json::from_str::<RootRecord>(&record) else {
            return Err(record);
        };
        let is_worth_it = match &parsed.joins {
            Some(join) => join.level < parsed.names.len(),
            None => parsed.age(crate::time::wall()) <= TWIN_GRACE,
        };
        if !is_worth_it {
            return Err(record);
        }
        let mut state = self.twin_state();
        state.last_made_at_ms = state.last_made_at_ms.max(parsed.made_at_ms);
        // The text is kept as it came: the daemon finds its entry by
        // it.
        state
            .roots
            .entry(record)
            .or_insert(RootMade::new(parsed, Some(crate::time::instant())));
        Ok(())
    }

    /// Arms the check of each walk to the cloud root that made a folder
    /// at the place of `file`, when `file` is another folder: the feed
    /// shows a folder there that can be the first one of two. A folder
    /// in the trash that another device took out as the later one, with
    /// the highest folder of a walk as the first one, is the answer to
    /// the check of that walk, which then ends, unless a check of it is
    /// due: another folder of the walk can still be the later one.
    pub(in crate::gdrive) fn arm_root_checks_for(&self, file: &GdFile) {
        if file.mime_type != FOLDER_MIME {
            return;
        }
        let mut state = self.twin_state();
        if state.roots.is_empty() {
            return;
        }
        if file.trashed {
            let Some(first) = property(file, TWIN_PROPERTY) else {
                return;
            };
            let answered: Vec<String> = state
                .roots
                .iter()
                .filter(|(_, made)| {
                    made.record.joins.is_none()
                        && made.due.is_none()
                        && made.record.ids.first().is_some_and(|id| id == first)
                })
                .map(|(key, _)| key.clone())
                .collect();
            for key in answered {
                state.end_root(&key);
            }
            return;
        }
        let Some(parent) = file.parents.first() else {
            return;
        };
        let now = crate::time::instant();
        for made in state.roots.values_mut() {
            if made.record.joins.is_some() {
                continue;
            }
            let record = &made.record;
            let at_a_made_place = record.names.iter().enumerate().any(|(level, name)| {
                *name == file.name
                    && record.parent_at(level) == Some(parent.as_str())
                    && record.ids.get(level) != Some(&file.id)
            });
            if at_a_made_place {
                made.due = Some(now);
            }
        }
    }

    /// Whether a check of a walk to the cloud root found that the merge
    /// changes the root that the provider works in: the engine is then
    /// told that the root changed, and asks
    /// [`crate::Provider::root_merge`].
    pub(in crate::gdrive) fn take_root_in_question(&self) -> bool {
        std::mem::take(&mut self.twin_state().root_in_question)
    }

    /// Works on the records of walks to the cloud root. A changes poll
    /// calls it, on a worker.
    pub(super) fn settle_root_twins(&self, budget: &mut Budget) {
        let wall = crate::time::wall();
        let now = crate::time::instant();
        let keys: Vec<String> = self.twin_state().roots.keys().cloned().collect();
        for key in keys {
            let Some((record, due)) = self
                .twin_state()
                .roots
                .get(&key)
                .map(|made| (made.record.clone(), made.due))
            else {
                continue;
            };
            if record.joins.is_none() {
                if record.age(wall) > TWIN_GRACE {
                    // No other folder came under one of its names.
                    self.twin_state().end_root(&key);
                    continue;
                }
                if !due.is_some_and(|due| due <= now) {
                    continue;
                }
                // A merge that the check starts acts at the next poll:
                // the daemon has its record by then, so a stop after
                // any request of the merge leaves the record.
                if let Err(error) = self.check_root(&key, budget) {
                    self.a_root_check_failed(&error);
                }
                continue;
            }
            let mut budget = Budget(ROOT_MERGE_REQUESTS);
            match self.join_step(&key, Leave::OF_A_POLL, &mut budget) {
                Ok(RootStep::NeedsTheEngine) => self.twin_state().root_in_question = true,
                Ok(RootStep::Later | RootStep::Done | RootStep::Off) => {}
                Err(error) => self.a_root_check_failed(&error),
            }
        }
    }

    fn a_root_check_failed(&self, error: &ProviderError) {
        // A check that fails is tried at the next poll or call.
        logging::debug(
            "Could not check a folder that this device made on the way to the cloud root in Google Drive; trying again",
            &[("error", error.message.clone())],
        );
    }

    /// Reads the place of each folder of the record `key`, the highest
    /// first, until one is the later one of two under its name: the
    /// record then joins the folder made first, when that one is its
    /// twin ([`are_twins`]). When each one keeps its name, the record
    /// waits for the feed, or ends when the highest one has a twin that
    /// Drive made later: this device made the first folder, and the
    /// checks of what it put there wait no longer. The answer is whether
    /// a merge starts.
    fn check_root(&self, key: &str, budget: &mut Budget) -> Result<bool, ProviderError> {
        let Some(record) = self
            .twin_state()
            .roots
            .get(key)
            .map(|made| made.record.clone())
        else {
            return Ok(false);
        };
        let mut ids: Vec<String> = Vec::new();
        // The walk names the top of My Drive by its alias, and a listing
        // by its id: the record keeps the id, which a merge compares.
        let mut top_parent = None;
        let mut has_a_later_twin = false;
        for (level, name) in record.names.iter().enumerate() {
            let parent = match level {
                0 => record.parent_id.clone(),
                level => ids[level - 1].clone(),
            };
            if !budget.spend() {
                return Ok(false);
            }
            let Some(named) = self.list_name(&parent, name)? else {
                logging::info(
                    "A folder that this device made on the way to the cloud root shares its name with more folders than one page of Google Drive shows; it stays as it is",
                    &[("folder", name.clone())],
                );
                self.twin_state().end_root(key);
                return Ok(false);
            };
            let known = record.ids.get(level);
            let Some(own) = named.iter().find(|object| {
                object.mime_type == FOLDER_MIME
                    && property(object, MADE_PROPERTY) == Some(record.token.as_str())
                    && known.is_none_or(|id| *id == object.id)
            }) else {
                // Gone, or under another name or in another folder: no
                // folder of the walk is the later one of two there.
                self.twin_state().end_root(key);
                return Ok(false);
            };
            ids.push(own.id.clone());
            if level == 0 && record.parent_id == MY_DRIVE {
                top_parent = own.parents.first().cloned();
            }
            let first = named
                .iter()
                .filter(|object| !is_google_native_non_folder(&object.mime_type))
                .min_by(|left, right| names_the_path_first(left, right))
                .unwrap_or(own);
            if first.id == own.id {
                has_a_later_twin |= level == 0
                    && named
                        .iter()
                        .any(|object| object.id != own.id && are_twins(object, own));
                continue;
            }
            if !are_twins(first, own) {
                // A file, or a folder that was there before: the name
                // is asked about as any other.
                self.twin_state().end_root(key);
                return Ok(false);
            }
            logging::info(
                "Two devices made one new folder on the way to the cloud root in Google Drive at the same moment; this device takes its own folder out",
                &[("folder", name.clone())],
            );
            let mut known = record.clone();
            if known.ids.len() < ids.len() {
                known.ids.clone_from(&ids);
            }
            if let Some(top_parent) = top_parent {
                known.parent_id = top_parent;
            }
            known.joins = Some(Join {
                level,
                into: first.id.clone(),
            });
            self.twin_state().replace_root(key, known);
            return Ok(true);
        }
        if has_a_later_twin {
            self.twin_state().end_root(key);
            return Ok(false);
        }
        let mut known = record;
        known.ids = ids;
        if let Some(top_parent) = top_parent {
            known.parent_id = top_parent;
        }
        let mut state = self.twin_state();
        let key = state.replace_root(key, known);
        if let Some(made) = state.roots.get_mut(&key) {
            made.due = None;
        }
        Ok(false)
    }

    /// One pass over the folders of this device from `own_top` down,
    /// with what each one holds against the folder that it joins. A
    /// child moves when its name is free there. A child stays, and goes
    /// to the trash with the own folder, when it is the next folder of
    /// the walk and the folder made first has its twin, or when it is
    /// another folder that this device made and the folder made first
    /// has a folder of its name (the pass goes into both), or when it is
    /// a file that this device sent as it is now and the folder made
    /// first has a file of its name. Anything else stops the merge: a
    /// cloud object that was not compared never goes to the trash.
    ///
    /// `in_the_trash` reads an own folder that is in the trash already:
    /// what it holds then is what did not go to the trash by a request
    /// of its own.
    fn root_pass(
        &self,
        record: &NewRoot,
        own_top: &str,
        into_top: &str,
        in_the_trash: bool,
        budget: &mut Budget,
    ) -> Result<Pass, ProviderError> {
        let mut levels = Vec::new();
        let mut moves = Vec::new();
        let mut pending = vec![(own_top.to_string(), into_top.to_string())];
        while let Some((own, into)) = pending.pop() {
            levels.push((own.clone(), into.clone()));
            if self.twin_state().creates_in.contains_key(&own) {
                return Ok(Pass::Later);
            }
            if !budget.spend() {
                return Ok(Pass::Later);
            }
            let listed = if in_the_trash {
                self.came_into(&own)?
            } else {
                self.list_children(&own)?
            };
            let Some(children) = listed else {
                return Ok(Pass::Off("it holds more than one listing shows"));
            };
            if children.is_empty() {
                continue;
            }
            if !budget.spend() {
                return Ok(Pass::Later);
            }
            let there = self.list_children(&into)?;
            for child in children {
                if self.twin_state().writes.contains_key(&child.id) {
                    return Ok(Pass::Later);
                }
                let named: Vec<GdFile> = match &there {
                    Some(all) => all
                        .iter()
                        .filter(|object| object.name == child.name)
                        .cloned()
                        .collect(),
                    None => {
                        if !budget.spend() {
                            return Ok(Pass::Later);
                        }
                        match self.list_name(&into, &child.name)? {
                            Some(named) => named,
                            None => {
                                return Ok(Pass::Off(
                                    "the folder made first holds more objects of one name than one page shows",
                                ));
                            }
                        }
                    }
                };
                // It moved, and the listing of the own folder is
                // behind.
                if named.iter().any(|object| object.id == child.id) {
                    return Ok(Pass::Later);
                }
                if named.is_empty() {
                    moves.push((child, own.clone(), into.clone()));
                    continue;
                }
                let Some(first) = named
                    .iter()
                    .filter(|object| !is_google_native_non_folder(&object.mime_type))
                    .min_by(|left, right| names_the_path_first(left, right))
                else {
                    return Ok(Pass::Off(
                        "it holds a name that a Google document has in the folder made first",
                    ));
                };
                if child.mime_type == FOLDER_MIME {
                    let of_the_walk =
                        property(&child, MADE_PROPERTY) == Some(record.token.as_str());
                    let joins = if of_the_walk {
                        are_twins(first, &child)
                    } else {
                        first.mime_type == FOLDER_MIME
                            && self.this_device_made_the_folder(&own, &child)
                    };
                    if joins {
                        // Another folder can have the name by now. A note names
                        // one folder, so what went into the other one comes
                        // back first, wherever that one is.
                        if let Some(noted) = property(&child, JOINS_PROPERTY)
                            && noted != first.id
                        {
                            self.bring_back_what_left(&child.id, noted, into_top)?;
                            self.note_the_join(&child.id, &first.id)?;
                        }
                        pending.push((child.id.clone(), first.id.clone()));
                        continue;
                    }
                    return Ok(Pass::Off(
                        "it holds a folder that does not join the object of its name in the folder made first",
                    ));
                }
                if first.mime_type != FOLDER_MIME && self.this_device_sent_the_file(&own, &child) {
                    continue;
                }
                return Ok(Pass::Off(
                    "it holds a file that this device did not send as it is, and the folder made first has its name",
                ));
            }
        }
        Ok(if moves.is_empty() {
            Pass::Clean { levels }
        } else {
            Pass::Moves { moves, levels }
        })
    }

    /// Whether this device made the folder `child` in the folder `own`:
    /// a create of it is on record.
    fn this_device_made_the_folder(&self, own: &str, child: &GdFile) -> bool {
        self.twin_state().made.values().any(|made| {
            made.record.is_a_folder() && made.record.parent_id() == own && made.record.made(child)
        })
    }

    /// Whether this device made the file `child` in the folder `own`,
    /// and the file holds what this device sent.
    fn this_device_sent_the_file(&self, own: &str, child: &GdFile) -> bool {
        self.twin_state().made.values().any(|made| {
            made.record.is_a_new_file()
                && made.record.parent_id() == own
                && made.record.name() == child.name
                && made.record.is_the_object(child)
        })
    }

    /// Whether one of `levels` is the cloud root: the folder that the
    /// provider works in, or the one that the profile adopted.
    fn holds_the_root(&self, levels: &[(String, String)], leave: Leave<'_>) -> bool {
        let root = self.root_id_now();
        levels
            .iter()
            .any(|(own, _)| is_the_root(own, root.as_deref(), leave))
    }

    fn root_id_now(&self) -> Option<String> {
        self.root_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Works on the merge of the record `key` for as long as `budget`
    /// lasts, and no further than `leave` allows: with no leave of the
    /// engine it moves nothing out of the cloud root, and puts neither
    /// that folder nor one that holds it in the trash. It can still take
    /// the folder of an ended merge back out of the trash.
    ///
    /// A merge whose time is over gets one last step, which needs no
    /// leave. When Drive does not answer that step, the record stays for
    /// the next one.
    fn join_step(
        &self,
        key: &str,
        leave: Leave<'_>,
        budget: &mut Budget,
    ) -> Result<RootStep, ProviderError> {
        let Some((record, join)) = self.twin_state().roots.get(key).and_then(|made| {
            let join = made.record.joins.clone()?;
            Some((made.record.clone(), join))
        }) else {
            return Ok(RootStep::Off);
        };
        let over = record.is_over(crate::time::wall());
        let step = self.join_step_of(key, &record, &join, over, leave, budget);
        if let Err(error) = &step {
            if over {
                self.the_last_step_failed(key, &record, error);
            }
            if !super::waits_for_the_cloud(error) {
                self.a_step_was_refused(key, &record, &join, error);
            }
        }
        step
    }

    /// Counts a step of the merge `key` that Drive refused, and ends the
    /// merge after as many as end any other check: no try after that can
    /// come to another end. The own folder does not stay in the trash.
    fn a_step_was_refused(&self, key: &str, record: &NewRoot, join: &Join, error: &ProviderError) {
        let ends = {
            let mut state = self.twin_state();
            let Some(made) = state.roots.get_mut(key) else {
                return;
            };
            made.refused += 1;
            made.refused >= REPLACED_WORK_ATTEMPTS
        };
        if !ends {
            return;
        }
        let back = (record.ids.get(join.level)).map_or(Ok(()), |id| self.put_back_if_it_left(id));
        logging::warning(
            "The merge of two folders on the way to the cloud root in Google Drive ended early: Google Drive refused a request too many times. What it moved, or its own folder, can be in the trash of Google Drive",
            &[
                ("folder", record.names.join("/")),
                ("error", error.message.clone()),
                ("its folder is back", back.is_ok().to_string()),
            ],
        );
        self.root_merge_ended(key, "Google Drive refused a request too many times");
    }

    /// Says one time that the time of the merge `key` is over and that
    /// its last step failed with `error`.
    fn the_last_step_failed(&self, key: &str, record: &NewRoot, error: &ProviderError) {
        {
            let mut state = self.twin_state();
            let Some(made) = state.roots.get_mut(key) else {
                return;
            };
            if std::mem::replace(&mut made.last_step_failed, true) {
                return;
            }
        }
        logging::info(
            "The time to merge two folders on the way to the cloud root in Google Drive is over, and the request that ends the merge failed; it is sent again until Google Drive answers it",
            &[
                ("folder", record.names.join("/")),
                ("error", error.message.clone()),
            ],
        );
    }

    /// One step of the merge `join` of the record `key`
    /// ([`Self::join_step`]). `over`: its time is over, so it ends with
    /// this step.
    fn join_step_of(
        &self,
        key: &str,
        record: &NewRoot,
        join: &Join,
        over: bool,
        leave: Leave<'_>,
        budget: &mut Budget,
    ) -> Result<RootStep, ProviderError> {
        let (level, into_top) = (join.level, join.into.as_str());
        let (Some(own_top), Some(place)) = (
            record.ids.get(level).cloned(),
            record.parent_at(level).map(str::to_string),
        ) else {
            self.root_merge_ended(key, "the check did not read its folder");
            return Ok(RootStep::Off);
        };
        let name = record.names[level].clone();
        if !budget.spend() {
            return Ok(RootStep::Later);
        }
        let Some(own) = self.read_object(&own_top)? else {
            self.root_merge_ended(key, "its folder is gone");
            return Ok(RootStep::Off);
        };
        let ours_in_the_trash = own.trashed && property(&own, TWIN_PROPERTY) == Some(into_top);
        if own.trashed && !ours_in_the_trash {
            // A person removed it: its removal is theirs to sync.
            self.root_merge_ended(key, "a person put its folder in the trash");
            return Ok(RootStep::Off);
        }
        // Each early end gives back what moved, unless the folder that it
        // moved into is still there.
        let off = |in_the_trash: bool, into_holds: bool, reason: &str| {
            if into_holds {
                self.give_back_in(&own_top, into_top, &|_| false)?;
            } else {
                self.bring_back_what_left(&own_top, into_top, &own_top)?;
            }
            self.the_root_join_is_off(key, record, &own, in_the_trash, leave, reason)
        };
        let holds = |into: Option<GdFile>| {
            into.is_some_and(|into| {
                !into.trashed && into.name == name && into.parents.first() == Some(&place)
            })
        };
        let has_left = own.name != name || own.parents.first() != Some(&place);
        if has_left || (over && !ours_in_the_trash) {
            let into_holds = holds(self.read_object(into_top)?);
            let reason = match has_left {
                true => "its folder has another name or place now",
                false => "its time is over",
            };
            return off(ours_in_the_trash, into_holds, reason);
        }
        let mut in_the_trash = ours_in_the_trash;
        loop {
            // The folder made first is read again before each round: a
            // person can remove it while the merge runs, or give it another
            // name, and what moves into it then goes where it went, out of
            // the synced folder. It comes back before the merge ends.
            if !budget.spend() {
                return Ok(RootStep::Later);
            }
            if !holds(self.read_object(into_top)?) {
                return off(in_the_trash, false, "the folder made first left its place");
            }
            let pass = self.root_pass(record, &own_top, into_top, in_the_trash, budget)?;
            let levels = match &pass {
                Pass::Off(reason) => return off(in_the_trash, true, reason),
                Pass::Moves { .. } | Pass::Later if over => {
                    return off(in_the_trash, true, "its time is over");
                }
                Pass::Clean { levels } | Pass::Moves { levels, .. } => levels.clone(),
                Pass::Later => return Ok(RootStep::Later),
            };
            if !leave.may_act && !over && self.holds_the_root(&levels, leave) {
                return Ok(RootStep::NeedsTheEngine);
            }
            match pass {
                Pass::Moves { moves, .. } => {
                    // The way back goes down by the note on each folder, so
                    // each one has it before something leaves the lowest. The
                    // record names the highest one.
                    for (own, into) in levels.iter().skip(1) {
                        if !self.twin_state().joined.contains_key(own) {
                            self.note_the_join(own, into)?;
                        }
                    }
                    for (child, from, into) in moves {
                        if !budget.spend() {
                            return Ok(RootStep::Later);
                        }
                        // A folder moves to a free name: the one that
                        // something of it went into left that name.
                        self.follow_the_note(&child, into_top)?;
                        if in_the_trash {
                            self.move_out_of_the_trash_into(&child, &from, &into)?;
                        } else {
                            self.move_into(&child, &from, &into)?;
                        }
                    }
                    // What is left is read again.
                }
                Pass::Clean { .. } if in_the_trash => {
                    return Ok(self.the_root_join_ended(key, record));
                }
                Pass::Clean { levels } => {
                    if let Some(next) = record.ids[level..]
                        .iter()
                        .find(|id| levels.iter().all(|(own, _)| own != *id))
                    {
                        // The listings showed no such folder of the
                        // walk. When it is still there, they are
                        // behind, and it would go to the trash with
                        // what it holds.
                        if !budget.spend() {
                            return Ok(RootStep::Later);
                        }
                        let is_there = self.read_object(next)?.is_some_and(|folder| {
                            !folder.trashed
                                && levels
                                    .iter()
                                    .any(|(own, _)| folder.parents.first() == Some(own))
                        });
                        if is_there {
                            return Ok(RootStep::Later);
                        }
                    }
                    if !self.take_the_root_join_out(key, &levels, leave, budget)? {
                        return Ok(RootStep::Later);
                    }
                    in_the_trash = true;
                }
                Pass::Later | Pass::Off(_) => unreachable!("handled above"),
            }
        }
    }

    /// Puts the highest own folder of a merge into the trash with the
    /// mark of a later twin, and marks the own folder that is the cloud
    /// root the same way, so that a read of that folder alone says
    /// where it went. `false` when the budget ran out first.
    fn take_the_root_join_out(
        &self,
        key: &str,
        levels: &[(String, String)],
        leave: Leave<'_>,
        budget: &mut Budget,
    ) -> Result<bool, ProviderError> {
        let root = self.root_id_now();
        let Some((own_top, into_top)) = levels.first() else {
            return Ok(false);
        };
        for (own, into) in levels.iter().skip(1) {
            if !is_the_root(own, root.as_deref(), leave) {
                continue;
            }
            if !budget.spend() {
                return Ok(false);
            }
            self.set_twin_mark(own, Some(into))?;
        }
        if !budget.spend() {
            return Ok(false);
        }
        let _: GdFile = self.api_json(
            "PATCH",
            format!("{API_BASE}/files/{own_top}?fields={FILE_FIELDS}"),
            Some(serde_json::json!({
                "trashed": true,
                "appProperties": { TWIN_PROPERTY: into_top },
            })),
        )?;
        let mut state = self.twin_state();
        for (own, _) in levels {
            state.note_left(own);
        }
        if let Some(made) = state.roots.get_mut(key) {
            made.left = levels.iter().map(|(own, _)| own.clone()).collect();
        }
        Ok(true)
    }

    fn set_twin_mark(&self, id: &str, into: Option<&str>) -> Result<(), ProviderError> {
        let _: GdFile = self.api_json(
            "PATCH",
            format!("{API_BASE}/files/{id}?fields=id"),
            Some(serde_json::json!({
                "appProperties": { TWIN_PROPERTY: into },
            })),
        )?;
        Ok(())
    }

    /// Ends the merge of the record `key`, which cannot go on or whose
    /// time is over. The own folders stay as they are, and the highest
    /// one comes back out of the trash when the merge put it there, with
    /// everything in it. Neither it nor the cloud root keeps the mark of
    /// a later twin, which says that the folder went into another one. A
    /// request that fails leaves the record, and the next step tries
    /// again: the marks go last, so that a merge that goes on after all
    /// still has them.
    fn the_root_join_is_off(
        &self,
        key: &str,
        record: &NewRoot,
        own: &GdFile,
        in_the_trash: bool,
        leave: Leave<'_>,
        reason: &str,
    ) -> Result<RootStep, ProviderError> {
        if in_the_trash {
            self.put_back(&own.id)?;
        } else if property(own, TWIN_PROPERTY).is_some() {
            // A person took it back out of the trash.
            self.clear_twin_mark(&own.id)?;
        }
        let root = leave
            .adopted
            .map(str::to_string)
            .or_else(|| self.root_id_now())
            .filter(|root| record.ids.contains(root))
            .or_else(|| record.ids.last().cloned());
        if let Some(root) = root
            && root != own.id
            && self
                .read_object(&root)?
                .is_some_and(|folder| property(&folder, TWIN_PROPERTY).is_some())
        {
            self.clear_twin_mark(&root)?;
        }
        self.root_merge_ended(key, reason);
        Ok(RootStep::Off)
    }

    /// Takes the mark of a later twin off the folder `id`.
    fn clear_twin_mark(&self, id: &str) -> Result<(), ProviderError> {
        match self.set_twin_mark(id, None) {
            // Gone in this moment, and its mark with it.
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    /// The end of a merge whose own folders are in the trash, with
    /// nothing in them that the folder made first does not have.
    fn the_root_join_ended(&self, key: &str, record: &NewRoot) -> RootStep {
        logging::info(
            "Two devices made one new folder on the way to the cloud root in Google Drive at the same moment; what the later folder held is in the first one, and the later folder went to the trash of Google Drive",
            &[("folder", record.names.join("/"))],
        );
        self.twin_state().end_root(key);
        RootStep::Done
    }

    /// Ends the merge of the record `key`, which cannot go on or whose
    /// time is over. The own folders stay as they are, and uploads start
    /// into them again.
    fn root_merge_ended(&self, key: &str, reason: &str) {
        let names = {
            let mut state = self.twin_state();
            let Some(made) = state.roots.get_mut(key) else {
                return;
            };
            let names = made.record.names.join("/");
            for id in std::mem::take(&mut made.left) {
                state.forget_left(&id);
            }
            state.end_root(key);
            names
        };
        logging::info(
            "Two devices made one new folder on the way to the cloud root in Google Drive at the same moment; the later folder stays as it is",
            &[("folder", names), ("reason", reason.to_string())],
        );
    }

    /// [`crate::Provider::root_merge`] for Google Drive.
    pub(in crate::gdrive) fn root_merge_of(
        &self,
        adopted: &str,
        found: &str,
        may_act: bool,
    ) -> Result<RootMerge, ProviderError> {
        // One worker at a time works on the records: a poll can run
        // while the engine does not hold the profile yet.
        let _running = self
            .twins_running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = self
            .twin_state()
            .roots
            .iter()
            .find(|(_, made)| made.record.ids.iter().any(|id| id == adopted))
            .map(|(key, _)| key.clone());
        if let Some(key) = key {
            let mut budget = Budget(ROOT_MERGE_REQUESTS);
            let leave = Leave {
                adopted: Some(adopted),
                may_act,
            };
            if let Some(answer) = self.root_merge_step(&key, leave, &mut budget)? {
                return Ok(answer);
            }
        }
        // No record of a merge lives: what Drive holds answers.
        self.a_root_merge_ended_in_drive(adopted, found)
    }

    /// Whether Drive holds the end of a merge of the root `adopted` into
    /// `found`: the folder carries the mark of a later twin of `found`,
    /// and it is in the trash, or a folder above it is. A merge marks the
    /// root and puts the highest folder that it took out into the trash.
    /// Drive can read a folder in a folder in the trash as not in the
    /// trash, so the folders above are read up to the first one in the
    /// trash. A folder that a person took back out of the trash is no
    /// end of a merge: the engine asks about it.
    fn a_root_merge_ended_in_drive(
        &self,
        adopted: &str,
        found: &str,
    ) -> Result<RootMerge, ProviderError> {
        let Some(mut object) = self.read_object(adopted)? else {
            return Ok(RootMerge::None);
        };
        if property(&object, TWIN_PROPERTY) != Some(found) {
            return Ok(RootMerge::None);
        }
        for _ in 0..MAX_ROOT_DEPTH {
            if object.trashed {
                return Ok(RootMerge::Done);
            }
            let Some(parent) = object.parents.first().cloned() else {
                break;
            };
            let Some(above) = self.read_object(&parent)? else {
                break;
            };
            object = above;
        }
        Ok(RootMerge::None)
    }

    /// The answer of the record `key` to the engine, after the work
    /// that `leave` allows. `None` when the record ended, and what
    /// Drive holds answers.
    fn root_merge_step(
        &self,
        key: &str,
        leave: Leave<'_>,
        budget: &mut Budget,
    ) -> Result<Option<RootMerge>, ProviderError> {
        let Some(record) = self
            .twin_state()
            .roots
            .get(key)
            .map(|made| made.record.clone())
        else {
            return Ok(None);
        };
        if record.joins.is_none() {
            if record.age(crate::time::wall()) > TWIN_GRACE {
                self.twin_state().end_root(key);
                return Ok(None);
            }
            // With no merge, each folder keeps its name, or the record
            // ended: the other folder at the path is no twin of this
            // walk. A merge acts at the next call, when the daemon has
            // its record.
            let starts_a_merge = self.check_root(key, budget)?;
            return Ok(starts_a_merge.then_some(RootMerge::UnderWay));
        }
        Ok(match self.join_step(key, leave, budget)? {
            RootStep::Later | RootStep::NeedsTheEngine => Some(RootMerge::UnderWay),
            RootStep::Done | RootStep::Off => None,
        })
    }
}
