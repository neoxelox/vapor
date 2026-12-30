//! The conflict copies of git refs: the ones that `1.0.0-alpha.2` left, and the ones that a
//! device still makes when two of them moved one branch.
//!
//! git allows no `~` in the name of a ref. With one file of that name under `refs/`,
//! `git gc`, `git fetch`, and `git log --all` end with an error. So each such copy gets
//! a name under the one of its device: `refs/heads/main~conflict-mac-1766000000000`
//! becomes `refs/remotes/mac/main`, which git shows as `mac/main`. It is one rename, so
//! the commit has a name at each moment, and it syncs like a rename of the user.
//!
//! The other copies in a `.git` (the index, `HEAD`, a reflog) disturb no command of git.
//! They stay, with their question. Some of them name commits that nothing else names:
//! `packed-refs`, a `HEAD` on no branch, and the reflog of the stash. `git gc` throws away
//! what no ref leads to, so each of these commits gets a ref under the name of its device.

use std::collections::BTreeSet;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::conflict::parse_conflict_copy_name;
use crate::git_at_work::{git_dir_of, is_locked};
use crate::git_objects::{Objects, is_an_id};
use crate::path_filter::is_internal_name;
use crate::root_identity::AdoptedLocalRoot;
use crate::state_db::SyncIndexEntry;

/// Each name of a ref that is taken gives the next number. A file that is in the way of
/// all of them ends the search.
const NAMES_AT_MOST: usize = 1_000;

/// A conflict copy of a ref.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CopyOfARef {
    git: PathBuf,
    /// The device in the name of the copy.
    device: String,
    /// The ref without `refs/heads/` or `refs/remotes/`, or without `refs/` for one that is
    /// neither.
    name: String,
}

impl CopyOfARef {
    /// What the name and the place of the file at `path` say. It reads no file.
    pub(crate) fn at(path: &Path) -> Option<Self> {
        let copy = parse_conflict_copy_name(path.file_name()?.to_str()?)?;
        let mut original = copy.canonical_file_name;
        // A copy of a copy has two such parts in its name.
        while let Some(copy) = parse_conflict_copy_name(&original) {
            original = copy.canonical_file_name;
        }
        let git = git_dir_of(path)?;
        let below = path.with_file_name(original);
        let below = below.strip_prefix(git.join("refs")).ok()?;
        let names: Option<Vec<&str>> = below.iter().map(|name| name.to_str()).collect();
        let name = names?.join("/");
        // A linked worktree (`commondir`) has the refs of its project. With `reftable` they
        // are in no file of their own.
        let has_its_refs_here = git.join("HEAD").is_file()
            && !git.join("commondir").exists()
            && !git.join("reftable").exists();
        // git takes a ref with this end for the lock of another one.
        let is_a_name = (name.contains('/') || name == "stash") && !name.ends_with(".lock");
        (is_a_name && !name.contains('~') && has_its_refs_here).then(|| Self {
            git,
            device: copy.device_id,
            name: short(&name).to_string(),
        })
    }

    pub(crate) fn git(&self) -> &Path {
        &self.git
    }

    /// The folder in which each new name is.
    pub(crate) fn remotes(&self) -> PathBuf {
        self.git.join("refs").join("remotes")
    }

    /// Whether the ref at `path` can be the new name of this copy: `mac/main`, or
    /// `mac-vapor/main-2` when others were taken. A folder that is there gives the name its
    /// capitals.
    pub(crate) fn can_have_become(&self, path: &Path) -> bool {
        let is_it = || {
            let below = path.strip_prefix(self.remotes()).ok()?.to_str()?;
            let below = below.replace(std::path::MAIN_SEPARATOR, "/").to_lowercase();
            let (device, name) = below.split_once('/')?;
            let wanted = self.name.to_lowercase();
            let is_of_the_device = device.starts_with(&as_a_ref(&self.device).to_lowercase());
            let is_the_name = name == wanted || name.starts_with(&wanted.replace('/', "-"));
            Some(is_of_the_device && is_the_name)
        };
        is_it().unwrap_or(false)
    }
}

/// A conflict copy that stays and that can name commits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CopyWithCommits {
    /// The git folder of the project, also for the `HEAD` of a linked worktree.
    git: PathBuf,
    device: String,
    of: Of,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Of {
    PackedRefs,
    /// With the name of the linked worktree.
    Head(Option<String>),
    Stash,
}

impl CopyWithCommits {
    /// What the name and the place of the file at `path` say. It reads no file.
    pub(crate) fn at(path: &Path) -> Option<Self> {
        let copy = parse_conflict_copy_name(path.file_name()?.to_str()?)?;
        let found = git_dir_of(path)?;
        let is_a_worktree = found.join("commondir").exists();
        let git = match is_a_worktree {
            true => found.parent()?.parent()?.to_path_buf(),
            false => found.clone(),
        };
        let below = path.with_file_name(copy.canonical_file_name);
        let below = below.strip_prefix(&found).ok()?;
        let of = match is_a_worktree {
            true if below == Path::new("HEAD") => {
                Of::Head(Some(as_a_ref(found.file_name()?.to_str()?)))
            }
            false if below == Path::new("HEAD") => Of::Head(None),
            false if below == Path::new("packed-refs") => Of::PackedRefs,
            false if below == Path::new("logs/refs/stash") => Of::Stash,
            _ => return None,
        };
        (git.join("HEAD").is_file() && !git.join("reftable").exists()).then_some(Self {
            git,
            device: copy.device_id,
            of,
        })
    }

    pub(crate) fn git(&self) -> &Path {
        &self.git
    }

    /// The commits that `text`, the content of the copy, names, each with a name for its ref.
    fn commits_in(&self, text: &str) -> Vec<(String, String)> {
        match &self.of {
            Of::PackedRefs => packed(text)
                .map(|(name, commit)| (short(name).to_string(), commit.to_string()))
                .collect(),
            Of::Head(worktree) => {
                let worktree = worktree.as_ref().map(|name| format!("-{name}"));
                let name = format!("detached{}", worktree.unwrap_or_default());
                vec![(name, text.trim().to_string())]
            }
            Of::Stash => {
                let given = text.lines().rev().filter_map(|line| line.split(' ').nth(1));
                let numbered = given.enumerate();
                let named = numbered.map(|(at, id)| (format!("stash-{at}"), id.to_string()));
                named.collect()
            }
        }
    }
}

/// The refs of the text of a `packed-refs`, each with its commit.
fn packed(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let lines = text.lines().filter(|line| !line.starts_with(['#', '^']));
    lines.filter_map(|line| line.split_once(' ').map(|(commit, name)| (name, commit)))
}

/// The ref `name` as the one of a device has it: `main`, `tags/v1`, `origin/main`.
fn short(name: &str) -> &str {
    let name = name.strip_prefix("refs/").unwrap_or(name);
    (name.strip_prefix("heads/"))
        .or_else(|| name.strip_prefix("remotes/"))
        .unwrap_or(name)
}

/// What became of the copies.
#[derive(Debug, Default)]
pub(crate) struct Named {
    /// Each with its new path.
    pub renamed: Vec<(PathBuf, PathBuf)>,
    /// No new name can be given now, with the reason.
    pub refused: Vec<(PathBuf, String)>,
    pub kept: Vec<Kept>,
}

/// What a look at the commits of a copy did.
#[derive(Debug)]
pub(crate) struct Kept {
    pub path: PathBuf,
    /// The version of the copy that was read.
    pub content_hash: String,
    /// How many commits got a ref.
    pub new: usize,
    /// How many commits are not on this device.
    pub missing: usize,
    pub error: Option<String>,
}

/// Where the copies are.
pub(crate) struct Around {
    pub local_root: PathBuf,
    pub adopted: Option<AdoptedLocalRoot>,
    /// Whether a rule keeps the file at a path on this device.
    pub is_hidden: Box<dyn Fn(&Path) -> bool + Send>,
}

/// Gives each copy its new name. A copy that is not the version of its row any more, or
/// whose repository git uses now, keeps its name, and a later look finds it again.
pub(crate) fn give_names(
    around: &Around,
    copies: Vec<(PathBuf, CopyOfARef, SyncIndexEntry)>,
    with_commits: Vec<(PathBuf, CopyWithCommits, SyncIndexEntry)>,
) -> Named {
    let mut named = Named::default();
    for (path, copy, row) in copies {
        let may_go = |to: &Path| around.may_go(&path, &row, to);
        // git can pack its refs at any moment, so each copy gets a look of its own.
        let outcome = Repository::read(&copy.git).and_then(|repository| {
            let names = repository.names_for(&copy.device, &copy.name);
            let rename =
                |to: &Path| vapor_platform::fs_ops::noclobber_rename_on_this_device(&path, to);
            put_at_the_first_free(names, &may_go, &around.is_hidden, &rename)
        });
        match outcome {
            Ok(Some(to)) => named.renamed.push((path, to)),
            Ok(None) => {}
            Err(error) => named.refused.push((path, error.to_string())),
        }
    }
    for (path, copy, row) in with_commits {
        let mut kept = Kept {
            path,
            content_hash: row.content_hash.clone(),
            new: 0,
            missing: 0,
            error: None,
        };
        match keep_the_commits(around, &copy, &row, &mut kept) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => kept.error = Some(error.to_string()),
        }
        named.kept.push(kept);
    }
    named
}

/// Gives each commit that the copy names a ref, when no ref of this device leads to it. What
/// cannot be read leads to nothing, so in doubt a commit gets one. git fails over a ref to a
/// commit that is not here. `false` when git began to work, or the copy changed.
fn keep_the_commits(
    around: &Around,
    copy: &CopyWithCommits,
    row: &SyncIndexEntry,
    kept: &mut Kept,
) -> io::Result<bool> {
    let text = String::from_utf8_lossy(&std::fs::read(&kept.path)?).into_owned();
    let mut lost = copy.commits_in(&text);
    lost.retain(|(_, commit)| is_an_id(commit));
    let mut named: BTreeSet<String> = commits_with_a_ref(&copy.git)?;
    lost.retain(|(_, commit)| !named.contains(commit));
    let objects = Objects::of(&copy.git);
    let wanted = lost.iter().map(|(_, commit)| commit.clone()).collect();
    let led_to = objects.led_to(named.iter().cloned(), &wanted);
    lost.retain(|(_, commit)| !led_to.contains(commit));
    for (name, commit) in lost {
        if !named.insert(commit.clone()) {
            continue;
        }
        if !objects.has(&commit) {
            kept.missing += 1;
            continue;
        }
        let names = Repository::read(&copy.git)?.names_for(&copy.device, &name);
        let may_go = |to: &Path| around.may_go(&kept.path, row, to);
        let write = |to: &Path| write_a_ref(&copy.git, to, &commit);
        if put_at_the_first_free(names, &may_go, &around.is_hidden, &write)?.is_none() {
            return Ok(false);
        }
        kept.new += 1;
    }
    Ok(true)
}

/// The commits that the refs of this device name, and each `HEAD` and the stash.
fn commits_with_a_ref(git: &Path) -> io::Result<BTreeSet<String>> {
    let read = |path: PathBuf| match std::fs::read(path) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    };
    let entries = |folder: PathBuf| match std::fs::read_dir(folder) {
        Ok(entries) => entries.collect::<io::Result<Vec<_>>>(),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    };
    let mut found = BTreeSet::new();
    let mut add = |id: &str| {
        if is_an_id(id) {
            found.insert(id.to_string());
        }
    };
    let packed_refs = read(git.join("packed-refs"))?;
    packed(&packed_refs).for_each(|(_, commit)| add(commit));
    add(read(git.join("HEAD"))?.trim());
    for worktree in entries(git.join("worktrees"))? {
        add(read(worktree.path().join("HEAD"))?.trim());
    }
    let stash = read(git.join("logs").join("refs").join("stash"))?;
    (stash.lines().filter_map(|line| line.split(' ').nth(1))).for_each(&mut add);
    let mut folders = vec![git.join("refs")];
    while let Some(folder) = folders.pop() {
        for entry in entries(folder)? {
            let name = entry.file_name();
            let is_a_ref = (name.to_str()).is_some_and(|name| {
                !name.contains('~') && !name.ends_with(".lock") && !is_internal_name(name)
            });
            if entry.file_type()?.is_dir() {
                folders.push(entry.path());
            } else if is_a_ref {
                add(read(entry.path())?.trim());
            }
        }
    }
    Ok(found)
}

/// Writes the ref `to` in one step. A ref that is there stays.
fn write_a_ref(git: &Path, to: &Path, commit: &str) -> io::Result<()> {
    let prefix = vapor_shared::constants::provider::TEMP_FILE_PREFIX;
    let staged = git.join(format!("{prefix}ref-of-a-copy"));
    let write = || {
        let mut file = std::fs::File::create(&staged)?;
        file.write_all(format!("{commit}\n").as_bytes())?;
        vapor_platform::fs_ops::make_durable(&file)?;
        drop(file);
        vapor_platform::fs_ops::noclobber_rename_on_this_device(&staged, to)
    };
    let done = write();
    if done.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    done
}

impl Around {
    /// The last look before a change: the copy at `path` is as its row has it, and nobody else
    /// uses its repository.
    fn may_go(&self, path: &Path, row: &SyncIndexEntry, to: &Path) -> bool {
        let is_behind_a_link = |path: &Path| {
            let link = vapor_shared::paths::link_above(&self.local_root, path);
            !matches!(link, Ok(None))
        };
        (self.adopted.as_ref()).is_none_or(AdoptedLocalRoot::is_there)
            && !is_behind_a_link(path)
            && !is_behind_a_link(to)
            && !is_locked(path)
            && (path.symlink_metadata())
                .is_ok_and(|found| found.is_file() && row.is_the_file(&found))
    }
}

/// Lets `put` bring the file to the first of `names` that is free.
fn put_at_the_first_free(
    names: impl Iterator<Item = PathBuf>,
    may_go: &dyn Fn(&Path) -> bool,
    is_hidden: &dyn Fn(&Path) -> bool,
    put: &dyn Fn(&Path) -> io::Result<()>,
) -> io::Result<Option<PathBuf>> {
    let is_taken = |error: &io::Error| {
        matches!(
            error.kind(),
            ErrorKind::AlreadyExists | ErrorKind::NotADirectory | ErrorKind::IsADirectory
        )
    };
    let mut last = io::Error::from(ErrorKind::AlreadyExists);
    for to in names {
        // The commit would have no name in the cloud any more.
        if is_hidden(&to) {
            return Err(io::Error::other("an ignore rule hides its new name"));
        }
        if !may_go(&to) {
            return Ok(None);
        }
        let folder = to.parent().unwrap_or(&to);
        match std::fs::create_dir_all(folder).and_then(|()| put(&to)) {
            Ok(()) => return Ok(Some(to)),
            Err(error) if is_taken(&error) => last = error,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Err(last)
}

/// What a name of a repository depends on.
struct Repository {
    git: PathBuf,
    config: String,
    packed: Vec<String>,
}

impl Repository {
    fn read(git: &Path) -> io::Result<Self> {
        let text = |name: &str| match std::fs::read(git.join(name)) {
            Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(error),
        };
        let refs = text("packed-refs")?;
        Ok(Self {
            git: git.to_path_buf(),
            config: text("config")?,
            packed: packed(&refs).map(|(name, _)| name.to_lowercase()).collect(),
        })
    }

    /// The paths that the ref `name` of `device` can have, the best one first. A ref in
    /// `packed-refs` has no file, and a file with its name would hide its commit.
    fn names_for(self, device: &str, name: &str) -> impl Iterator<Item = PathBuf> + use<> {
        let device = name_for(device, &self.config);
        let names = names_like(&device, name).take(NAMES_AT_MOST);
        let Self { git, packed, .. } = self;
        let free = names.filter(move |name| {
            let name = name.to_lowercase();
            !packed.iter().any(|packed| {
                let is_under = |inner: &str, outer: &str| {
                    (inner.strip_prefix(outer)).is_some_and(|rest| rest.starts_with('/'))
                };
                *packed == name || is_under(packed, &name) || is_under(&name, packed)
            })
        });
        free.map(move |name| git.join(name))
    }
}

/// The names for the ref `name` of `device`: `feature/x`, then `feature-x` for a place where
/// `feature` is a ref already, and then the numbers.
fn names_like(device: &str, name: &str) -> impl Iterator<Item = String> + use<> {
    let full = format!("refs/remotes/{device}/{name}");
    let flat = format!("refs/remotes/{device}/{}", name.replace('/', "-"));
    let is_flat = full == flat;
    let numbered = {
        let flat = flat.clone();
        (2..).map(move |number| format!("{flat}-{number}"))
    };
    let flat = (!is_flat).then_some(flat);
    std::iter::once(full).chain(flat).chain(numbered)
}

/// The name under which the refs of the device `device` stand. `config` is the text of the
/// settings of the repository: a remote of the user can have the name already, and a fetch
/// from it can remove what it does not know.
fn name_for(device: &str, config: &str) -> String {
    let name = as_a_ref(device);
    let is_a_remote = |name: &str| {
        config.lines().any(|line| {
            let section = line.trim().strip_prefix("[remote").map(str::trim_start);
            let quoted = section.and_then(|rest| rest.strip_prefix('"')?.split_once("\"]"));
            quoted.is_some_and(|(remote, _)| {
                let first = remote.split('/').next().unwrap_or_default();
                first.eq_ignore_ascii_case(name)
            })
        })
    };
    let numbered = (2..).map(|number| format!("{name}-vapor-{number}"));
    let mut names = [name.clone(), format!("{name}-vapor")]
        .into_iter()
        .chain(numbered);
    names.find(|name| !is_a_remote(name)).unwrap_or(name)
}

/// `name` with nothing in it that a ref cannot have.
fn as_a_ref(name: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// `1.0.0-alpha.2` made a copy of the lock of a ref too.
    #[test]
    fn the_copy_of_a_lock_never_locks_another_ref() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        let git = folder.path().join("app/.git");
        std::fs::create_dir_all(git.join("objects")).expect("a repository");
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main").expect("a repository");
        for (name, is_one) in [
            ("main~conflict-mac-1766000000000", true),
            ("main~conflict-mac-1766000000000.lock", false),
        ] {
            let copy = CopyOfARef::at(&git.join("refs/heads").join(name));
            assert_eq!(copy.is_some(), is_one, "{name}");
        }
    }
}
