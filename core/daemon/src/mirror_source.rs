//! A look at the folder that a mirror copies from: what tells the folder
//! from another one, and whether a file in it syncs. The yes to a mirror
//! keeps what a look found, and the first contact compares it with a look
//! of its own (`one_way::settle_the_source`). Both ends use the one look
//! here. It reads folders and ignore files, and in the cloud it sends
//! requests: it runs on a worker or in a command, never on the tick
//! thread.

use std::collections::VecDeque;
use std::path::Path;

use vapor_providers::{Provider, ProviderError, RemoteEntryKind, RemotePath};
use vapor_shared::{SyncMode, constants};

use crate::path_filter::{Entered, EventPathFilter, EventPathFilterOptions, RulesOnTheWay};
use crate::root_identity::{RootSide, is_no_file_of_the_user, source_of_the_mirror};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SourceLook {
    /// What tells the folder from another one. `None` when nothing does,
    /// or when another folder took its place during the look.
    pub folder: Option<String>,
    /// A file in the folder syncs. `false` also when the look reached its
    /// bound before it found one, or could not read the folder.
    pub a_file_syncs: bool,
}

impl SourceLook {
    /// The folder, as a yes to its mirror keeps it. `None` for a folder
    /// that a yes cannot be for: the first contact then asks.
    pub fn for_a_yes(&self) -> Option<&str> {
        self.folder.as_deref().filter(|_| self.a_file_syncs)
    }
}

/// What a yes that the user gives now, on this device, keeps of the
/// source of its mirror. `None` when nothing here can look: the folder is
/// away, or the cloud needs a sign-in to look into it.
pub fn source_for_a_yes(
    mode: SyncMode,
    local_root: &Path,
    provider: &dyn Provider,
    cloud_root: &str,
    options: &EventPathFilterOptions,
) -> Option<String> {
    let folder = match source_of_the_mirror(mode)? {
        RootSide::Local => local_root.to_path_buf(),
        RootSide::Cloud => provider.root_on_this_device(cloud_root).ok()??,
    };
    look_at_a_folder(&folder, options)
        .for_a_yes()
        .map(str::to_string)
}

/// The look at a folder on this device.
pub fn look_at_a_folder(root: &Path, options: &EventPathFilterOptions) -> SourceLook {
    SourceLook {
        folder: crate::root_identity::what_tells_the_folder(root)
            .ok()
            .flatten(),
        a_file_syncs: a_file_syncs(root, options, constants::engine::SOURCE_LOOK_MAX_ENTRIES),
    }
}

/// The look at the cloud folder that `provider` works in. The rules that
/// `vapor.json` gives hide a name under `local_root`: an ignore file in
/// the cloud is itself a file that syncs.
pub fn look_at_the_cloud(
    provider: &dyn Provider,
    cloud_root: &str,
    local_root: &Path,
    options: &EventPathFilterOptions,
) -> Result<SourceLook, ProviderError> {
    if let Some(folder) = provider.root_on_this_device(cloud_root)? {
        return Ok(look_at_a_folder(&folder, options));
    }
    let folder = provider.root_identity(cloud_root)?;
    let filter = EventPathFilter::without_ignore_files(local_root, options);
    let mut folders = VecDeque::from([RemotePath::root()]);
    for _ in 0..constants::engine::SOURCE_LOOK_MAX_CLOUD_LISTINGS {
        let Some(next) = folders.pop_front() else {
            break;
        };
        for entry in provider.enumerate(&next)? {
            let is_a_folder = entry.kind == RemoteEntryKind::Directory;
            if entry.path.file_name().is_some_and(is_no_file_of_the_user)
                || filter.should_ignore_kind(&entry.path.resolve_under(local_root), is_a_folder)
            {
                continue;
            }
            if !is_a_folder {
                return Ok(SourceLook {
                    folder,
                    a_file_syncs: true,
                });
            }
            folders.push_back(entry.path);
        }
    }
    Ok(SourceLook {
        folder,
        a_file_syncs: false,
    })
}

/// Whether a file under `root` syncs, by the rules of `options` and of the
/// ignore files on the way to it. It ends at the first one, so for a
/// folder of the user it reads a few names, and at the latest after
/// `most_entries`. A folder whose ignore file cannot be read is held, and
/// nothing in it counts.
fn a_file_syncs(root: &Path, options: &EventPathFilterOptions, most_entries: usize) -> bool {
    let boundary = crate::volumes::VolumeBoundary::new(root);
    let volumes = boundary.look();
    let mut rules = RulesOnTheWay::new(root, options);
    let mut folders = VecDeque::from([(root.to_path_buf(), Entered::default())]);
    let mut entries = 0;
    while let Some((folder, above)) = folders.pop_front() {
        let Some(entered) = rules.enter(&folder, above) else {
            continue;
        };
        let Ok(listed) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in listed {
            entries += 1;
            if entries > most_entries {
                return false;
            }
            let Ok(entry) = entry else { continue };
            let (path, name) = (entry.path(), entry.file_name());
            // A name that is no text, or that holds a backslash, does not
            // sync, and neither does a link.
            let (Some(name), Ok(kind)) = (name.to_str(), entry.file_type()) else {
                continue;
            };
            if name.contains('\\')
                || !(kind.is_file() || kind.is_dir())
                || is_no_file_of_the_user(name)
                || !rules.let_sync(&path, kind.is_dir(), entered)
            {
                continue;
            }
            if kind.is_file() {
                return true;
            }
            if !entry
                .metadata()
                .is_ok_and(|metadata| volumes.entry_is_outside(&path, &metadata))
            {
                folders.push_back((path, entered));
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn tree(entries: &[(&str, &str)]) -> TempDir {
        let temp = TempDir::new().expect("temp dir");
        for (name, content) in entries {
            let path = temp.path().join(name);
            if name.ends_with('/') {
                std::fs::create_dir_all(path).expect("folder");
                continue;
            }
            std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
            std::fs::write(path, content).expect("file");
        }
        temp
    }

    #[test]
    fn a_folder_counts_by_its_first_file_that_syncs() {
        for (what, entries, syncs) in [
            ("nothing", &[][..], false),
            ("folders only", &[("a/b/", ""), ("c/", "")], false),
            ("a file deep in it", &[("a/", ""), ("b/c/d.txt", "")], true),
            (
                "hidden by the built-in rules",
                &[
                    ("node_modules/x/index.js", ""),
                    ("run.log", ""),
                    (".DS_Store", ""),
                ],
                false,
            ),
            (
                "hidden by an ignore file that hides itself",
                &[(".vaporignore", "*\n"), ("plan.txt", ""), ("a/b.txt", "")],
                false,
            ),
            (
                "hidden by the ignore file of a folder between",
                &[("a/.gitignore", "*\n"), ("a/b/c.txt", "")],
                false,
            ),
            (
                "an ignore file that syncs",
                &[(".vaporignore", "*.txt\n")],
                true,
            ),
            (
                "shown again by a rule",
                &[
                    (".vaporignore", "!build/\n.vaporignore\n"),
                    ("build/a.txt", ""),
                ],
                true,
            ),
            (
                "only what Vapor and the system put there",
                &[
                    (".vapor-root", "{}"),
                    (".vapor/x.txt", ""),
                    (".fseventsd/x", ""),
                    ("._.Trashes", ""),
                ],
                false,
            ),
        ] {
            let temp = tree(entries);
            let look = look_at_a_folder(temp.path(), &EventPathFilterOptions::default());
            assert_eq!(look.a_file_syncs, syncs, "{what}");
            assert!(look.folder.is_some(), "{what}");
            assert_eq!(look.for_a_yes().is_some(), syncs, "{what}");
        }
    }

    /// The bound is on the entries that the look reads. It enters no folder
    /// that a rule hides, so what is in there does not count.
    #[test]
    fn a_look_ends_at_its_bound() {
        let temp = tree(&[
            ("a.log", ""),
            ("node_modules/a/index.js", ""),
            ("node_modules/b/index.js", ""),
            ("z/plan.txt", ""),
        ]);
        let options = EventPathFilterOptions::default();
        assert!(!a_file_syncs(temp.path(), &options, 3));
        assert!(a_file_syncs(temp.path(), &options, 4));
    }

    /// Another folder at the path is another source, and a folder that
    /// moves away and back is the same one.
    #[test]
    fn a_look_tells_one_folder_from_another() {
        let temp = TempDir::new().expect("temp dir");
        let (root, away) = (temp.path().join("root"), temp.path().join("away"));
        let options = EventPathFilterOptions::default();
        crate::root_identity::another_folder_at(&root);
        std::fs::write(root.join("a.txt"), b"a").expect("file");
        let first = look_at_a_folder(&root, &options);
        std::fs::rename(&root, &away).expect("away");
        crate::root_identity::another_folder_at(&root);
        std::fs::write(root.join("a.txt"), b"a").expect("file");
        assert_ne!(look_at_a_folder(&root, &options).folder, first.folder);
        std::fs::remove_dir_all(&root).expect("the other one goes");
        std::fs::rename(&away, &root).expect("back");
        std::fs::write(root.join("b.txt"), b"b").expect("a new file");
        assert_eq!(look_at_a_folder(&root, &options), first);
    }
}
