//! The `folder-names` decision: the names in one folder that one of the two
//! sides cannot hold, each with a name that both can. One question for a
//! folder, and one answer for all of its names.
//!
//! A name cannot be a sync path when it has a `/` or a `\` in it, when it is
//! `.` or `..`, or when it is no valid UTF-8. The disk of this device refuses
//! one that is too long, or that has a letter which the system does not know
//! yet. Google Drive holds all of them.
//!
//! Most disks also take two names that differ only in capitals, or in the form
//! of an accent, for one name. The second file comes down as a conflict copy
//! then ([`crate::conflict`]). It is in the list with the name that it has in the
//! cloud. When the other file is gone, the copy is in the list with the name of now,
//! and `rename` gives it its real name.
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
use vapor_providers::filesystem::is_internal_file_name;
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
    /// Another file of the folder has the name in other capitals, or with the other form
    /// of an accent, and this device cannot hold both.
    Spelling,
    /// The file is here as a conflict copy for that reason, and its real name is free now.
    RealName,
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
    /// The name of the other file, for one that this device cannot hold next to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_to: Option<String>,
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
            next_to: None,
        }
    }

    /// The file that is in `folder` as the conflict copy `copy` and stands in for the cloud
    /// file `name`, while `folder` cannot hold that name next to the one of another file. The
    /// record of the copy says so ([`DurableStateDb::name_aliases_in`]) and never its own
    /// name: an ordinary copy keeps that one when its file gets other capitals.
    pub fn of_a_copy(folder: &Path, copy: &std::ffi::OsStr, name: String) -> Option<Self> {
        let other = crate::name_collision::colliding_local_path(&folder.join(&name))?;
        let is_a_file =
            |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file());
        if !is_a_file(&folder.join(copy)) || !is_a_file(&other) {
            return None;
        }
        Some(Self {
            next_to: Some(other.file_name()?.to_str()?.to_string()),
            ..Self::new(name, Side::Local, false, Why::Spelling, key_of(copy))
        })
    }

    /// The conflict copy `copy`, whose real name nothing has here any more.
    pub fn with_a_free_name(copy: &std::ffi::OsStr, real_name: &std::ffi::OsStr) -> Option<Self> {
        Some(Self {
            new_name: Some(real_name.to_str()?.to_string()),
            ..Self::here(copy, false, Why::RealName)
        })
    }

    /// Whether the mode lets the user give this name another one. A mirror that only pulls
    /// has no rights over either side, and one that only pushes removes what the cloud has
    /// under a name of its own. The real name of a copy is the one that the cloud has, so no
    /// mirror has to undo it.
    pub fn may_change(&self, sync_mode: SyncMode) -> bool {
        self.why == Why::RealName || may_rename(sync_mode, self.side)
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

/// `"plan 3/4.pdf" to "plan 3-4.pdf"`, in one line whatever the name holds. One that cannot be
/// next to another file names that one too.
impl std::fmt::Display for BadName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "\"{}\"", in_one_line(&self.name))?;
        if let Some(new) = &self.new_name {
            write!(f, " to \"{}\"", in_one_line(new))?;
        }
        match &self.next_to {
            Some(other) => write!(f, " (next to \"{}\")", in_one_line(other)),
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

/// The rule of [`BadName::may_change`] for a name of `side`.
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

/// The first name on the way from `root` to `path` that the disk refuses, and the folder
/// that holds it. `None` when this device can hold all of them.
pub fn first_refused_name(root: &Path, path: &Path) -> Option<(PathBuf, String)> {
    let mut folder = root.to_path_buf();
    for name in path.strip_prefix(root).ok()?.iter() {
        let text = name.to_str()?;
        if the_disk_refuses(root, text) {
            return Some((folder, text.to_string()));
        }
        folder.push(name);
    }
    None
}

/// How many numbers a new name tries when an ignore rule hides them.
const NUMBERS_TRIED: u32 = 100;

/// Gives each of `names` the name that `rename` makes of it, where the mode
/// allows that. A new name is free on both sides: `others` are all names that the
/// folder has on either side. It is one that no ignore rule hides (`hides`, with
/// whether the name is a folder): a file with a hidden name stays here, and leaves
/// the cloud with its old one. When the rules hide each number, there is no new name.
pub fn with_new_names(
    names: &mut [BadName],
    root: &Path,
    sync_mode: SyncMode,
    others: impl IntoIterator<Item = String>,
    hides: &dyn Fn(&str, bool) -> bool,
) {
    let mut taken: HashSet<String> = others
        .into_iter()
        .map(|name| fold_name_fully(&name))
        .collect();
    for bad in names.iter_mut() {
        if !may_rename(sync_mode, bad.side) {
            continue;
        }
        let hidden_ones = std::cell::Cell::new(0);
        let is_hidden_and_not_the_last = |name: &str| {
            let is_hidden = hidden_ones.get() < NUMBERS_TRIED && hides(name, bad.folder);
            hidden_ones.set(hidden_ones.get() + u32::from(is_hidden));
            is_hidden
        };
        let new_name_of = |name: &str| {
            new_name::new_name(
                name,
                |letter| {
                    letter == char::REPLACEMENT_CHARACTER && bad.why == Why::NotText
                        || new_name::can_be_unknown(letter)
                            && the_disk_refuses(root, &letter.to_string())
                },
                |name| the_disk_refuses(root, name),
                |name| taken.contains(&fold_name_fully(name)) || is_hidden_and_not_the_last(name),
            )
        };
        // The names of Vapor's own files are for nobody else: a scan takes an old temporary
        // file away.
        let new = [
            bad.name.clone(),
            format!("-{}", bad.name),
            format!("-{}-", bad.name),
        ]
        .iter()
        .map(|name| new_name_of(name))
        .find(|new| !is_internal_file_name(new))
        .unwrap_or_else(|| new_name_of("-"));
        if hides(&new, bad.folder) {
            continue;
        }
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
    let all_are = |why: Why| names.iter().all(|bad| bad.why == why);
    let in_the_cloud = names.iter().all(|bad| bad.side == Side::Cloud);
    let one_is_a_copy = (names.iter()).any(|bad| [Why::Spelling, Why::RealName].contains(&bad.why));
    let cannot = match (all_are(Why::Disk), in_the_cloud, one_is_a_copy) {
        (true, ..) => "cannot be saved on this device",
        (_, true, _) => "in the cloud cannot be a name on a device",
        (.., true) => "are not the same on both sides",
        (.., false) => "cannot be synced",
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
    let can_rename = names.iter().any(|bad| bad.new_name.is_some());
    if all_are(Why::RealName) {
        let (are_here, get) = match names.len() {
            1 => (
                format!("One file in {folder} is here as a conflict copy"),
                "it gets its real name",
            ),
            count => (
                format!("{count} files in {folder} are here as conflict copies"),
                "they get their real names",
            ),
        };
        return format!(
            "{are_here}, and nothing has the real name any more: {list}. Choose rename, and {get}; \
             choose skip to leave the name as it is and stop being asked about it."
        );
    }
    if all_are(Why::Spelling) {
        let differ = match names.len() {
            1 => "One name".to_string() + " in {folder} differs",
            count => format!("{count} names in {{folder}} differ"),
        }
        .replace("{folder}", &folder.to_string());
        let (here, stay) = match names.len() {
            1 => (
                "the second one is here as a conflict copy",
                "both files stay, one with a number",
            ),
            _ => (
                "the second ones are here as conflict copies",
                "all files stay, one of each pair with a number",
            ),
        };
        let answers = match can_rename {
            true => format!(
                "Choose rename, and {stay}; choose skip to leave them as they are and stop being \
                 asked about them."
            ),
            false => {
                let give = match names.len() {
                    1 => "Both files stay. Give one of them",
                    _ => "All files stay. Give one of each pair",
                };
                format!(
                    "{give} another name in the cloud, or choose skip to stop being asked about \
                     them."
                )
            }
        };
        return format!(
            "{differ} from another one only in capitals or accents. This device cannot hold both \
             next to each other, so {here}: {list}. {answers}"
        );
    }
    if can_rename {
        let place = if in_the_cloud { " in the cloud" } else { "" };
        // The second one of a pair syncs already, under the name of a copy.
        let answers = match one_is_a_copy {
            true => {
                "Choose rename, and all of them sync under the new names; choose skip to leave \
                 them as they are and stop being asked about them."
            }
            false => {
                "Choose rename, and they sync; choose skip to leave them out and stop being asked \
                 about them."
            }
        };
        format!("{count} in {folder} {cannot}. Vapor can rename{place}: {list}. {answers}")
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
    new_name::new_name(
        name,
        |_| false,
        |candidate| the_disk_refuses(folder, candidate),
        |candidate| candidate == name || std::fs::symlink_metadata(folder.join(candidate)).is_ok(),
    )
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
/// name. No file is replaced: a name that is taken gets a number, and so does one that an
/// ignore rule `hides` by now. A copy gets its real name or none: with a number a mirror would
/// undo it. An entry that a rule hides by now stays as it is: what is in it
/// is for this device only. An entry that the disk keeps as it is does not stop the others. `None` when `go_on` ended the work before the last name.
pub fn rename_here(
    root: &Path,
    folder: &Path,
    names: &[BadName],
    hides: &dyn Fn(&str, bool) -> bool,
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
        if (from.file_name()).is_some_and(|name| hides(&name.to_string_lossy(), bad.folder)) {
            done.elsewhere += 1;
            continue;
        }
        let mut hidden_ones = 0;
        let only_this_one = bad.why == Why::RealName;
        let renamed = (1..).find_map(|number| {
            let to = new_name::with_number(new, number);
            if hides(&to, bad.folder) {
                hidden_ones += 1;
                let error = std::io::Error::other("the ignore rules hide each new name");
                return (only_this_one || hidden_ones >= NUMBERS_TRIED).then_some(Err(error));
            }
            match vapor_platform::fs_ops::noclobber_rename_on_this_device(from, &folder.join(to)) {
                Err(error)
                    if !only_this_one && error.kind() == std::io::ErrorKind::AlreadyExists =>
                {
                    None
                }
                outcome => Some(outcome),
            }
        });
        match renamed {
            Some(Ok(())) => done.renamed += 1,
            Some(Err(error))
                if [
                    std::io::ErrorKind::NotFound,
                    std::io::ErrorKind::AlreadyExists,
                ]
                .contains(&error.kind()) =>
            {
                done.elsewhere += 1;
            }
            _ => done.refused += 1,
        }
    }
    Some(done)
}

#[cfg(test)]
mod new_name_tests {
    use super::*;

    /// `.vapor-tmp/notes.txt` must not become a temporary file of Vapor, which a scan removes.
    #[test]
    fn a_new_name_is_never_one_of_the_files_of_vapor() {
        let temp = tempfile::TempDir::new().expect("temp");
        let marker = vapor_shared::constants::provider::OP_ID_SIDE_FILE_SUFFIX;
        for name in [".vapor-tmp/notes.txt", &format!("a/b{marker}")] {
            let bad = BadName::new(
                name.to_string(),
                Side::Cloud,
                false,
                Why::Sign,
                "id".to_string(),
            );
            let mut names = [bad];
            with_new_names(&mut names, temp.path(), SyncMode::TwoWay, [], &|_, _| false);
            let new = names[0].new_name.clone().expect("a new name");
            assert!(!is_internal_file_name(&new), "{name}: {new}");
        }
    }

    /// A file that gets a hidden name leaves the cloud, because its old name is gone here.
    #[test]
    fn a_new_name_is_one_that_no_rule_hides() {
        let temp = tempfile::TempDir::new().expect("temp");
        let new_name = |hides: &dyn Fn(&str, bool) -> bool| {
            let id = "id".to_string();
            let bad = BadName::new("a.txt".to_string(), Side::Local, false, Why::Spelling, id);
            let (mut names, others) = ([bad], ["A.txt".to_string()]);
            with_new_names(&mut names, temp.path(), SyncMode::TwoWay, others, hides);
            names[0].new_name.clone()
        };
        let second = |name: &str, _: bool| name == "a (2).txt";
        assert_eq!(new_name(&second).as_deref(), Some("a (3).txt"));
        assert_eq!(new_name(&|name, _| name.contains(" (")), None);
    }

    /// The user hid the file after the question. Its new name would show it to the cloud.
    #[test]
    fn a_file_that_a_rule_hides_keeps_its_name() {
        let temp = tempfile::TempDir::new().expect("temp");
        let copy = "a~conflict-mac-1750000000000.txt";
        std::fs::write(temp.path().join(copy), "own").expect("the copy");
        let mut bad = BadName::here(copy.as_ref(), false, Why::Spelling);
        bad.new_name = Some("a (2).txt".to_string());
        let rename = |hides: &dyn Fn(&str, bool) -> bool| {
            let names = std::slice::from_ref(&bad);
            let done = rename_here(temp.path(), temp.path(), names, hides, &|| true);
            done.expect("the end of the renames").renamed
        };
        assert_eq!(rename(&|name, _| name.contains("~conflict-")), 0);
        assert!(temp.path().join(copy).is_file());
        assert_eq!(rename(&|_, _| false), 1);
        assert!(temp.path().join("a (2).txt").is_file());
    }

    /// The first file came back right before the rename. A mirror that pulls would remove a
    /// file with a number.
    #[test]
    fn a_copy_gets_its_real_name_or_none() {
        let temp = tempfile::TempDir::new().expect("temp");
        let copy = "a~conflict-mac-1750000000000.txt";
        std::fs::write(temp.path().join(copy), "own").expect("the copy");
        std::fs::write(temp.path().join("a.txt"), "back").expect("the first file");
        let bad = BadName::with_a_free_name(copy.as_ref(), "a.txt".as_ref()).expect("text");
        assert!(bad.may_change(SyncMode::PullOnly));
        let rename = |hides: &dyn Fn(&str, bool) -> bool| {
            let names = std::slice::from_ref(&bad);
            let done = rename_here(temp.path(), temp.path(), names, hides, &|| true);
            let done = done.expect("the end of the renames");
            (done.renamed, done.elsewhere, done.refused)
        };
        assert_eq!(rename(&|_, _| false), (0, 1, 0));
        std::fs::remove_file(temp.path().join("a.txt")).expect("it goes again");
        assert_eq!(rename(&|name, _| name == "a.txt"), (0, 0, 1));
        assert!(temp.path().join(copy).is_file());
        assert_eq!(rename(&|_, _| false), (1, 0, 0));
        assert!(temp.path().join("a.txt").is_file());
    }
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
        let rename = |folder: &Path| rename_here(&root, folder, &names, &|_, _| false, &|| true);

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
            rename_here(&root, &folder, &names, &|_, _| false, &|| false),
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
