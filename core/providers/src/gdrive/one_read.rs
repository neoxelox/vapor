//! One request for the work that needs the same folder at the same moment.
//!
//! The files of a burst are looked for together, one on each lane. When nobody
//! looked at their folder for a while, each of these looks would walk the path to
//! it for itself: a list for each level, times the number of lanes. And the
//! uploads of a burst need new folders together: each folder is made one time,
//! while others are made next to it.

use std::collections::BTreeMap;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// The longest wait for the read of somebody else. A request takes a part of a second.
/// One whose connection is dead can take two minutes, and each look at that folder
/// waits this long and no longer in that time.
const LONGEST_WAIT: Duration = Duration::from_secs(5);

/// The folders that are read or made at this moment, by their path, or by the
/// name in the folder that holds them.
pub(super) struct FolderReads {
    state: Mutex<State>,
    ended: Condvar,
    longest_wait: Duration,
}

impl Default for FolderReads {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            ended: Condvar::new(),
            longest_wait: LONGEST_WAIT,
        }
    }
}

#[derive(Default)]
struct State {
    /// The number of the read of each path.
    under_way: BTreeMap<String, u64>,
    next: u64,
    #[cfg(test)]
    waiting: usize,
}

/// The read of one folder. It ends with this value, also when the request
/// failed.
pub(super) struct FolderRead<'a> {
    reads: &'a FolderReads,
    path: String,
}

impl FolderReads {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The caller reads the folder `path` when nobody does. Otherwise this waits
    /// for the end of that read, for [`LONGEST_WAIT`] at most, and gives `None`: the
    /// folder is confirmed then, or the caller reads it too. It waits one time only,
    /// so the looks at a folder that is not there do not stand in a line.
    pub(super) fn read_or_wait(&self, path: &str) -> Option<FolderRead<'_>> {
        let mut state = self.state();
        let Some(number) = state.under_way.get(path).copied() else {
            let number = state.next;
            state.next += 1;
            state.under_way.insert(path.to_string(), number);
            return Some(FolderRead {
                reads: self,
                path: path.to_string(),
            });
        };
        #[cfg(test)]
        {
            state.waiting += 1;
        }
        let is_read = |state: &mut State| state.under_way.get(path) == Some(&number);
        let waited = (self.ended).wait_timeout_while(state, self.longest_wait, is_read);
        drop(waited);
        None
    }
}

impl FolderReads {
    /// How often somebody waited so far.
    #[cfg(test)]
    pub(super) fn waits(&self) -> usize {
        self.state().waiting
    }

    /// The turn of the caller at the folder `key`, after everybody who came
    /// before. What they found or made is known then.
    pub(super) fn turn(&self, key: &str) -> FolderRead<'_> {
        loop {
            if let Some(turn) = self.read_or_wait(key) {
                return turn;
            }
        }
    }
}

impl Drop for FolderRead<'_> {
    fn drop(&mut self) {
        self.reads.state().under_way.remove(&self.path);
        self.reads.ended.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_look_waits_for_the_read_that_is_under_way_and_no_longer() {
        let reads = FolderReads::default();
        let first = reads.read_or_wait("docs").expect("nobody reads it");
        // Another folder goes on next to it.
        drop(reads.read_or_wait("docs/deep").expect("nobody reads it"));
        let is_over = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    assert!(reads.read_or_wait("docs").is_none(), "it waits");
                    assert!(is_over.load(Ordering::SeqCst), "the first read goes on");
                });
            }
            while reads.state().waiting < 4 {
                std::thread::yield_now();
            }
            is_over.store(true, Ordering::SeqCst);
            drop(first);
        });
        assert!(reads.read_or_wait("docs").is_some(), "nobody reads it");
    }

    #[test]
    fn a_look_does_not_wait_for_ever_for_a_request_that_hangs() {
        let reads = FolderReads {
            longest_wait: Duration::ZERO,
            ..FolderReads::default()
        };
        let hangs = reads.read_or_wait("docs").expect("nobody reads it");
        // Each look reads by itself then. The end of one of them ends no other read.
        for _ in 0..3 {
            assert!(reads.read_or_wait("docs").is_none());
        }
        drop(hangs);
        assert!(reads.read_or_wait("docs").is_some(), "nobody reads it");
    }
}
