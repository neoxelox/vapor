//! The `cloud-only-files` decision. The user removed a folder on this
//! device, and in the cloud the folder holds files that do not sync:
//! no listing shows them (a Google Docs file, a shortcut, a name that
//! cannot be a sync path). No deletion compared them, so they do not
//! go with the folder. The folder stays in the cloud, it is back on
//! this device empty, and the question names what it holds. A file
//! that took the name of the folder here, or of a folder above it, stays,
//! and the question says so.
//!
//! `remove` removes the named files from the cloud, each one only while
//! it is still what the question names. A file that changed since stays
//! and gets a question of its own. Then the folder goes on
//! both sides, when neither side holds anything more, and a file that
//! took its name here, or the name of a folder above it, goes up in its
//! place. `keep` leaves both as they are, and such a file gets a walk that
//! asks whether the file or the folder stays. A later removal of the
//! folder asks again.
//! Design: `docs/architecture/data-flow.md` §Decisions.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use vapor_providers::{RemotePath, UnlistedObject};

use crate::event_intents::PendingIntentKind;
use crate::state_db::{
    DecisionOption, DecisionRecord, DecisionScope, DurableStateDb, StateDbError,
};

pub use vapor_shared::constants::decision::{
    KIND_CLOUD_ONLY_FILES as DECISION_KIND, OPTION_KEEP, OPTION_REMOVE,
};

/// How many names the question spells out; it counts the rest.
const NAMES_IN_THE_QUESTION: usize = 10;

/// The question about a cloud folder that a deletion from this device
/// kept, as the deletion wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub local_path: PathBuf,
    pub decision_id: i64,
    pub asking: Asking,
    /// How many files and folders the question names now.
    pub objects: usize,
}

/// What a deletion did to the question about its folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asking {
    /// No question was open, and this one is new.
    New,
    /// The open question `withdrawn` did not name every object that the
    /// deletion found. An answer covers only what the user saw, so that
    /// question is withdrawn, and this one names every object.
    Replaced { withdrawn: i64 },
    /// The question names every object already, and stays. `rewritten`:
    /// its text says now what has the name of the folder here.
    Open { rewritten: bool },
}

/// Asks about the cloud folder `remote_path`, which a deletion of
/// `local_path` kept for `objects`. A folder with an open question that
/// names every object keeps that question, with a text that fits `here`.
/// When the deletion found an
/// object that the open question does not name, a new question names
/// them all, and the open one is withdrawn in the same write: an answer
/// to it fails and says that the question changed. An answer that is
/// still to act decides, and nothing asks next to it. The deletion asks
/// before it completes, so a stop between the two leaves the question.
pub fn ask(
    state_db: &mut DurableStateDb,
    local_path: &Path,
    remote_path: &RemotePath,
    objects: &[UnlistedObject],
    here: Here,
    now: SystemTime,
) -> Result<Asked, StateDbError> {
    let Some(open) = state_db.open_decision(DECISION_KIND, Some(local_path))? else {
        if let Some(answered) = state_db.open_decision_question(DECISION_KIND, local_path)? {
            return Ok(Asked {
                local_path: local_path.to_path_buf(),
                decision_id: answered.id,
                asking: Asking::Open { rewritten: false },
                objects: objects.len(),
            });
        }
        let decision_id = create(state_db, local_path, remote_path, objects, here, now)?;
        return Ok(Asked {
            local_path: local_path.to_path_buf(),
            decision_id,
            asking: Asking::New,
            objects: objects.len(),
        });
    };
    let known = from_evidence(&open.evidence)
        .map(|(_, objects)| objects)
        .unwrap_or_default();
    let named = known.len();
    let objects = merged(known, objects);
    if objects.len() == named {
        let question = question(local_path, &objects, here);
        let rewritten = question != open.question
            && state_db.update_open_decision(
                open.id,
                &question,
                &options(&objects, here),
                &open.evidence,
                now,
            )?;
        return Ok(Asked {
            local_path: local_path.to_path_buf(),
            decision_id: open.id,
            asking: Asking::Open { rewritten },
            objects: named,
        });
    }
    let decision_id = state_db.in_one_write(|state_db| {
        state_db.withdraw_decision(open.id, now)?;
        create(state_db, local_path, remote_path, &objects, here, now)
    })?;
    Ok(Asked {
        local_path: local_path.to_path_buf(),
        decision_id,
        asking: Asking::Replaced { withdrawn: open.id },
        objects: objects.len(),
    })
}

/// Writes a new question about `objects`, in the cloud folder
/// `remote_path` of the folder `local_path`.
pub fn create(
    state_db: &mut DurableStateDb,
    local_path: &Path,
    remote_path: &RemotePath,
    objects: &[UnlistedObject],
    here: Here,
    now: SystemTime,
) -> Result<i64, StateDbError> {
    state_db.create_decision(
        DECISION_KIND,
        DecisionScope::Path,
        Some(local_path),
        &question(local_path, objects, here),
        &options(objects, here),
        &evidence(remote_path, objects),
        now,
    )
}

/// What holds the path of the folder on this device when the question
/// is asked. The question says what each answer does to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Here {
    /// The folder, which is back here empty.
    TheFolder,
    /// Nothing: the volume did not take the folder back.
    Nothing,
    /// A file of the user took the name of the folder.
    YourFile,
    /// A file of the user took the name of a folder above it.
    UnderYourFile,
    /// A link or a special file took the name of the folder.
    SomethingElse,
    /// A link or a special file took the name of a folder above it.
    UnderSomethingElse,
}

impl Here {
    /// What holds `local_path`, below `local_root`, now. The name nearest to
    /// the root counts: what is behind a link is no part of the sync.
    pub fn at(local_root: Option<&Path>, local_path: &Path) -> Self {
        let no_folder = local_root.and_then(|root| {
            vapor_shared::paths::first_that_is_no_folder(root, local_path)
                .ok()
                .flatten()
        });
        match no_folder {
            Some((name, metadata)) => match (metadata.is_file(), name == local_path) {
                (true, true) => Self::YourFile,
                (true, false) => Self::UnderYourFile,
                (false, true) => Self::SomethingElse,
                (false, false) => Self::UnderSomethingElse,
            },
            None if local_path.is_dir() => Self::TheFolder,
            None => Self::Nothing,
        }
    }
}

/// The question names each object as a file or a folder: an answer
/// removes only what it names, under the word that fits it.
pub fn question(local_path: &Path, objects: &[UnlistedObject], here: Here) -> String {
    let mut names = objects
        .iter()
        .take(NAMES_IN_THE_QUESTION)
        .map(|object| {
            if object.folder {
                format!("the folder \"{}\"", object.name)
            } else {
                format!("\"{}\"", object.name)
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    if objects.len() > NAMES_IN_THE_QUESTION {
        names.push_str(&format!(
            " and {} more (the evidence of this question in `vapor decisions list --json` names each one)",
            objects.len() - NAMES_IN_THE_QUESTION
        ));
    }
    let folders = objects.iter().filter(|object| object.folder).count();
    let one = objects.len() == 1;
    let with_all = match (folders, one) {
        (0, _) => "",
        (1, true) => " That folder goes with all that it holds.",
        (1, false) => " The folder among them goes with all that it holds.",
        _ => " Each folder among them goes with all that it holds.",
    };
    let (they_stay, them) = if one {
        ("It stays", "it")
    } else {
        ("They stay", "them")
    };
    let what = counted(objects.len() - folders, folders);
    let path = local_path.display();
    let back = match here {
        Here::TheFolder => ", and the folder is back on this device, empty",
        _ => "",
    };
    let (its_name, that_name) = match here {
        Here::UnderSomethingElse => ("the name of a folder above it", "that name"),
        _ => ("its name", "its name"),
    };
    match here {
        Here::TheFolder | Here::Nothing => format!(
            "You removed the folder {path} on this device. In the cloud it holds {what} that Vapor \
             does not sync: {names}. {they_stay} in the cloud with the folder{back}. Choose remove \
             to remove {them} from the cloud and to remove the folder, or keep to keep \
             {them}.{with_all}"
        ),
        Here::YourFile => format!(
            "You replaced the folder {path} with a file on this device. In the cloud the folder \
             holds {what} that Vapor does not sync: {names}. {they_stay} in the cloud with the \
             folder, and your file stays on this device. Choose remove to remove {them} from the \
             cloud. The folder then leaves the cloud when it holds nothing more, and your file \
             takes its place there. Choose keep to keep {them} and the folder in the cloud. Vapor \
             then asks whether your file or the folder stays.{with_all}"
        ),
        Here::UnderYourFile => format!(
            "The folder {path} is not on this device any more: a file of yours has the name of a \
             folder above it. In the cloud the folder holds {what} that Vapor does not sync: \
             {names}. {they_stay} in the cloud with the folder, and your file stays on this device. \
             Choose remove to remove {them} from the cloud. The folders then leave the cloud when \
             they hold nothing more, and your file takes their place there. Choose keep to keep \
             {them} and the folder in the cloud. Vapor then asks whether your file or the folder \
             in its place stays.{with_all}"
        ),
        Here::SomethingElse | Here::UnderSomethingElse => format!(
            "You removed the folder {path} on this device, and a link or a special file has \
             {its_name} there now. In the cloud the folder holds {what} that Vapor does not sync: \
             {names}. {they_stay} in the cloud with the folder, and the link or special file stays \
             on this device. Choose remove to remove {them} from the cloud. The folder stays in \
             the cloud while {that_name} is taken on this device. Choose keep to keep \
             {them}.{with_all}"
        ),
    }
}

/// The start of the summary of a `remove` answer: "removed 1 named item
/// from the cloud", or the count of several.
pub fn removed_from_the_cloud(count: usize) -> String {
    let items = if count == 1 { "item" } else { "items" };
    format!("removed {count} named {items} from the cloud")
}

/// "a file", "3 files", "a folder", "2 files and a folder".
fn counted(files: usize, folders: usize) -> String {
    let some = |count: usize, one: &str, many: &str| match count {
        1 => format!("a {one}"),
        count => format!("{count} {many}"),
    };
    match (files, folders) {
        (files, 0) => some(files, "file", "files"),
        (0, folders) => some(folders, "folder", "folders"),
        (files, folders) => format!(
            "{} and {}",
            some(files, "file", "files"),
            some(folders, "folder", "folders")
        ),
    }
}

pub fn options(objects: &[UnlistedObject], here: Here) -> [DecisionOption; 2] {
    let folders = objects.iter().filter(|object| object.folder).count();
    let what = match (objects.len() - folders, folders) {
        (1, 0) => "This File",
        (_, 0) => "These Files",
        (0, 1) => "This Folder with All It Holds",
        (0, _) => "These Folders with All They Hold",
        _ => "These Files and Folders",
    };
    [
        DecisionOption {
            key: OPTION_REMOVE.to_string(),
            label: match here {
                Here::SomethingElse | Here::UnderSomethingElse => {
                    format!("Remove {what} from the Cloud")
                }
                _ => format!("Remove {what} from the Cloud, and Remove the Folder"),
            },
        },
        DecisionOption {
            key: OPTION_KEEP.to_string(),
            label: format!("Keep the Folder and {what} in the Cloud"),
        },
    ]
}

/// What the question keeps for `remove`: the cloud folder, and for
/// each object the key, the name, the kind, the size of a file where
/// the backend gives one, and the modification time that the compare
/// reads before the object goes.
pub fn evidence(folder: &RemotePath, objects: &[UnlistedObject]) -> serde_json::Value {
    serde_json::json!({
        "folder": folder.as_str(),
        "objects": objects
            .iter()
            .map(|object| {
                let mut entry = serde_json::json!({
                    "id": object.id,
                    "name": object.name,
                    "kind": if object.folder { "directory" } else { "file" },
                    "modifiedAtMs": object.modified_at_ms,
                });
                if let Some(size) = object.size {
                    entry["sizeBytes"] = size.into();
                }
                entry
            })
            .collect::<Vec<_>>(),
    })
}

/// What the questions about a folder, and about the folders in it, say to
/// another question at its path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// An answer is not applied yet, or the deletions that a `remove`
    /// answer queued have not ended: until then the cloud folder can still
    /// be there.
    Answered,
    /// The questions about these folders wait for their answer.
    Asked(Vec<PathBuf>),
    /// None is open. The time when the last answer was applied, if there
    /// was one.
    Over { last_answer: Option<SystemTime> },
}

/// Where the questions about `local_path`, and about the folders in it,
/// stand.
pub fn standing(state_db: &DurableStateDb, local_path: &Path) -> Result<Standing, StateDbError> {
    let questions = state_db.decisions_at_or_under(DECISION_KIND, local_path)?;
    let deletion_is_queued = |path: &Path| -> Result<bool, StateDbError> {
        let kinds = state_db.queued_kinds_at(path)?;
        Ok(kinds.contains(&PendingIntentKind::Delete))
    };
    if questions.iter().any(DecisionRecord::waits_to_be_applied) {
        return Ok(Standing::Answered);
    }
    for (path, choice) in last_answers(&questions) {
        if choice == OPTION_REMOVE && (deletion_is_queued(path)? || deletion_is_queued(local_path)?)
        {
            return Ok(Standing::Answered);
        }
    }
    let asked: Vec<PathBuf> = questions
        .iter()
        .filter(|question| question.is_open())
        .filter_map(|question| question.path.clone())
        .collect();
    if !asked.is_empty() {
        return Ok(Standing::Asked(asked));
    }
    Ok(Standing::Over {
        last_answer: questions
            .iter()
            .filter(|question| {
                matches!(
                    question.choice.as_deref(),
                    Some(OPTION_REMOVE | OPTION_KEEP)
                )
            })
            .filter_map(|question| question.applied_at)
            .max(),
    })
}

/// The folders at and under `folder` that the user keeps in the cloud: the
/// last question about each one ended with `keep`.
pub fn kept_by_an_answer(
    state_db: &DurableStateDb,
    folder: &Path,
) -> Result<Vec<PathBuf>, StateDbError> {
    let questions = state_db.decisions_at_or_under(DECISION_KIND, folder)?;
    Ok(last_answers(&questions)
        .into_iter()
        .filter(|(_, choice)| *choice == OPTION_KEEP)
        .map(|(path, _)| path.to_path_buf())
        .collect())
}

/// How the last question about each folder ended, for the folders whose
/// last question is over.
fn last_answers(questions: &[DecisionRecord]) -> BTreeMap<&Path, &str> {
    let mut last: BTreeMap<&Path, &DecisionRecord> = BTreeMap::new();
    for question in questions {
        if let Some(path) = question.path.as_deref() {
            let known = last.entry(path).or_insert(question);
            if known.id < question.id {
                *known = question;
            }
        }
    }
    last.into_iter()
        .filter_map(|(path, question)| Some((path, question.choice.as_deref()?)))
        .collect()
}

/// Withdraws each open question about `local_path` and about the folders in
/// it, and returns how many that were.
pub fn withdraw_questions(
    state_db: &mut DurableStateDb,
    local_path: &Path,
    now: SystemTime,
) -> Result<usize, StateDbError> {
    let at_it = state_db.open_decision_question(DECISION_KIND, local_path)?;
    let asked_by_now = now + Duration::from_millis(1);
    let under_it = state_db.open_decisions_under(DECISION_KIND, local_path, asked_by_now)?;
    let open: Vec<i64> = at_it
        .filter(|question| !question.answered)
        .map(|question| question.id)
        .into_iter()
        .chain(under_it.into_iter().map(|(id, _)| id))
        .collect();
    for id in &open {
        state_db.withdraw_decision(*id, now)?;
    }
    Ok(open.len())
}

/// What this run knows about the removals of folders that keep something.
///
/// A removal asks about each entry one time. It leaves alone what was kept
/// since it was queued: a folder that the cloud keeps for files which no
/// listing shows, one that an answer keeps, and a file that this device
/// never compared. To ask again finds the same, and without end when the
/// entry cannot come back here.
///
/// The removal by the user took all else. A removal that Vapor queues again
/// later, for an answer or for a scan, takes only the folders in question
/// and what leads to them: another folder is one that another device made
/// since, and so is one of the same name with another id.
///
/// In memory only. After a restart, a removal that was in the queue asks one
/// time more, and counts as one of the user.
#[derive(Debug, Default)]
pub struct KeptFolders {
    /// When each folder and file was kept.
    kept: BTreeMap<PathBuf, SystemTime>,
    /// The removals that Vapor queued again, by the folder that goes.
    removed_again: HashMap<PathBuf, RemovedAgain>,
}

/// A removal that Vapor queued again.
#[derive(Clone, Debug, Default)]
pub struct RemovedAgain {
    /// When it was queued first and last. The queue keeps whole milliseconds,
    /// and so does this. A removal by the user that is in work at that moment
    /// was queued before, and is none of these.
    queued: Option<(SystemTime, SystemTime)>,
    /// The folders that it is for: the ones in question, and the highest one
    /// above them that is not here.
    folders: BTreeSet<PathBuf>,
}

impl RemovedAgain {
    fn with(mut self, folders: &[PathBuf]) -> Self {
        self.folders.extend(folders.iter().cloned());
        self
    }

    /// Whether the user removed the cloud folder that is at `local` with the
    /// id `id`. The index knows the id of a folder that this device synced,
    /// where the provider has ids: another device can have made the folder
    /// again. Else the folder counts that this removal is for, or that leads
    /// to one of those.
    pub fn is_of(&self, state_db: &DurableStateDb, local: &Path, id: Option<&str>) -> bool {
        match (state_db.synced_folder_id(local).ok().flatten(), id) {
            (Some(known), Some(id)) => known == id,
            _ => self.folders.iter().any(|folder| folder.starts_with(local)),
        }
    }
}

impl KeptFolders {
    pub fn keep(&mut self, folder: &Path, now: SystemTime) {
        self.kept.insert(folder.to_path_buf(), now);
    }

    /// Whether `folder` was kept since the removal that was queued at
    /// `queued_at`. The mark then takes the time `now`, so it holds for the
    /// deletions that this removal queues next. A mark later than `now` is
    /// from before the clock went back, and counts for nothing: the removal
    /// asks the cloud.
    pub fn is_kept_since(&mut self, folder: &Path, queued_at: SystemTime, now: SystemTime) -> bool {
        match self.kept.get_mut(folder) {
            Some(at) if queued_at <= *at && *at <= now => {
                *at = now;
                true
            }
            _ => false,
        }
    }

    /// Vapor queues the removal of `folder` again now, for `folders`.
    /// `waiting` is the time of the deletion that waits in the queue already,
    /// and `in_work` the time of the one that runs. The new one joins the one
    /// that waits. One of the user stays one of the user and takes all that it
    /// finds. One that Vapor queued again is for `folders` too. The one in
    /// work keeps what is known of it: it can go back to the queue.
    pub fn remove_again(
        &mut self,
        folder: &Path,
        folders: &[PathBuf],
        (waiting, in_work): (Option<SystemTime>, Option<SystemTime>),
        now: SystemTime,
    ) {
        let joined = match waiting {
            None => in_work
                .and_then(|queued_at| self.removed_again(folder, queued_at))
                .unwrap_or_default(),
            Some(queued_at) => match self.removed_again(folder, queued_at) {
                Some(again) => again,
                None => return,
            },
        };
        self.goes_on(folder, joined.with(folders), now);
    }

    /// The removal `again` queues the one of `folder` next. That one takes
    /// `folder` itself too.
    pub fn goes_on(&mut self, folder: &Path, again: RemovedAgain, now: SystemTime) {
        let mut again = again.with(&[folder.to_path_buf()]);
        let now = in_whole_millis(now);
        // With a clock that went back, the row that this one joins can have
        // the later time.
        let (first, last) = again.queued.unwrap_or((now, now));
        again.queued = Some((first.min(now), last.max(now)));
        self.removed_again.insert(folder.to_path_buf(), again);
    }

    /// The removal of `folder` that Vapor queued again ended, and the folder
    /// stays in the cloud. A later removal is another one.
    pub fn is_over(&mut self, folder: &Path) {
        self.removed_again.remove(folder);
    }

    /// The removal of `folder` that was queued at `queued_at`, when Vapor
    /// queued it again, and `None` for one of the user.
    pub fn removed_again(&self, folder: &Path, queued_at: SystemTime) -> Option<RemovedAgain> {
        self.removed_again
            .get(folder)
            .filter(|again| {
                again
                    .queued
                    .is_some_and(|(first, last)| first <= queued_at && queued_at <= last)
            })
            .cloned()
    }

    #[cfg(test)]
    pub(crate) fn kept(&self) -> usize {
        self.kept.len()
    }

    #[cfg(test)]
    pub(crate) fn has_a_mark(&self, folder: &Path) -> bool {
        self.removed_again.contains_key(folder)
    }

    /// The cloud does not hold `folder` any more.
    pub fn left(&mut self, folder: &Path) {
        self.nothing_waits_for(folder);
        self.removed_again.remove(folder);
    }

    /// No removal of `folder` or of a folder above it waits any more, so what
    /// was kept at and under it matters to none.
    pub fn nothing_waits_for(&mut self, folder: &Path) {
        let over: Vec<PathBuf> = self
            .kept
            .range::<Path, _>((Bound::Included(folder), Bound::Unbounded))
            .map(|(path, _)| path)
            .take_while(|path| path.starts_with(folder))
            .cloned()
            .collect();
        for path in over {
            self.kept.remove(&path);
        }
    }
}

/// `time` as the queue stores it.
fn in_whole_millis(time: SystemTime) -> SystemTime {
    let since = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    time - Duration::from_nanos(u64::from(since.subsec_nanos() % 1_000_000))
}

/// Reads back what [`evidence`] wrote. `None` for evidence that does
/// not hold a folder and a list of objects.
pub fn from_evidence(evidence: &serde_json::Value) -> Option<(RemotePath, Vec<UnlistedObject>)> {
    let folder = RemotePath::new(evidence["folder"].as_str()?).ok()?;
    let objects = evidence["objects"]
        .as_array()?
        .iter()
        .map(|object| {
            Some(UnlistedObject {
                id: object["id"].as_str()?.to_string(),
                name: object["name"].as_str()?.to_string(),
                modified_at_ms: object["modifiedAtMs"].as_u64()?,
                size: match &object["sizeBytes"] {
                    serde_json::Value::Null => None,
                    size => Some(size.as_u64()?),
                },
                folder: match object["kind"].as_str()? {
                    "directory" => true,
                    "file" => false,
                    _ => return None,
                },
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some((folder, objects))
}

/// The objects of an open question with the ones that a later deletion
/// of the folder found: one entry for each key, and the new keys come
/// last. A known object keeps the version that the question named,
/// which the user may have read: a later version of it fails the
/// compare of `remove`, and gets a question of its own.
pub fn merged(mut open: Vec<UnlistedObject>, found: &[UnlistedObject]) -> Vec<UnlistedObject> {
    for object in found {
        if !open.iter().any(|known| known.id == object.id) {
            open.push(object.clone());
        }
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(id: &str, name: &str, modified_at_ms: u64) -> UnlistedObject {
        UnlistedObject {
            id: id.to_string(),
            name: name.to_string(),
            modified_at_ms,
            size: Some(modified_at_ms / 100),
            folder: false,
        }
    }

    fn a_folder(id: &str, name: &str) -> UnlistedObject {
        UnlistedObject {
            folder: true,
            size: None,
            ..object(id, name, 0)
        }
    }

    #[test]
    fn the_evidence_gives_back_what_the_compare_reads() {
        let folder = RemotePath::new("Projects/Plans").expect("path");
        let objects = vec![
            object("id-1", "Budget", 1_000),
            object("6162", "a\\b", 2_000),
            UnlistedObject {
                size: None,
                ..object("id-4", "Plan", 3_000)
            },
            a_folder("id-3", "Old/New"),
        ];
        let (read_folder, read_objects) =
            from_evidence(&evidence(&folder, &objects)).expect("evidence reads back");
        assert_eq!(read_folder, folder);
        assert_eq!(read_objects, objects);
        assert!(from_evidence(&serde_json::json!({"folder": "Plans"})).is_none());
    }

    #[test]
    fn a_mark_from_before_the_clock_went_back_makes_no_removal_take_more() {
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let folder = Path::new("/home/ana/Plans");
        let mut folders = KeptFolders::default();
        folders.keep(folder, at(5_000));
        let of = [folder.join("f0")];
        folders.remove_again(folder, &of, (None, None), at(5_000));
        folders.remove_again(folder, &of, (Some(at(5_000)), None), at(100));
        assert!(!folders.is_kept_since(folder, at(100), at(101)));
        assert!(folders.removed_again(folder, at(5_000)).is_some());

        // A mark goes on with its removal: it holds for what that one queues
        // at 5 002, and not for a removal after it.
        assert!(folders.is_kept_since(folder, at(5_000), at(5_002)));
        assert!(folders.is_kept_since(folder, at(5_002), at(5_003)));
        assert!(!folders.is_kept_since(folder, at(5_004), at(5_005)));
        assert!(folders.removed_again(folder, at(5_001)).is_none());
    }

    #[test]
    fn what_was_kept_ends_with_the_last_removal_above_it() {
        let (at, top) = (SystemTime::UNIX_EPOCH, Path::new("/home/ana/Top"));
        let mut folders = KeptFolders::default();
        let kept = ["Top", "Top/a", "Top/a/b.txt", "Top b", "Top.txt", "Zoo"];
        for name in kept {
            folders.keep(&Path::new("/home/ana").join(name), at);
        }
        folders.nothing_waits_for(&top.join("a"));
        assert!(folders.is_kept_since(top, at, at));
        assert!(!folders.is_kept_since(&top.join("a/b.txt"), at, at));
        folders.left(top);
        assert_eq!(folders.kept(), 3, "the names next to it stay");
    }

    #[test]
    fn a_removal_that_vapor_queues_again_is_for_its_own_folders_and_ends() {
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let temp = tempfile::TempDir::new().expect("temp dir");
        let state_db = DurableStateDb::open(temp.path().join("vapor.sqlite")).expect("state db");
        let top = Path::new("/home/ana/Top");
        let takes = |folders: &KeptFolders, queued: u64, name: &str| {
            let again = folders
                .removed_again(top, at(queued))
                .expect("queued again");
            again.is_of(&state_db, &top.join(name), None)
        };
        let mut folders = KeptFolders::default();
        // The queue keeps whole milliseconds.
        let now = at(10) + Duration::from_micros(700);
        folders.remove_again(top, &[top.join("a/f0")], (None, None), now);
        assert!(
            ["", "a", "a/f0"]
                .iter()
                .all(|name| takes(&folders, 10, name))
        );
        assert!(!takes(&folders, 10, "b") && !takes(&folders, 10, "a/f0/new"));

        // A second answer joins the removal that waits.
        folders.remove_again(top, &[top.join("b/f1")], (Some(at(10)), None), at(11));
        assert!(takes(&folders, 10, "a") && takes(&folders, 10, "b"));

        // That one is over, and the next one is for its own folders. The
        // removal by the user that is in work since 11 is not that one.
        folders.remove_again(top, &[top.join("c")], (None, Some(at(9))), at(12));
        assert!(takes(&folders, 12, "c") && !takes(&folders, 12, "b"));
        assert!(folders.removed_again(top, at(11)).is_none());
        folders.is_over(top);
        assert!(!folders.has_a_mark(top));

        // A folder that goes for a synced file in it goes on its own too.
        let (file_in_it, again) = (top.join("g"), RemovedAgain::default());
        folders.goes_on(&file_in_it, again, at(12));
        let again = folders.removed_again(&file_in_it, at(12));
        assert!(again.is_some_and(|again| again.is_of(&state_db, &file_in_it, None)));

        // The removal by the user that waits stays one of the user.
        folders.remove_again(top, &[top.join("c")], (Some(at(13)), None), at(14));
        assert!(!folders.has_a_mark(top));
    }

    #[test]
    fn a_later_deletion_adds_new_objects_and_keeps_the_known_version_of_the_others() {
        let open = vec![
            object("id-1", "Budget", 1_000),
            object("id-2", "Notes", 1_000),
        ];
        let found = [
            object("id-2", "Notes v2", 5_000),
            object("id-3", "Slides", 3_000),
        ];
        assert_eq!(
            merged(open, &found),
            vec![
                object("id-1", "Budget", 1_000),
                object("id-2", "Notes", 1_000),
                object("id-3", "Slides", 3_000),
            ]
        );
    }

    #[test]
    fn the_question_names_ten_files_and_counts_the_rest() {
        let many = (0..12)
            .map(|n| object(&format!("id-{n}"), &format!("Doc {n}"), 0))
            .collect::<Vec<_>>();
        let text = question(Path::new("/home/ana/Plans"), &many, Here::TheFolder);
        assert!(text.contains("/home/ana/Plans"), "{text}");
        assert!(text.contains("12 files"), "{text}");
        assert!(text.contains("They stay in the cloud"), "{text}");
        assert!(
            text.contains("Choose remove to remove them from the cloud and to remove the folder"),
            "{text}"
        );
        assert!(
            text.contains("\"Doc 9\" and 2 more (the evidence of this question in `vapor decisions list --json` names each one)"),
            "{text}"
        );
        assert!(!text.contains("Doc 10"), "{text}");
        let one = question(Path::new("/home/ana/Plans"), &many[..1], Here::TheFolder);
        assert!(one.contains("holds a file that"), "{one}");
        assert!(one.contains("It stays in the cloud"), "{one}");
        assert!(one.contains("to remove it from the cloud"), "{one}");
        assert!(one.contains("or keep to keep it."), "{one}");
        assert!(!one.contains("folder among"), "{one}");
        assert_eq!(
            options(&many[..1], Here::TheFolder)[0].label,
            "Remove This File from the Cloud, and Remove the Folder"
        );
    }

    #[test]
    fn the_question_names_a_folder_as_a_folder_that_goes_with_all_it_holds() {
        let both = [object("id-1", "Budget", 0), a_folder("id-2", "a\\b")];
        let text = question(Path::new("/home/ana/Plans"), &both, Here::TheFolder);
        assert!(text.contains("holds a file and a folder that"), "{text}");
        assert!(text.contains("\"Budget\", the folder \"a\\b\""), "{text}");
        assert!(
            text.contains("The folder among them goes with all that it holds."),
            "{text}"
        );
        let [remove, keep] = options(&both, Here::TheFolder);
        assert_eq!(
            remove.label,
            "Remove These Files and Folders from the Cloud, and Remove the Folder"
        );
        assert_eq!(
            keep.label,
            "Keep the Folder and These Files and Folders in the Cloud"
        );

        let one = question(Path::new("/home/ana/Plans"), &both[1..], Here::TheFolder);
        assert!(one.contains("holds a folder that"), "{one}");
        assert!(
            one.contains("That folder goes with all that it holds."),
            "{one}"
        );
        assert!(
            !one.contains("file"),
            "no folder goes under the word file: {one}"
        );
        let [remove, _] = options(&both[1..], Here::TheFolder);
        assert_eq!(
            remove.label,
            "Remove This Folder with All It Holds from the Cloud, and Remove the Folder"
        );
    }

    #[test]
    fn the_question_says_what_happens_to_what_took_the_name_of_the_folder_here() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let file = temp.path().join("Plans");
        std::fs::write(&file, b"a file now").expect("file");
        std::fs::create_dir(temp.path().join("Back")).expect("folder");
        let at = |name: &str| Here::at(Some(temp.path()), &temp.path().join(name));
        assert_eq!(at("Plans"), Here::YourFile);
        assert_eq!(at("Back"), Here::TheFolder);
        assert_eq!(at("gone"), Here::Nothing);
        assert_eq!(at("gone/a"), Here::Nothing);
        assert_eq!(at("Plans/a/b"), Here::UnderYourFile);
        #[cfg(unix)]
        {
            // `Linked/Back` is a folder behind the link.
            std::os::unix::fs::symlink(temp.path(), temp.path().join("Linked")).expect("link");
            assert_eq!(at("Linked"), Here::SomethingElse);
            assert_eq!(at("Linked/Back"), Here::UnderSomethingElse);
        }

        let path = Path::new("/home/ana/Plans");
        let objects = [object("id-1", "Budget", 0)];
        let swap = question(path, &objects, Here::YourFile);
        assert!(swap.contains("with a file on this device"), "{swap}");
        assert!(
            swap.contains("and your file stays on this device"),
            "{swap}"
        );
        assert!(
            swap.contains("and your file takes its place there"),
            "{swap}"
        );
        assert!(
            swap.contains("Vapor then asks whether your file or the folder stays."),
            "{swap}"
        );
        assert!(!swap.contains("back on this device"), "{swap}");

        let under = question(path, &objects, Here::UnderYourFile);
        assert!(
            under.contains("a file of yours has the name of a folder above it")
                && under.contains("your file takes their place there")
                && under.contains(
                    "Vapor then asks whether your file or the folder in its place stays."
                ),
            "{under}"
        );
        assert!(!under.contains("back on this device"), "{under}");

        let taken = question(path, &objects, Here::SomethingElse);
        assert!(
            taken.contains("a link or a special file has its name there now"),
            "{taken}"
        );
        assert!(
            taken.contains("It stays in the cloud with the folder, and the link or special file stays on this device."),
            "{taken}"
        );
        assert!(
            taken.contains("The folder stays in the cloud while its name is taken on this device."),
            "{taken}"
        );
        let nothing = question(path, &objects, Here::Nothing);
        assert!(!nothing.contains("back on this device"), "{nothing}");
        assert!(
            nothing.contains("It stays in the cloud with the folder. Choose remove to remove it"),
            "{nothing}"
        );

        let linked = question(path, &objects, Here::UnderSomethingElse);
        assert!(
            linked.contains("a link or a special file has the name of a folder above it there now")
                && linked.contains("while that name is taken on this device"),
            "{linked}"
        );
        for here in [
            Here::TheFolder,
            Here::Nothing,
            Here::YourFile,
            Here::UnderYourFile,
            Here::SomethingElse,
            Here::UnderSomethingElse,
        ] {
            let text = question(path, &objects, here);
            assert!(
                !text.contains("trash"),
                "the stored words name no trash, which the user can turn off later: {text}"
            );
        }
        assert!(!taken.contains("back on this device"), "{taken}");
        assert!(!taken.contains("takes its place"), "{taken}");
        for here in [Here::SomethingElse, Here::UnderSomethingElse] {
            let [remove, keep] = options(&objects, here);
            assert_eq!(remove.label, "Remove This File from the Cloud");
            assert_eq!(keep.label, "Keep the Folder and This File in the Cloud");
        }
    }
}
