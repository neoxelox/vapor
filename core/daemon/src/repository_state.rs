//! The state of a git repository on one side, and the refs that keep a commit when the
//! state that names it gives way.
//!
//! The state says where the work stands: `HEAD`, the index, the branches, the
//! tags, the stash, and their reflogs. No commit may lose its last name: git throws
//! away in some weeks what nothing names. So such a commit gets a ref under the name
//! of its device.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use crate::git_objects::is_an_id;
use crate::path_filter::is_internal_name;

/// One of the two sides.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Which {
    Here,
    There,
}

impl Which {
    pub fn other(self) -> Self {
        match self {
            Self::Here => Self::There,
            Self::There => Self::Here,
        }
    }
}

pub const PACKED_REFS: &str = "packed-refs";
const REMOTES: &str = "refs/remotes/";
const REFLOGS_OF_REMOTES: &str = "logs/refs/remotes/";
const WORKTREES: &str = "worktrees/";
pub(crate) const STASH: &str = "refs/stash";
pub(crate) const REFLOG_OF_THE_STASH: &str = "logs/refs/stash";

/// Whether the file `name` of a git folder, written with `/`, belongs to its
/// state. What a fetch wrote does not: the next one writes it again. Nor does a conflict copy
/// that Vapor made next to one of these files: git allows no `~` in the name of a ref.
pub fn is_state(name: &str) -> bool {
    let folders = [
        "refs/",
        "logs/",
        WORKTREES,
        "rebase-merge/",
        "rebase-apply/",
        "sequencer/",
    ];
    let has_capitals = name.chars().all(|c| c.is_ascii_uppercase() || c == '_');
    // A look into the folder with the Finder leaves a file there. No ref has such a name.
    let last = name.rsplit('/').next().unwrap_or_default();
    let is_of_the_os =
        vapor_shared::constants::filtering::is_os_folder_file(last) || last.starts_with("._");
    !is_of_the_os
        && !is_of_a_fetch(name)
        && !name.contains(vapor_shared::constants::conflict::COPY_MARKER)
        && (matches!(name, "index" | "packed-refs")
            || has_capitals && !name.is_empty()
            || folders.iter().any(|folder| name.starts_with(folder)))
}

/// Whether the file `name` of a git folder is one that each `git fetch` writes: a ref
/// of a remote, its reflog, or the list of the last fetch.
pub fn is_of_a_fetch(name: &str) -> bool {
    name.starts_with(REMOTES) || name.starts_with(REFLOGS_OF_REMOTES) || name == "FETCH_HEAD"
}

/// Whether the file `name` of a git folder is a list or a cache that git writes about the refs
/// and the packs that are here. The one of another device says nothing that is not elsewhere too.
pub fn is_about_this_copy(name: &str) -> bool {
    [
        "info/refs",
        "objects/info/packs",
        "objects/info/commit-graph",
        "objects/info/commit-graphs/commit-graph-chain",
    ]
    .contains(&name)
}

/// What git keeps while an operation is open, in the folder of the project and in the
/// one of each linked worktree.
const OPEN: [&str; 8] = [
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "REBASE_HEAD",
    "rebase-merge/",
    "rebase-apply/",
    "sequencer/",
    "BISECT_LOG",
];

/// Whether the file `name` of a state is one that git keeps while an operation is open.
pub fn is_of_an_open_operation(name: &str) -> bool {
    let below = &name[folder_of(name).len()..];
    let mut open = OPEN.iter();
    open.any(|open| below == *open || open.ends_with('/') && below.starts_with(open))
}

/// The state on one side: each file by its name in the git folder, and where this
/// device can read it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Side {
    pub files: BTreeMap<String, PathBuf>,
}

impl Side {
    /// The state in the git folder `git` of this device. A folder that cannot be
    /// read is an error: a file that is not seen would count as removed.
    pub fn here(git: &Path) -> io::Result<Self> {
        let mut side = Self::default();
        side.add_the_files_in(git, "")?;
        Ok(side)
    }

    fn add_the_files_in(&mut self, folder: &Path, prefix: &str) -> io::Result<()> {
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let name = entry.file_name();
            // A name of a ref is text. git wrote none of the others.
            let Some(text) = name.to_str().filter(|text| !is_internal_name(text)) else {
                continue;
            };
            let name = format!("{prefix}{text}");
            let kind = entry.file_type()?;
            if kind.is_dir() {
                // The folders of objects are large, and hold no state.
                if is_state(&format!("{name}/x")) || name == "refs" || name == "logs" {
                    self.add_the_files_in(&entry.path(), &format!("{name}/"))?;
                }
            } else if kind.is_file()
                && is_state(&name)
                && entry.path().extension() != Some(OsStr::new("lock"))
            {
                self.files.insert(name, entry.path());
            }
        }
        Ok(())
    }

    /// The folder of the project (`""`), and the one of each linked worktree with a
    /// `/` at its end.
    pub fn folders(&self) -> impl Iterator<Item = &str> {
        let folders = self
            .files
            .keys()
            .filter_map(|name| name.strip_suffix("HEAD"));
        folders.filter(|folder| folder_of(&format!("{folder}HEAD")) == *folder)
    }

    /// Whether git has to end something in `folder`: a merge, a rebase, and the like.
    pub fn has_an_open_operation(&self, folder: &str) -> bool {
        let mut names = self.files.keys().filter(|name| folder_of(name) == folder);
        names.any(|name| is_of_an_open_operation(name))
    }

    pub fn text(&self, name: &str) -> io::Result<Option<String>> {
        let Some(path) = self.files.get(name) else {
            return Ok(None);
        };
        let bytes = std::fs::read(path)?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

/// Whether the file `name` of a state names a commit, or says on which branch a work
/// tree is.
pub fn names_a_commit(name: &str) -> bool {
    let is_a_head = name == "HEAD"
        || worktree_of(name).is_some_and(|tree| name[WORKTREES.len() + tree.len()..] == *"/HEAD");
    is_a_head
        || name == "packed-refs"
        || name == REFLOG_OF_THE_STASH
        || name.starts_with("refs/") && !is_of_a_fetch(name)
}

/// Whether the file `name` of a state says what was done: it names a commit, or it is an
/// index or a reflog.
pub fn says_what_was_done(name: &str) -> bool {
    names_a_commit(name) || in_its_folder(name) == "index" || is_a_reflog(name)
}

/// Whether the file `name` of a state is a reflog, also one of a linked worktree.
pub fn is_a_reflog(name: &str) -> bool {
    is_state(name) && in_its_folder(name).starts_with("logs/")
}

/// The name of a file inside of the folder of its linked worktree, which has an index and
/// reflogs of its own, or `name` for a file of the project.
pub(crate) fn in_its_folder(name: &str) -> &str {
    worktree_of(name).map_or(name, |tree| &name[WORKTREES.len() + tree.len() + 1..])
}

/// The refs of a `packed-refs`, each with its commit.
pub fn packed(refs: &str) -> impl Iterator<Item = (&str, &str)> {
    let lines = refs.lines().filter(|line| !line.starts_with(['#', '^']));
    lines.filter_map(|line| line.split_once(' ').map(|(commit, of)| (of, commit)))
}

/// The commits that a ref had one after the other, by its reflog.
pub fn commits_of_a_reflog(log: &str) -> impl DoubleEndedIterator<Item = &str> {
    let given = log.lines().filter_map(|line| line.split(' ').nth(1));
    given.filter(|id| is_an_id(id))
}

/// Whether the text of a `packed-refs` has another commit for the ref `name` than the
/// one in `payload`, the file of that ref in the cloud. Such a file would hide the
/// commit that this device has for it.
pub fn a_pack_has_another(refs: &str, name: &str, payload: &str) -> bool {
    packed(refs).any(|(of, commit)| of == name && commit != payload.trim())
}

/// The commits that the state of one side names.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Refs {
    /// Each branch, tag, and note with its commit.
    pub commits: BTreeMap<String, String>,
    /// The commit of each `HEAD` that is on no branch, by the name of its file.
    pub detached: BTreeMap<String, String>,
    /// The commits of the stash, the newest first. The reflog alone names the
    /// older ones.
    pub stash: Vec<String>,
    /// The refs that name another ref, as `refs/heads/master` can name `refs/heads/main`.
    pub symbolic: BTreeSet<String>,
    /// A file could not be read as git writes it, or `HEAD` is missing.
    pub is_unclear: bool,
}

impl Refs {
    pub fn of(side: &Side) -> io::Result<Self> {
        let mut refs = Self::default();
        let text = side.text("packed-refs")?.unwrap_or_default();
        for (name, commit) in packed(&text) {
            refs.is_unclear |= !is_an_id(commit);
            if is_state(name) && is_an_id(commit) {
                refs.commits.insert(name.to_string(), commit.to_string());
            }
        }
        for name in side.files.keys() {
            let is_a_head = !name.starts_with("refs/");
            if !names_a_commit(name) || matches!(name.as_str(), "packed-refs" | REFLOG_OF_THE_STASH)
            {
                continue;
            }
            let text = side.text(name)?.unwrap_or_default();
            let text = text.trim();
            match text.strip_prefix("ref: ") {
                None if is_an_id(text) && is_a_head => {
                    refs.detached.insert(name.clone(), text.to_string());
                }
                None if is_an_id(text) => {
                    refs.commits.insert(name.clone(), text.to_string());
                }
                // Then it has no commit of its own, also none that is packed.
                Some(_) if !is_a_head => {
                    refs.commits.remove(name);
                    refs.symbolic.insert(name.clone());
                }
                Some(_) => {}
                None => refs.is_unclear = true,
            }
        }
        // With no `refs/stash` git has no stash, whatever the reflog says.
        if let Some(newest) = refs.commits.remove(STASH) {
            let reflog = side.text(REFLOG_OF_THE_STASH)?.unwrap_or_default();
            let entries = commits_of_a_reflog(&reflog).rev();
            refs.stash = entries.map(str::to_string).collect();
            if !refs.stash.contains(&newest) {
                refs.stash.insert(0, newest);
            }
        }
        Ok(refs)
    }

    /// Every commit that has a name on this side.
    pub fn all(&self) -> impl Iterator<Item = &String> {
        let named = self.commits.values().chain(self.detached.values());
        named.chain(&self.stash)
    }

    /// The commit that the work tree of `folder` is at ([`Side::folders`]).
    pub fn head_of(&self, side: &Side, folder: &str) -> io::Result<Option<String>> {
        let text = side.text(&format!("{folder}HEAD"))?.unwrap_or_default();
        let text = text.trim();
        Ok(match text.strip_prefix("ref: ") {
            Some(branch) => self.commits.get(branch).cloned(),
            None => Some(text.to_string()),
        })
    }
}

/// Whether a ref `name` can stand next to the refs of `others`. In git a ref `a`
/// and a ref `a/b` cannot both be. Two names with other capitals are one file on
/// most Macs.
pub(crate) fn has_place<'a>(name: &str, mut others: impl Iterator<Item = &'a String>) -> bool {
    let name = name.to_lowercase();
    !others.any(|other| {
        let other = other.to_lowercase();
        let is_under = |inner: &str, outer: &str| {
            (inner.strip_prefix(outer)).is_some_and(|rest| rest.starts_with('/'))
        };
        other == name || is_under(&other, &name) || is_under(&name, &other)
    })
}

fn short(name: &str) -> String {
    let short = name.strip_prefix("refs/heads/");
    let short = short.or_else(|| name.strip_prefix("refs/"));
    short.unwrap_or(name).to_string()
}

/// A `HEAD` that is on no branch.
fn short_of_a_head(head: &str) -> String {
    let worktree = worktree_of(head).map(|name| format!("-{}", as_a_ref(name)));
    format!("detached{}", worktree.unwrap_or_default())
}

/// The ref that keeps the commit of `name`, a ref or a `HEAD`, for `device`.
pub(crate) fn name_that_keeps(device: &str, name: &str) -> String {
    let short = match in_its_folder(name) {
        "HEAD" => short_of_a_head(name),
        _ => short(name),
    };
    format!("{REMOTES}{device}/{short}")
}

/// The refs that keep each commit of `one` that nothing in `after`, the refs of both from
/// now on, names or leads to. `led_to(from, wanted)` says which of the wanted commits the
/// others lead to. What cannot be read leads to nothing, so in doubt a commit gets a ref.
pub fn kept_after(
    device: &str,
    one: &Refs,
    after: &Refs,
    led_to: impl FnOnce(Vec<String>, &BTreeSet<String>) -> BTreeSet<String>,
) -> BTreeMap<String, String> {
    let stays: BTreeSet<&String> = after.all().collect();
    let lost: BTreeSet<String> = (one.all().filter(|commit| !stays.contains(commit)))
        .cloned()
        .collect();
    if lost.is_empty() {
        return BTreeMap::new();
    }
    // The commit that took the name is the one that leads there most of the time.
    let names = one
        .commits
        .iter()
        .filter(|(_, commit)| lost.contains(*commit));
    let same_name = names.filter_map(|(name, _)| after.commits.get(name));
    let mut from: Vec<String> = same_name.cloned().collect();
    let first: BTreeSet<String> = from.iter().cloned().collect();
    from.extend(
        stays
            .into_iter()
            .filter(|commit| !first.contains(*commit))
            .cloned(),
    );
    let has_a_name = led_to(from, &lost);
    let named = one
        .commits
        .iter()
        .map(|(name, commit)| (short(name), commit));
    let stash = one.stash.iter().enumerate();
    let stash = stash.map(|(at, commit)| (format!("stash-{at}"), commit));
    let heads = (one.detached.iter()).map(|(head, commit)| (short_of_a_head(head), commit));
    let mut kept: Vec<(String, String)> = Vec::new();
    for (name, commit) in named.chain(stash).chain(heads) {
        let is_kept = kept.iter().any(|(_, own)| own == commit);
        if !is_kept && lost.contains(commit) && !has_a_name.contains(commit) {
            kept.push((name, commit.clone()));
        }
    }
    under(device, kept)
}

/// The refs of `device` for these names. Two that cannot both be get a number.
fn under(device: &str, names: Vec<(String, String)>) -> BTreeMap<String, String> {
    let mut kept: BTreeMap<String, String> = BTreeMap::new();
    for (name, commit) in names {
        let full = format!("{REMOTES}{device}/{name}");
        let numbered = (2..).map(|number| format!("{full}-{number}"));
        let mut names = std::iter::once(full.clone()).chain(numbered);
        if let Some(free) = names.find(|name| has_place(name, kept.keys())) {
            kept.insert(free, commit);
        }
    }
    kept
}

/// The folder of the work tree that the file `name` of the state belongs to
/// ([`Side::folders`]).
pub fn folder_of(name: &str) -> &str {
    worktree_of(name).map_or("", |tree| &name[..WORKTREES.len() + tree.len() + 1])
}

/// The linked worktree that the file `name` of the state belongs to.
fn worktree_of(name: &str) -> Option<&str> {
    Some(name.strip_prefix(WORKTREES)?.split_once('/')?.0)
}

/// `name` with nothing in it that a ref cannot have.
pub fn as_a_ref(name: &str) -> String {
    let fits = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    let text: String = name
        .chars()
        .map(|c| if fits(c) { c } else { '-' })
        .collect();
    let mut text = text.replace("..", "-");
    while text.ends_with('.') || text.ends_with(".lock") {
        text.truncate(text.rfind('.').unwrap_or_default());
    }
    match text.trim_start_matches(['.', '-']) {
        "" => "device".to_string(),
        text => text.to_string(),
    }
}

/// The name under which the refs of the device `device` stand. `config` is the
/// text of the settings of the repository: a remote of the user can have the name
/// already.
pub fn name_for(device: &str, config: &str) -> String {
    let name = as_a_ref(device);
    let remotes = remotes_in(config);
    let numbered = (2..).map(|number| format!("{name}-vapor-{number}"));
    let mut names = [name.clone(), format!("{name}-vapor")]
        .into_iter()
        .chain(numbered);
    names
        .find(|name| !remotes.contains(&name.to_lowercase()))
        .unwrap_or(name)
}

/// The remotes of the user in the settings `config`: the first part of each name, in small
/// letters.
pub fn remotes_in(config: &str) -> BTreeSet<String> {
    let remotes = config.lines().filter_map(|line| {
        let rest = line.trim().strip_prefix("[remote")?.trim_start();
        let (remote, _) = rest.strip_prefix('"')?.split_once("\"]")?;
        Some(remote.split('/').next()?.to_lowercase())
    });
    remotes.collect()
}

/// Whether the ref `name` stands under a remote that the user does not have, as the refs that
/// keep a commit do. No fetch brings it back.
pub fn comes_with_no_fetch(name: &str, remotes: &BTreeSet<String>) -> bool {
    let remote = name
        .strip_prefix(REMOTES)
        .and_then(|rest| rest.split('/').next());
    remote.is_some_and(|remote| !remotes.contains(&remote.to_lowercase()))
}

/// What a file of the state holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Content {
    /// The same as this file.
    Of(PathBuf),
    /// The commit of a ref that had no file of its own.
    Commit(String),
    /// A `packed-refs` that neither side had.
    Text(String),
}

#[cfg(test)]
pub(crate) mod tests {
    /// Each kind of name that a state has: in the folder of the project, in a submodule, and,
    /// with the second value, in the folder of a linked worktree.
    pub(crate) const NAMES: [(&str, bool); 27] = [
        ("HEAD", true),
        ("index", true),
        ("packed-refs", false),
        ("refs/heads/main", false),
        ("refs/heads/topic/x", false),
        ("refs/tags/v1", false),
        ("refs/stash", false),
        ("refs/notes/commits", false),
        ("refs/bisect/bad", true),
        ("refs/worktree/one", true),
        ("logs/HEAD", true),
        ("logs/refs/heads/main", false),
        ("logs/refs/stash", false),
        ("logs/refs/notes/commits", false),
        ("ORIG_HEAD", true),
        ("COMMIT_EDITMSG", true),
        ("MERGE_HEAD", true),
        ("MERGE_MSG", true),
        ("CHERRY_PICK_HEAD", true),
        ("REVERT_HEAD", true),
        ("REBASE_HEAD", true),
        ("BISECT_LOG", true),
        ("AUTO_MERGE", true),
        ("rebase-merge/head-name", true),
        ("rebase-apply/head-name", true),
        ("sequencer/todo", true),
        ("SQUASH_MSG", true),
    ];

    use super::*;
    use std::fs;

    pub(crate) fn id(letter: char) -> String {
        letter.to_string().repeat(40)
    }

    /// The state of a device: each file with its text. A letter alone stands for
    /// the id of a commit.
    pub(crate) fn side(folder: &Path, files: &[(&str, &str)]) -> Side {
        for (name, text) in files {
            let path = folder.join(name);
            fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
            let mut letters = text.chars();
            let text = match (letters.next(), letters.next()) {
                (Some(letter), None) => format!("{}\n", id(letter)),
                _ => text.to_string(),
            };
            fs::write(path, text).expect("write");
        }
        Side::here(folder).expect("the state")
    }

    pub(crate) fn reflog(commits: &str) -> String {
        let line = |new: char| format!("{} {} A <a@example.com> 1 +0100\tx\n", id('0'), id(new));
        commits.chars().map(line).collect()
    }

    fn as_letters(refs: &BTreeMap<String, String>) -> Vec<(&str, char)> {
        let letter = |id: &String| id.chars().next().expect("a letter");
        refs.iter()
            .map(|(name, id)| (name.as_str(), letter(id)))
            .collect()
    }

    #[test]
    fn the_state_is_what_says_where_the_work_stands() {
        for (name, is_one) in [
            ("refs/heads/main~conflict-mac-1766000000000", false),
            ("logs/refs/heads/main~conflict-mac-1766000000000", false),
            ("HEAD", true),
            ("ORIG_HEAD", true),
            ("refs/.DS_Store", false),
            ("refs/heads/._main", false),
            ("index", true),
            ("packed-refs", true),
            ("refs/heads/main", true),
            ("refs/stash", true),
            ("logs/HEAD", true),
            ("worktrees/wt/index", true),
            ("rebase-merge/done", true),
            ("refs/remotes/origin/main", false),
            ("logs/refs/remotes/origin/main", false),
            ("FETCH_HEAD", false),
            ("objects/ab/cdef", false),
            ("config", false),
            ("hooks/pre-commit", false),
            ("info/exclude", false),
            ("modules/lib/HEAD", false),
            ("", false),
        ] {
            assert_eq!(is_state(name), is_one, "{name}");
        }
        let temp = tempfile::TempDir::new().expect("temp dir");
        let found = side(
            temp.path(),
            &[
                ("HEAD", "ref: refs/heads/main\n"),
                ("index.lock", "x"),
                ("refs/heads/one/two", "a"),
                ("refs/remotes/origin/main", "a"),
                ("objects/ab/cdef", "xx"),
                ("modules/lib/HEAD", "xx"),
            ],
        );
        let names: Vec<&String> = found.files.keys().collect();
        assert_eq!(names, ["HEAD", "refs/heads/one/two"]);
    }

    #[test]
    fn a_side_names_its_branches_its_whole_stash_and_each_head_on_no_branch() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let packed = format!(
            "# pack-refs with: peeled\n{} refs/heads/main\n{} refs/tags/v1\n^{}\n{} refs/remotes/origin/x\n",
            id('a'),
            id('b'),
            id('c'),
            id('d'),
        );
        let refs = Refs::of(&side(
            temp.path(),
            &[
                ("packed-refs", &packed),
                ("refs/heads/main", "e"),
                ("refs/stash", "3"),
                ("logs/refs/stash", &reflog("123")),
                ("HEAD", "f"),
                ("worktrees/one/HEAD", "ref: refs/heads/main\n"),
                ("worktrees/two/HEAD", "9"),
                ("worktrees/two/logs/HEAD", &reflog("9")),
            ],
        ))
        .expect("refs");
        assert_eq!(
            as_letters(&refs.commits),
            [("refs/heads/main", 'e'), ("refs/tags/v1", 'b')],
            "a file goes before the pack"
        );
        assert_eq!(
            as_letters(&refs.detached),
            [("HEAD", 'f'), ("worktrees/two/HEAD", '9')]
        );
        assert_eq!(refs.stash, [id('3'), id('2'), id('1')]);
    }

    #[test]
    fn a_work_tree_is_where_a_head_is() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let found = side(
            temp.path(),
            &[
                ("HEAD", "ref: refs/heads/HEAD\n"),
                ("ORIG_HEAD", "a"),
                ("logs/HEAD", &reflog("a")),
                ("refs/heads/HEAD", "b"),
                ("worktrees/one/HEAD", "c"),
                ("worktrees/one/ORIG_HEAD", "a"),
                ("worktrees/one/logs/HEAD", &reflog("a")),
                ("worktrees/HEAD/HEAD", "d"),
            ],
        );
        let folders: Vec<&str> = found.folders().collect();
        assert_eq!(folders, ["", "worktrees/HEAD/", "worktrees/one/"]);
        let refs = Refs::of(&found).expect("refs");
        assert_eq!(as_letters(&refs.commits), [("refs/heads/HEAD", 'b')]);
        assert_eq!(refs.detached.len(), 2);
        assert_eq!(refs.head_of(&found, "").expect("a look"), Some(id('b')));
    }

    #[test]
    fn each_commit_that_loses_its_name_gets_one_under_the_device() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let one = side(
            &temp.path().join("one"),
            &[
                ("refs/heads/main", "a"),
                ("refs/heads/same", "c"),
                ("refs/heads/only", "d"),
                ("refs/heads/topic/x", "e"),
                ("refs/tags/v1", "f"),
                ("refs/stash", "2"),
                ("logs/refs/stash", &reflog("12")),
                ("HEAD", "7"),
                ("worktrees/a b/HEAD", "8"),
                ("worktrees/named/HEAD", "a"),
            ],
        );
        let other = side(
            &temp.path().join("other"),
            &[
                ("refs/heads/main", "b"),
                ("refs/heads/same", "c"),
                ("refs/heads/topic", "9"),
                ("refs/tags/v1", "6"),
                ("refs/stash", "2"),
                ("logs/refs/stash", &reflog("2")),
            ],
        );
        let [one, other] = [one, other].map(|side| Refs::of(&side).expect("refs"));
        let nothing = |_: Vec<String>, _: &BTreeSet<String>| BTreeSet::new();
        let kept = kept_after("laptop", &one, &other, nothing);
        assert_eq!(
            as_letters(&kept),
            [
                ("refs/remotes/laptop/detached", '7'),
                ("refs/remotes/laptop/detached-a-b", '8'),
                ("refs/remotes/laptop/main", 'a'),
                ("refs/remotes/laptop/only", 'd'),
                ("refs/remotes/laptop/stash-1", '1'),
                ("refs/remotes/laptop/tags/v1", 'f'),
                ("refs/remotes/laptop/topic/x", 'e'),
            ]
        );
        let kept = kept_after("laptop", &one, &one, nothing);
        assert_eq!(kept.len(), 0, "each has its name");
        // Two names that become one.
        let clash = Refs {
            commits: [("refs/heads/tags/v1", 'a'), ("refs/tags/v1", 'b')]
                .map(|(name, letter)| (name.to_string(), id(letter)))
                .into(),
            ..Refs::default()
        };
        let both = Refs {
            commits: [("refs/heads/tags/v1", 'c'), ("refs/tags/v1", 'd')]
                .map(|(name, letter)| (name.to_string(), id(letter)))
                .into(),
            ..Refs::default()
        };
        assert_eq!(kept_after("laptop", &clash, &both, nothing).len(), 2);
    }

    #[test]
    fn the_name_of_a_device_is_one_that_no_remote_of_the_user_has() {
        for (device, config, name) in [
            ("mac-studio", "", "mac-studio"),
            ("Anna's Mac", "", "Anna-s-Mac"),
            ("..x..lock", "", "x-lock"),
            ("mac.lock", "", "mac"),
            ("...", "", "device"),
            (
                "mac-studio",
                "[core]\n[remote \"Mac-Studio\"]\n\turl = x\n",
                "mac-studio-vapor",
            ),
            (
                "origin",
                "[remote \"origin/x\"]\n [remote \"origin-vapor\"]\n",
                "origin-vapor-2",
            ),
        ] {
            assert_eq!(name_for(device, config), name, "{device}");
        }
    }

    /// Only what nothing leads to any more needs a ref of its own.
    #[test]
    fn a_commit_that_the_new_state_leads_to_gets_no_ref() {
        let refs = |commits: &[(&str, char)]| Refs {
            commits: (commits.iter())
                .map(|(name, letter)| (name.to_string(), id(*letter)))
                .collect(),
            ..Refs::default()
        };
        let loser = refs(&[
            ("refs/heads/main", '2'),
            ("refs/heads/old", '5'),
            ("refs/tags/v", '5'),
        ]);
        let after = refs(&[("refs/heads/main", '3')]);
        let kept = kept_after("laptop", &loser, &after, |from, wanted| {
            assert_eq!(from, [id('3')]);
            assert_eq!(*wanted, ['2', '5'].map(id).into());
            [id('2')].into()
        });
        assert_eq!(as_letters(&kept), [("refs/remotes/laptop/old", '5')]);
        let kept = kept_after("laptop", &loser, &after, |_, _| BTreeSet::new());
        assert_eq!(kept.len(), 2, "what cannot be read leads to nothing");
    }

    #[test]
    fn a_pack_with_another_commit_for_a_ref_is_found() {
        let text = format!(
            "# pack\n{} refs/heads/a\n{} refs/heads/a/b\n",
            id('1'),
            id('2')
        );
        for (name, payload, has_another) in [
            ("refs/heads/a", id('1'), false),
            ("refs/heads/a", id('3') + "\n", true),
            ("refs/heads/a/b", id('2') + "\n", false),
            ("refs/heads/c", id('3'), false),
        ] {
            assert_eq!(
                a_pack_has_another(&text, name, &payload),
                has_another,
                "{name}"
            );
        }
    }
}
