//! The `unsyncable-name` decision: a name that is taken, so a file or a
//! folder never syncs. A name that no path can carry, and one that the disk
//! refuses, is a matter of its folder ([`crate::folder_names`]).
//!
//! The cloud folder folds case, holds the entry under other capitals, and
//! cannot hold both (`photos` here, with a `Photos` in the cloud that an ignore
//! rule hides, or with a second folder `Photos` on a device that keeps the two
//! apart). The provider refuses the upload, and a walk of the name decides: it
//! has both listings, so it tells a taken name from a rename that another device
//! made a moment before. The name of a folder is one question, whatever the
//! folder holds.
//!
//! A file here has no name in the cloud either when a cloud folder that
//! an ignore rule hides has that very name. And Google Drive lets two objects
//! in one folder have one name, of which a device can hold one.
//!
//! `rename` gives an entry here the same name with a number, which replaces
//! nothing. `skip` stops the asking. After a rename by hand the walk finds the
//! name gone and withdraws the question. Design: `docs/architecture/data-flow.md` §Decisions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::state_db::{DecisionOption, DurableStateDb, StateDbError};

pub use vapor_shared::constants::decision::{
    KIND_UNSYNCABLE_NAME as DECISION_KIND, OPTION_RENAME, OPTION_SKIP,
};

/// The key of the evidence that holds the name which `rename` gives the entry here.
pub const NEW_NAME: &str = "newName";

/// The key of the evidence that holds the name in the cloud folder that
/// takes the place of the name here.
pub const TAKEN_BY: &str = "takenBy";

/// The key of the evidence that says what the two objects of one name in
/// the cloud are. A surface tells such a name from one that cannot be
/// synced: the first of the two does sync.
pub const SHARED_BY: &str = "sharedBy";

/// A name the walk could not carry, with the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsyncableName {
    /// The path, spelled as closely as the name allows (a byte that is
    /// not UTF-8 shows as the replacement character); the decision's
    /// scope key.
    pub shown_path: PathBuf,
    pub reason: String,
    /// The name is in the cloud folder, not on this device.
    pub in_the_cloud: bool,
    /// The name that the cloud folder holds in the place of this one,
    /// when it cannot tell the two apart.
    pub taken_by: Option<String>,
    /// Two objects in the cloud have the name: what the two are, in words.
    pub shared_by: Option<&'static str>,
}

/// A name here that the cloud folder holds under another spelling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakenHere {
    /// The name that the cloud folder holds.
    pub stored: String,
    /// The comparison of the two sides had its turn: what the index
    /// knows under the name here was settled, and the name is still
    /// taken. Before that, the rows can say that the cloud gave the
    /// entry other capitals a moment ago.
    pub compared: bool,
}

/// What a walk says of a name that was refused as taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameVerdict {
    /// Both names are there, and neither goes by itself.
    Taken,
    /// One of the two names is gone, or goes now.
    Free,
    /// The index has rows under the name here, so the walk compared it
    /// as any other name.
    Compared,
}

impl UnsyncableName {
    /// A name here in whose place the cloud folder holds `stored`.
    pub fn taken(path: &Path, stored: &str) -> Self {
        let only_capitals = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.to_lowercase() == stored.to_lowercase());
        let which = if only_capitals {
            "that differ only in capitals"
        } else {
            "that it reads as one"
        };
        Self {
            shown_path: path.to_path_buf(),
            reason: format!(
                "the folder in the cloud has \"{stored}\", and it cannot hold two names {which}"
            ),
            in_the_cloud: false,
            taken_by: Some(stored.to_string()),
            shared_by: None,
        }
    }

    /// A name that the provider found in the cloud folder that
    /// `local_directory` syncs with, and that cannot be a sync path.
    /// The key is where the file would be on this device. A `/` cannot
    /// be in a name there, so it shows as the division slash.
    pub fn in_the_cloud(
        local_directory: &Path,
        name: &vapor_providers::UnsyncableRemoteName,
    ) -> Self {
        Self {
            shown_path: shown_in(local_directory, &name.name),
            reason: name.reason.clone(),
            in_the_cloud: true,
            taken_by: None,
            shared_by: name.shared_by,
        }
    }

    /// A file here whose name a folder in the cloud has, and an ignore
    /// rule hides that folder.
    pub fn taken_by_a_hidden_folder(path: &Path) -> Self {
        Self {
            shown_path: path.to_path_buf(),
            reason: "the cloud has a folder of this name, which an ignore rule hides".to_string(),
            in_the_cloud: false,
            taken_by: None,
            shared_by: None,
        }
    }

    /// What `rename` makes of the name. An entry of the cloud has none, and in
    /// `pull-only` nothing here goes up under any name.
    pub fn new_name(&self, sync_mode: vapor_shared::SyncMode) -> Option<String> {
        let is_offered = !self.in_the_cloud && sync_mode != vapor_shared::SyncMode::PullOnly;
        let (folder, name) = (
            self.shown_path.parent()?,
            self.shown_path.file_name()?.to_str()?,
        );
        is_offered.then(|| crate::folder_names::with_a_free_number(folder, name))
    }

    /// What the question keeps of the name.
    pub fn evidence(&self) -> serde_json::Value {
        let mut evidence = serde_json::json!({
            "reason": self.reason,
            "side": if self.in_the_cloud { "cloud" } else { "local" },
        });
        if let Some(stored) = &self.taken_by {
            evidence[TAKEN_BY] = stored.as_str().into();
        }
        if let Some(the_two) = self.shared_by {
            evidence[SHARED_BY] = the_two.into();
        }
        evidence
    }
}

/// Where a cloud file named `name` would be in `folder` on this device. A `/`
/// cannot be in a name there, so it shows as the division slash.
pub fn shown_in(folder: &Path, name: &str) -> PathBuf {
    folder.join(name.replace('/', "\u{2215}"))
}

/// The names here that the user was asked about because the cloud folder
/// holds another spelling of them. Also the ones that the user chose to
/// skip: that ends the asking, and the name syncs once it is free. Such
/// a name can have synced since, so what the index knows under it is
/// compared first, each time.
pub fn taken_names(
    state_db: &DurableStateDb,
) -> Result<BTreeMap<PathBuf, TakenHere>, StateDbError> {
    Ok(state_db
        .decision_paths_with(DECISION_KIND, TAKEN_BY, OPTION_SKIP)?
        .into_iter()
        .map(|(path, stored, answered)| {
            (
                path,
                TakenHere {
                    stored,
                    compared: !answered,
                },
            )
        })
        .collect())
}

/// The names of `taken` that can be free after the entry at `path` left,
/// on either side: `path` is one of the two names, or a folder above.
pub fn freed_by<'a>(
    taken: &'a BTreeMap<PathBuf, TakenHere>,
    path: &'a Path,
) -> impl Iterator<Item = &'a PathBuf> {
    taken
        .iter()
        .filter(move |(name, here)| {
            name.starts_with(path) || name.with_file_name(&here.stored).starts_with(path)
        })
        .map(|(name, _)| name)
}

/// Whether the user is asked about the name at `path` for an entry of the cloud, such as the second
/// one of a name.
pub fn asks_about_the_cloud(state_db: &DurableStateDb, path: &Path) -> Result<bool, StateDbError> {
    let asked = state_db.open_decision(DECISION_KIND, Some(path))?;
    Ok(asked.is_some_and(|asked| asked.evidence["side"] == "cloud"))
}

/// The names in `folder` that the user is asked about for an entry of the cloud
/// ([`asks_about_the_cloud`]).
pub fn asked_about_the_cloud_in(
    state_db: &DurableStateDb,
    folder: &Path,
) -> Result<Vec<PathBuf>, StateDbError> {
    let asked = state_db.open_decision_paths(DECISION_KIND, "side")?;
    let is_in_it = |path: &Path, side: &Option<String>| {
        side.as_deref() == Some("cloud") && path.parent() == Some(folder)
    };
    Ok(asked
        .into_iter()
        .filter(|(path, side)| is_in_it(path, side))
        .map(|(path, _)| path)
        .collect())
}

/// Whether the user is asked about the name at `path`, or answered that
/// they want to hear no more of it.
pub fn was_told(state_db: &DurableStateDb, path: &Path) -> Result<bool, StateDbError> {
    Ok(state_db.open_decision(DECISION_KIND, Some(path))?.is_some()
        || state_db.decision_answered(DECISION_KIND, path, OPTION_SKIP)?)
}

pub fn question(name: &UnsyncableName) -> String {
    if let Some(the_two) = name.shared_by {
        return format!(
            "The cloud has {the_two} named \"{}\" in one place, and Vapor syncs the one that was \
             made first. What this device had of the other one stays here, and a change of it \
             waits. Rename one of the two in the cloud, and both sync; choose skip to stop being \
             asked about it.",
            name.shown_path
                .file_name()
                .unwrap_or(name.shown_path.as_os_str())
                .to_string_lossy(),
        );
    }
    if name.in_the_cloud {
        return format!(
            "{} in the cloud cannot be synced: {}. What this device has of it stays here, \
             and a change of it waits. Rename it there and it syncs; choose skip to stop being \
             asked about it.",
            name.shown_path
                .file_name()
                .unwrap_or(name.shown_path.as_os_str())
                .to_string_lossy(),
            name.reason
        );
    }
    if let Some(stored) = &name.taken_by {
        return format!(
            "{} cannot be synced: {}. It stays on this device only. Rename it here, or rename \
             \"{stored}\" in the cloud, and it syncs; choose skip to stop being asked about it.",
            name.shown_path.display(),
            name.reason
        );
    }
    format!(
        "{} cannot be synced: {}. It does not go to the cloud. Rename it and it syncs; choose \
         skip to stop being asked about it.",
        name.shown_path.display(),
        name.reason
    )
}

pub fn options() -> [DecisionOption; 1] {
    [DecisionOption {
        key: OPTION_SKIP.to_string(),
        label: "Skip This Name".to_string(),
    }]
}

/// [`options`] with `rename`, which gives the entry the name `new_name`.
pub fn options_with(new_name: Option<&str>) -> Vec<DecisionOption> {
    let rename = new_name.map(|_| DecisionOption {
        key: OPTION_RENAME.to_string(),
        label: "Rename".to_string(),
    });
    rename.into_iter().chain(options()).collect()
}

/// The question about `name`, its options, and what it keeps, for `sync_mode`.
pub fn asked(
    name: &UnsyncableName,
    sync_mode: vapor_shared::SyncMode,
) -> (String, Vec<DecisionOption>, serde_json::Value) {
    let new_name = name.new_name(sync_mode);
    let mut text = question(name);
    let mut evidence = name.evidence();
    if let Some(new) = &new_name {
        text += &format!(" Or choose rename, and it gets the name \"{new}\" and syncs.");
        evidence[NEW_NAME] = new.as_str().into();
    }
    (text, options_with(new_name.as_deref()), evidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_about_a_taken_name_names_both_and_what_tells_them_apart() {
        for (name, stored, apart) in [
            ("photos", "Photos", "two names that differ only in capitals"),
            ("stra\u{df}e", "STRASSE", "two names that it reads as one"),
        ] {
            let path = Path::new("/home/sam/Sync").join(name);
            let taken = UnsyncableName::taken(&path, stored);
            let asked = question(&taken);
            for part in [
                path.display().to_string(),
                format!("the folder in the cloud has \"{stored}\""),
                apart.to_string(),
                format!("rename \"{stored}\" in the cloud"),
            ] {
                assert!(asked.contains(&part), "{part:?} is not in {asked:?}");
            }
            assert_eq!(taken.evidence()["takenBy"], stored);
            assert!(taken.evidence().get("sharedBy").is_none());
        }
    }

    /// The app has words of its own for it, because one of the two syncs.
    #[test]
    fn the_evidence_says_that_two_in_the_cloud_have_the_name() {
        let twice = UnsyncableName::in_the_cloud(
            Path::new("/home/sam/Sync"),
            &vapor_providers::UnsyncableRemoteName {
                id: "id-1".to_string(),
                folder: false,
                name: "Photos".to_string(),
                reason: "a second folder there has this name".to_string(),
                shared_by: Some("two folders"),
            },
        );
        assert_eq!(twice.evidence()["sharedBy"], "two folders");
        assert_eq!(twice.evidence()["side"], "cloud");
    }

    /// A name that the user skipped can have synced since, so a walk
    /// compares its rows first. The answer is about one cloud folder:
    /// another one can hold both names.
    #[test]
    fn a_skip_of_a_taken_name_lasts_as_long_as_its_cloud_folder() {
        let at = |seconds| std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        let temp = tempfile::TempDir::new().expect("temp");
        let mut db = DurableStateDb::open(temp.path().join("vapor.sqlite")).expect("open");
        let root = Path::new("/home/sam/Sync");
        let (taken, hidden) = (root.join("photos"), root.join("build"));
        let mut ask = |name: UnsyncableName| {
            db.create_decision(
                DECISION_KIND,
                crate::state_db::DecisionScope::Path,
                Some(&name.shown_path),
                &question(&name),
                &options(),
                &name.evidence(),
                at(0),
            )
            .expect("question")
        };
        let ids = [
            ask(UnsyncableName::taken(&taken, "Photos")),
            ask(UnsyncableName::taken_by_a_hidden_folder(&hidden)),
        ];
        let compared = |db: &DurableStateDb| -> Vec<(PathBuf, bool)> {
            taken_names(db)
                .expect("read")
                .into_iter()
                .map(|(path, here)| (path, here.compared))
                .collect()
        };
        assert_eq!(compared(&db), vec![(taken.clone(), true)], "an open one");

        for id in ids {
            db.resolve_decision(id, OPTION_SKIP, at(1)).expect("skip");
            db.mark_decision_applied(id, at(1)).expect("applied");
        }
        assert_eq!(compared(&db), vec![(taken.clone(), false)], "a skipped one");

        db.withdraw_path_questions(at(2))
            .expect("another cloud folder");
        assert_eq!(compared(&db), vec![]);
        let skipped = |path: &Path| {
            db.decision_answered(DECISION_KIND, path, OPTION_SKIP)
                .expect("read")
        };
        assert!(!skipped(&taken), "the user is asked again there");
        assert!(skipped(&hidden), "a rule of this device hides that name");
    }

    /// The change that frees a name is at one of the two names, or at a
    /// folder above them, and at nothing under them.
    #[test]
    fn a_change_frees_the_names_that_it_can_end() {
        let root = Path::new("/home/sam/Sync");
        let taken = BTreeMap::from([(
            root.join("work/photos"),
            TakenHere {
                stored: "Photos".to_string(),
                compared: true,
            },
        )]);
        for (change, frees) in [
            ("work/photos", true),
            ("work/Photos", true),
            ("work", true),
            ("work/photos/a.txt", false),
            ("work/Photos/a.txt", false),
            ("work/PHOTOS", false),
            ("other", false),
        ] {
            assert_eq!(
                freed_by(&taken, &root.join(change)).count(),
                usize::from(frees),
                "{change}"
            );
        }
    }
}
