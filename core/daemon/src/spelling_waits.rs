//! Changes of spelling that wait for the work under an entry.
//!
//! A walk that finds an entry under other capitals in the cloud gives
//! it those capitals on this device, but not while work runs under it:
//! that work records its outcome under the spelling of this device.
//! Until the rename, new work under that spelling would reach a cloud
//! that matches names exactly (Google Drive) at a path where the cloud
//! has nothing: a file saved with no change reads as a file that the
//! cloud deleted, and a file with new content makes a second folder.
//! So the planner holds the work under a spelling whose change waits.
//!
//! A record begins when the changes feed reports the new capitals and
//! leaves the rename to a walk, or at the end of the slice of a walk
//! that compares the folder, whichever comes first. The records are in
//! memory: after a start, a folder has no record until one of the two.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::reconcile_walk::{SPELLING_WAIT_LONGEST, SPELLING_WAIT_SHORTEST};

/// What a walk decided about the changes of spelling in one folder.
#[derive(Debug)]
pub struct SpellingVerdict {
    /// The folder whose entries the walk compared.
    pub directory: PathBuf,
    /// The walk compared every entry of the folder. A second look at
    /// the entries that a walk held compares those and no other.
    pub whole: bool,
    /// Each entry whose change of spelling waits: its path on this
    /// device, and when the walk that decides it again is due.
    pub waits: Vec<(PathBuf, SystemTime)>,
}

/// The entries whose change of spelling waits, by their path on this
/// device, each with the time at which the walk that decides it again
/// is due.
#[derive(Debug, Default)]
pub struct SpellingWaits {
    walks_due: BTreeMap<PathBuf, SystemTime>,
}

impl SpellingWaits {
    /// Takes in what a walk decided. A folder that the walk compared
    /// in whole keeps a record only for an entry that waits again: the
    /// others were renamed, or the walk found no change of spelling.
    /// A record past its end goes.
    pub fn take(&mut self, verdict: SpellingVerdict, now: SystemTime) {
        if verdict.whole {
            self.walks_due
                .retain(|path, _| path.parent() != Some(verdict.directory.as_path()));
        }
        self.walks_due.extend(verdict.waits);
        self.walks_due.retain(|_, due| !has_ended(*due, now));
    }

    /// The changes feed reports other capitals for the folder at `path`
    /// and leaves its rename to a walk. The work under it waits from
    /// now, as for a walk that is due now: what that walk decides
    /// renews the record or ends it.
    pub fn left_to_a_walk(&mut self, path: PathBuf, now: SystemTime) {
        let due = self.walks_due.entry(path).or_insert(now);
        if has_ended(*due, now) {
            *due = now;
        }
    }

    /// The entry at `path` has the cloud's spelling now.
    pub fn renamed(&mut self, path: &Path) {
        self.walks_due.remove(path);
    }

    /// How long work at `path` waits before it is planned again, or
    /// `None` when no change of spelling waits at or above it. A walk
    /// that is due and has not run yet holds the work too. A record
    /// ends one longest wait after its walk was due, so a walk that
    /// never comes does not hold the work for ever.
    ///
    /// A record exists only where the volume folds names, so every
    /// spelling of a path names the entry: a program can name a file by
    /// a spelling that the volume does not store, and the watcher
    /// reports the path as it gets it.
    pub fn hold(&self, path: &Path, now: SystemTime) -> Option<Duration> {
        if self.walks_due.is_empty() {
            return None;
        }
        let path = crate::name_collision::folded_path(path);
        let due = self
            .walks_due
            .iter()
            .filter(|(spelling, due)| {
                !has_ended(**due, now)
                    && path.starts_with(crate::name_collision::folded_path(spelling))
            })
            .max_by_key(|(spelling, _)| spelling.components().count())
            .map(|(_, due)| *due)?;
        Some(
            due.duration_since(now)
                .ok()
                .filter(|left| !left.is_zero())
                .unwrap_or(SPELLING_WAIT_SHORTEST),
        )
    }
}

fn has_ended(due: SystemTime, now: SystemTime) -> bool {
    now >= due + SPELLING_WAIT_LONGEST
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn waits_on_docs(due: SystemTime) -> SpellingWaits {
        let mut waits = SpellingWaits::default();
        waits.take(
            SpellingVerdict {
                directory: PathBuf::from("/root"),
                whole: true,
                waits: vec![(PathBuf::from("/root/docs"), due)],
            },
            at(0),
        );
        waits
    }

    #[test]
    fn work_at_or_under_a_waiting_spelling_waits_until_the_walk_and_no_other_work_does() {
        let waits = waits_on_docs(at(30));

        // A record is made only where the volume folds names, so every
        // spelling of the path is the entry.
        for path in [
            "/root/docs",
            "/root/docs/a.txt",
            "/root/docs/deep/b.txt",
            "/root/Docs/a.txt",
            "/root/DOCS/Deep/B.txt",
        ] {
            assert_eq!(
                waits.hold(Path::new(path), at(0)),
                Some(Duration::from_secs(30)),
                "{path}"
            );
        }
        // Another folder, and a name that only starts the same: neither
        // is under the entry.
        for path in ["/root/papers/a.txt", "/root/docs2/a.txt"] {
            assert_eq!(waits.hold(Path::new(path), at(0)), None, "{path}");
        }
        // The walk is due and has not run: the work is asked about
        // again after the shortest wait.
        assert_eq!(
            waits.hold(Path::new("/root/docs/a.txt"), at(30)),
            Some(SPELLING_WAIT_SHORTEST)
        );
    }

    #[test]
    fn a_change_of_capitals_that_the_feed_leaves_to_a_walk_holds_the_work_until_the_walk() {
        let file = Path::new("/root/docs/a.txt");
        let mut waits = SpellingWaits::default();
        waits.left_to_a_walk(PathBuf::from("/root/docs"), at(0));
        assert_eq!(waits.hold(file, at(0)), Some(SPELLING_WAIT_SHORTEST));

        // A walk that waits for work under the folder keeps the record,
        // and a later report of the feed does not move its walk sooner.
        waits.take(
            SpellingVerdict {
                directory: PathBuf::from("/root"),
                whole: true,
                waits: vec![(PathBuf::from("/root/docs"), at(40))],
            },
            at(1),
        );
        waits.left_to_a_walk(PathBuf::from("/root/docs"), at(2));
        assert_eq!(waits.hold(file, at(2)), Some(Duration::from_secs(38)));

        // A whole walk that finds no wait ends it.
        waits.take(
            SpellingVerdict {
                directory: PathBuf::from("/root"),
                whole: true,
                waits: Vec::new(),
            },
            at(3),
        );
        assert_eq!(waits.hold(file, at(3)), None);

        // With no walk, the record ends one longest wait after the
        // report, and a report after that holds again.
        waits.left_to_a_walk(PathBuf::from("/root/docs"), at(10));
        let end = at(10) + SPELLING_WAIT_LONGEST;
        assert_eq!(waits.hold(file, end), None, "past its end");
        waits.left_to_a_walk(PathBuf::from("/root/docs"), end);
        assert_eq!(waits.hold(file, end), Some(SPELLING_WAIT_SHORTEST));
    }

    #[test]
    fn a_record_ends_with_the_rename_with_a_walk_that_finds_no_wait_and_at_its_end() {
        let file = Path::new("/root/docs/a.txt");

        let mut waits = waits_on_docs(at(30));
        waits.renamed(Path::new("/root/docs"));
        assert_eq!(waits.hold(file, at(0)), None, "renamed");

        // A walk of the whole folder that finds no wait ends it; a
        // second look at other entries does not.
        let mut waits = waits_on_docs(at(30));
        let verdict = |whole| SpellingVerdict {
            directory: PathBuf::from("/root"),
            whole,
            waits: Vec::new(),
        };
        waits.take(verdict(false), at(1));
        assert!(waits.hold(file, at(1)).is_some(), "a second look");
        waits.take(verdict(true), at(1));
        assert_eq!(waits.hold(file, at(1)), None, "a whole walk");

        // A walk of another folder leaves it, and a walk that waits
        // again renews it.
        let mut waits = waits_on_docs(at(30));
        waits.take(
            SpellingVerdict {
                directory: PathBuf::from("/root/docs"),
                whole: true,
                waits: Vec::new(),
            },
            at(1),
        );
        assert!(waits.hold(file, at(1)).is_some(), "another folder");
        let end = at(30) + SPELLING_WAIT_LONGEST;
        assert!(waits.hold(file, end - Duration::from_secs(1)).is_some());
        assert_eq!(waits.hold(file, end), None, "past its end");
        waits.take(
            SpellingVerdict {
                directory: PathBuf::from("/root"),
                whole: true,
                waits: vec![(PathBuf::from("/root/docs"), end + Duration::from_secs(10))],
            },
            end,
        );
        assert_eq!(
            waits.hold(file, end),
            Some(Duration::from_secs(10)),
            "renewed"
        );
    }
}
