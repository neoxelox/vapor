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
use std::ffi::OsString;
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
    /// Each entry whose change of spelling waits: its path under the
    /// cloud's spelling of its name, and when the walk that decides it
    /// again is due.
    pub waits: Vec<(PathBuf, SystemTime)>,
}

#[derive(Debug, Clone)]
struct Wait {
    /// When the walk that decides the entry again is due.
    due: SystemTime,
    /// The order ticket of the newest report of the wait: a walk that
    /// renames nothing ends the record only with a listing asked for
    /// after it.
    reported: u64,
    /// The name that the newest report gives the entry. A walk that
    /// gave the entry this name did what the report asks for.
    cloud_name: OsString,
}

/// The entries whose change of spelling waits, by their folded path.
#[derive(Debug, Default)]
pub struct SpellingWaits {
    waits: BTreeMap<PathBuf, Wait>,
}

impl SpellingWaits {
    /// Takes in what a walk decided. An entry that the walk compared
    /// keeps its record only when it waits again, or when the feed
    /// reported it after the listing. The others wait for no walk any
    /// more: the walk renamed the entry, found no change of spelling,
    /// or left the entry as it is (the disk refused the rename, or the
    /// folder at the root is not the one of the profile). A record past
    /// its end goes.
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
        for (cloud_spelled, due) in verdict.waits {
            self.report(&cloud_spelled, verdict.listed, due).due = due;
        }
    }

    /// The changes feed reports other capitals for a folder, at
    /// `cloud_spelled` now, and leaves its rename to a walk. `landed` is
    /// the order ticket of the page. The work under the folder waits
    /// from now, as for a walk that is due now: a walk that lists the
    /// folder after the page renews the record or ends it.
    pub fn left_to_a_walk(&mut self, cloud_spelled: &Path, landed: u64, now: SystemTime) {
        let wait = self.report(cloud_spelled, landed, now);
        if has_ended(wait.due, now) {
            wait.due = now;
        }
    }

    /// A walk renamed an entry on this device, and it is at `path` now.
    /// With the name of the newest report, nothing is left to wait for,
    /// also when the walk listed the folder before that report. With
    /// another name, the cloud gave it other capitals again since the
    /// listing, and the record stays for the walk of that change.
    pub fn renamed(&mut self, path: &Path) {
        let key = folded_path(path);
        if self
            .waits
            .get(&key)
            .is_some_and(|wait| path.file_name() == Some(&wait.cloud_name))
        {
            self.waits.remove(&key);
        }
    }

    /// The record of the entry at `cloud_spelled` with the report of
    /// `ticket` in it, made with `due` when there is none.
    fn report(&mut self, cloud_spelled: &Path, ticket: u64, due: SystemTime) -> &mut Wait {
        let cloud_name = cloud_spelled.file_name().unwrap_or_default();
        let wait = self
            .waits
            .entry(folded_path(cloud_spelled))
            .or_insert_with(|| Wait {
                due,
                reported: ticket,
                cloud_name: cloud_name.to_os_string(),
            });
        if ticket >= wait.reported {
            wait.reported = ticket;
            wait.cloud_name = cloud_name.to_os_string();
        }
        wait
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
        waits.take(every(1, vec![(PathBuf::from("/root/Docs"), due)]), at(0));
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
            every(11, vec![(PathBuf::from("/root/Docs"), at(40))]),
            at(1),
        );
        waits.left_to_a_walk(Path::new("/root/Docs"), 12, at(2));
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
        waits.left_to_a_walk(Path::new("/root/Docs"), 14, at(10));
        let end = at(10) + SPELLING_WAIT_LONGEST;
        assert_eq!(waits.hold(file, end), None, "past its end");
        waits.left_to_a_walk(Path::new("/root/Docs"), 15, end);
        assert_eq!(waits.hold(file, end), Some(SPELLING_WAIT_SHORTEST));
    }

    #[test]
    fn a_rename_to_the_capitals_of_the_newest_report_ends_the_record_whatever_the_listing() {
        let file = Path::new("/root/Docs/a.txt");
        let (docs, all_capitals) = (Path::new("/root/Docs"), Path::new("/root/DOCS"));

        // The walk asked for its listing, the feed reported the capitals
        // that the listing already has, and the walk made the rename:
        // new work under the new name does not wait.
        let mut waits = SpellingWaits::default();
        waits.left_to_a_walk(docs, 12, at(0));
        waits.take(every(11, Vec::new()), at(1));
        assert!(waits.hold(file, at(1)).is_some(), "the older listing");
        waits.renamed(docs);
        assert_eq!(waits.hold(file, at(1)), None, "renamed");

        // The cloud gave the folder other capitals again after the
        // listing: the rename to the ones before leaves the record, and
        // so does a wait that an older listing gives.
        waits.left_to_a_walk(docs, 10, at(2));
        waits.left_to_a_walk(all_capitals, 12, at(2));
        waits.take(every(11, vec![(docs.to_path_buf(), at(40))]), at(3));
        waits.renamed(docs);
        assert_eq!(waits.hold(file, at(3)), Some(Duration::from_secs(37)));
        waits.renamed(all_capitals);
        assert_eq!(waits.hold(file, at(3)), None, "the newest capitals");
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
