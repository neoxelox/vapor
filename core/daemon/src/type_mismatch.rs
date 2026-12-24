//! The `type-mismatch` decision: a path that is a file on one side and
//! a directory on the other. Two-way sync has no rule that picks a
//! winner without guessing, so both sides stay untouched and the user
//! is asked. Design: `docs/architecture/data-flow.md` §Decisions.

use std::path::{Path, PathBuf};

use crate::event_intents::PendingIntentKind;
use crate::name_collision::folded_path;
use crate::state_db::{DecisionOption, DurableStateDb, StateDbError};

pub use vapor_shared::constants::decision::{
    KIND_TYPE_MISMATCH as DECISION_KIND, OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD, OPTION_PREFER_LOCAL,
};

/// A cloud file that the index cannot vouch for: why the side here does
/// not replace the cloud side. With a file here, a file in the cloud
/// folder; with a folder here, the cloud file at the name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unvouched {
    /// Its path on this device.
    pub path: PathBuf,
    pub since: Since,
    /// The cloud file as Vapor read it when it asked.
    pub version: Version,
}

/// A file against a folder that a plan met, for the runtime to ask
/// about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Met {
    /// The name: the file here, or the folder here.
    pub name: PathBuf,
    /// The cloud files that the index cannot vouch for: under the name
    /// of a file here, or at the name of a folder here.
    pub shown: Vec<Unvouched>,
    /// A deletion keeps these cloud files: the question opens at once,
    /// also while an answer about the name lands.
    pub kept_by_a_deletion: bool,
}

/// A link, or a special file, here that has the name of a cloud entry,
/// for the runtime to ask about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkMet {
    pub link: PathBuf,
    pub cloud_is_folder: bool,
    /// As [`Met::kept_by_a_deletion`].
    pub kept_by_a_deletion: bool,
}

/// Why the index cannot vouch for a cloud file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Since {
    /// This device never synced it.
    NeverSynced,
    /// It synced, and changed in the cloud since the last sync.
    LastSync,
    /// A question showed it, and it changed in the cloud since.
    LastQuestion,
}

impl Since {
    fn label(self) -> &'static str {
        match self {
            Self::NeverSynced => "never-synced",
            Self::LastSync => "last-sync",
            Self::LastQuestion => "last-question",
        }
    }

    fn from_label(label: &str) -> Option<Self> {
        [Self::NeverSynced, Self::LastSync, Self::LastQuestion]
            .into_iter()
            .find(|since| since.label() == label)
    }
}

/// A cloud file as a listing or a look gave it: enough to tell later
/// whether it is still that file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub size_bytes: u64,
    pub content_hash: Option<String>,
    pub modified_at_ms: u64,
}

impl Version {
    pub fn of(entry: &vapor_providers::RemoteEntry) -> Self {
        Self {
            size_bytes: entry.size_bytes,
            content_hash: entry.content_hash.clone(),
            modified_at_ms: entry
                .modified_at
                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                .map_or(0, |since| since.as_millis() as u64),
        }
    }

    /// The same size, and the same hash where both have one, else the
    /// same time.
    fn is(&self, other: &Self) -> bool {
        self.size_bytes == other.size_bytes
            && match (&self.content_hash, &other.content_hash) {
                (Some(this), Some(that)) => this == that,
                _ => self.modified_at_ms == other.modified_at_ms,
            }
    }
}

/// The cloud file at the name of a folder here, when its row does not
/// vouch for it: no row, or a row that it no longer matches. A row
/// with no time of the cloud file, and a listing with no hash, cannot
/// tell: that is no change.
pub fn cloud_file_at_the_name(
    row: Option<&crate::state_db::SyncIndexEntry>,
    path: &Path,
    entry: &vapor_providers::RemoteEntry,
) -> Option<Unvouched> {
    let since = match row {
        None => Since::NeverSynced,
        Some(row) if cloud_file_changed(row, entry) => Since::LastSync,
        Some(_) => return None,
    };
    Some(Unvouched {
        path: path.to_path_buf(),
        since,
        version: Version::of(entry),
    })
}

fn cloud_file_changed(
    row: &crate::state_db::SyncIndexEntry,
    remote: &vapor_providers::RemoteEntry,
) -> bool {
    if row.size_bytes != remote.size_bytes {
        return true;
    }
    if let Some(hash) = remote.content_hash.as_deref()
        && !row.content_hash.is_empty()
    {
        return hash != row.content_hash;
    }
    row.remote_modified_at.is_some() && !row.matches_remote(remote.size_bytes, remote.modified_at)
}

/// What has a name on this device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Here {
    File,
    Folder,
    /// A link, or a special file. It never syncs.
    Link,
}

impl Here {
    pub fn of(metadata: &std::fs::Metadata) -> Self {
        if metadata.is_dir() {
            Self::Folder
        } else if metadata.is_file() {
            Self::File
        } else {
            Self::Link
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Folder => "directory",
            Self::Link => "link",
        }
    }

    /// The side here when Vapor asked, as the evidence of a question
    /// says it.
    pub fn from_label(label: Option<&str>) -> Self {
        [Self::Folder, Self::Link]
            .into_iter()
            .find(|here| Some(here.label()) == label)
            .unwrap_or(Self::File)
    }
}

/// The evidence of a question: the kinds of the two sides, and the
/// cloud files that the index could not vouch for when Vapor asked. An
/// answer that removes the cloud side acts only while the cloud holds
/// no other such file, and each one is still the version shown.
pub fn evidence(local_is_dir: bool, shown: &[Unvouched]) -> serde_json::Value {
    let files = shown
        .iter()
        .map(|file| {
            serde_json::json!({
                "path": file.path.to_string_lossy(),
                "since": file.since.label(),
                "size": file.version.size_bytes,
                "hash": file.version.content_hash,
                "modifiedAt": file.version.modified_at_ms,
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "local": if local_is_dir { Here::Folder } else { Here::File }.label(),
        "cloud": if local_is_dir { "file" } else { "directory" },
        "files": files,
    })
}

/// The cloud files that a question showed, as [`evidence`] wrote them.
/// A file that the evidence does not name in full is left out: the
/// answer then reads it as one that the question did not show.
pub fn shown(evidence: &serde_json::Value) -> Vec<Unvouched> {
    let Some(files) = evidence["files"].as_array() else {
        return Vec::new();
    };
    files
        .iter()
        .filter_map(|file| {
            Some(Unvouched {
                path: PathBuf::from(file["path"].as_str()?),
                since: Since::from_label(file["since"].as_str()?)?,
                version: Version {
                    size_bytes: file["size"].as_u64()?,
                    content_hash: file["hash"].as_str().map(str::to_string),
                    modified_at_ms: file["modifiedAt"].as_u64()?,
                },
            })
        })
        .collect()
}

/// What the question shows when it is asked again: the cloud files that
/// the index cannot vouch for `now`, with first the one that the
/// question did not show as it is now. `None` when it showed each one:
/// the answer acts. A file that the question showed and that left the
/// cloud since asks nothing.
pub fn asked_again(shown: &[Unvouched], now: &[Unvouched]) -> Option<Vec<Unvouched>> {
    let shown: std::collections::HashMap<&Path, &Version> = shown
        .iter()
        .map(|was| (was.path.as_path(), &was.version))
        .collect();
    let changed = now.iter().position(|file| {
        shown
            .get(file.path.as_path())
            .is_none_or(|was| !was.is(&file.version))
    })?;
    let mut files = now.to_vec();
    let mut first = files.remove(changed);
    if shown.contains_key(first.path.as_path()) {
        first.since = Since::LastQuestion;
    }
    files.insert(0, first);
    Some(files)
}

/// The question. Its reason is the first file of `shown`, a cloud file
/// that the index cannot vouch for, when Vapor found one; a cloud file
/// at the name that never synced needs none, the clash says it.
///
/// The texts of a question are stored with it, and its answer can come
/// after the user turned the trash on or off. So they say what an answer
/// removes, and never where it goes.
pub fn question(path: &Path, local_is_dir: bool, shown: &[Unvouched]) -> String {
    let (here, there) = if local_is_dir {
        ("a folder", "a file")
    } else {
        ("a file", "a folder")
    };
    let why = shown
        .first()
        .filter(|file| !(local_is_dir && file.since == Since::NeverSynced))
        .map(|file| {
            let since = match file.since {
                Since::NeverSynced => "this device never synced",
                Since::LastSync => "changed in the cloud since the last sync",
                Since::LastQuestion => "changed in the cloud after the last question",
            };
            if local_is_dir {
                format!(" The cloud file is one that {since}.")
            } else {
                format!(
                    " The cloud folder holds {}, which {since}.",
                    file.path.display()
                )
            }
        })
        .unwrap_or_default();
    format!(
        "{} is {here} on this device and {there} in the cloud.{why} Vapor is leaving both untouched. \
         Keep both (the local one moves to a conflict name and the cloud one comes down under \
         the original name), keep this device's (the cloud one is removed), or keep the cloud's \
         (the local one is removed)?",
        path.display()
    )
}

/// Whether the question `asked` about the file here at `path` shows a
/// cloud file as its reason. A question with no reason was asked by a
/// walk that did not list the cloud folder. Read from the text of the
/// question, with no parse of its evidence. What [`Asking::after`] says
/// comes before that text.
pub fn shows_a_file(path: &Path, asked: &str) -> bool {
    !asked.ends_with(&question(path, false, &[]))
}

/// Whether the side on this device was a folder when Vapor asked, as
/// the evidence of the question says.
pub fn local_was_a_folder(evidence: &serde_json::Value) -> bool {
    evidence["local"].as_str() == Some("directory")
}

/// An open question about a file against a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenQuestion {
    pub path: PathBuf,
    /// The side here when Vapor asked. The cloud side was a file against
    /// a folder, a folder against a file, and either against a link.
    pub local: Here,
}

/// The open questions about a file against a folder.
pub fn open_questions(
    state_db: &crate::state_db::DurableStateDb,
) -> Result<Vec<OpenQuestion>, crate::state_db::StateDbError> {
    Ok(state_db
        .open_decision_paths(DECISION_KIND, "local")?
        .into_iter()
        .map(|(path, local)| OpenQuestion {
            path,
            local: Here::from_label(local.as_deref()),
        })
        .collect())
}

/// The folder to walk after a change on this device at `path`, when
/// the change can end a question: the entry at the name of a question
/// is gone or of another kind now, or a folder above that name is no
/// folder now. `now_here` reads what is at `path` (`None`: nothing); it
/// runs only when a question is at `path` or under it. A save of a file
/// ends nothing. The two spellings of one name count as one: a question
/// about a link has the name as the cloud spells it. Where the volume
/// keeps them apart, the walk finds nothing to do.
pub fn walk_for_local_change(
    questions: &[OpenQuestion],
    path: &Path,
    now_here: impl FnOnce() -> Option<Here>,
) -> Option<PathBuf> {
    if questions.is_empty() {
        return None;
    }
    let changed = folded_path(path);
    let mut at_or_under = questions
        .iter()
        .map(|question| (folded_path(&question.path), question.local))
        .filter(|(name, _)| name.starts_with(&changed))
        .peekable();
    at_or_under.peek()?;
    let here = now_here();
    at_or_under
        .any(|(name, local)| {
            // A folder above the name was a folder on both sides.
            let was = if name == changed { local } else { Here::Folder };
            here != Some(was)
        })
        .then(|| path.to_path_buf())
}

/// The folder to walk after a change of the cloud at `path` (the path
/// of this device that it maps to), when the change can end a
/// question: a removal at the name of a question or above it, a file
/// at the name where the cloud had a folder, or an entry under the
/// name where the cloud had a file. A change of the cloud file of a
/// question ends nothing, and while a link is here, only a removal ends
/// its question.
pub fn walk_for_cloud_change(
    questions: &[OpenQuestion],
    path: &Path,
    removed: bool,
) -> Option<PathBuf> {
    if removed {
        return questions
            .iter()
            .any(|question| question.path.starts_with(path))
            .then(|| path.to_path_buf());
    }
    questions.iter().find_map(|question| {
        let ends = match question.local {
            Here::Folder => path != question.path && path.starts_with(&question.path),
            Here::File => path == question.path,
            Here::Link => false,
        };
        ends.then(|| question.path.clone())
    })
}

/// Removes the rows that the look of a `prefer-local` answer about
/// `name` wrote and that no deletion uses any more. Such a row lives
/// only while a deletion that the answer queued compares a cloud file
/// with it: without the row, nothing is deleted on either side. A row
/// of a file that synced stays.
pub fn forget_the_rows_of_a_look(
    state_db: &mut DurableStateDb,
    name: &Path,
) -> Result<usize, StateDbError> {
    state_db.remove_rows_of_a_look(name, name, true)
}

/// The writes that go with a new question about `name`: an earlier
/// answer about the name no longer holds. Its deletions that wait
/// leave the queue, a deletion in work ends its one file, and the rows
/// of its look go with them. Part of the write that opens the
/// question.
pub fn end_earlier_answers(state_db: &mut DurableStateDb, name: &Path) -> Result<(), StateDbError> {
    state_db.withdraw_waiting_deletions_of_answers(name)?;
    forget_the_rows_of_a_look(state_db, name)?;
    Ok(())
}

/// A deletion that an answer queued at `path` ended: it removed its
/// cloud object, kept it, or failed for good. The row of the look that
/// it used goes. With the last deletion of an answer, every row of its
/// look goes, also one that no deletion was queued for. Each end does
/// the same small work, however many files the cloud folder holds.
pub fn after_a_deletion_of_an_answer(
    state_db: &mut DurableStateDb,
    path: &Path,
) -> Result<(), StateDbError> {
    for name in path.ancestors() {
        if !state_db.decision_answered(DECISION_KIND, name, OPTION_PREFER_LOCAL)? {
            continue;
        }
        if state_db.has_deletions_of_answers(name)? {
            state_db.remove_rows_of_a_look(name, path, false)?;
        } else {
            forget_the_rows_of_a_look(state_db, name)?;
        }
    }
    Ok(())
}

/// A move took the cloud objects at `path`, or with `under` those under
/// it too: the deletions of them that wait leave the queue, since they
/// have nothing left to remove. One that an answer queued ends here as
/// it ends after its work. Returns how many went.
pub fn withdraw_deletions_after_a_move(
    state_db: &mut DurableStateDb,
    path: &Path,
    under: bool,
) -> Result<usize, StateDbError> {
    let withdrawn = if under {
        state_db.discard_queued_of_kind_under(path, PendingIntentKind::Delete)?
    } else {
        state_db.discard_queued_of_kind_at(path, PendingIntentKind::Delete)?
    };
    if withdrawn > 0 {
        after_a_deletion_of_an_answer(state_db, path)?;
    }
    Ok(withdrawn)
}

/// The queue lost every deletion while the index stayed: the rows of
/// the look of each `prefer-local` answer go.
pub fn after_every_deletion_went(state_db: &mut DurableStateDb) -> Result<(), StateDbError> {
    for name in state_db.paths_answered(DECISION_KIND, OPTION_PREFER_LOCAL)? {
        forget_the_rows_of_a_look(state_db, &name)?;
    }
    Ok(())
}

/// The rows at `from` and under it moved to `to`, and the deletions
/// queued for them stayed at the old paths. The rows of the look of a
/// `prefer-local` answer that moved go: at the new place of the name,
/// or at the new place under it. Comes before a write that gives the
/// moved rows a new time.
pub fn after_rows_moved(
    state_db: &mut DurableStateDb,
    from: &Path,
    to: &Path,
) -> Result<(), StateDbError> {
    for name in state_db.paths_answered(DECISION_KIND, OPTION_PREFER_LOCAL)? {
        if name.starts_with(from) || from.starts_with(&name) {
            state_db.remove_rows_of_a_look(&name, to, true)?;
        }
    }
    Ok(())
}

pub fn options(local_is_dir: bool) -> [DecisionOption; 3] {
    let local = if local_is_dir { "Folder" } else { "File" };
    let cloud = if local_is_dir { "File" } else { "Folder" };
    [
        DecisionOption {
            key: OPTION_KEEP_BOTH.to_string(),
            label: format!(
                "Keep Both: Move This Device's {local} to a Conflict Name, Bring the Cloud's {cloud} Down"
            ),
        },
        DecisionOption {
            key: OPTION_PREFER_LOCAL.to_string(),
            label: format!("Keep This Device's {local}; Remove the Cloud's {cloud}"),
        },
        DecisionOption {
            key: OPTION_PREFER_CLOUD.to_string(),
            label: format!("Keep the Cloud's {cloud}; Remove This Device's {local}"),
        },
    ]
}

/// What a link or a special file is called in a question.
fn link_in_words(is_link: bool) -> &'static str {
    if is_link { "link" } else { "special file" }
}

/// The question about a link (`is_link`), or a special file, here that
/// has the name of a cloud entry. It never syncs, so no answer sends it
/// to the cloud, and none removes the cloud's side for it.
pub fn question_about_a_link(path: &Path, is_link: bool, cloud_is_folder: bool) -> String {
    let here = link_in_words(is_link);
    let there = if cloud_is_folder { "folder" } else { "file" };
    format!(
        "{} is a {here} on this device and a {there} in the cloud. A {here} never syncs, so the \
         {there} stays in the cloud only, and Vapor is leaving both untouched. Keep both (the \
         {here} moves to a conflict name and the {there} comes down under the original name), or \
         keep the cloud's (the {here} is removed)?",
        path.display()
    )
}

pub fn options_about_a_link(is_link: bool, cloud_is_folder: bool) -> [DecisionOption; 2] {
    let here = if is_link { "Link" } else { "Special File" };
    let there = if cloud_is_folder { "Folder" } else { "File" };
    [
        DecisionOption {
            key: OPTION_KEEP_BOTH.to_string(),
            label: format!(
                "Keep Both: Move This Device's {here} to a Conflict Name, Bring the Cloud's {there} Down"
            ),
        },
        DecisionOption {
            key: OPTION_PREFER_CLOUD.to_string(),
            label: format!("Keep the Cloud's {there}; Remove This Device's {here}"),
        },
    ]
}

/// The evidence of the question about a link here, with the keys of
/// [`evidence`]. It names no cloud file: no answer removes one.
pub fn evidence_about_a_link(cloud_is_folder: bool) -> serde_json::Value {
    serde_json::json!({
        "local": Here::Link.label(),
        "cloud": if cloud_is_folder { "directory" } else { "file" },
    })
}

/// Whether the question `asked` about the name `path` is one about a
/// link or a special file. Read from its text, as [`shows_a_file`].
pub fn is_about_a_link(path: &Path, asked: &str) -> bool {
    [(true, true), (true, false), (false, true), (false, false)]
        .into_iter()
        .any(|(is_link, cloud_is_folder)| {
            asked == question_about_a_link(path, is_link, cloud_is_folder)
        })
}

/// What a new question holds: its text, its answers, and its evidence.
pub struct Asking {
    pub question: String,
    pub options: Vec<DecisionOption>,
    pub evidence: serde_json::Value,
}

impl Asking {
    /// About a file against a folder, with the cloud files that the
    /// index cannot vouch for.
    pub fn about_a_clash(path: &Path, local_is_dir: bool, shown: &[Unvouched]) -> Self {
        Self {
            question: question(path, local_is_dir, shown),
            options: options(local_is_dir).into(),
            evidence: evidence(local_is_dir, shown),
        }
    }

    /// The same question after an answer that could not remove the side on
    /// this device, for the reason `why`. It comes first: the same answer
    /// ends the same way until the user changed it.
    pub fn after(mut self, why: &str) -> Self {
        self.question = format!(
            "Vapor could not remove the side on this device: {why}. Change that before you choose the cloud side again. {}",
            self.question
        );
        self
    }

    /// About the link, or the special file, that is here at `path`.
    pub fn about_a_link(path: &Path, cloud_is_folder: bool) -> Self {
        let is_link =
            std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink());
        Self {
            question: question_about_a_link(path, is_link, cloud_is_folder),
            options: options_about_a_link(is_link, cloud_is_folder).into(),
            evidence: evidence_about_a_link(cloud_is_folder),
        }
    }

    /// Opens the question about `name`, and ends what an earlier answer
    /// about it left. Part of the write that closes the question before
    /// it, when there is one.
    pub fn open(
        &self,
        state_db: &mut DurableStateDb,
        name: &Path,
        now: std::time::SystemTime,
    ) -> Result<i64, StateDbError> {
        end_earlier_answers(state_db, name)?;
        state_db.create_decision(
            DECISION_KIND,
            crate::state_db::DecisionScope::Path,
            Some(name),
            &self.question,
            &self.options,
            &self.evidence,
            now,
        )
    }
}

/// What the look of an answer read of one cloud file.
#[cfg(test)]
pub(crate) struct Read<'a> {
    pub path: PathBuf,
    pub body: &'a [u8],
    pub id: Option<&'a str>,
}

/// The user kept the side here of `name`, and the answer acted at
/// `at`: the look wrote a row for each of `files`. The deletions that
/// the answer queues are for the caller.
#[cfg(test)]
pub(crate) fn an_answer_kept_the_side_here(
    state_db: &mut DurableStateDb,
    name: &Path,
    files: &[Read<'_>],
    at: std::time::SystemTime,
) {
    let id = state_db
        .create_decision(
            DECISION_KIND,
            crate::state_db::DecisionScope::Path,
            Some(name),
            "which side stays?",
            &options(false),
            &evidence(false, &[]),
            at,
        )
        .expect("question");
    state_db
        .resolve_decision(id, OPTION_PREFER_LOCAL, at)
        .expect("answer");
    for file in files {
        state_db
            .set_sync_index_from_a_look(
                &file.path,
                file.body.len() as u64,
                at,
                Some(&vapor_providers::filesystem::hash_hex_of_bytes(file.body)),
                Some("op-other"),
                file.id,
                at,
            )
            .expect("the row of the look");
    }
    state_db.mark_decision_applied(id, at).expect("applied");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The user can turn the trash on or off between a question and its
    /// answer, so a text that names it can be wrong by then.
    #[test]
    fn the_texts_say_what_an_answer_removes_and_not_where_it_goes() {
        let path = Path::new("/sync/notes");
        for (question, options, kept, removed) in [
            (
                question(path, false, &[]),
                options(false).to_vec(),
                "Folder",
                "File",
            ),
            (
                question(path, true, &[]),
                options(true).to_vec(),
                "File",
                "Folder",
            ),
            (
                question_about_a_link(path, true, true),
                options_about_a_link(true, true).to_vec(),
                "Folder",
                "Link",
            ),
            (
                question_about_a_link(path, false, false),
                options_about_a_link(false, false).to_vec(),
                "File",
                "Special File",
            ),
        ] {
            assert!(question.ends_with("is removed)?"), "{question}");
            let prefer_cloud = options.last().expect("options");
            assert_eq!(prefer_cloud.key, OPTION_PREFER_CLOUD);
            assert_eq!(
                prefer_cloud.label,
                format!("Keep the Cloud's {kept}; Remove This Device's {removed}")
            );
            for text in options
                .iter()
                .map(|option| &option.label)
                .chain([&question])
            {
                assert!(!text.contains("trash"), "{text}");
            }
        }
    }

    #[test]
    fn the_question_says_whether_the_cloud_file_never_synced_or_changed() {
        let path = Path::new("/sync/Top");
        let file = |since| Unvouched {
            path: PathBuf::from("/sync/Top/new.txt"),
            since,
            version: version(1, None, 1),
        };
        let new = question(path, false, &[file(Since::NeverSynced)]);
        assert!(
            new.contains("holds /sync/Top/new.txt, which this device never synced."),
            "{new}"
        );
        let changed = question(path, false, &[file(Since::LastSync)]);
        assert!(
            changed.contains(
                "holds /sync/Top/new.txt, which changed in the cloud since the last sync."
            ),
            "{changed}"
        );
        let again = question(path, false, &[file(Since::LastQuestion)]);
        assert!(
            again.contains(
                "holds /sync/Top/new.txt, which changed in the cloud after the last question."
            ),
            "{again}"
        );
        assert!(!question(path, false, &[]).contains("holds"));
        let folder_here = question(path, true, &[file(Since::LastSync)]);
        assert!(
            folder_here
                .contains("The cloud file is one that changed in the cloud since the last sync."),
            "{folder_here}"
        );
        assert_eq!(
            question(path, true, &[file(Since::NeverSynced)]),
            question(path, true, &[]),
            "a cloud file that never synced is what the clash says"
        );
        assert!(!shows_a_file(path, &question(path, false, &[])));
        assert!(shows_a_file(
            path,
            &question(path, false, &[file(Since::NeverSynced)])
        ));
        for about_a_link in [
            question_about_a_link(path, true, true),
            question_about_a_link(path, false, false),
        ] {
            assert!(is_about_a_link(path, &about_a_link), "{about_a_link}");
        }
        assert!(!is_about_a_link(path, &question(path, false, &[])));
    }

    fn version(size_bytes: u64, hash: Option<&str>, modified_at_ms: u64) -> Version {
        Version {
            size_bytes,
            content_hash: hash.map(str::to_string),
            modified_at_ms,
        }
    }

    fn file(path: &str, since: Since, version: Version) -> Unvouched {
        Unvouched {
            path: PathBuf::from(path),
            since,
            version,
        }
    }

    #[test]
    fn the_evidence_gives_back_the_files_that_the_question_showed() {
        let shown = vec![
            file("/sync/Top/a.txt", Since::LastSync, version(3, Some("h"), 7)),
            file("/sync/Top/b.txt", Since::NeverSynced, version(4, None, 9)),
            file("/sync/Top/c.txt", Since::LastQuestion, version(5, None, 0)),
        ];
        let evidence = evidence(false, &shown);
        assert!(!local_was_a_folder(&evidence));
        assert_eq!(super::shown(&evidence), shown);
        assert!(super::shown(&serde_json::json!({"local": "file"})).is_empty());
        // A file named by its path alone is left out: the answer reads
        // it as one that the question did not show.
        let by_path = serde_json::json!({
            "local": "file",
            "files": [{"path": "/sync/Top/a.txt", "since": "never-synced"}],
        });
        assert!(super::shown(&by_path).is_empty());
    }

    #[test]
    fn an_answer_acts_only_while_the_cloud_holds_no_file_that_its_question_did_not_show() {
        let a = |version| file("/sync/Top/a.txt", Since::NeverSynced, version);
        let b = file("/sync/Top/b.txt", Since::LastSync, version(5, None, 1));
        let shown = [a(version(3, Some("h"), 7)), b.clone()];

        // As shown, or with a shown file gone: the answer acts.
        assert_eq!(asked_again(&shown, &shown), None);
        assert_eq!(asked_again(&shown, std::slice::from_ref(&b)), None);
        assert_eq!(asked_again(&shown, &[]), None);
        // The hash decides where both have one: a new time with the same
        // bytes is the same file.
        assert_eq!(
            asked_again(&shown, &[a(version(3, Some("h"), 8)), b.clone()]),
            None
        );
        // Another version of a shown file comes first, as changed after
        // the question.
        let again =
            asked_again(&shown, &[b.clone(), a(version(3, Some("g"), 7))]).expect("asked again");
        assert_eq!(again[0].path, PathBuf::from("/sync/Top/a.txt"));
        assert_eq!(again[0].since, Since::LastQuestion);
        assert_eq!(again[1], b);
        // With no hash, the time decides.
        let at_another_time = asked_again(
            &[file(
                "/sync/Top/b.txt",
                Since::LastSync,
                version(5, None, 1),
            )],
            &[file(
                "/sync/Top/b.txt",
                Since::LastSync,
                version(5, None, 2),
            )],
        )
        .expect("asked again");
        assert_eq!(at_another_time[0].since, Since::LastQuestion);
        // A file that the question did not show keeps its reason.
        let new = file("/sync/Top/new.txt", Since::NeverSynced, version(1, None, 1));
        let again = asked_again(&shown, &[b.clone(), new.clone()]).expect("asked again");
        assert_eq!(again, vec![new.clone(), b.clone()]);
        // A question that showed no file asks again for any file.
        assert_eq!(
            asked_again(&[], std::slice::from_ref(&new)),
            Some(vec![new])
        );
        assert_eq!(asked_again(&[], &[]), None);
    }

    /// `path` under the sync root, with the separator of the system.
    fn here(path: &str) -> PathBuf {
        let mut here = PathBuf::from(std::path::MAIN_SEPARATOR_STR);
        here.push("sync");
        here.extend(path.split('/').filter(|name| !name.is_empty()));
        here
    }

    /// A database in which the user kept the side here of `Top`.
    /// The look of the answer wrote the rows of `files`, and each file
    /// in `deleted` has its deletion in the queue. Next to them is the
    /// row of an upload whose file changed on its way, `Top/sent.txt`:
    /// it has no local time either.
    fn an_answer_that_acted(files: &[&str], deleted: &[&str]) -> DurableStateDb {
        let at = |ms| std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(ms);
        let mut db = DurableStateDb::open_in_memory().expect("open");
        let read: Vec<_> = files
            .iter()
            .map(|file| Read {
                path: here(&format!("Top/{file}")),
                body: b"cloud",
                id: None,
            })
            .collect();
        an_answer_kept_the_side_here(&mut db, &here("Top"), &read, at(3));
        let queued: Vec<_> = deleted
            .iter()
            .map(|file| {
                (
                    here(&format!("Top/{file}")),
                    PendingIntentKind::Delete,
                    at(3),
                )
            })
            .collect();
        db.enqueue_intents_coalesced_with(
            &queued,
            crate::safeguards::IntentSource::Fresh,
            crate::state_db::Approval::Guards,
        )
        .expect("deletions");
        db.set_sync_index(
            &here("Top/sent.txt"),
            "s",
            4,
            None,
            Some(at(1)),
            "tag",
            at(4),
        )
        .expect("the row of an upload");
        db
    }

    /// The paths of the rows under the sync root, without the root.
    fn rows_of(db: &DurableStateDb) -> Vec<PathBuf> {
        let root = here("");
        db.sync_index_rows_under(&root)
            .expect("rows")
            .into_iter()
            .map(|row| row.path.strip_prefix(&root).expect("under").to_path_buf())
            .collect()
    }

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(|name| name.split('/').collect()).collect()
    }

    /// The deletion that the queue has at `path` ends.
    fn a_deletion_ends(db: &mut DurableStateDb, path: &Path) {
        db.discard_queued_of_kind_at(path, PendingIntentKind::Delete)
            .expect("the deletion leaves the queue");
        after_a_deletion_of_an_answer(db, path).expect("the end of the deletion");
    }

    #[test]
    fn each_end_of_a_deletion_takes_one_row_and_the_last_one_takes_the_rest() {
        // No deletion was queued for `left.txt`: it left the cloud
        // between the look and the deletion of its folder. Its row
        // waits for the last deletion, so no end reads every row.
        let mut db = an_answer_that_acted(&["a.txt", "b.txt", "left.txt"], &["a.txt", "b.txt"]);
        a_deletion_ends(&mut db, &here("Top/a.txt"));
        assert_eq!(
            rows_of(&db),
            paths(&["Top/b.txt", "Top/left.txt", "Top/sent.txt"])
        );
        a_deletion_ends(&mut db, &here("Top/b.txt"));
        assert_eq!(rows_of(&db), paths(&["Top/sent.txt"]));
    }

    #[test]
    fn a_move_that_withdraws_the_last_deletion_takes_the_rows_of_the_look() {
        // The file `sub/b.txt`, or the folder `sub`, got another name
        // here, and the cloud object went there as one move.
        for (moved, under) in [("Top/sub/b.txt", false), ("Top/sub", true)] {
            let mut db = an_answer_that_acted(&["a.txt", "left.txt"], &["a.txt", "sub/b.txt"]);
            let withdrawn =
                withdraw_deletions_after_a_move(&mut db, &here(moved), under).expect("the move");
            assert_eq!(withdrawn, 1, "{moved}");
            assert_eq!(
                rows_of(&db),
                paths(&["Top/a.txt", "Top/left.txt", "Top/sent.txt"]),
                "{moved}: a deletion of the answer waits"
            );

            let withdrawn = withdraw_deletions_after_a_move(&mut db, &here("Top/a.txt"), false)
                .expect("the move");
            assert_eq!(withdrawn, 1, "{moved}");
            assert_eq!(rows_of(&db), paths(&["Top/sent.txt"]), "{moved}");
        }
    }

    #[test]
    fn the_row_of_a_look_is_no_synced_row() {
        let db = an_answer_that_acted(&["a.txt"], &["a.txt"]);
        let read = |file: &str| {
            let path = here(&format!("Top/{file}"));
            (
                db.sync_index(&path).expect("read").is_some(),
                db.synced_row(&path).expect("read").is_some(),
            )
        };
        assert_eq!(read("a.txt"), (true, false));
        // The bytes of this file went up from here, so its row says
        // what synced. Read as no row, the next save of the file would
        // end as a conflict copy of its own last version.
        assert_eq!(read("sent.txt"), (true, true));
    }

    #[test]
    fn the_rows_of_a_look_go_when_their_folder_moves_and_the_rows_that_synced_move_with_it() {
        // The folder `Top` is here now, and takes another name. The
        // deletion of `a.txt` stays at the old path.
        let mut db = an_answer_that_acted(&["a.txt", "b.txt"], &["a.txt"]);
        let (from, to) = (here("Top"), here("Other"));
        db.rekey_sync_index_under(&from, &to)
            .expect("the rows move");
        after_rows_moved(&mut db, &from, &to).expect("after the move");
        assert_eq!(rows_of(&db), paths(&["Other/sent.txt"]));

        // A folder inside it leaves, and the folder itself goes into
        // another one.
        for (from, to, left) in [
            ("Top/in", "out", "Top/sent.txt"),
            ("Top", "up/Top", "up/Top/sent.txt"),
        ] {
            let mut db = an_answer_that_acted(&["in/a.txt"], &["in/a.txt"]);
            let (from, to) = (here(from), here(to));
            db.rekey_sync_index_under(&from, &to)
                .expect("the rows move");
            after_rows_moved(&mut db, &from, &to).expect("after the move");
            assert_eq!(rows_of(&db), paths(&[left]));
        }
    }

    fn asked(path: &str, local: Here) -> OpenQuestion {
        OpenQuestion {
            path: PathBuf::from(path),
            local,
        }
    }

    #[test]
    fn a_change_here_walks_the_name_only_when_its_entry_left_or_changed_kind() {
        let questions = [
            asked("/sync/Top", Here::File),
            asked("/sync/A/B", Here::Folder),
            asked("/sync/Docs", Here::Link),
        ];
        let walk = |path: &str, here: Option<Here>| {
            let mut looked = 0;
            let walk = walk_for_local_change(&questions, Path::new(path), || {
                looked += 1;
                here
            });
            (walk.map(|path| path.display().to_string()), looked)
        };
        // A save of the file, and a change to a folder that holds the
        // folder of a question.
        assert_eq!(walk("/sync/Top", Some(Here::File)), (None, 1));
        assert_eq!(walk("/sync/A/B", Some(Here::Folder)), (None, 1));
        assert_eq!(walk("/sync/A", Some(Here::Folder)), (None, 1));
        // No question at the path or under it: no look at the path.
        assert_eq!(walk("/sync/other.txt", None), (None, 0));
        assert_eq!(walk("/sync/A/B/inner.txt", None), (None, 0));
        assert_eq!(walk("/sync/Docs", Some(Here::Link)), (None, 1));
        // Gone, or of another kind.
        for here in [None, Some(Here::File), Some(Here::Folder)] {
            assert_eq!(walk("/sync/Docs", here), (Some("/sync/Docs".into()), 1));
            assert_eq!(walk("/sync/docs", here), (Some("/sync/docs".into()), 1));
        }
        assert_eq!(
            walk("/sync/Top", Some(Here::Link)),
            (Some("/sync/Top".into()), 1)
        );
        assert_eq!(walk("/sync/Top", None), (Some("/sync/Top".into()), 1));
        assert_eq!(
            walk("/sync/Top", Some(Here::Folder)),
            (Some("/sync/Top".into()), 1)
        );
        assert_eq!(
            walk("/sync/A/B", Some(Here::File)),
            (Some("/sync/A/B".into()), 1)
        );
        assert_eq!(walk("/sync/A", None), (Some("/sync/A".into()), 1));
        assert_eq!(
            walk("/sync/A", Some(Here::File)),
            (Some("/sync/A".into()), 1)
        );
    }

    #[test]
    fn a_change_of_the_cloud_walks_the_name_only_when_it_can_end_the_question() {
        // A file here against a cloud folder, and a folder here against
        // a cloud file.
        let questions = [
            asked("/sync/Top", Here::File),
            asked("/sync/A/B", Here::Folder),
            asked("/sync/Docs", Here::Link),
        ];
        let walk = |path: &str, removed: bool| {
            walk_for_cloud_change(&questions, Path::new(path), removed)
                .map(|path| path.display().to_string())
        };
        assert_eq!(walk("/sync/Top", true), Some("/sync/Top".into()));
        assert_eq!(walk("/sync/A", true), Some("/sync/A".into()));
        assert_eq!(walk("/sync/A/B", true), Some("/sync/A/B".into()));
        // A file where the cloud had the folder.
        assert_eq!(walk("/sync/Top", false), Some("/sync/Top".into()));
        // A folder where the cloud had the file.
        assert_eq!(walk("/sync/A/B/inner.txt", false), Some("/sync/A/B".into()));
        assert_eq!(walk("/sync/Docs", true), Some("/sync/Docs".into()));
        // A change of the cloud side of a link, of a cloud file, a file
        // added in the cloud folder, and a removal elsewhere.
        assert_eq!(walk("/sync/Docs", false), None);
        assert_eq!(walk("/sync/Docs/new.txt", false), None);
        assert_eq!(walk("/sync/A/B", false), None);
        assert_eq!(walk("/sync/Top/new.txt", false), None);
        assert_eq!(walk("/sync/Top/new.txt", true), None);
        assert_eq!(walk("/sync/other.txt", true), None);
    }
}
