//! A look at the folder that a mirror copies from: what tells the folder
//! from another one, and whether a file in it syncs. The yes to a mirror
//! keeps what a look found, and the first contact compares it with a look
//! of its own (`one_way::settle_the_source`). Both ends use the one look
//! here. It reads folders and ignore files, and in the cloud it sends
//! requests: it runs on a worker or in a command, never on the tick
//! thread.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vapor_providers::{Provider, ProviderError, RemoteEntryKind, RemotePath, root_marker};
use vapor_shared::{ProviderErrorKind, SyncMode, constants};

use crate::path_filter::{
    Entered, EventPathFilterOptions, RulesOnTheWay, cause_of, nothing_is_there,
};
use crate::root_identity::{
    RootSide, is_no_file_of_the_user, source_of_the_mirror, what_tells_the_folder,
};

/// What a look found in the folder.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InTheFolder {
    AFileSyncs,
    /// The look read all of it, and no file in it syncs.
    #[default]
    NothingSyncs,
    /// The look found no file that syncs in the part that it read: it
    /// reached its bound, or it could not read a folder or an ignore file.
    NotAllRead,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceLook {
    /// What tells the folder from another one. `None` when nothing does.
    pub folder: Option<String>,
    /// What an adoption of the folder records: its root marker, or its id
    /// in an account. `None` for a folder on a disk with no marker yet.
    pub root: Option<String>,
    pub holds: InTheFolder,
}

/// Why a command has no look at the folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NoLook {
    NoFolder,
    /// The account of the provider with this name did not answer.
    NoAnswer(String),
    /// The cause, in words for a user.
    Cannot(String),
}

/// What a yes keeps of a folder in which no file synced, in place of what
/// tells the folder.
pub const NOTHING_SYNCED: &str = "nothing-synced";

impl SourceLook {
    /// What a yes to the mirror keeps of the folder: what tells it, or
    /// [`NOTHING_SYNCED`]. `None` when nobody can compare it later: nothing
    /// tells the folder, or the look saw no file and did not read all of it.
    pub fn for_a_yes(&self) -> Option<&str> {
        let folder = self.folder.as_deref()?;
        match self.holds {
            InTheFolder::AFileSyncs => Some(folder),
            InTheFolder::NothingSyncs => Some(NOTHING_SYNCED),
            InTheFolder::NotAllRead => None,
        }
    }

    /// Whether it found a folder that something tells, and a file in it
    /// that syncs.
    pub fn found_a_source(&self) -> bool {
        self.folder.is_some() && self.holds == InTheFolder::AFileSyncs
    }
}

/// The look at the source of a mirror when the user says yes to it.
/// `cloud_folder` is the cloud root when it is a folder on this device;
/// `in_an_account` looks into any other one.
pub fn look_for_a_yes(
    mode: SyncMode,
    local_root: &Path,
    cloud_folder: Option<&Path>,
    options: &EventPathFilterOptions,
    in_an_account: impl FnOnce() -> Result<SourceLook, NoLook>,
) -> Result<SourceLook, NoLook> {
    let folder = match source_of_the_mirror(mode) {
        Some(RootSide::Local) => local_root,
        Some(RootSide::Cloud) => match cloud_folder {
            Some(folder) => folder,
            None => return in_an_account(),
        },
        None => return Err(NoLook::NoFolder),
    };
    match what_tells_the_folder(folder).and_then(|_| root_marker::read_marker(folder)) {
        Ok(_) => Ok(look_at_a_folder(folder, local_root, options)),
        Err(error) if nothing_is_there(&error) => Err(NoLook::NoFolder),
        Err(error) => Err(NoLook::Cannot(cause_of(&error))),
    }
}

/// The look at the folder `root` on this device: the local root, or the
/// cloud folder on a disk. Vapor judges both sides by the ignore files of
/// `local_root`. When another folder comes to the path while the look
/// reads, it is of no folder that anything tells, and nobody knows what is
/// in it.
pub fn look_at_a_folder(
    root: &Path,
    local_root: &Path,
    options: &EventPathFilterOptions,
) -> SourceLook {
    let at_the_path = || {
        let marker = root_marker::read_marker(root).ok().flatten();
        (
            what_tells_the_folder(root).ok().flatten(),
            marker.map(|marker| marker.root_id),
        )
    };
    let (folder, marker) = at_the_path();
    #[cfg(test)]
    run_the_hook(Moment::AfterTheFirstRead);
    let holds = a_file_in(
        root,
        local_root,
        options,
        constants::engine::SOURCE_LOOK_MAX_ENTRIES,
    );
    #[cfg(test)]
    run_the_hook(Moment::BeforeTheSecondRead);
    let (folder_after, marker_after) = at_the_path();
    // An adoption can write the marker during the look. It is one of the
    // same folder only when something else tells the folder.
    let is_new = marker.is_none() && folder.is_some();
    if folder_after != folder || (marker_after != marker && !is_new) {
        return SourceLook {
            holds: InTheFolder::NotAllRead,
            ..SourceLook::default()
        };
    }
    SourceLook {
        folder,
        root: marker_after,
        holds,
    }
}

/// A moment in a look at a folder on this device, around its listing.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Moment {
    AfterTheFirstRead,
    BeforeTheSecondRead,
}

#[cfg(test)]
type Hook = std::cell::RefCell<Option<(Moment, Box<dyn FnOnce()>)>>;

#[cfg(test)]
thread_local! {
    /// Runs one time on this thread, at its moment of the next look.
    pub(crate) static IN_A_LOOK: Hook = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_the_hook(now: Moment) {
    let hook = IN_A_LOOK.with(|hook| hook.borrow_mut().take_if(|(moment, _)| *moment == now));
    if let Some((_, hook)) = hook {
        hook();
    }
}

/// The look at the cloud folder that `provider` works in, by the ignore
/// files of `local_root`. `taken` is the identity that the provider gave
/// when it took that folder. In an account each listing goes by that id, so
/// what the look finds is in that folder whatever comes to the path. An
/// error is one of the root, or a fault of the provider that passes.
pub fn look_at_the_cloud(
    provider: &dyn Provider,
    cloud_root: &str,
    taken: Option<String>,
    local_root: &Path,
    options: &EventPathFilterOptions,
) -> Result<SourceLook, ProviderError> {
    if let Some(folder) = provider.root_on_this_device(cloud_root)? {
        return Ok(look_at_a_folder(&folder, local_root, options));
    }
    Ok(SourceLook {
        folder: taken.clone(),
        root: taken,
        holds: a_file_in_the_cloud(provider, local_root, options)?,
    })
}

/// [`a_file_in`] for the folder in an account that `provider` works in.
fn a_file_in_the_cloud(
    provider: &dyn Provider,
    local_root: &Path,
    options: &EventPathFilterOptions,
) -> Result<InTheFolder, ProviderError> {
    let on_this_device = crate::volumes::VolumeBoundary::new(local_root);
    let on_this_device = on_this_device.look();
    let mut rules = RulesOnTheWay::new(local_root, options);
    let mut folders = VecDeque::from([(RemotePath::root(), Entered::default())]);
    let mut failed_before = Vec::new();
    let mut holds = InTheFolder::NothingSyncs;
    let mut no_files = Vec::new();
    let mut requests = 0;
    let may_go_on = |requests: usize| requests < constants::engine::SOURCE_LOOK_MAX_CLOUD_REQUESTS;
    while let Some((next, above)) = folders.pop_front() {
        let Some(entered) = rules.enter(&next.resolve_under(local_root), above) else {
            holds = InTheFolder::NotAllRead;
            continue;
        };
        if !may_go_on(requests) {
            return Ok(InTheFolder::NotAllRead);
        }
        requests += 1;
        let mut is_the_first = true;
        let mut a_file = None;
        let mut below = Vec::new();
        let listed = provider.enumerate_pages(&next, &mut |entries| {
            if !std::mem::take(&mut is_the_first) {
                requests += 1;
            }
            for entry in entries {
                let is_a_folder = entry.kind == RemoteEntryKind::Directory;
                let here = entry.path.resolve_under(local_root);
                if entry.path.file_name().is_some_and(is_no_file_of_the_user)
                    || !rules.let_sync(&here, is_a_folder, entered)
                    || on_this_device.path_is_outside(&here)
                    || no_files.contains(&entry.path)
                {
                    continue;
                }
                if !is_a_folder {
                    a_file = Some(entry.path);
                    return false;
                }
                below.push((entry.path, entered));
            }
            may_go_on(requests)
        });
        // A store can hold two objects of one name, and only the one that a
        // lookup finds syncs. When that is no file, the folder is listed
        // again, for another one.
        if let Some(file) = a_file {
            if !may_go_on(requests) {
                return Ok(InTheFolder::NotAllRead);
            }
            requests += 1;
            let found = provider.stat(&file);
            if matches!(found, Ok(Some(found)) if found.kind == RemoteEntryKind::File) {
                return Ok(InTheFolder::AFileSyncs);
            }
            holds = InTheFolder::NotAllRead;
            no_files.push(file);
            folders.push_front((next, above));
            continue;
        }
        match listed {
            Ok(true) => folders.extend(below),
            Ok(false) => return Ok(InTheFolder::NotAllRead),
            Err(error) if next == RemotePath::root() => return Err(error),
            // A folder that the provider refuses for good holds nothing
            // else back, as in the walk of a scan.
            Err(error) if is_of_the_folder(&error) => holds = InTheFolder::NotAllRead,
            // A server can fail for one folder each time. After a second
            // failure the root says whether the fault is of the folder.
            Err(error) if error.kind == ProviderErrorKind::Transient => {
                if !failed_before.contains(&next) {
                    failed_before.push(next.clone());
                    folders.push_back((next, above));
                    continue;
                }
                if may_go_on(requests) {
                    requests += 1;
                    provider.enumerate_pages(&RemotePath::root(), &mut |_| false)?;
                }
                holds = InTheFolder::NotAllRead;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(holds)
}

/// Whether `error` is a lasting fault of the folder that was listed, and
/// none of the provider or the sign-in.
fn is_of_the_folder(error: &ProviderError) -> bool {
    !matches!(
        error.kind,
        ProviderErrorKind::Authentication
            | ProviderErrorKind::CloudRootUnavailable
            | ProviderErrorKind::RateLimited { .. }
            | ProviderErrorKind::StoreUnavailable
            | ProviderErrorKind::Transient
    )
}

/// Whether a file under `root` syncs, by the rules of `options` and of the
/// ignore files under `local_root` on the way to it. It ends at the first
/// one, so for a folder of the user it reads a few names, and at the
/// latest after `most_entries`. A folder whose ignore file cannot be read
/// is held, and nothing in it counts. Nothing counts either where another
/// disk is mounted, on either side.
fn a_file_in(
    root: &Path,
    local_root: &Path,
    options: &EventPathFilterOptions,
    most_entries: usize,
) -> InTheFolder {
    let boundary = crate::volumes::VolumeBoundary::new(root);
    let volumes = boundary.look();
    let on_this_device = crate::volumes::VolumeBoundary::new(local_root);
    let on_this_device = on_this_device.look();
    let mut rules = RulesOnTheWay::new(local_root, options);
    let mut folders = VecDeque::from([(PathBuf::new(), Entered::default())]);
    let mut holds = InTheFolder::NothingSyncs;
    let mut entries = 0;
    while let Some((below, above)) = folders.pop_front() {
        let Some(entered) = rules.enter(&under(local_root, &below), above) else {
            holds = InTheFolder::NotAllRead;
            continue;
        };
        let Ok(listed) = std::fs::read_dir(under(root, &below)) else {
            holds = InTheFolder::NotAllRead;
            continue;
        };
        for entry in listed {
            entries += 1;
            if entries > most_entries {
                return InTheFolder::NotAllRead;
            }
            let Ok(entry) = entry else {
                holds = InTheFolder::NotAllRead;
                continue;
            };
            let name = entry.file_name();
            // A name that is no text, or that holds a backslash, does not
            // sync, and neither does a link.
            let (Some(name), Ok(kind)) = (name.to_str(), entry.file_type()) else {
                continue;
            };
            let below = below.join(name);
            let here = under(local_root, &below);
            if name.contains('\\')
                || !(kind.is_file() || kind.is_dir())
                || is_no_file_of_the_user(name)
                || !rules.let_sync(&here, kind.is_dir(), entered)
                || on_this_device.path_is_outside(&here)
            {
                continue;
            }
            if kind.is_file() {
                return InTheFolder::AFileSyncs;
            }
            if !entry
                .metadata()
                .is_ok_and(|metadata| volumes.entry_is_outside(&entry.path(), &metadata))
            {
                folders.push_back((below, entered));
            }
        }
    }
    holds
}

/// `below` under `root`; the root itself with no name below it.
fn under(root: &Path, below: &Path) -> PathBuf {
    if below.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(below)
    }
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
                    (".vapor-tmp-root-1", ""),
                    (".fseventsd/x", ""),
                    (".Trash-501/x", ""),
                    ("._.Trashes", ""),
                    ("._.vapor-root", ""),
                ],
                false,
            ),
        ] {
            let temp = tree(entries);
            let look =
                look_at_a_folder(temp.path(), temp.path(), &EventPathFilterOptions::default());
            let expected = match syncs {
                true => InTheFolder::AFileSyncs,
                false => InTheFolder::NothingSyncs,
            };
            assert_eq!(look.holds, expected, "{what}");
            assert!(look.folder.is_some(), "{what}");
            assert_eq!(look.for_a_yes() == Some(NOTHING_SYNCED), !syncs, "{what}");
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
        let look = |most| a_file_in(temp.path(), temp.path(), &options, most);
        assert_eq!(look(3), InTheFolder::NotAllRead);
        assert_eq!(look(4), InTheFolder::AFileSyncs);
    }

    /// An ignore file that cannot be read can hide every file, so the look
    /// does not count what is there. A local folder that is not there yet
    /// has no rule: a new profile that fills it from the cloud asks nothing.
    #[cfg(unix)]
    #[test]
    fn an_ignore_file_that_cannot_be_read_hides_its_folder() {
        use std::os::unix::fs::PermissionsExt;
        let cloud = tree(&[("a.txt", "")]);
        let local = tree(&[("home/.vaporignore", "*.txt\n")]);
        let options = EventPathFilterOptions::default();
        let look = |local: &Path| look_at_a_folder(cloud.path(), local, &options).holds;
        let home = local.path().join("home");
        assert_eq!(look(&home), InTheFolder::NothingSyncs);
        assert_eq!(look(&local.path().join("new")), InTheFolder::AFileSyncs);
        let set_mode = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("mode")
        };
        let rules = home.join(".vaporignore");
        set_mode(&rules, 0o000);
        if std::fs::read(&rules).is_ok() {
            // Permissions do not stop this user.
            return;
        }
        let part = look_at_a_folder(cloud.path(), &home, &options);
        assert_eq!(part.holds, InTheFolder::NotAllRead);
        assert_eq!(
            part.for_a_yes(),
            None,
            "it can hold files, so it is not empty"
        );
        set_mode(&rules, 0o644);
        std::fs::write(&rules, "").expect("no rule");
        // The second one can be entered and not listed, and the third one
        // listed and not entered: nobody knows if an ignore file is there.
        for mode in [0o000, 0o311, 0o444] {
            set_mode(&home, mode);
            let closed = look(&home);
            set_mode(&home, 0o755);
            assert_eq!(closed, InTheFolder::NotAllRead, "{mode:o}");
        }
        assert_eq!(look(&home), InTheFolder::AFileSyncs);
    }

    /// `/dev` is a volume of its own, so a profile on `/` syncs nothing in
    /// it, and a file at that place in the cloud does not count.
    #[cfg(unix)]
    #[test]
    fn a_place_where_this_device_has_another_disk_counts_for_no_file() {
        let cloud = tree(&[("dev/a.txt", "")]);
        let options = EventPathFilterOptions::default();
        let look = look_at_a_folder(cloud.path(), Path::new("/"), &options);
        assert_eq!(look.holds, InTheFolder::NothingSyncs);
        let local = tree(&[("dev/", "")]);
        let look = look_at_a_folder(cloud.path(), local.path(), &options);
        assert_eq!(look.holds, InTheFolder::AFileSyncs);
    }

    /// The daemon judges the cloud by the ignore files of the local folder:
    /// one in the cloud is a file like any other until it is downloaded.
    #[test]
    fn a_cloud_folder_is_judged_by_the_rules_of_the_local_one() {
        let hides_text = ".vaporignore\n*.txt\n";
        for (what, local, cloud, expected) in [
            (
                "a local rule hides the one file of the cloud",
                &[(".vaporignore", hides_text), ("notes.md", "")][..],
                &[("a.txt", "")][..],
                InTheFolder::NothingSyncs,
            ),
            (
                "a rule in a folder below hides it",
                &[("a/.vaporignore", hides_text)],
                &[("a/b/c.txt", "")],
                InTheFolder::NothingSyncs,
            ),
            (
                "a rule of the cloud hides nothing yet",
                &[],
                &[(".vaporignore", "*\n"), ("a.txt", "")],
                InTheFolder::AFileSyncs,
            ),
        ] {
            let (local, cloud) = (tree(local), tree(cloud));
            let options = EventPathFilterOptions::default();
            let look = look_at_a_folder(cloud.path(), local.path(), &options);
            assert_eq!(look.holds, expected, "{what}");
        }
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
        let first = look_at_a_folder(&root, &root, &options);
        std::fs::rename(&root, &away).expect("away");
        crate::root_identity::another_folder_at(&root);
        std::fs::write(root.join("a.txt"), b"a").expect("file");
        assert_ne!(
            look_at_a_folder(&root, &root, &options).folder,
            first.folder
        );
        std::fs::remove_dir_all(&root).expect("the other one goes");
        std::fs::rename(&away, &root).expect("back");
        std::fs::write(root.join("b.txt"), b"b").expect("a new file");
        assert_eq!(look_at_a_folder(&root, &root, &options), first);
    }
}
