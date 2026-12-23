//! The mounts of a Linux host, from `/proc/self/mountinfo`: the mounts
//! of the mount namespace that this process is in.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use super::MountTable;

/// The kernel also marks an open file of it when a mount comes or
/// leaves, which the watcher waits for.
pub(crate) const MOUNTINFO: &str = "/proc/self/mountinfo";

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeMountTable;

impl NativeMountTable {
    pub fn for_current_host() -> Self {
        Self
    }
}

impl MountTable for NativeMountTable {
    fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
        // A file of the kernel: the read touches no disk.
        Ok(parse_mountinfo(&std::fs::read(MOUNTINFO)?))
    }

    /// A btrfs subvolume has a device of its own, and it is in this
    /// list only when it is mounted on its own.
    fn covers_every_volume(&self) -> bool {
        false
    }
}

/// The mount points inside `root` of another disk than the one `root` is
/// on. A folder of the same disk that is mounted a second time (a bind
/// mount) is none. The numbers of the list tell them apart, so nothing
/// waits for a network disk whose server is away.
pub(crate) fn disks_inside(root: &Path) -> io::Result<Vec<PathBuf>> {
    Ok(parse_disks_inside(&std::fs::read(MOUNTINFO)?, root))
}

fn parse_disks_inside(text: &[u8], root: &Path) -> Vec<PathBuf> {
    // Of two mounts at one point the later line is the upper one, and
    // `max_by_key` gives the last of equals.
    let own = mounts(text)
        .filter(|(_, point)| root.starts_with(point))
        .max_by_key(|(_, point)| point.components().count())
        .map(|(device, _)| device);
    mounts(text)
        .filter(|(device, point)| point.starts_with(root) && point != root && Some(*device) != own)
        .map(|(_, point)| point)
        .collect()
}

fn parse_mountinfo(text: &[u8]) -> Vec<PathBuf> {
    mounts(text).map(|(_, point)| point).collect()
}

/// The device (`8:2`) and the mount point of each line: the third and the
/// fifth field. A line that is too short to hold them is left out.
fn mounts(text: &[u8]) -> impl Iterator<Item = (&[u8], PathBuf)> {
    text.split(|byte| *byte == b'\n').filter_map(|line| {
        let mut fields = line.split(|byte| *byte == b' ');
        let device = fields.nth(2)?;
        let point = fields.nth(1).filter(|point| !point.is_empty())?;
        Some((device, PathBuf::from(OsString::from_vec(unescape(point)))))
    })
}

/// The kernel writes a space, a tab, a newline, and a backslash in a
/// path as a backslash and three octal digits.
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut index = 0;
    while index < field.len() {
        let octal = field.get(index + 1..index + 4).filter(|digits| {
            field[index] == b'\\' && digits.iter().all(|digit| (b'0'..=b'7').contains(digit))
        });
        match octal {
            Some(digits) => {
                let value = digits
                    .iter()
                    .fold(0u32, |value, digit| value * 8 + u32::from(digit - b'0'));
                out.push(value as u8);
                index += 4;
            }
            None => {
                out.push(field[index]);
                index += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_disks_inside_a_root_are_the_mounts_of_another_device() {
        let text = b"\
36 28 8:2 / / rw shared:1 - ext4 /dev/sda2 rw
40 36 8:17 / /home/sam rw - ext4 /dev/sdb1 rw
41 40 0:50 / /home/sam/sync/remote\\040disk rw - nfs4 server:/ rw
42 40 8:17 /home/other /home/sam/sync/bound rw - ext4 /dev/sdb1 rw
43 41 8:33 / /home/sam/sync/remote\\040disk/inner rw - ext4 /dev/sdc1 rw
44 36 8:49 / /home/sam/sync-two rw - ext4 /dev/sdd1 rw
45 40 8:65 / /home/sam/full rw - ext4 /dev/sde1 rw
46 45 8:81 / /home/sam/full rw - ext4 /dev/sdf1 rw
47 46 8:65 / /home/sam/full/lower rw - ext4 /dev/sde1 rw
";
        assert_eq!(
            parse_disks_inside(text, Path::new("/home/sam/sync")),
            vec![
                PathBuf::from("/home/sam/sync/remote disk"),
                PathBuf::from("/home/sam/sync/remote disk/inner"),
            ]
        );
        // The root is on the upper one of two disks at its path.
        assert_eq!(
            parse_disks_inside(text, Path::new("/home/sam/full")),
            vec![PathBuf::from("/home/sam/full/lower")]
        );
    }

    #[test]
    fn the_mount_point_is_the_fifth_field_with_its_escapes_undone() {
        let text = b"\
22 28 0:21 / /proc rw,nosuid shared:5 - proc proc rw
36 28 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
97 36 8:17 / /mnt/my\\040disk rw - ext4 /dev/sdb1 rw
98 36 8:18 /sub /home/sam/back\\134slash rw - btrfs /dev/sdc1 rw,subvol=/sub
short line
";
        assert_eq!(
            parse_mountinfo(text),
            vec![
                PathBuf::from("/proc"),
                PathBuf::from("/"),
                PathBuf::from("/mnt/my disk"),
                PathBuf::from("/home/sam/back\\slash"),
            ]
        );
    }
}
