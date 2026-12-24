//! What every [`OpenFiles`] holds to. The fake and the native one run
//! this one body.

use std::any::Any;
use std::path::Path;

use super::{Hold, OpenFiles};

/// Ends the hold of a made-up program when it drops.
pub(super) struct LetGo(pub Option<Box<dyn FnOnce()>>);

impl Drop for LetGo {
    fn drop(&mut self) {
        if let Some(let_go) = self.0.take() {
            let_go();
        }
    }
}

/// `take` makes a program open the file at a path to write, until its
/// answer drops.
pub(super) fn run_contract(
    open_files: &dyn OpenFiles,
    folder: &Path,
    take: &dyn Fn(&Path) -> Box<dyn Any>,
) {
    let [free, held] = ["free.txt", "held.txt"].map(|name| folder.join(name));
    std::fs::write(&free, b"nobody has it").expect("a file");
    std::fs::write(&held, b"a program has it").expect("a file");
    let missing = folder.join("no-such-file");
    let program = take(&held);

    // One answer for each path, in the order of the question.
    let answers = open_files.holds(&[&held, &missing, &free, &held]);
    assert!(
        matches!(
            &answers[..],
            [
                Hold::Program(_),
                Hold::Unknown,
                Hold::Nobody,
                Hold::Program(_)
            ]
        ),
        "{answers:?}"
    );

    // The program keeps the file under another name.
    let renamed = folder.join("renamed.txt");
    std::fs::rename(&held, &renamed).expect("another name");
    assert!(matches!(
        open_files.holds(&[&renamed])[..],
        [Hold::Program(_)]
    ));

    // One that only reads does not count.
    let reader = std::fs::File::open(&free).expect("a reader");
    assert_eq!(open_files.holds(&[&free]), [Hold::Nobody]);
    drop(reader);

    drop(program);
    assert_eq!(open_files.holds(&[&renamed]), [Hold::Nobody]);
    assert!(open_files.holds(&[]).is_empty());
}

/// A mapping of a whole file by this process, whose handle is closed.
#[cfg(unix)]
pub(super) struct Mapping {
    address: *mut libc::c_void,
    length: usize,
}

#[cfg(unix)]
impl Mapping {
    /// `shared`: a write reaches the file. Else it stays in memory.
    #[allow(unsafe_code)]
    pub fn of(path: &Path, shared: bool) -> Self {
        use std::os::fd::AsRawFd as _;
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(path)
            .expect("open to write");
        let length = file.metadata().expect("its size").len() as usize;
        let kind = if shared {
            libc::MAP_SHARED
        } else {
            libc::MAP_PRIVATE
        };
        // SAFETY: a new mapping at an address that the system picks, of a
        // file that is open for the call and is `length` bytes long.
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                kind,
                file.as_raw_fd(),
                0,
            )
        };
        assert_ne!(address, libc::MAP_FAILED, "a mapping");
        Self { address, length }
    }

    #[cfg(target_os = "macos")]
    #[allow(unsafe_code)]
    pub fn write_a_byte(&mut self) {
        // SAFETY: the mapping is there until this value drops, it can be
        // written, and nothing else in the process uses it.
        unsafe { self.address.cast::<u8>().write_volatile(1) };
    }
}

#[cfg(unix)]
impl Drop for Mapping {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: the address and the length of the mapping that `of`
        // made, which nothing uses after this.
        unsafe { libc::munmap(self.address, self.length) };
    }
}
