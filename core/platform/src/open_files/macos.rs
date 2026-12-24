//! The open files and the mapped files of each process of a Mac, from
//! `libproc`.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::mem::{MaybeUninit, size_of};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use super::{Hold, OpenFiles};

/// `PROC_PIDFDVNODEINFO`: the file behind a handle.
const FILE_OF_A_HANDLE: libc::c_int = 1;
/// `PROC_PIDREGIONINFO`: one region of the memory of a process.
const REGION: libc::c_int = 7;
/// `PROC_PIDREGIONPATHINFO`: a region with the file that is mapped there.
const REGION_WITH_FILE: libc::c_int = 8;
/// `PROC_PIDREGIONPATHINFO2`: the next region that has a file. The public
/// header does not name it. A pass that asks for each region takes about
/// 25 times as long, so that one is the way out for a system without it.
const NEXT_REGION_WITH_FILE: libc::c_int = 22;
/// `FWRITE` of `fcntl.h`: the handle is open to write.
const OPEN_TO_WRITE: u32 = 2;
/// `SM_COW`: a write into the region stays in the memory of the process.
const COPY_ON_WRITE: u32 = 1;
/// How many times a pass looks for processes that started during it.
const LOOKS_FOR_NEW_PROCESSES: usize = 3;

/// `struct proc_fileinfo`.
#[repr(C)]
struct FileInfo {
    open_flags: u32,
    status: u32,
    offset: i64,
    kind: i32,
    guard_flags: u32,
}

/// `struct vnode_fdinfo`.
#[repr(C)]
struct HandleInfo {
    file: FileInfo,
    vnode: libc::vnode_info,
}

/// `struct proc_regioninfo`.
#[repr(C)]
struct RegionInfo {
    protection: u32,
    max_protection: u32,
    inheritance: u32,
    flags: u32,
    offset: u64,
    behavior: u32,
    user_wired_count: u32,
    user_tag: u32,
    pages_resident: u32,
    pages_shared_now_private: u32,
    pages_swapped_out: u32,
    pages_dirtied: u32,
    ref_count: u32,
    shadow_depth: u32,
    share_mode: u32,
    private_pages_resident: u32,
    shared_pages_resident: u32,
    object_id: u32,
    depth: u32,
    address: u64,
    size: u64,
}

/// `struct proc_regionwithpathinfo`.
#[repr(C)]
struct RegionWithFile {
    region: RegionInfo,
    file: libc::vnode_info_path,
}

/// The device number and the inode of a file.
type FileKey = (u32, u64);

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
            let hold = holders.get(&key).map_or(Hold::Nobody, |process| {
                Hold::Program(name_of_the_program(*process))
            });
            for place in places {
                answers[place] = hold.clone();
            }
        }
        answers
    }
}

/// The answer instead of the key, with no file at `path` and on a volume
/// whose numbers do not name a file for sure.
fn key_of(path: &Path) -> Result<FileKey, Hold> {
    match path.symlink_metadata() {
        Ok(metadata) if !metadata.is_file() => Err(Hold::Unknown),
        Ok(_) if !numbers_are_sure(path) => Err(Hold::CannotAsk),
        Ok(metadata) => Ok((metadata.dev() as u32, metadata.ino())),
        Err(_) => Err(Hold::Unknown),
    }
}

/// A volume on a disk of this Mac gives one number for a file, for as long
/// as a program has it, also after a rename. exFAT and FAT32 keep none on
/// the disk, and the system gives the same one here and there all the same.
/// A share has the numbers of its server.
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
    let kind: Vec<u8> = stats
        .f_fstypename
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| *byte as u8)
        .collect();
    matches!(&kind[..], b"apfs" | b"hfs" | b"exfat" | b"msdos")
}

/// One process for each wanted file that some process can write into.
/// `None` when the system does not list the processes.
fn holders_of(wanted: &HashMap<FileKey, Vec<usize>>) -> Option<HashMap<FileKey, libc::pid_t>> {
    let mut holders = HashMap::new();
    let mut asked = HashSet::new();
    let region_flavor = match region_at::<RegionWithFile>(this_process(), NEXT_REGION_WITH_FILE, 0)
    {
        Some(_) => NEXT_REGION_WITH_FILE,
        None => REGION_WITH_FILE,
    };
    // A process can start another one, which has its files, and end before
    // the pass comes to it.
    for _ in 0..LOOKS_FOR_NEW_PROCESSES {
        let new: Vec<_> = processes()?
            .into_iter()
            .filter(|process| *process > 0 && asked.insert(*process))
            .collect();
        if new.is_empty() {
            break;
        }
        for process in new {
            let mut note = |key: FileKey| {
                if wanted.contains_key(&key) {
                    holders.entry(key).or_insert(process);
                }
            };
            files_open_to_write(process, &mut note);
            files_mapped_to_write(
                process,
                region_flavor,
                &mut |key| wanted.contains_key(&key),
                &mut note,
            );
        }
    }
    Some(holders)
}

fn this_process() -> libc::pid_t {
    std::process::id() as libc::pid_t
}

#[allow(unsafe_code)]
fn processes() -> Option<Vec<libc::pid_t>> {
    let mut list: Vec<libc::pid_t> = Vec::new();
    let mut room = 1_024;
    loop {
        list.resize(room, 0);
        let bytes = libc::c_int::try_from(room * size_of::<libc::pid_t>()).ok()?;
        // SAFETY: the buffer is `bytes` bytes long, and the call writes at
        // most that many.
        let count = unsafe { libc::proc_listallpids(list.as_mut_ptr().cast(), bytes) };
        let count = usize::try_from(count).ok().filter(|count| *count > 0)?;
        if count < room {
            list.truncate(count);
            return Some(list);
        }
        room *= 2;
    }
}

/// Tells `note` each file that `process` has open to write. A process of
/// another user gives no answer, and one that ended has none.
#[allow(unsafe_code)]
fn files_open_to_write(process: libc::pid_t, note: &mut dyn FnMut(FileKey)) {
    let entry = size_of::<libc::proc_fdinfo>();
    let mut handles: Vec<libc::proc_fdinfo> = Vec::new();
    let mut room = 256;
    loop {
        handles.resize(
            room,
            libc::proc_fdinfo {
                proc_fd: 0,
                proc_fdtype: 0,
            },
        );
        let Ok(bytes) = libc::c_int::try_from(room * entry) else {
            return;
        };
        // SAFETY: the buffer is `bytes` bytes long, and the call writes at
        // most that many.
        let written = unsafe {
            libc::proc_pidinfo(
                process,
                libc::PROC_PIDLISTFDS,
                0,
                handles.as_mut_ptr().cast(),
                bytes,
            )
        };
        let count = usize::try_from(written).unwrap_or(0) / entry;
        if count < room {
            handles.truncate(count);
            break;
        }
        room *= 2;
    }
    for handle in &handles {
        if handle.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
            continue;
        }
        let mut info = MaybeUninit::<HandleInfo>::uninit();
        let size = size_of::<HandleInfo>() as libc::c_int;
        // SAFETY: the buffer is exactly `size` bytes of the struct that
        // the system names for this question, and the call writes at most
        // that many.
        let written = unsafe {
            libc::proc_pidfdinfo(
                process,
                handle.proc_fd,
                FILE_OF_A_HANDLE,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if written != size {
            continue;
        }
        // SAFETY: the kernel filled the whole struct.
        let info = unsafe { info.assume_init() };
        if info.file.open_flags & OPEN_TO_WRITE != 0 {
            note(key_of_vnode(&info.vnode));
        }
    }
}

/// Tells `note` each wanted file that `process` has mapped so that a write
/// reaches it, also when the pages can only be read right now.
fn files_mapped_to_write(
    process: libc::pid_t,
    flavor: libc::c_int,
    is_wanted: &mut dyn FnMut(FileKey) -> bool,
    note: &mut dyn FnMut(FileKey),
) {
    let mut from = 0;
    while let Some(found) = region_at::<RegionWithFile>(process, flavor, from) {
        let key = key_of_vnode(&found.file.vip_vi);
        let region = &found.region;
        if key.1 != 0
            && region.max_protection & libc::VM_PROT_WRITE as u32 != 0
            && is_wanted(key)
            && region_at::<RegionInfo>(process, REGION, region.address)
                .is_none_or(|region| region.share_mode != COPY_ON_WRITE)
        {
            note(key);
        }
        let next = region.address.saturating_add(region.size);
        if next <= from {
            return;
        }
        from = next;
    }
}

/// The region of `process` at `address` or the next one after it, in the
/// form of `flavor`.
#[allow(unsafe_code)]
fn region_at<T: Region>(process: libc::pid_t, flavor: libc::c_int, address: u64) -> Option<T> {
    let mut region = MaybeUninit::<T>::uninit();
    let size = size_of::<T>() as libc::c_int;
    // SAFETY: the buffer is exactly `size` bytes of the struct that the
    // system names for this question (see [`Region`]), and the call writes
    // at most that many.
    let written =
        unsafe { libc::proc_pidinfo(process, flavor, address, region.as_mut_ptr().cast(), size) };
    // SAFETY: the kernel filled the whole struct, whose fields are all
    // numbers.
    (written == size).then(|| unsafe { region.assume_init() })
}

/// The two answers about a region. Both are plain numbers.
trait Region {}
impl Region for RegionInfo {}
impl Region for RegionWithFile {}

fn key_of_vnode(vnode: &libc::vnode_info) -> FileKey {
    (vnode.vi_stat.vst_dev, vnode.vi_stat.vst_ino)
}

#[allow(unsafe_code)]
fn name_of_the_program(process: libc::pid_t) -> Option<String> {
    let mut name = [0_u8; 64];
    // SAFETY: the buffer is as long as the call is told.
    let length = unsafe { libc::proc_name(process, name.as_mut_ptr().cast(), name.len() as u32) };
    let length = usize::try_from(length).ok().filter(|length| *length > 0)?;
    Some(String::from_utf8_lossy(&name[..length.min(name.len())]).into_owned())
}
