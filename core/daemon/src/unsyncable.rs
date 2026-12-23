//! The `unsyncable-name` decision: a file whose name cannot be
//! carried to the other side, so it never syncs. On this device that
//! is a name that is not valid UTF-8 (possible on Linux; macOS refuses
//! to create one) and a name with a backslash in it (macOS allows one;
//! the sync path model keeps `\` for the Windows separator and refuses
//! it in a name). In the cloud it is whatever the provider's listing
//! reports as no sync path: the same two in a cloud folder on a drive,
//! a `/` in a Google Drive name.
//!
//! A name can also be taken: the cloud folder folds case, holds the
//! entry under other capitals, and cannot hold both (`photos` here, with
//! a `Photos` in the cloud that an ignore rule hides, or with a second
//! folder `Photos` on a device that keeps the two apart). The provider
//! refuses the upload, and a walk of the name decides: it has both
//! listings, so it tells a taken name from a rename that another device
//! made a moment before. The name of a folder is one question, whatever
//! the folder holds.
//!
//! Nothing is at stake but the user's awareness, so the question
//! has one answer, `skip`, which stops the asking; the fix is a rename,
//! after which the walk finds the name gone and withdraws the
//! question. Design: `docs/architecture/data-flow.md` §Decisions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::state_db::{DecisionOption, DurableStateDb, StateDbError};

pub use vapor_shared::constants::decision::{KIND_UNSYNCABLE_NAME as DECISION_KIND, OPTION_SKIP};

/// The key of the evidence that holds the name in the cloud folder that
/// takes the place of the name here.
const TAKEN_BY: &str = "takenBy";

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
    /// A name with a backslash in it.
    pub fn backslash(path: &Path) -> Self {
        Self {
            shown_path: path.to_path_buf(),
            reason: "its name has a backslash in it, which the sync path model cannot carry"
                .to_string(),
            in_the_cloud: false,
            taken_by: None,
        }
    }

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
                "the cloud folder has \"{stored}\", and it cannot hold two names {which}"
            ),
            in_the_cloud: false,
            taken_by: Some(stored.to_string()),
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
            shown_path: local_directory.join(name.name.replace('/', "\u{2215}")),
            reason: name.reason.clone(),
            in_the_cloud: true,
            taken_by: None,
        }
    }

    pub fn not_utf8(path: &Path) -> Self {
        Self {
            shown_path: PathBuf::from(path.to_string_lossy().into_owned()),
            reason: "its name is not valid UTF-8, which the sync path model cannot carry"
                .to_string(),
            in_the_cloud: false,
            taken_by: None,
        }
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
        evidence
    }
}

/// The names here that the user was asked about because the cloud folder
/// holds another spelling of them. Also the ones that the user chose to
/// skip: that ends the asking, and the name syncs once it is free.
pub fn taken_names(
    state_db: &DurableStateDb,
) -> Result<BTreeMap<PathBuf, TakenHere>, StateDbError> {
    Ok(state_db
        .decision_paths_with(DECISION_KIND, TAKEN_BY, OPTION_SKIP)?
        .into_iter()
        .map(|(path, stored)| {
            (
                path,
                TakenHere {
                    stored,
                    compared: true,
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

pub fn question(name: &UnsyncableName) -> String {
    if name.in_the_cloud {
        return format!(
            "{} in the cloud folder cannot be synced: {}. It stays in the cloud only. Rename it \
             there and it syncs; choose skip to stop being asked about it.",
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
        "{} cannot be synced: {}. It stays on this device only. Rename it and it syncs; choose \
         skip to stop being asked about it.",
        name.shown_path.display(),
        name.reason
    )
}

pub fn options() -> [DecisionOption; 1] {
    [DecisionOption {
        key: OPTION_SKIP.to_string(),
        label: "Skip This Name; Stop Asking".to_string(),
    }]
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
                format!("the cloud folder has \"{stored}\""),
                apart.to_string(),
                format!("rename \"{stored}\" in the cloud"),
            ] {
                assert!(asked.contains(&part), "{part:?} is not in {asked:?}");
            }
            assert_eq!(taken.evidence()["takenBy"], stored);
        }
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
