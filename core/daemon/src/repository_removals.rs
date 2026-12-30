//! What stays in a `.git` of this device although it left the cloud, and the folders
//! that git needs also when they are empty.
//!
//! git throws an object away when nothing on *its* device names it. A ref that
//! another device does not have, a file that is staged here, and a checkpoint of a
//! tool name objects that only this device needs. So an object that left the cloud
//! stays here, and git on this device throws it away in its own time. Its row in the
//! index stays too, and says that this content was sent: nobody sends it again.
//!
//! With the project the whole `.git` goes, as the user asked. Its `HEAD` says which
//! of the two it is.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::event_intents::PendingIntentKind;
use crate::git_at_work::{Asker, git_dir_of, small_file};
use crate::repository_order::{is_a_head, is_an_object, is_of_a_repository};
use crate::state_db::{DurableStateDb, StateDbError};

/// Whether something of a `.git` that left the cloud goes here too.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LeftTheCloud {
    Goes,
    Stays,
    /// The removal of the `HEAD` of its repository, or of the work tree that it belongs to, is
    /// on its way here. When that one goes, so does this.
    Waits,
}

pub(crate) fn what_becomes_of(
    asker: Asker<'_>,
    local_root: Option<&Path>,
    path: &Path,
) -> Result<LeftTheCloud, StateDbError> {
    if is_a_folder_that_git_needs(path) {
        return Ok(LeftTheCloud::Stays);
    }
    match use_by_a_worktree(asker, local_root, path)? {
        Some((git_dir, LeftTheCloud::Stays)) => return goes_with_its_head(asker, git_dir),
        Some((_, LeftTheCloud::Waits)) => return Ok(LeftTheCloud::Waits),
        _ => {}
    }
    let is_of_use = is_an_object(path) && !is_a_rest_of_a_pack(path);
    match git_dir_of_an_object(path).filter(|_| is_of_use) {
        Some(git_dir) => goes_with_its_head(asker, git_dir),
        None => Ok(LeftTheCloud::Goes),
    }
}

/// Whether the file at `path` is of a pack that lacks its `.pack` or its `.idx`. The pack can
/// leave the cloud before both came down. git reads nothing of it then, and `git gc` leaves it
/// there for ever.
fn is_a_rest_of_a_pack(path: &Path) -> bool {
    let name = path.file_name().and_then(OsStr::to_str);
    let is_of_a_pack = name.is_some_and(|name| name.starts_with("pack-"))
        && path.parent().and_then(Path::file_name) == Some(OsStr::new("pack"));
    is_of_a_pack
        && ["pack", "idx"]
            .iter()
            .any(|part| !path.with_extension(part).is_file())
}

/// With its project the whole `.git` goes, and else what git here can need stays.
fn goes_with_its_head(asker: Asker<'_>, git_dir: &Path) -> Result<LeftTheCloud, StateDbError> {
    let head = git_dir.join("HEAD");
    if head.symlink_metadata().is_err() {
        return Ok(LeftTheCloud::Goes);
    }
    Ok(match leaves(asker.state_db, &head)? {
        true => LeftTheCloud::Waits,
        false => LeftTheCloud::Stays,
    })
}

/// Whether the cloud removed what is at `path`, and the removal here is still to come.
pub(crate) fn leaves(state_db: &DurableStateDb, path: &Path) -> Result<bool, StateDbError> {
    let kinds = state_db.queued_kinds_at(path)?;
    Ok(kinds.contains(&PendingIntentKind::ApplyRemoteDelete))
}

/// The git folder of the object at `path`, by the names alone: the `HEAD` of a submodule can be
/// gone already.
fn git_dir_of_an_object(path: &Path) -> Option<&Path> {
    let is_named = |at: &Path, name: &str| at.file_name() == Some(OsStr::new(name));
    let objects = path.ancestors().find(|at| is_named(at, "objects"))?;
    let above = objects.parent()?;
    match is_named(above, "lfs") {
        true => above.parent(),
        false => Some(above),
    }
}

/// Whether git wrote the file at `path` about the packs of this copy: a `multi-pack-index`, or
/// what is next to it for it. It says nothing to the user, and goes with its folder.
pub(crate) fn is_a_list_of_packs(path: &Path) -> bool {
    let is_among_packs = |at: &&Path| {
        at.parent()
            .is_some_and(|folder| folder.ends_with("objects/pack"))
    };
    let entry = path.ancestors().find(is_among_packs);
    let name = entry.and_then(Path::file_name).and_then(OsStr::to_str);
    is_of_a_repository(path) && name.is_some_and(|name| name.starts_with("multi-pack-index"))
}

/// Whether git takes the `.git` for no repository without the folder at `path`:
/// `objects/` and `refs/` next to a `HEAD`. git leaves `refs/` with no file when it
/// packed every branch.
pub(crate) fn is_a_folder_that_git_needs(path: &Path) -> bool {
    let has_the_name = path
        .file_name()
        .is_some_and(|name| name == "objects" || name == "refs");
    has_the_name
        && git_dir_of(path).as_deref() == path.parent()
        && path.with_file_name("HEAD").is_file()
}

/// The folders that git needs next to the `HEAD` at `path`.
pub(crate) fn folders_next_to(path: &Path) -> Option<[PathBuf; 2]> {
    let git_dir = path.parent().filter(|_| is_a_head(path))?;
    // A linked worktree has none of its own.
    let of_a_worktree = git_dir.parent().and_then(Path::file_name) == Some(OsStr::new("worktrees"));
    let is_its_own = !of_a_worktree && !git_dir.join("commondir").exists();
    is_its_own.then(|| ["objects", "refs"].map(|name| git_dir.join(name)))
}

/// The empty folders in the git folder that lost its `HEAD` with `gone`. git leaves some, such as
/// `refs/heads` when each branch is packed. No file leaves them, so nothing else asks about them.
pub(crate) fn empty_folders_without_their_head(gone: &Path) -> Vec<PathBuf> {
    let git_dir = gone.parent().filter(|git_dir| {
        let has_its_name = gone.file_name() == Some(OsStr::new("HEAD"));
        let is_a_reflog = git_dir.file_name() == Some(OsStr::new("logs"));
        has_its_name && !is_a_reflog && is_of_a_repository(git_dir)
    });
    let mut folders: Vec<PathBuf> = git_dir.map(Path::to_path_buf).into_iter().collect();
    let mut empty = Vec::new();
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        let mut is_empty = true;
        for entry in entries {
            is_empty = false;
            if let Ok(entry) = entry
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                folders.push(entry.path());
            }
        }
        if is_empty {
            empty.push(folder);
        }
    }
    empty
}

/// The git folder of the project and what becomes of the data of a linked worktree at `path`,
/// or of a folder that holds such data: it stays while this device can use the worktree, and it
/// waits while the work tree is on its way out.
fn use_by_a_worktree<'a>(
    asker: Asker<'_>,
    local_root: Option<&Path>,
    path: &'a Path,
) -> Result<Option<(&'a Path, LeftTheCloud)>, StateDbError> {
    let is_the_folder = |folder: &&Path| {
        folder.file_name() == Some(OsStr::new("worktrees"))
            && git_dir_of(folder).as_deref() == folder.parent()
    };
    let Some(worktrees) = path.ancestors().find(is_the_folder) else {
        return Ok(None);
    };
    let Some(git_dir) = worktrees.parent() else {
        return Ok(None);
    };
    let below = path.strip_prefix(worktrees).ok();
    let of_one = below.and_then(|below| below.iter().next());
    let all = match of_one {
        Some(name) => vec![worktrees.join(name)],
        None => {
            let entries = std::fs::read_dir(worktrees).into_iter().flatten().flatten();
            entries.map(|entry| entry.path()).collect()
        }
    };
    let mut outcome = LeftTheCloud::Goes;
    for data in all {
        match use_of_a_worktree(asker, local_root, &data)? {
            LeftTheCloud::Stays => return Ok(Some((git_dir, LeftTheCloud::Stays))),
            LeftTheCloud::Waits => outcome = LeftTheCloud::Waits,
            LeftTheCloud::Goes => {}
        }
    }
    Ok(Some((git_dir, outcome)))
}

fn use_of_a_worktree(
    asker: Asker<'_>,
    local_root: Option<&Path>,
    data: &Path,
) -> Result<LeftTheCloud, StateDbError> {
    let Some(git_file) = git_file_of_a_worktree(data) else {
        return Ok(LeftTheCloud::Goes);
    };
    let Some(root) = local_root.filter(|root| git_file.starts_with(root)) else {
        // It can be on a disk that is away, and the answer of a share can take long. So nobody
        // asks for it, and the device that made the worktree has it.
        let row = asker.state_db.sync_index(&data.join("gitdir"))?;
        let is_of_this_device = row.is_none_or(|row| {
            row.last_op_id.is_empty() || row.last_op_id.starts_with(asker.own_op_ids)
        });
        return Ok(match is_of_this_device {
            true => LeftTheCloud::Stays,
            false => LeftTheCloud::Goes,
        });
    };
    if git_file.symlink_metadata().is_err() {
        return Ok(LeftTheCloud::Goes);
    }
    // `git worktree remove` takes the work tree and then its data.
    for place in git_file.ancestors().take_while(|place| *place != root) {
        if leaves(asker.state_db, place)? {
            return Ok(LeftTheCloud::Waits);
        }
    }
    Ok(LeftTheCloud::Stays)
}

/// The file `.git` of the work tree of the linked worktree with its data in `data`. git 2.48
/// can write its path from the folder with the data on.
fn git_file_of_a_worktree(data: &Path) -> Option<PathBuf> {
    let of = small_file(&data.join("gitdir"), 1..=LONGEST_PATH_BYTES)?;
    let git_file = data.join(Path::new(String::from_utf8_lossy(&of).trim_end()));
    crate::fs_events::normalize_absolute_path(git_file)
}

const LONGEST_PATH_BYTES: u64 = 4096;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::SystemTime;

    fn asker(state_db: &DurableStateDb) -> Asker<'_> {
        Asker {
            state_db,
            own_op_ids: "laptop-",
        }
    }

    #[test]
    fn an_object_stays_until_the_head_of_its_repository_goes() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let mut state_db = DurableStateDb::open(temp.path().join("vapor.sqlite")).expect("open");
        let git = temp.path().join("app/.git");
        for folder in [
            "objects/ab",
            "objects/pack",
            "refs/heads",
            "modules/lib/objects/cd",
        ] {
            fs::create_dir_all(git.join(folder)).expect("folder");
        }
        for name in ["pack-1.pack", "pack-1.idx", "pack-2.pack", "pack-3.idx"] {
            fs::write(git.join("objects/pack").join(name), "x").expect("write");
        }
        fs::write(git.join("HEAD"), "x").expect("write");
        fs::write(git.join("modules/lib/HEAD"), "x").expect("write");
        let becomes = |state_db: &DurableStateDb, name: &str| {
            what_becomes_of(asker(state_db), Some(temp.path()), &git.join(name)).expect("the queue")
        };
        for (name, wanted) in [
            ("objects/ab/cdef", LeftTheCloud::Stays),
            ("objects/ab", LeftTheCloud::Stays),
            ("objects/pack/pack-1.pack", LeftTheCloud::Stays),
            ("objects/pack/pack-1.idx", LeftTheCloud::Stays),
            ("objects/pack/pack-1.rev", LeftTheCloud::Stays),
            ("objects/pack/multi-pack-index", LeftTheCloud::Stays),
            // One came down, and the other one left the cloud before that.
            ("objects/pack/pack-2.pack", LeftTheCloud::Goes),
            ("objects/pack/pack-3.idx", LeftTheCloud::Goes),
            ("modules/lib/objects/cd/1", LeftTheCloud::Stays),
            ("objects", LeftTheCloud::Stays),
            ("refs", LeftTheCloud::Stays),
            ("refs/heads", LeftTheCloud::Goes),
            ("refs/heads/one", LeftTheCloud::Goes),
            ("index", LeftTheCloud::Goes),
        ] {
            assert_eq!(becomes(&state_db, name), wanted, "{name}");
        }
        let project = temp.path().join("app");
        assert_eq!(
            what_becomes_of(asker(&state_db), Some(temp.path()), &project).expect("the queue"),
            LeftTheCloud::Goes
        );

        // Somebody removed the project in the cloud.
        (state_db)
            .enqueue_intent(
                &git.join("HEAD"),
                PendingIntentKind::ApplyRemoteDelete,
                SystemTime::UNIX_EPOCH,
            )
            .expect("enqueue");
        assert_eq!(becomes(&state_db, "objects/ab/cdef"), LeftTheCloud::Waits);
        assert_eq!(
            becomes(&state_db, "modules/lib/objects/cd/1"),
            LeftTheCloud::Stays
        );
        // A submodule that somebody removed file by file: its `HEAD` went before its objects.
        fs::remove_file(git.join("modules/lib/HEAD")).expect("it goes");
        assert_eq!(
            becomes(&state_db, "modules/lib/objects/cd/1"),
            LeftTheCloud::Goes
        );
        fs::remove_file(git.join("HEAD")).expect("it goes");
        assert_eq!(becomes(&state_db, "objects/ab/cdef"), LeftTheCloud::Goes);
        assert_eq!(becomes(&state_db, "refs"), LeftTheCloud::Goes);
    }

    #[test]
    fn the_data_of_a_worktree_stays_while_this_device_can_use_it() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let mut state_db = DurableStateDb::open(temp.path().join("vapor.sqlite")).expect("open");
        let git = temp.path().join("app/.git");
        let tree = temp.path().join("one");
        fs::create_dir_all(git.join("objects")).expect("folder");
        fs::create_dir_all(&tree).expect("folder");
        fs::write(git.join("HEAD"), "x").expect("write");
        fs::write(tree.join(".git"), "gitdir: x").expect("write");
        let inside = |name: &str| temp.path().join(name).join(".git").display().to_string();
        let outside = if cfg!(windows) {
            "Q:/wt/.git"
        } else {
            "/no/disk/wt/.git"
        };
        // Who wrote the data, by the id in its row.
        for (name, of, op_id) in [
            ("one", inside("one"), Some("laptop-1")),
            (
                "from-here",
                "../../../../one/.git".to_string(),
                Some("desktop-1"),
            ),
            ("gone", inside("gone"), Some("laptop-1")),
            ("away", outside.to_string(), Some("laptop-1")),
            ("no-id", outside.to_string(), Some("")),
            ("new", outside.to_string(), None),
            ("of-another", outside.to_string(), Some("desktop-1")),
        ] {
            let data = git.join("worktrees").join(name);
            fs::create_dir_all(data.join("logs")).expect("folder");
            fs::write(data.join("gitdir"), format!("{of}\n")).expect("write");
            fs::write(data.join("HEAD"), "x").expect("write");
            if let Some(op_id) = op_id {
                let (at, now) = (data.join("gitdir"), SystemTime::UNIX_EPOCH);
                (state_db)
                    .set_sync_index(&at, "hash", 1, None, None, op_id, now)
                    .expect("row");
            }
        }
        let becomes = |state_db: &DurableStateDb, name: &str| {
            what_becomes_of(asker(state_db), Some(temp.path()), &git.join(name)).expect("the queue")
        };
        for (name, wanted) in [
            ("worktrees", LeftTheCloud::Stays),
            ("worktrees/one", LeftTheCloud::Stays),
            ("worktrees/one/HEAD", LeftTheCloud::Stays),
            ("worktrees/one/logs/HEAD", LeftTheCloud::Stays),
            ("worktrees/from-here/HEAD", LeftTheCloud::Stays),
            ("worktrees/gone/HEAD", LeftTheCloud::Goes),
            ("worktrees/away/HEAD", LeftTheCloud::Stays),
            ("worktrees/no-id/HEAD", LeftTheCloud::Stays),
            ("worktrees/new/HEAD", LeftTheCloud::Stays),
            ("worktrees/of-another/HEAD", LeftTheCloud::Goes),
        ] {
            assert_eq!(becomes(&state_db, name), wanted, "{name}");
        }

        // `git worktree remove` on another device: the work tree goes, and then its data. When
        // the whole project goes, its `HEAD` takes the data along.
        for (leaves, waits) in [
            (tree.clone(), "worktrees/one/HEAD"),
            (git.join("HEAD"), "worktrees/away/HEAD"),
        ] {
            let removal = PendingIntentKind::ApplyRemoteDelete;
            (state_db)
                .enqueue_intent(&leaves, removal, SystemTime::UNIX_EPOCH)
                .expect("enqueue");
            assert_eq!(becomes(&state_db, waits), LeftTheCloud::Waits, "{waits}");
        }
        fs::remove_dir_all(&tree).expect("it goes");
        assert_eq!(becomes(&state_db, "worktrees/one/HEAD"), LeftTheCloud::Goes);
        fs::remove_file(git.join("HEAD")).expect("it goes");
        assert_eq!(
            becomes(&state_db, "worktrees/away/HEAD"),
            LeftTheCloud::Goes
        );
    }

    #[test]
    fn a_head_needs_two_folders_next_to_it() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let git = temp.path().join("app/.git");
        fs::create_dir_all(git.join("worktrees/one")).expect("folder");
        fs::write(git.join("HEAD"), "x").expect("write");
        fs::write(git.join("worktrees/one/HEAD"), "x").expect("write");
        fs::write(git.join("worktrees/one/commondir"), "../..").expect("write");
        let two = Some(["objects", "refs"].map(|name| git.join(name)));
        assert_eq!(folders_next_to(&git.join("HEAD")), two);
        // Its `HEAD` is still to come.
        let of_a_submodule =
            Some(["objects", "refs"].map(|name| git.join("modules/lib").join(name)));
        assert_eq!(
            folders_next_to(&git.join("modules/lib/HEAD")),
            of_a_submodule
        );
        for other in [
            "index",
            "logs/HEAD",
            "worktrees/one/HEAD",
            "worktrees/new/HEAD",
            "refs/remotes/origin/HEAD",
        ] {
            assert_eq!(folders_next_to(&git.join(other)), None, "{other}");
        }
        assert_eq!(folders_next_to(&temp.path().join("app/HEAD")), None);
    }

    #[test]
    fn the_empty_folders_of_a_git_folder_go_with_its_head() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let git = temp.path().join("app/.git");
        for folder in [
            "refs/heads",
            "refs/tags",
            "objects/info",
            "logs/refs",
            "hooks",
        ] {
            fs::create_dir_all(git.join(folder)).expect("folder");
        }
        fs::create_dir_all(temp.path().join("app/src")).expect("folder");
        fs::write(git.join("hooks/pre-commit"), "x").expect("write");
        let mut empty = empty_folders_without_their_head(&git.join("HEAD"));
        empty.sort();
        let wanted = ["logs/refs", "objects/info", "refs/heads", "refs/tags"];
        assert_eq!(empty, wanted.map(|name| git.join(name)));
        for other in [".git/config", ".git/logs/HEAD", "HEAD"] {
            let gone = temp.path().join("app").join(other);
            assert!(
                empty_folders_without_their_head(&gone).is_empty(),
                "{other}"
            );
        }
    }
}
