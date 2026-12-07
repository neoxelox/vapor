//! Changes of spelling that wait for the work under an entry.
//!
//! A walk that finds an entry under other capitals in the cloud gives
//! it those capitals on this device, but not while work runs under it:
//! that work records its outcome under the spelling of this device.
//! Until the rename, new work under that spelling would reach a cloud
//! that matches names exactly (Google Drive) at a path where the cloud
//! has nothing: a file saved with no change reads as a file that the
//! cloud deleted, and a file with new content makes a second folder.
//! So the planner and the upload gate hold the work under a spelling
//! whose change waits.
//!
//! A record begins when the changes feed reports the new capitals and
//! leaves the rename to a walk, or at the end of the slice of a walk
//! that compares the folder, whichever comes first. The records are in
//! memory: after a start, a folder has no record until one of the two.
//!
//! A record exists only where the volume folds names, so every spelling
//! of a path names the entry: the records are kept by the path with each
//! name folded. A program can name a file by a spelling that the volume
//! does not store, and the watcher reports the path as it gets it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::name_collision::folded_path;
use crate::reconcile_walk::{SPELLING_WAIT_LONGEST, SPELLING_WAIT_SHORTEST};

/// Which entries of a folder a walk compared.
#[derive(Debug)]
pub enum Compared {
    /// Every entry of the folder.
    Every,
    /// The entries whose names fold to one of these: the pass in the
    /// folder that holds a folder that moved in the cloud, or a second
    /// look at the entries that a walk held.
    Names(BTreeSet<String>),
}

/// What a walk decided about the changes of spelling in one folder.
#[derive(Debug)]
pub struct SpellingVerdict {
    /// The folder whose entries the walk compared.
    pub directory: PathBuf,
    /// Which of its entries the walk compared.
    pub compared: Compared,
    /// The order ticket of the listing that the walk compared. A report
    /// of the feed with a later ticket can be of a change that the
    /// listing did not see.
    pub listed: u64,
    /// Each entry whose change of spelling waits: its path on this
    /// device, and when the walk that decides it again is due.
    pub waits: Vec<(PathBuf, SystemTime)>,
}

#[derive(Debug, Clone, Copy)]
struct Wait {
    /// When the walk that decides the entry again is due.
    due: SystemTime,
    /// The order ticket of the newest report of the wait: a walk ends
    /// the record only with a listing asked for after it.
    reported: u64,
}

/// The entries whose change of spelling waits, by their folded path on
/// this device.
#[derive(Debug, Default)]
pub struct SpellingWaits {
    waits: BTreeMap<PathBuf, Wait>,
}

impl SpellingWaits {
    /// Takes in what a walk decided. An entry that the walk compared
    /// keeps its record only when it waits again, or when the feed
    /// reported it after the listing: the walk renamed the others, or
    /// found no change of spelling. A record past its end goes.
    pub fn take(&mut self, verdict: SpellingVerdict, now: SystemTime) {
        let directory = folded_path(&verdict.directory);
        let compared = |path: &Path| {
            path.parent() == Some(directory.as_path())
                && match &verdict.compared {
                    Compared::Every => true,
                    Compared::Names(names) => path
                        .file_name()
                        .is_some_and(|name| names.contains(name.to_string_lossy().as_ref())),
                }
        };
        self.waits.retain(|path, wait| {
            !has_ended(wait.due, now) && (wait.reported >= verdict.listed || !compared(path))
        });
        for (path, due) in verdict.waits {
            let wait = self.waits.entry(folded_path(&path)).or_insert(Wait {
                due,
                reported: verdict.listed,
            });
            wait.due = due;
            wait.reported = wait.reported.max(verdict.listed);
        }
    }

    /// The changes feed reports other capitals for the folder at `path`
    /// and leaves its rename to a walk. `landed` is the order ticket of
    /// the page. The work under the folder waits from now, as for a
    /// walk that is due now: a walk that lists the folder after the
    /// page renews the record or ends it.
    pub fn left_to_a_walk(&mut self, path: &Path, landed: u64, now: SystemTime) {
        let wait = self.waits.entry(folded_path(path)).or_insert(Wait {
            due: now,
            reported: landed,
        });
        if has_ended(wait.due, now) {
            wait.due = now;
        }
        wait.reported = wait.reported.max(landed);
    }

    /// How long work at `path` waits before it is planned again, or
    /// `None` when no change of spelling waits at or above it. A walk
    /// that is due and has not run yet holds the work too. A record
    /// ends one longest wait after its walk was due, so a walk that
    /// never comes does not hold the work for ever.
    pub fn hold(&self, path: &Path, now: SystemTime) -> Option<Duration> {
        if self.waits.is_empty() {
            return None;
        }
        let path = folded_path(path);
        let due = self
            .waits
            .iter()
            .filter(|(spelling, wait)| !has_ended(wait.due, now) && path.starts_with(spelling))
            .max_by_key(|(spelling, _)| spelling.components().count())
            .map(|(_, wait)| wait.due)?;
        Some(
            due.duration_since(now)
                .ok()
                .filter(|left| !left.is_zero())
                .map_or(SPELLING_WAIT_SHORTEST, |left| {
                    left.min(SPELLING_WAIT_LONGEST)
                }),
        )
    }

    /// When the walk that decides the entry at `path` again is due.
    #[cfg(test)]
    pub(crate) fn due_of(&self, path: &Path) -> Option<SystemTime> {
        self.waits.get(&folded_path(path)).map(|wait| wait.due)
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

    fn every(listed: u64, waits: Vec<(PathBuf, SystemTime)>) -> SpellingVerdict {
        SpellingVerdict {
            directory: PathBuf::from("/root"),
            compared: Compared::Every,
            listed,
            waits,
        }
    }

    fn waits_on_docs(due: SystemTime) -> SpellingWaits {
        let mut waits = SpellingWaits::default();
        waits.take(every(1, vec![(PathBuf::from("/root/docs"), due)]), at(0));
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
        // A clock that went back holds the work no longer than the
        // longest wait.
        let waits = waits_on_docs(at(3_600));
        assert_eq!(
            waits.hold(Path::new("/root/docs/a.txt"), at(0)),
            Some(SPELLING_WAIT_LONGEST)
        );
    }

    #[test]
    fn a_change_of_capitals_that_the_feed_leaves_to_a_walk_holds_the_work_until_the_walk() {
        let file = Path::new("/root/docs/a.txt");
        let mut waits = SpellingWaits::default();
        waits.left_to_a_walk(Path::new("/root/Docs"), 10, at(0));
        assert_eq!(waits.hold(file, at(0)), Some(SPELLING_WAIT_SHORTEST));

        // A walk that waits for work under the folder keeps the record,
        // and a later report of the feed does not move its walk sooner.
        waits.take(
            every(11, vec![(PathBuf::from("/root/docs"), at(40))]),
            at(1),
        );
        waits.left_to_a_walk(Path::new("/root/docs"), 12, at(2));
        assert_eq!(waits.hold(file, at(2)), Some(Duration::from_secs(38)));

        // A walk that listed the folder before that report does not end
        // the record: it can have read the cloud before the change.
        waits.take(every(11, Vec::new()), at(3));
        assert_eq!(waits.hold(file, at(3)), Some(Duration::from_secs(37)));

        // A walk that listed it after the report and finds no wait ends
        // it.
        waits.take(every(13, Vec::new()), at(3));
        assert_eq!(waits.hold(file, at(3)), None);

        // With no walk, the record ends one longest wait after the
        // report, and a report after that holds again.
        waits.left_to_a_walk(Path::new("/root/docs"), 14, at(10));
        let end = at(10) + SPELLING_WAIT_LONGEST;
        assert_eq!(waits.hold(file, end), None, "past its end");
        waits.left_to_a_walk(Path::new("/root/docs"), 15, end);
        assert_eq!(waits.hold(file, end), Some(SPELLING_WAIT_SHORTEST));
    }

    #[test]
    fn a_walk_ends_the_records_of_the_entries_that_it_compared_and_no_other() {
        let file = Path::new("/root/docs/a.txt");
        let names =
            |names: &[&str]| Compared::Names(names.iter().map(|name| name.to_string()).collect());

        // A pass that compares other names, or the entries of another
        // folder, leaves the record.
        let mut waits = waits_on_docs(at(30));
        for (directory, compared) in [
            ("/root", names(&["papers"])),
            ("/root/docs", Compared::Every),
        ] {
            waits.take(
                SpellingVerdict {
                    directory: PathBuf::from(directory),
                    compared,
                    listed: 2,
                    waits: Vec::new(),
                },
                at(1),
            );
            assert!(waits.hold(file, at(1)).is_some(), "{directory}");
        }
        // A pass that compares the folded name of the entry ends it.
        waits.take(
            SpellingVerdict {
                directory: PathBuf::from("/Root"),
                compared: names(&["docs"]),
                listed: 2,
                waits: Vec::new(),
            },
            at(1),
        );
        assert_eq!(waits.hold(file, at(1)), None, "the pass of its name");

        // A record ends at its end, and a walk that waits again renews
        // it.
        let mut waits = waits_on_docs(at(30));
        let end = at(30) + SPELLING_WAIT_LONGEST;
        assert!(waits.hold(file, end - Duration::from_secs(1)).is_some());
        assert_eq!(waits.hold(file, end), None, "past its end");
        waits.take(
            every(
                2,
                vec![(PathBuf::from("/root/Docs"), end + Duration::from_secs(10))],
            ),
            end,
        );
        assert_eq!(
            waits.hold(file, end),
            Some(Duration::from_secs(10)),
            "renewed"
        );
    }
}
