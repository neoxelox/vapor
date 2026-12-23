//! The mounts of the host: the folders that a volume is mounted at.
//!
//! A disk that is mounted at a folder inside a sync folder does not
//! sync. Whether a folder holds such a disk, and whether a path is on
//! one, are questions about the whole tree under the folder. The list
//! of the mounts answers both in one call to the OS, with no folder
//! read and no file opened, so the answer is safe on a thread that
//! must not wait for a disk.
//!
//! macOS asks `getfsstat` (`macos.rs`) and Linux reads
//! `/proc/self/mountinfo` (`linux.rs`). Windows is not a shipping
//! surface yet and reports no mount (`windows.rs`).

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::NativeMountTable;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::NativeMountTable;
#[cfg(target_os = "linux")]
pub(crate) use linux::{MOUNTINFO, disks_inside};

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod windows;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub use windows::NativeMountTable;

#[cfg(test)]
mod contract;

pub trait MountTable: Send + Sync {
    /// The folders that a volume is mounted at, at this moment, as
    /// absolute paths in the spelling the OS holds. The caller asks
    /// again when it wants the mounts of now: a disk comes and goes
    /// while the daemon runs. An error means that the list could not
    /// be read, never that the host has no mount.
    fn mount_points(&self) -> io::Result<Vec<PathBuf>>;

    /// Whether every place where one volume ends and another begins is
    /// a mount point of this list. Where it is not (a btrfs subvolume
    /// on Linux sits in a folder with no mount of its own), a folder
    /// with no mount point in it can still hold another volume, and
    /// only a look at the device of each folder under it finds that.
    fn covers_every_volume(&self) -> bool;
}

/// How two spellings of a name are compared on the volume of a path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NameRule {
    /// The volume keeps `Disk` and `disk` apart.
    Exact,
    /// The volume folds names: `Disk` and `disk` are one folder.
    Folded,
}

impl NameRule {
    /// Whether `path` is `prefix` or a path under it, component by
    /// component.
    pub fn starts_with(self, path: &Path, prefix: &Path) -> bool {
        let path = in_one_spelling(path);
        let prefix = in_one_spelling(prefix);
        match self {
            Self::Exact => path.starts_with(&prefix),
            Self::Folded => {
                let mut names = path.components();
                prefix
                    .components()
                    .all(|wanted| names.next().is_some_and(|found| same_folded(found, wanted)))
            }
        }
    }

    /// Whether `a` and `b` are spellings of one path.
    pub fn same(self, a: &Path, b: &Path) -> bool {
        self.starts_with(a, b) && self.starts_with(b, a)
    }
}

/// The data volume of a Mac has two spellings for one folder:
/// `/Users/sam` and `/System/Volumes/Data/Users/sam`. The mounts of
/// the host carry the short one, whatever spelling the mount was made
/// with, and a canonical path keeps the one it was asked with. Every
/// path is compared in the short one.
#[cfg(target_os = "macos")]
fn in_one_spelling(path: &Path) -> std::borrow::Cow<'_, Path> {
    match path.strip_prefix("/System/Volumes/Data") {
        Ok(below) if below.components().next().is_some() => {
            std::borrow::Cow::Owned(Path::new("/").join(below))
        }
        _ => std::borrow::Cow::Borrowed(path),
    }
}

#[cfg(not(target_os = "macos"))]
fn in_one_spelling(path: &Path) -> std::borrow::Cow<'_, Path> {
    std::borrow::Cow::Borrowed(path)
}

fn same_folded(a: Component<'_>, b: Component<'_>) -> bool {
    a == b
        || match (a.as_os_str().to_str(), b.as_os_str().to_str()) {
            (Some(a), Some(b)) => {
                vapor_shared::paths::fold_name(a) == vapor_shared::paths::fold_name(b)
            }
            _ => false,
        }
}

/// Whether one of `mount_points` is `folder` or a folder inside it, at
/// any depth. `folder` is an absolute path with no link on the way
/// (`vapor_shared::paths::canonicalize`), as a mount point is, and
/// `names` is the rule of its volume.
pub fn holds_a_mount(mount_points: &[PathBuf], folder: &Path, names: NameRule) -> bool {
    mount_points
        .iter()
        .any(|point| names.starts_with(point, folder))
}

/// The mount point inside `root` that `path` is at or under: the one
/// nearest to `root` when a disk is mounted inside another. The mount
/// that `root` itself is on, and every mount above it, is not inside
/// `root` and does not count. Both paths are absolute with no link on
/// the way, and `names` is the rule of the volume of `root`.
pub fn mount_inside<'a>(
    mount_points: &'a [PathBuf],
    root: &Path,
    path: &Path,
    names: NameRule,
) -> Option<&'a Path> {
    mount_points
        .iter()
        .map(PathBuf::as_path)
        .filter(|point| is_inside(point, root, names) && names.starts_with(path, point))
        .min_by_key(|point| in_one_spelling(point).components().count())
}

/// The mount points that are inside `root`, in the order of the list.
pub fn mounts_inside(mount_points: &[PathBuf], root: &Path, names: NameRule) -> Vec<PathBuf> {
    mount_points
        .iter()
        .filter(|point| is_inside(point, root, names))
        .cloned()
        .collect()
}

/// The folders inside `root` whose volume left between two readings of
/// the mounts: what is at the path now is on the volume of `root`. A
/// folder that is still at or under a mount inside `root` is none of
/// them (the upper one of two mounts at one folder left, or a disk
/// inside a disk), and of a disk that left with another one in it, only
/// the outer mount point is named.
pub fn mounts_that_left(
    before: &[PathBuf],
    now: &[PathBuf],
    root: &Path,
    names: NameRule,
) -> Vec<PathBuf> {
    let mut left: Vec<PathBuf> = Vec::new();
    for point in mounts_inside(before, root, names) {
        if mount_inside(now, root, &point, names).is_some()
            || left.iter().any(|outer| names.starts_with(&point, outer))
        {
            continue;
        }
        left.retain(|inner| !names.starts_with(inner, &point));
        left.push(point);
    }
    left
}

/// The path of the mount point `point` under `root`: the names that
/// follow those of `root`, as `point` spells them. `None` for a point
/// that is not inside `root`. The two can spell the names they share
/// in two ways, by `names` and on the data volume of a Mac.
pub fn path_under(point: &Path, root: &Path, names: NameRule) -> Option<PathBuf> {
    if !is_inside(point, root, names) {
        return None;
    }
    let depth = in_one_spelling(root).components().count();
    Some(in_one_spelling(point).components().skip(depth).collect())
}

fn is_inside(point: &Path, root: &Path, names: NameRule) -> bool {
    names.starts_with(point, root) && !names.same(point, root)
}

/// A list of mounts that a test sets.
#[derive(Debug, Default)]
pub struct InMemoryMountTable {
    points: Mutex<Vec<PathBuf>>,
    unreadable: Mutex<bool>,
    misses_volumes: Mutex<bool>,
}

impl InMemoryMountTable {
    pub fn new(points: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            points: Mutex::new(points.into_iter().collect()),
            unreadable: Mutex::new(false),
            misses_volumes: Mutex::new(false),
        }
    }

    /// A volume is mounted at `point`.
    pub fn mount(&self, point: impl Into<PathBuf>) {
        let point = point.into();
        let mut points = self.lock_points();
        if !points.contains(&point) {
            points.push(point);
        }
    }

    /// The volume at `point` leaves.
    pub fn unmount(&self, point: &Path) {
        self.lock_points().retain(|known| known != point);
    }

    /// From now on the list cannot be read, or can be read again.
    pub fn set_unreadable(&self, unreadable: bool) {
        *self
            .unreadable
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = unreadable;
    }

    /// From now on the list stands for a host where a volume can sit
    /// in a folder with no mount point of its own.
    pub fn set_misses_volumes(&self, misses: bool) {
        *self
            .misses_volumes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = misses;
    }

    fn lock_points(&self) -> std::sync::MutexGuard<'_, Vec<PathBuf>> {
        self.points
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl MountTable for InMemoryMountTable {
    fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
        if *self
            .unreadable
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
        {
            return Err(io::Error::other("the list of mounts cannot be read"));
        }
        Ok(self.lock_points().clone())
    }

    fn covers_every_volume(&self) -> bool {
        !*self
            .misses_volumes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_in_memory_table_satisfies_the_contract() {
        // A path that is absolute on every OS: a path with no drive is
        // not one on Windows.
        let mount = std::env::temp_dir()
            .join("sync")
            .join("photos")
            .join("disk");
        let filesystem_root = mount
            .ancestors()
            .last()
            .expect("a path has a root")
            .to_path_buf();
        let table = InMemoryMountTable::new([filesystem_root, mount.clone()]);
        contract::run_contract(&table, &mount);
    }

    /// `/dev` is a mount of its own on macOS and on Linux, on a
    /// developer machine and on a CI runner.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_native_table_satisfies_the_contract() {
        contract::run_contract(&NativeMountTable::for_current_host(), Path::new("/dev"));
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    #[test]
    fn the_stub_reports_no_mount() {
        let points = NativeMountTable::for_current_host()
            .mount_points()
            .expect("the stub answers");
        assert!(points.is_empty(), "{points:?}");
    }

    #[test]
    fn a_folder_with_the_start_of_a_mount_name_holds_no_mount() {
        let points = vec![PathBuf::from("/sync/disk-two")];
        for names in [NameRule::Exact, NameRule::Folded] {
            assert!(!holds_a_mount(&points, Path::new("/sync/disk"), names));
            assert!(holds_a_mount(&points, Path::new("/sync"), names));
            assert!(
                mount_inside(
                    &points,
                    Path::new("/sync"),
                    Path::new("/sync/disk-two-more"),
                    names
                )
                .is_none()
            );
        }
    }

    #[test]
    fn a_disk_inside_a_disk_answers_with_the_outer_mount() {
        let points = vec![
            PathBuf::from("/"),
            PathBuf::from("/cloud/outer/inner"),
            PathBuf::from("/cloud/outer"),
        ];
        assert_eq!(
            mount_inside(
                &points,
                Path::new("/cloud"),
                Path::new("/cloud/outer/inner/file.txt"),
                NameRule::Exact
            ),
            Some(Path::new("/cloud/outer"))
        );
    }

    #[test]
    fn a_disk_that_left_is_named_by_its_outer_folder_and_only_when_nothing_covers_it() {
        let root = Path::new("/sync");
        let paths = |paths: &[&str]| -> Vec<PathBuf> { paths.iter().map(PathBuf::from).collect() };
        let left = |before: &[&str], now: &[&str]| {
            mounts_that_left(&paths(before), &paths(now), root, NameRule::Exact)
        };
        // A disk that stays, one that comes, and one of another folder.
        assert_eq!(left(&["/", "/sync/a"], &["/", "/sync/a"]), paths(&[]));
        assert_eq!(left(&["/"], &["/", "/sync/a"]), paths(&[]));
        assert_eq!(left(&["/", "/other/a"], &["/"]), paths(&[]));
        // The root and what is above it are no disk inside it.
        assert_eq!(left(&["/", "/sync"], &["/"]), paths(&[]));

        assert_eq!(
            left(&["/", "/sync/a", "/sync/b"], &["/", "/sync/b"]),
            paths(&["/sync/a"])
        );
        // A disk with another one in it, in both orders of the list.
        for before in [
            ["/sync/a", "/sync/a/deep/inner"],
            ["/sync/a/deep/inner", "/sync/a"],
        ] {
            assert_eq!(left(&before, &[]), paths(&["/sync/a"]), "{before:?}");
            assert_eq!(
                left(&before, &["/sync/a"]),
                paths(&[]),
                "the outer disk still covers the folder"
            );
        }
        // Two mounts at one folder: the folder is free when both left.
        assert_eq!(left(&["/sync/a", "/sync/a"], &["/sync/a"]), paths(&[]));
        assert_eq!(left(&["/sync/a", "/sync/a"], &[]), paths(&["/sync/a"]));
    }

    /// A wrong "no" lets a mirror remove a folder with a disk in it.
    /// On a volume that folds names, the OS can hold the mount point
    /// under another spelling than the one a path was asked with.
    #[test]
    fn a_volume_that_folds_names_finds_a_mount_under_another_spelling() {
        let points = vec![PathBuf::from("/Sync/Photos/D\u{e9}j\u{e0} Vu")];
        let asked = Path::new("/sync/photos");
        let decomposed = Path::new("/sync/PHOTOS/De\u{301}ja\u{300} vu/file.txt");
        assert!(holds_a_mount(&points, asked, NameRule::Folded));
        assert!(!holds_a_mount(&points, asked, NameRule::Exact));
        assert_eq!(
            mount_inside(&points, Path::new("/SYNC"), decomposed, NameRule::Folded),
            Some(points[0].as_path())
        );
        assert_eq!(
            mount_inside(&points, Path::new("/SYNC"), decomposed, NameRule::Exact),
            None
        );
        // The same folder under two spellings is not a mount inside
        // itself.
        assert_eq!(
            mount_inside(
                &points,
                Path::new("/sync/photos/d\u{e9}j\u{e0} vu"),
                decomposed,
                NameRule::Folded
            ),
            None
        );
        assert_eq!(
            path_under(&points[0], Path::new("/SYNC"), NameRule::Folded),
            Some(PathBuf::from("Photos/D\u{e9}j\u{e0} Vu"))
        );
        assert_eq!(
            path_under(&points[0], Path::new("/SYNC"), NameRule::Exact),
            None
        );
        assert_eq!(
            path_under(&points[0], &points[0], NameRule::Folded),
            None,
            "the root is not under itself"
        );
    }

    /// A mount made through either spelling of a folder of the data
    /// volume is listed under the short one. A folder that is asked
    /// for in the long one holds it all the same.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_two_spellings_of_the_data_volume_are_one_folder() {
        let points = vec![
            PathBuf::from("/"),
            PathBuf::from("/System/Volumes/Data"),
            PathBuf::from("/Users/sam/Sync/dir/disk"),
        ];
        let long = Path::new("/System/Volumes/Data/Users/sam/Sync");
        for names in [NameRule::Exact, NameRule::Folded] {
            assert!(holds_a_mount(&points, &long.join("dir"), names));
            assert!(!holds_a_mount(&points, &long.join("other"), names));
            assert_eq!(
                mount_inside(&points, long, &long.join("dir/disk/file.txt"), names),
                Some(points[2].as_path())
            );
            assert_eq!(mounts_inside(&points, long, names), vec![points[2].clone()]);
            // The mount of the data volume itself is above every
            // folder on it, in both spellings.
            assert_eq!(
                mount_inside(&points, Path::new("/Users/sam/Sync"), long, names),
                None
            );
            assert_eq!(
                path_under(&points[2], long, names),
                Some(PathBuf::from("dir/disk"))
            );
        }
    }

    #[test]
    fn a_table_that_cannot_be_read_says_so() {
        let table = InMemoryMountTable::new([PathBuf::from("/disk")]);
        table.set_unreadable(true);
        assert!(table.mount_points().is_err());
        table.set_unreadable(false);
        table.unmount(Path::new("/disk"));
        assert_eq!(
            table.mount_points().expect("readable"),
            Vec::<PathBuf>::new()
        );
        table.mount("/disk");
        table.mount("/disk");
        assert_eq!(
            table.mount_points().expect("readable"),
            vec![PathBuf::from("/disk")]
        );
    }
}
