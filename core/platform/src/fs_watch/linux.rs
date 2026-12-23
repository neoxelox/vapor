//! Linux `FsWatcher`: inotify through the shared `notify` backend. The
//! backend registers one watch per directory, so a large tree spends
//! the user's `fs.inotify.max_user_watches`; running out fails the
//! start with the sysctl to raise, and a full kernel queue reaches the
//! engine as an `Other` event on the root (a whole-scope reconcile).
//! inotify refuses a watch on a folder that the user may not read: the
//! backend leaves that folder out and watches the rest.
//!
//! inotify watches the folder that is at a path when the watch is
//! added, and `notify` drops the event of an unmount. So a folder whose
//! disk leaves gives no event, and when the disk was there before the
//! watcher, the folder under it has no watch either. The watcher waits
//! for a change of the mounts of the host for that: the folder gets its
//! watches and is reported as `Created`, which is what FSEvents reports
//! on macOS.

use std::fs::File;
use std::io::{self, PipeReader, PipeWriter};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use vapor_shared::constants;
use vapor_shared::logging::GlobalComponentLogger;

pub use super::notify_backend::NativeFsWatcher;
use crate::fs_ops;
use crate::mounts::{self, MOUNTINFO, MountTable, NameRule, NativeMountTable};

static LOGGER: GlobalComponentLogger =
    GlobalComponentLogger::new("platform", constants::runtime::DAEMON_LOG_FILE_NAME);

/// The mounts inside a watch root, as the watcher last read them.
pub(super) struct MountsInside {
    root: PathBuf,
    /// The kernel marks this file when a mount of the host comes or
    /// leaves after it was opened.
    changes: File,
    points: Vec<PathBuf>,
}

/// The wait for the disks that leave `root`. It ends when this drops.
pub(super) struct MountWatch {
    _stop: PipeWriter,
}

impl MountsInside {
    /// Reads the mounts. The caller does it before it adds the first
    /// watch, so a disk that leaves meanwhile is a change to wait for.
    pub(super) fn read(root: &Path) -> io::Result<Self> {
        // Opened before the list is read, for the same reason.
        let changes = File::open(MOUNTINFO)?;
        Ok(Self {
            root: root.to_path_buf(),
            changes,
            points: mounts_inside(root)?,
        })
    }

    /// Calls `left` with each folder inside the root whose disk leaves,
    /// on a thread of its own that sleeps until a mount changes.
    pub(super) fn watch(self, left: impl Fn(&Path) + Send + 'static) -> io::Result<MountWatch> {
        let (stopped, stop) = io::pipe()?;
        std::thread::Builder::new()
            .name("vapor-fswatch-mounts".to_string())
            .spawn(move || self.wait_for_disks_that_leave(&stopped, left))?;
        Ok(MountWatch { _stop: stop })
    }

    fn wait_for_disks_that_leave(mut self, stopped: &PipeReader, left: impl Fn(&Path)) {
        loop {
            match a_mount_changed(&self.changes, stopped) {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    LOGGER.warning(
                        "The watcher cannot wait for the mounts of the host; a disk that leaves a sync folder is found later",
                        &[("error", error.to_string())],
                    );
                    return;
                }
            }
            // A host with containers changes its mounts all the time.
            // Each change costs one read of this list, and no folder is
            // looked at for a mount outside the root. A list that cannot
            // be read says nothing: the next change compares with the
            // last one that could.
            let Ok(now) = mounts_inside(&self.root) else {
                continue;
            };
            for folder in mounts::mounts_that_left(&self.points, &now, &self.root, NameRule::Exact)
            {
                left(&folder);
            }
            self.points = now;
        }
    }
}

fn mounts_inside(root: &Path) -> io::Result<Vec<PathBuf>> {
    let points = NativeMountTable::for_current_host().mount_points()?;
    Ok(mounts::mounts_inside(&points, root, NameRule::Exact))
}

/// The folders inside `root` that a disk is mounted at. A folder of the
/// same volume that is mounted a second time (a bind mount) syncs, and is
/// none of them. A list that cannot be read names no disk.
pub(super) fn disks_inside(root: &Path) -> Vec<PathBuf> {
    let Ok(volume) = fs_ops::volume_of(root) else {
        return Vec::new();
    };
    mounts_inside(root)
        .unwrap_or_default()
        .into_iter()
        .filter(|point| fs_ops::volume_of(point).is_ok_and(|other| other != volume))
        .collect()
}

/// Sleeps until a mount comes or leaves (`true`) or the other end of
/// `stopped` closes (`false`).
fn a_mount_changed(changes: &File, stopped: &PipeReader) -> io::Result<bool> {
    let mut waits = [
        libc::pollfd {
            fd: stopped.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        // Always readable: only the mark of a change (`POLLPRI`, and
        // `POLLERR`, which is never masked) ends the wait.
        libc::pollfd {
            fd: changes.as_raw_fd(),
            events: libc::POLLPRI,
            revents: 0,
        },
    ];
    loop {
        // SAFETY: `waits` is an array of this frame and its length is
        // the one given; both files stay open for the call.
        #[allow(unsafe_code)]
        let ready = unsafe { libc::poll(waits.as_mut_ptr(), waits.len() as libc::nfds_t, -1) };
        if ready >= 0 {
            return Ok(waits[0].revents == 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    /// The bridge of the daemon ends when each sender of the channel is
    /// gone, and the wait for the mounts holds one.
    #[test]
    fn the_wait_for_the_mounts_ends_with_the_watcher() {
        let temp = tempfile::TempDir::new().expect("temp");
        let (sender, receiver) = mpsc::channel::<PathBuf>();
        let watch = MountsInside::read(temp.path())
            .expect("the mounts are read")
            .watch(move |folder| {
                let _ = sender.send(folder.to_path_buf());
            })
            .expect("the wait starts");
        assert_eq!(
            receiver.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "no disk left, and the wait goes on"
        );
        drop(watch);
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(10)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }
}
