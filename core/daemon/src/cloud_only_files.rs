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

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use vapor_providers::{RemotePath, UnlistedObject};

use crate::event_intents::PendingIntentKind;
use crate::state_db::{DecisionOption, DecisionScope, DurableStateDb, StateDbError};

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
    /// The open question names every object already, and stays.
    Open,
}

/// Asks about the cloud folder `remote_path`, which a deletion of
/// `local_path` kept for `objects`. A folder with an open question that
/// names every object keeps that question. When the deletion found an
/// object that the open question does not name, a new question names
/// them all, and the open one is withdrawn in the same write: an answer
/// to it fails and says that the question changed. The deletion asks
/// before it completes, so a stop between the two leaves the question.
pub fn ask(
    state_db: &mut DurableStateDb,
    local_path: &Path,
    remote_path: &RemotePath,
    objects: &[UnlistedObject],
    now: SystemTime,
) -> Result<Asked, StateDbError> {
    let Some(open) = state_db.open_decision(DECISION_KIND, Some(local_path))? else {
        let decision_id = create(state_db, local_path, remote_path, objects, now)?;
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
        return Ok(Asked {
            local_path: local_path.to_path_buf(),
            decision_id: open.id,
            asking: Asking::Open,
            objects: named,
        });
    }
    let decision_id = state_db.in_one_write(|state_db| {
        state_db.withdraw_decision(open.id, now)?;
        create(state_db, local_path, remote_path, &objects, now)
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
    now: SystemTime,
) -> Result<i64, StateDbError> {
    let here = Here::at(local_path);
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
    /// Nothing, or the folder, which is back here empty.
    TheFolder,
    /// A file of the user took the name of the folder.
    YourFile,
    /// A file of the user took the name of a folder above it.
    UnderYourFile,
    /// A link or a special file took the name of the folder.
    SomethingElse,
}

impl Here {
    /// What holds `local_path` now.
    pub fn at(local_path: &Path) -> Self {
        let entry = |path: &Path| std::fs::symlink_metadata(path).ok();
        match entry(local_path) {
            Some(metadata) if metadata.is_file() => Self::YourFile,
            Some(metadata) if !metadata.is_dir() => Self::SomethingElse,
            Some(_) => Self::TheFolder,
            None => match local_path.ancestors().skip(1).find_map(entry) {
                Some(above) if above.is_file() => Self::UnderYourFile,
                _ => Self::TheFolder,
            },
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
    match here {
        Here::TheFolder => format!(
            "You removed the folder {path} on this device. In the cloud it holds {what} that Vapor \
             does not sync: {names}. {they_stay} in the cloud with the folder, and the folder is \
             back on this device, empty. Choose remove to remove {them} from the cloud and to \
             remove the folder, or keep to keep {them}.{with_all}"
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
        Here::SomethingElse => format!(
            "You removed the folder {path} on this device, and a link or a special file has its \
             name there now. In the cloud the folder holds {what} that Vapor does not sync: \
             {names}. {they_stay} in the cloud with the folder, and the link or special file stays \
             on this device. Choose remove to remove {them} from the cloud. The folder stays in \
             the cloud while its name is taken on this device. Choose keep to keep {them}.{with_all}"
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
                Here::SomethingElse => format!("Remove {what} from the Cloud"),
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

/// The folders at and under `folder` whose question waits for an answer, or
/// has one that is not applied yet. The cloud keeps each of them.
pub fn waiting_at_or_under(
    state_db: &DurableStateDb,
    folder: &Path,
) -> Result<BTreeSet<PathBuf>, StateDbError> {
    Ok(state_db
        .decisions_at_or_under(DECISION_KIND, folder)?
        .into_iter()
        .filter(|decision| decision.applied_at.is_none())
        .filter_map(|decision| decision.path)
        .collect())
}

/// Whether a question about the folder `local_path`, or about a folder in it,
/// decides whether the cloud folder stays: it waits for an answer, or its
/// answer is not applied yet. A `remove` answer holds until the deletions that
/// it queued ended: until then the cloud folder can still be there.
pub fn is_in_question(state_db: &DurableStateDb, local_path: &Path) -> Result<bool, StateDbError> {
    let mut newest = BTreeMap::new();
    for decision in state_db.decisions_at_or_under(DECISION_KIND, local_path)? {
        if decision.applied_at.is_none() {
            return Ok(true);
        }
        if let Some(path) = decision.path.clone() {
            let known = newest.entry(path).or_insert_with(|| decision.clone());
            if known.id < decision.id {
                *known = decision;
            }
        }
    }
    let deletion_is_queued = |path: &Path| -> Result<bool, StateDbError> {
        let kinds = state_db.queued_kinds_at(path)?;
        Ok(kinds.contains(&PendingIntentKind::Delete))
    };
    for (path, decision) in newest {
        if decision.choice.as_deref() == Some(OPTION_REMOVE)
            && (deletion_is_queued(&path)? || deletion_is_queued(local_path)?)
        {
            return Ok(true);
        }
    }
    Ok(false)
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
        assert_eq!(Here::at(&file), Here::YourFile);
        assert_eq!(Here::at(temp.path()), Here::TheFolder);
        assert_eq!(Here::at(&temp.path().join("gone")), Here::TheFolder);
        assert_eq!(Here::at(&file.join("a/b")), Here::UnderYourFile);
        #[cfg(unix)]
        {
            let link = temp.path().join("Linked");
            std::os::unix::fs::symlink(temp.path(), &link).expect("link");
            assert_eq!(Here::at(&link), Here::SomethingElse);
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
        for here in [
            Here::TheFolder,
            Here::YourFile,
            Here::UnderYourFile,
            Here::SomethingElse,
        ] {
            let text = question(path, &objects, here);
            assert!(
                !text.contains("trash"),
                "the stored words name no trash, which the user can turn off later: {text}"
            );
        }
        assert!(!taken.contains("back on this device"), "{taken}");
        assert!(!taken.contains("takes its place"), "{taken}");
        let [remove, keep] = options(&objects, Here::SomethingElse);
        assert_eq!(remove.label, "Remove This File from the Cloud");
        assert_eq!(keep.label, "Keep the Folder and This File in the Cloud");
    }
}
