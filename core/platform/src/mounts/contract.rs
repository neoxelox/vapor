//! What every [`MountTable`] holds to. The fake and the native table
//! run this one body, each with a mount point it is known to hold.

use std::path::{Path, PathBuf};

use super::{MountTable, NameRule, holds_a_mount, mount_inside, mounts_inside};

/// `mount` is a mount point that `table` holds and that is not the
/// root of the filesystem, and the root of the filesystem is one too.
/// No mount is at or under the two paths that the body makes up from
/// `mount`: an entry inside it and a folder next to it.
pub(super) fn run_contract(table: &dyn MountTable, mount: &Path) {
    let points = table.mount_points().expect("the list of mounts is read");
    assert!(
        points.iter().all(|point| point.is_absolute()),
        "every mount point is an absolute path: {points:?}"
    );
    let filesystem_root = mount.ancestors().last().expect("a path has a root");
    for known in [mount, filesystem_root] {
        assert!(
            points.iter().any(|point| point == known),
            "{} is a mount point of {points:?}",
            known.display()
        );
    }
    // A second read: the mounts of a host change while a test runs,
    // so the two lists are not compared. The known mount is in both.
    assert!(
        table
            .mount_points()
            .expect("the list is read a second time")
            .iter()
            .any(|point| point == mount)
    );

    let above = mount.parent().expect("the mount is not the root");
    let inside = mount.join("vapor-no-such-entry-inside-it");
    let beside = sibling(mount);

    for names in [NameRule::Exact, NameRule::Folded] {
        // A folder that a mirror would remove as a whole.
        assert!(
            holds_a_mount(&points, mount, names),
            "a mount at the folder"
        );
        assert!(
            holds_a_mount(&points, above, names),
            "a mount below the folder"
        );
        assert!(
            !holds_a_mount(&points, &inside, names),
            "a mount above the folder"
        );
        assert!(
            !holds_a_mount(&points, &beside, names),
            "a mount beside the folder"
        );

        // A path of a sync folder at `above`.
        assert_eq!(mount_inside(&points, above, mount, names), Some(mount));
        assert_eq!(mount_inside(&points, above, &inside, names), Some(mount));
        assert_eq!(mount_inside(&points, above, &beside, names), None);
        assert_eq!(mount_inside(&points, above, above, names), None);
        assert!(
            mounts_inside(&points, above, names)
                .iter()
                .any(|point| point == mount)
        );
        // The mount that the sync folder is on is not a mount inside it.
        assert_eq!(mount_inside(&points, mount, &inside, names), None);
        assert_eq!(mount_inside(&points, mount, mount, names), None);
        assert!(
            !mounts_inside(&points, mount, names)
                .iter()
                .any(|point| point == mount || point == filesystem_root)
        );
        assert_eq!(
            mounts_inside(&points, &beside, names),
            Vec::<PathBuf>::new()
        );
    }
}

fn sibling(mount: &Path) -> PathBuf {
    let mut name = mount
        .file_name()
        .expect("the mount has a name")
        .to_os_string();
    name.push("-no-such-folder-beside-it");
    mount.with_file_name(name)
}
