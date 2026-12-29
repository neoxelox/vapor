//! The `folder-names` decision: the names in one folder that one of the two
//! sides cannot hold, each with a name that both can. One question for a
//! folder, and one answer for all of its names.
//!
//! A name cannot be a sync path when it has a `/` or a `\` in it, when it is
//! `.` or `..`, or when it is no valid UTF-8. The disk of this device refuses
//! one that is too long, or that has a letter which the system does not know
//! yet. Google Drive holds all of them.
//!
//! `rename` gives each name of the question the new one next to it: in the
//! cloud by the key of the object, so it keeps its versions and its shares, and
//! here by a rename that replaces nothing. What changed since the question stays
//! as it is, and what is still in the way is a new question. `skip` ends the
//! asking about the names that the question lists. A mode that forbids the
//! rename offers only `skip`. Design: `docs/architecture/data-flow.md`
//! §Decisions.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vapor_platform::fs_caps::{FilesystemCapabilities, NativeFilesystemCapabilities};
use vapor_shared::SyncMode;
use vapor_shared::new_name;
use vapor_shared::paths::fold_name_fully;

use crate::state_db::{DecisionOption, DurableStateDb, StateDbError};

pub use vapor_shared::constants::decision::{
    KIND_FOLDER_NAMES as DECISION_KIND, OPTION_RENAME, OPTION_SKIP,
};

/// The key of the evidence that lists the names.
const NAMES: &str = "names";
/// How many names the text of the question shows. The evidence has all.
const SHOWN: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Local,
    Cloud,
}

/// Why no side can hold the name of the other one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Why {
    /// A sign that no path can carry, or a name that stands for a place.
    Sign,
    /// The disk of this device takes no name of this length, or not this letter.
    Disk,
    NotText,
}

/// A name in a folder that one of the two sides cannot hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BadName {
    /// The name, as closely as text can show it.
    pub name: String,
    /// What `rename` makes of it. `None` where the mode forbids the rename.
    pub new_name: Option<String>,
    /// The side that has it.
    pub side: Side,
    pub folder: bool,
    pub why: Why,
    /// The key of the object at the provider, or the bytes of the name here.
    pub id: String,
}

impl BadName {
    pub fn new(name: String, side: Side, folder: bool, why: Why, id: String) -> Self {
        Self {
            name,
            new_name: None,
            side,
            folder,
            why,
            id,
        }
    }

    /// A name on this device.
    pub fn here(name: &std::ffi::OsStr, folder: bool, why: Why) -> Self {
        let id = key_of(name);
        Self::new(
            name.to_string_lossy().into_owned(),
            Side::Local,
            folder,
            why,
            id,
        )
    }

    fn is_about(&self, skipped: &HashSet<(Side, String)>) -> bool {
        skipped.contains(&(self.side, self.name.clone()))
    }
}

/// `"plan 3/4.pdf" to "plan 3-4.pdf"`, in one line whatever the name holds.
impl std::fmt::Display for BadName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "\"{}\"", in_one_line(&self.name))?;
        match &self.new_name {
            Some(new) => write!(f, " to \"{}\"", in_one_line(new)),
            None => Ok(()),
        }
    }
}

/// The key of a name on this device: its bytes, also when they are no text.
pub fn key_of(name: &std::ffi::OsStr) -> String {
    let bytes = name.as_encoded_bytes().iter();
    bytes.map(|byte| format!("{byte:02x}")).collect()
}

/// What a walk found in one folder that it compared whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamesOfAFolder {
    pub folder: PathBuf,
    pub names: Vec<BadName>,
}

/// Whether the mode lets the user give a name of `side` another one. A mirror that
/// only pulls has no rights over either side, and one that only pushes removes what
/// the cloud has under a name of its own.
pub fn may_rename(sync_mode: SyncMode, side: Side) -> bool {
    match sync_mode {
        SyncMode::TwoWay => true,
        SyncMode::PushOnly => side == Side::Local,
        SyncMode::PullOnly => false,
    }
}

/// Whether the disk of `root` refuses `name`.
pub fn the_disk_refuses(root: &Path, name: &str) -> bool {
    NativeFilesystemCapabilities::for_current_host().refuses_name(root, name)
}

/// Gives each of `names` the name that `rename` makes of it, where the mode
/// allows that. A new name is free on both sides: `others` are all names that the
/// folder has on either side.
pub fn with_new_names(
    names: &mut [BadName],
    root: &Path,
    sync_mode: SyncMode,
    others: impl IntoIterator<Item = String>,
) {
    let mut taken: HashSet<String> = others
        .into_iter()
        .map(|name| fold_name_fully(&name))
        .collect();
    for bad in names.iter_mut() {
        if !may_rename(sync_mode, bad.side) {
            continue;
        }
        let new = new_name::new_name(
            &bad.name,
            |letter| {
                letter == char::REPLACEMENT_CHARACTER && bad.why == Why::NotText
                    || new_name::can_be_unknown(letter)
                        && the_disk_refuses(root, &letter.to_string())
            },
            |name| the_disk_refuses(root, name),
            |name| taken.contains(&fold_name_fully(name)),
        );
        taken.insert(fold_name_fully(&new));
        bad.new_name = Some(new);
    }
}

pub fn evidence(names: &[BadName]) -> serde_json::Value {
    serde_json::json!({ NAMES: names })
}

/// The names that a question lists.
pub fn from_evidence(evidence: &serde_json::Value) -> Vec<BadName> {
    serde_json::from_value(evidence[NAMES].clone()).unwrap_or_default()
}

/// The names in `folder` that the user wants to hear no more of.
pub fn skipped_in(
    state_db: &DurableStateDb,
    folder: &Path,
) -> Result<HashSet<(Side, String)>, StateDbError> {
    let answers = state_db.evidence_of_answers(DECISION_KIND, folder, OPTION_SKIP)?;
    let names = answers.iter().flat_map(from_evidence);
    Ok(names.map(|bad| (bad.side, bad.name)).collect())
}

/// Leaves out of `names` what the user skipped, also in a question about one
/// file, as `1.0.0-alpha.2` asked it.
pub fn without_the_skipped(
    state_db: &DurableStateDb,
    folder: &Path,
    names: Vec<BadName>,
) -> Result<Vec<BadName>, StateDbError> {
    if names.is_empty() {
        return Ok(names);
    }
    let skipped = skipped_in(state_db, folder)?;
    let mut left = Vec::with_capacity(names.len());
    for bad in names {
        let of_one_file = crate::unsyncable::shown_in(folder, &bad.name);
        let kind = crate::unsyncable::DECISION_KIND;
        if !bad.is_about(&skipped)
            && !state_db.decision_answered(kind, &of_one_file, OPTION_SKIP)?
        {
            left.push(bad);
        }
    }
    Ok(left)
}

/// Whether the user is asked about `name` in `folder`, or skipped it.
pub fn was_told(
    state_db: &DurableStateDb,
    folder: &Path,
    side: Side,
    name: &str,
) -> Result<bool, StateDbError> {
    let asked = state_db.open_decision(DECISION_KIND, Some(folder))?;
    let lists_it = |evidence: &serde_json::Value| {
        let mut names = from_evidence(evidence).into_iter();
        names.any(|bad| bad.side == side && bad.name == name)
    };
    if asked.is_some_and(|asked| lists_it(&asked.evidence)) {
        return Ok(true);
    }
    let bad = BadName::new(name.to_string(), side, false, Why::Sign, String::new());
    Ok(without_the_skipped(state_db, folder, vec![bad])?.is_empty())
}

pub fn options(names: &[BadName]) -> Vec<DecisionOption> {
    let option = |key: &str, label: &str| DecisionOption {
        key: key.to_string(),
        label: label.to_string(),
    };
    let rename = names
        .iter()
        .any(|bad| bad.new_name.is_some())
        .then(|| option(OPTION_RENAME, "Rename"));
    rename
        .into_iter()
        .chain([option(OPTION_SKIP, "Skip")])
        .collect()
}

pub fn question(folder: &Path, names: &[BadName]) -> String {
    let of_the_disk = names.iter().all(|bad| bad.why == Why::Disk);
    let in_the_cloud = names.iter().all(|bad| bad.side == Side::Cloud);
    let cannot = match (of_the_disk, in_the_cloud) {
        (true, _) => "cannot be saved on this device",
        (false, true) => "in the cloud cannot be a name on a device",
        (false, false) => "cannot be synced",
    };
    let count = match names.len() {
        1 => "One name".to_string(),
        count => format!("{count} names"),
    };
    let shown = names.iter().take(SHOWN).map(ToString::to_string);
    let mut list = shown.collect::<Vec<_>>().join(", ");
    if names.len() > SHOWN {
        list += &format!(", and {} more", names.len() - SHOWN);
    }
    let folder = folder.display();
    if names.iter().any(|bad| bad.new_name.is_some()) {
        let place = if in_the_cloud { " in the cloud" } else { "" };
        format!(
            "{count} in {folder} {cannot}. Vapor can rename{place}: {list}. Choose rename, and they \
             sync; choose skip to leave them out and stop being asked about them."
        )
    } else {
        format!(
            "{count} in {folder} {cannot}: {list}. They stay where they are. Give them other names \
             there, and they sync; choose skip to stop being asked about them."
        )
    }
}

/// `name` with each sign that ends a line, or that moves text, as its code.
fn in_one_line(name: &str) -> String {
    name.chars()
        .flat_map(|sign| match sign.is_control() {
            true => sign.escape_unicode().collect::<Vec<_>>(),
            false => vec![sign],
        })
        .collect()
}

/// The name with the first number that nothing has in `folder` here: for a name that is
/// taken on the other side.
pub fn with_a_free_number(folder: &Path, name: &str) -> String {
    (2..)
        .map(|number| new_name::with_number(name, number))
        .find(|name| std::fs::symlink_metadata(folder.join(name)).is_err())
        .unwrap_or_default()
}

/// What `rename` did, for the record of the answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Done {
    pub renamed: usize,
    /// Another name, another place, or gone since the question.
    pub elsewhere: usize,
    pub refused: usize,
}

impl Done {
    pub fn count(&mut self, outcome: &vapor_providers::Renamed) {
        match outcome {
            vapor_providers::Renamed::To(_) => self.renamed += 1,
            vapor_providers::Renamed::Elsewhere => self.elsewhere += 1,
            vapor_providers::Renamed::Refused(_) => self.refused += 1,
            vapor_providers::Renamed::NotReached => {}
        }
    }

    pub fn summary(&self) -> String {
        let count = |count: usize| match count {
            1 => "1 name".to_string(),
            count => format!("{count} names"),
        };
        let mut summary = format!("renamed {}", count(self.renamed));
        if self.elsewhere > 0 {
            summary += &format!("; {} changed since the question", count(self.elsewhere));
        }
        if self.refused > 0 {
            summary += &format!("; {} cannot be changed there", count(self.refused));
        }
        summary
    }
}

/// Renames the entries of `folder` here that `names` lists, each by the bytes of its
/// name. No file is replaced: a name that is taken gets a number. An entry that the
/// disk keeps as it is does not stop the others. `None` when `go_on` ended the work
/// before the last name.
pub fn rename_here(
    root: &Path,
    folder: &Path,
    names: &[BadName],
    go_on: &dyn Fn() -> bool,
) -> Option<Done> {
    let mut done = Done::default();
    let names: Vec<&BadName> = names.iter().filter(|bad| bad.side == Side::Local).collect();
    if names.is_empty() {
        return Some(done);
    }
    // Behind a link is another folder than the one of the question.
    let is_the_folder = matches!(vapor_shared::paths::link_on_the_way(root, folder), Ok(None));
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) if is_the_folder => entries,
        Err(error) if is_the_folder && error.kind() == std::io::ErrorKind::PermissionDenied => {
            done.refused = names.len();
            return Some(done);
        }
        _ => {
            done.elsewhere = names.len();
            return Some(done);
        }
    };
    let here: HashMap<String, PathBuf> = entries
        .flatten()
        .map(|entry| (key_of(&entry.file_name()), entry.path()))
        .collect();
    for bad in names {
        if !go_on() {
            return None;
        }
        let (Some(new), Some(from)) = (&bad.new_name, here.get(&bad.id)) else {
            done.elsewhere += 1;
            continue;
        };
        for number in 1.. {
            let to = folder.join(new_name::with_number(new, number));
            match vapor_platform::fs_ops::noclobber_rename_on_this_device(from, &to) {
                Ok(()) => done.renamed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => done.elsewhere += 1,
                Err(_) => done.refused += 1,
            }
            break;
        }
    }
    Some(done)
}

// A name here has a sign that no path can carry only where a disk takes it.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn bad(name: &str, new_name: &str) -> BadName {
        BadName {
            new_name: Some(new_name.to_string()),
            ..BadName::here(name.as_ref(), false, Why::Sign)
        }
    }

    fn done(renamed: usize, elsewhere: usize, refused: usize) -> Option<Done> {
        Some(Done {
            renamed,
            elsewhere,
            refused,
        })
    }

    /// What is in the way of one name stops no other one, and the answer comes to its end.
    #[test]
    fn a_rename_here_goes_on_past_each_name_that_cannot_change() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let folder = root.join("Plans");
        std::fs::create_dir_all(&folder).expect("folder");
        for name in ["1\\2", "3\\4", "3-4"] {
            std::fs::write(folder.join(name), name).expect("a file");
        }
        let names = [
            bad("1\\2", "1-2"),
            bad("gone\\1", "gone-1"),
            bad("3\\4", "3-4"),
        ];
        let rename = |folder: &Path| rename_here(&root, folder, &names, &|| true);

        let rights = |mode| {
            let rights = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&folder, rights).expect("the rights");
        };
        rights(0o555);
        let locked = std::fs::write(folder.join("probe"), b"").is_err();
        let answer = rename(&folder);
        rights(0o755);
        // An account that no right stops renames them here already.
        if locked {
            assert_eq!(answer, done(0, 1, 2));
            assert_eq!(rename(&folder), done(2, 1, 0));
        }
        let text = |name: &str| std::fs::read_to_string(folder.join(name)).expect(name);
        assert_eq!(
            (text("1-2"), text("3-4 (2)")),
            ("1\\2".into(), "3\\4".into())
        );
        assert_eq!(text("3-4"), "3-4", "nothing is replaced");

        assert_eq!(
            rename_here(&root, &folder, &names, &|| false),
            None,
            "a stop"
        );
        assert_eq!(
            rename(&root.join("left")),
            done(0, 3, 0),
            "the folder is gone"
        );
        let away = temp.path().join("away");
        std::fs::create_dir(&away).expect("another folder");
        std::fs::write(away.join("1\\2"), b"not in the synced folder").expect("a file");
        std::os::unix::fs::symlink(&away, root.join("link")).expect("a link");
        assert_eq!(rename(&root.join("link")), done(0, 3, 0), "behind a link");
        assert!(away.join("1\\2").is_file());
    }
}
