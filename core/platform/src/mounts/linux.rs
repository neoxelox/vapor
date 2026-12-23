//! The mounts of a Linux host, from `/proc/self/mountinfo`: the mounts
//! of the mount namespace that this process is in.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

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

/// The mount point of each line: the fifth field. A line that is too
/// short to hold one is left out.
fn parse_mountinfo(text: &[u8]) -> Vec<PathBuf> {
    text.split(|byte| *byte == b'\n')
        .filter_map(|line| line.split(|byte| *byte == b' ').nth(4))
        .filter(|field| !field.is_empty())
        .map(|field| PathBuf::from(OsString::from_vec(unescape(field))))
        .collect()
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
