//! The open files and the mapped files of each process of a Linux host,
//! from `/proc`.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::{Hold, OpenFiles};

/// How many times a pass looks for processes that started during it.
const LOOKS_FOR_NEW_PROCESSES: usize = 3;

/// The file systems that keep the number of a file on the disk, or in
/// memory for as long as the file lives: ext2 to ext4, XFS, Btrfs, F2FS,
/// tmpfs, ZFS, and overlayfs.
const SURE_FILE_SYSTEMS: [u32; 7] = [
    0x0000_ef53,
    0x5846_5342,
    0x9123_683e,
    0xf2f5_2010,
    0x0102_1994,
    0x2fc1_2fc1,
    0x794c_7630,
];

/// The device number and the inode of a file.
type FileKey = (u64, u64);

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeOpenFiles;

impl OpenFiles for NativeOpenFiles {
    fn holds(&self, files: &[&Path]) -> Vec<Hold> {
        let mut answers = vec![Hold::Unknown; files.len()];
        let mut wanted: HashMap<FileKey, Vec<usize>> = HashMap::new();
        for (index, path) in files.iter().enumerate() {
            match key_of(path) {
                Ok(key) => wanted.entry(key).or_default().push(index),
                Err(answer) => answers[index] = answer,
            }
        }
        if wanted.is_empty() {
            return answers;
        }
        let Some(holders) = holders_of(&wanted) else {
            return answers;
        };
        for (key, places) in wanted {
            let hold = holders
                .get(&key)
                .map_or(Hold::Nobody, |program| Hold::Program(program.clone()));
            for place in places {
                answers[place] = hold.clone();
            }
        }
        answers
    }
}

/// The answer instead of the key, with no file at `path` and on a file
/// system whose numbers do not name a file for sure (exFAT, FAT32, a
/// share).
fn key_of(path: &Path) -> Result<FileKey, Hold> {
    match path.symlink_metadata() {
        Ok(metadata) if !metadata.is_file() => Err(Hold::Unknown),
        Ok(_) if !numbers_are_sure(path) => Err(Hold::CannotAsk),
        Ok(metadata) => Ok((metadata.dev(), metadata.ino())),
        Err(_) => Err(Hold::Unknown),
    }
}

#[allow(unsafe_code)]
fn numbers_are_sure(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut stats = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `path` is a NUL-terminated C string that lives for the call,
    // and `stats` has room for one `statfs`, which the call fills when it
    // returns 0.
    if unsafe { libc::statfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: the call returned 0, so it wrote the whole struct.
    let stats = unsafe { stats.assume_init() };
    SURE_FILE_SYSTEMS.contains(&(stats.f_type as u32))
}

/// The program of one process for each wanted file that some process can
/// write into. `None` when `/proc` cannot be read.
fn holders_of(wanted: &HashMap<FileKey, Vec<usize>>) -> Option<HashMap<FileKey, Option<String>>> {
    let mut holders = HashMap::new();
    let mut asked = HashSet::new();
    // A process can start another one, which has its files, and end before
    // the pass comes to it.
    for _ in 0..LOOKS_FOR_NEW_PROCESSES {
        let new: Vec<_> = processes()?
            .into_iter()
            .filter(|process| asked.insert(*process))
            .collect();
        if new.is_empty() {
            break;
        }
        for process in new {
            let folder = Path::new("/proc").join(process.to_string());
            let mut note = |key: FileKey| {
                holders
                    .entry(key)
                    .or_insert_with(|| name_of_the_program(&folder));
            };
            files_open_to_write(&folder, wanted, &mut note);
            files_mapped_to_write(&folder, wanted, &mut note);
        }
    }
    Some(holders)
}

fn processes() -> Option<Vec<u32>> {
    Some(
        fs::read_dir("/proc")
            .ok()?
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .collect(),
    )
}

/// Tells `note` each wanted file that the process has open to write. A
/// process of another user gives no answer, and one that ended has none.
fn files_open_to_write(
    process: &Path,
    wanted: &HashMap<FileKey, Vec<usize>>,
    note: &mut dyn FnMut(FileKey),
) {
    let Ok(handles) = fs::read_dir(process.join("fd")) else {
        return;
    };
    for handle in handles.flatten() {
        // The link of a handle leads to its file, whatever its name is.
        let Ok(metadata) = fs::metadata(handle.path()) else {
            continue;
        };
        let key = (metadata.dev(), metadata.ino());
        if !wanted.contains_key(&key) {
            continue;
        }
        let flags = fs::read_to_string(process.join("fdinfo").join(handle.file_name()));
        if flags.map_or(true, |text| is_open_to_write(&text)) {
            note(key);
        }
    }
}

/// Whether the text of `/proc/<pid>/fdinfo/<handle>` is of a handle that is
/// open to write. A text with no flags counts as one.
fn is_open_to_write(text: &str) -> bool {
    text.lines()
        .find_map(|line| line.strip_prefix("flags:"))
        .and_then(|flags| i32::from_str_radix(flags.trim(), 8).ok())
        .is_none_or(|flags| flags & libc::O_ACCMODE != libc::O_RDONLY)
}

/// Tells `note` each wanted file that the process has in a shared mapping.
/// The list does not say whether the handle of the mapping was open to
/// write, so one that only reads counts too. The device number in it is
/// another one than the files have on Btrfs, so the inode alone decides.
fn files_mapped_to_write(
    process: &Path,
    wanted: &HashMap<FileKey, Vec<usize>>,
    note: &mut dyn FnMut(FileKey),
) {
    let Ok(list) = fs::read(process.join("maps")) else {
        return;
    };
    for line in String::from_utf8_lossy(&list).lines() {
        let Some(inode) = inode_of_a_shared_mapping(line) else {
            continue;
        };
        for key in wanted.keys().filter(|key| key.1 == inode) {
            note(*key);
        }
    }
}

/// A line is `address perms offset device inode path`.
fn inode_of_a_shared_mapping(line: &str) -> Option<u64> {
    let mut words = line.split_ascii_whitespace();
    let permissions = words.nth(1)?;
    let inode = words.nth(2)?.parse().ok()?;
    (permissions.ends_with('s') && inode != 0).then_some(inode)
}

fn name_of_the_program(process: &Path) -> Option<String> {
    let name = fs::read(process.join("comm")).ok()?;
    let name = String::from_utf8_lossy(&name).trim().to_string();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flags_of_a_handle_say_whether_it_can_write() {
        for (flags, writes) in [
            ("0100000", false),
            ("0100001", true),
            ("0100002", true),
            ("02102001", true),
        ] {
            let text = format!("pos:\t0\nflags:\t{flags}\nmnt_id:\t30\n");
            assert_eq!(is_open_to_write(&text), writes, "{flags}");
        }
        assert!(is_open_to_write("pos:\t0\n"), "no flags");
    }

    #[test]
    fn a_line_of_a_shared_mapping_gives_its_inode() {
        for (line, inode) in [
            (
                "7f0000000000-7f0000010000 rw-s 00000000 08:01 131090    /home/ana/a file.db",
                Some(131_090),
            ),
            (
                "7f0000000000-7f0000010000 r--s 00000000 08:01 7 /home/ana/b",
                Some(7),
            ),
            (
                "7f0000000000-7f0000010000 rw-p 00000000 08:01 131090 /home/ana/a",
                None,
            ),
            (
                "7ffd00000000-7ffd00021000 rw-p 00000000 00:00 0 [stack]",
                None,
            ),
            (
                "7f0000000000-7f0000010000 rw-s 00000000 00:01 0 /dev/zero",
                None,
            ),
            ("", None),
        ] {
            assert_eq!(inode_of_a_shared_mapping(line), inode, "{line}");
        }
    }
}
