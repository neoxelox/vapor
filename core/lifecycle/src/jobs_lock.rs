//! One change of the jobs of an install at a time.
//!
//! An app that starts and a command in a terminal can register the same
//! job at the same moment. Each of them writes the file of the job, unloads
//! the job, and loads it again, and launchd refuses the second load with
//! "Bootstrap failed: 5". So a command holds this lock from its first look
//! at the jobs to its last change of them, and the one that waited finds the
//! work done. The supervisor starts no daemon meanwhile.

use std::fs::{File, TryLockError};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use vapor_platform::ServiceInstallError;
use vapor_platform::fs_ops::takes_no_lock;
use vapor_shared::constants;

/// The lock of one runtime directory: a file that stays, and is empty.
#[derive(Clone, Debug)]
pub struct JobsLock {
    path: PathBuf,
    limit: Duration,
}

/// Holds the lock until it is dropped.
#[derive(Debug)]
pub struct JobsChange {
    file: Option<File>,
    waited: Duration,
}

impl JobsLock {
    pub fn new(path: PathBuf) -> Self {
        let limit = Duration::from_secs(constants::service::JOBS_CHANGE_WAIT_SECONDS);
        Self { path, limit }
    }

    /// With another limit for the wait.
    pub fn with_limit(self, limit: Duration) -> Self {
        Self { limit, ..self }
    }

    /// Waits for the change that another command makes now. A command that
    /// holds the lock for longer than any change takes hangs, and this one
    /// says so.
    pub fn hold(&self) -> Result<JobsChange, ServiceInstallError> {
        let backend = |error: io::Error| ServiceInstallError::Backend(Box::new(error));
        let file = self.open().map_err(backend)?;
        let started = Instant::now();
        loop {
            let held = match file.try_lock() {
                Ok(()) => Some(file),
                Err(TryLockError::Error(error)) if takes_no_lock(&error) => None,
                Err(TryLockError::Error(error)) => return Err(backend(error)),
                Err(TryLockError::WouldBlock) if started.elapsed() < self.limit => {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(backend(io::Error::other(format!(
                        "another command of Vapor changes the service for more than {} s; \
                         try again when it ended",
                        self.limit.as_secs()
                    ))));
                }
            };
            return Ok(JobsChange {
                file: held,
                waited: started.elapsed(),
            });
        }
    }
}

impl JobsLock {
    /// The turn of a caller that never waits: `None` while a command has it.
    /// Where no lock can be taken at all, the caller has its turn, because its
    /// work goes on without one.
    pub fn try_hold(&self) -> Option<JobsChange> {
        let file = self.open().ok();
        let is_taken = file
            .as_ref()
            .is_some_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)));
        (!is_taken).then_some(JobsChange {
            file,
            waited: Duration::ZERO,
        })
    }

    fn open(&self) -> io::Result<File> {
        if let Some(directory) = self.path.parent() {
            vapor_shared::runtime_paths::ensure_private_directory(directory)?;
        }
        File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&self.path)
    }
}

impl JobsChange {
    /// How long the other command took.
    pub fn waited(&self) -> Duration {
        self.waited
    }
}

impl Drop for JobsChange {
    fn drop(&mut self) {
        // `launchctl`, started by another thread at this moment, holds a
        // copy of the open file, so the close alone does not free the lock.
        if let Some(file) = &self.file {
            let _ = file.unlock();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn a_second_change_waits_for_the_first_and_says_so_when_it_does_not_end() {
        let temp = TempDir::new().expect("temp");
        let lock = JobsLock::new(temp.path().join("state/service.lock"));
        let first = lock.hold().expect("the first");
        let error = lock
            .clone()
            .with_limit(Duration::ZERO)
            .hold()
            .expect_err("two at one time");
        assert!(error.to_string().contains("another command"), "{error}");
        assert!(lock.try_hold().is_none());

        let (began, begins) = std::sync::mpsc::channel();
        let second = std::thread::spawn(move || {
            began.send(()).expect("begin");
            lock.hold().map(drop)
        });
        begins.recv().expect("it began");
        drop(first);
        second.join().expect("join").expect("the second");
    }

    /// The supervisor goes on with its work where the file cannot be made.
    #[test]
    fn with_no_lock_to_take_a_caller_that_never_waits_has_its_turn() {
        let temp = TempDir::new().expect("temp");
        let no_folder = temp.path().join("a file");
        std::fs::write(&no_folder, "").expect("a file");
        let lock = JobsLock::new(no_folder.join("service.lock"));
        assert!(lock.hold().is_err());
        assert!(lock.try_hold().is_some());
    }
}
