//! The mark of the rows that new ignore rules hide.
//!
//! For the sync, a file that a rule hides does not exist. So a file that
//! leaves this device under a rule is no removal for the cloud, and its row
//! from before the rule is no evidence for one. A walk marks the rows of the
//! hidden names that it meets. It can come late: the cloud is away, sync is
//! paused, or the tree is large. The rule can be gone by then, and nothing
//! else says that it was there: the watcher reports no event of a hidden name.
//!
//! So a profile marks every row that a set of rules hides when that set comes
//! into force, before it does any other work. A row that is written later, or
//! that moves, is asked for at once. The mark outlives the rule and a stop of
//! the daemon. The scan after the end of the rule takes it away from a file
//! that is on both sides.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::path_filter::EventPathFilter;
use crate::state_db::{DurableStateDb, SizeAndTime, StateDbError};

/// How many rows one call looks at. The caller is the tick thread.
pub(crate) const ROWS_IN_ONE_PART: usize = 2_000;

/// The size and the time of each changed file here that new rules hide.
pub(crate) type HiddenChanges = Arc<BTreeSet<SizeAndTime>>;

/// A pass over the rows.
#[derive(Debug, Default)]
pub(crate) struct Pass {
    /// The folder whose rows it looks at, or all rows.
    pub folder: Option<PathBuf>,
    /// The number of the last rules that it asks.
    pub upto: u64,
    /// The last row that it looked at.
    pub after: Option<PathBuf>,
    /// Nobody knows which files the rules of the last run hid, so every row
    /// counts as one of a hidden file.
    pub every_row: bool,
    /// What [`UnsyncedChanges::hidden`] found under these rules.
    pub hidden_changes: HiddenChanges,
}

/// The changes on this device that are not synced when new rules come. One of
/// them can be a synced file under a new name, while its row has the old one.
#[derive(Debug, Default)]
pub(crate) struct UnsyncedChanges {
    /// The paths left to look at.
    pub places: Vec<PathBuf>,
    /// The size and the time of each changed file that the rules hide.
    pub hidden: BTreeSet<SizeAndTime>,
}

/// Looks at the next places of `changes`. A folder that is new, or that took the
/// name of a synced one, gives what is in it. `true` once no place is left.
pub(crate) fn look_at_changes(
    state_db: &DurableStateDb,
    rules: &[&EventPathFilter],
    changes: &mut UnsyncedChanges,
) -> Result<bool, StateDbError> {
    let hides = |file: &Path| {
        let mut rules = rules.iter();
        rules.any(|rules| rules.should_ignore_kind(file, false))
    };
    for _ in 0..ROWS_IN_ONE_PART {
        let Some(place) = changes.places.pop() else {
            return Ok(true);
        };
        let Ok(metadata) = std::fs::symlink_metadata(&place) else {
            continue;
        };
        if metadata.is_dir() {
            let is_the_synced_one = state_db.sync_index_has_rows_under(&place)?
                && crate::remote_move::is_the_synced_folder(state_db, &place)?;
            if !is_the_synced_one && let Ok(entries) = std::fs::read_dir(&place) {
                changes
                    .places
                    .extend(entries.flatten().map(|entry| entry.path()));
            }
        } else if metadata.is_file() && hides(&place) {
            let time = metadata.modified().ok();
            let time = time.and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok());
            if let Some(Ok(time)) = time.map(|time| i64::try_from(time.as_millis())) {
                changes.hidden.insert((metadata.len(), time));
            }
        }
    }
    Ok(changes.places.is_empty())
}

/// What tells `rules` from other rules, as one short text.
pub(crate) fn digest(rules: &EventPathFilter) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for rule in rules.signature() {
        digest.update(rule.as_bytes());
        digest.update([0]);
    }
    format!("{:x}", digest.finalize())
}

/// Marks the rows that one of `rules` hides among the next `limit` ones of
/// `pass`, in the order of their paths, and moves the pass on. `true` once it
/// looked at each row.
pub(crate) fn mark_a_part(
    state_db: &mut DurableStateDb,
    rules: &[&EventPathFilter],
    pass: &mut Pass,
    limit: usize,
    at: SystemTime,
) -> Result<bool, StateDbError> {
    // The rows of an entry that this device renamed keep the old name until
    // the cloud has the new one. The rules are for the name that is here.
    let renamed = state_db.name_carries()?;
    let every_row = pass.every_row;
    let hides = |file: &Path| {
        let renamed = renamed.iter().find_map(|owed| {
            let below = file.strip_prefix(&owed.rows_at).ok()?;
            Some(match below.as_os_str().is_empty() {
                true => owed.new.clone(),
                false => owed.new.join(below),
            })
        });
        let name_here = renamed.as_deref().unwrap_or(file);
        let mut rules = rules.iter();
        every_row || rules.any(|rules| rules.should_ignore_kind(name_here, false))
    };
    // A file that is gone from its name, and a new one here that the rules hide
    // has its size and its time: it got that name before the cloud knew. Another
    // file with both keeps a cloud copy too much, and no file is lost. A row that
    // lost its time, because a program wrote into the file, has the size only.
    let hidden_sizes: std::collections::BTreeSet<u64> = (pass.hidden_changes.iter())
        .map(|(size, _)| *size)
        .collect();
    let has_a_hidden_name = |file: &Path, version: &Option<SizeAndTime>, size: Option<u64>| {
        let looks_like_it = match (version, size) {
            (Some(version), _) => pass.hidden_changes.contains(version),
            (None, Some(size)) => hidden_sizes.contains(&size),
            (None, None) => false,
        };
        looks_like_it && !crate::name_collision::exactly_present(file)
    };
    let is_of_the_pass = |file: &Path| {
        let folder = pass.folder.as_deref();
        folder.is_none_or(|folder| file.starts_with(folder))
    };
    if pass.after.is_none() {
        // The object that such an upload left is no evidence either.
        for (file, _) in state_db.upload_records()? {
            if is_of_the_pass(&file) && hides(&file) {
                state_db.forget_upload_record(&file)?;
            }
        }
    }
    let files =
        state_db.files_with_evidence(pass.folder.as_deref(), pass.after.as_deref(), limit)?;
    let mut hidden = Vec::with_capacity(files.len());
    for (file, version) in &files {
        // The user answered that this cloud file goes, and the question named
        // it. Its row is what the answer rests on.
        let row = match version {
            Some(_) => None,
            None => state_db.sync_index(file)?,
        };
        let is_of_an_answer = match &row {
            Some(row) => state_db.is_row_of_a_look(row)?,
            None => false,
        };
        let size = row.map(|row| row.size_bytes);
        hidden.push(!is_of_an_answer && (hides(file) || has_a_hidden_name(file, version, size)));
    }
    let mut first = 0;
    while let Some(is_hidden) = hidden.get(first) {
        let alike = hidden[first..].iter().take_while(|one| *one == is_hidden);
        let next = first + alike.count();
        if *is_hidden {
            // Each row with evidence between the first and the last of these is
            // one of them, so one statement marks them all.
            state_db.mark_files_hidden_by_a_rule(&files[first].0, &files[next - 1].0, at)?;
        }
        first = next;
    }
    let is_over = files.len() < limit;
    pass.after = files
        .into_iter()
        .last()
        .map(|(file, _)| file)
        .or(pass.after.take());
    Ok(is_over)
}

/// [`mark_a_part`] for every row and the rules in force, as a runtime does it.
#[cfg(test)]
pub(crate) fn mark_all(
    state_db: &mut DurableStateDb,
    filter: &crate::fs_events::SharedEventPathFilter,
    at: SystemTime,
) {
    let number = filter.rules_number();
    filter.with_rules_between(number - 1, number, |rules| {
        assert_eq!(rules.len(), 1, "the rules in force");
        let mut pass = Pass {
            upto: number,
            ..Pass::default()
        };
        mark_a_part(state_db, rules, &mut pass, usize::MAX, at).expect("marks");
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path_filter::EventPathFilterOptions;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn the_parts_mark_each_row_that_a_rule_hides_and_no_other() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("root");
        let rules = EventPathFilter::for_watch_root(
            &root,
            &EventPathFilterOptions {
                post_user_rules: ["renders/", "*.log", "notes", "!notes/"]
                    .map(String::from)
                    .to_vec(),
                ..Default::default()
            },
        );
        let rows = [
            ("photos/a.txt", false),
            ("photos/notes", true),
            ("photos/other/notes/a.txt", false),
            ("photos/renders/deep/out.png", true),
            ("photos/renders/out.png", true),
            ("photos/today.log", true),
            ("renders.txt", false),
            ("renders/beside.png", true),
        ];
        let at = UNIX_EPOCH + Duration::from_secs(1);
        for limit in [1, 2, 3, 100] {
            let mut state_db = DurableStateDb::open_in_memory().expect("state db");
            for (name, _) in rows {
                state_db
                    .set_sync_index(&root.join(name), "hash", 1, None, None, "op", at)
                    .expect("row");
            }
            for name in ["photos/renders/sent.png", "photos/sent.txt"] {
                let upload = ("op-1".to_string(), "hash".to_string());
                state_db
                    .set_upload_record(&root.join(name), &[upload], at)
                    .expect("record of an upload");
            }

            let mut pass = Pass {
                upto: 1,
                ..Pass::default()
            };
            while !mark_a_part(&mut state_db, &[&rules], &mut pass, limit, at).expect("marks") {}

            for (name, hidden) in rows {
                let marked = state_db.sync_index_was_hidden_by_a_rule(&root.join(name));
                assert_eq!(marked.expect("row"), hidden, "{name}, {limit} in one part");
            }
            let records: Vec<_> = state_db.upload_records().expect("records");
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].0, root.join("photos/sent.txt"));
        }
    }

    /// The user answered that the cloud folder at the name of a file goes, and
    /// the question named the hidden file in it. The removal rests on the row
    /// that the answer wrote, so rules that come before it runs leave that row
    /// as it is.
    #[test]
    fn the_row_of_an_answer_gets_no_mark() {
        use crate::type_mismatch::{DECISION_KIND, OPTION_PREFER_LOCAL};
        let temp = tempfile::TempDir::new().expect("temp dir");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("root");
        let options = EventPathFilterOptions {
            post_user_rules: vec!["*.log".to_string()],
            ..Default::default()
        };
        let rules = EventPathFilter::for_watch_root(&root, &options);
        let mut state_db = DurableStateDb::open_in_memory().expect("state db");
        let (asked, at) = (UNIX_EPOCH, UNIX_EPOCH + Duration::from_secs(1));
        let notes = root.join("notes");
        let option = crate::state_db::DecisionOption {
            key: OPTION_PREFER_LOCAL.to_string(),
            label: "Keep This One".to_string(),
        };
        let id = state_db
            .create_decision(
                DECISION_KIND,
                crate::state_db::DecisionScope::Path,
                Some(&notes),
                "which one stays?",
                &[option],
                &serde_json::json!({}),
                asked,
            )
            .expect("question");
        state_db
            .resolve_decision(id, OPTION_PREFER_LOCAL, asked)
            .expect("answer");
        let (named, synced) = (notes.join("today.log"), root.join("other.log"));
        state_db
            .set_sync_index_from_a_look(&named, 1, asked, None, None, None, at)
            .expect("the row of the look");
        state_db.mark_decision_applied(id, at).expect("applied");
        state_db
            .set_sync_index(&synced, "hash", 1, None, None, "op", at)
            .expect("row");

        let mut pass = Pass {
            upto: 1,
            ..Pass::default()
        };
        assert!(mark_a_part(&mut state_db, &[&rules], &mut pass, 100, at).expect("marks"));

        for (file, hidden) in [(&named, false), (&synced, true)] {
            let marked = state_db.sync_index_was_hidden_by_a_rule(file);
            assert_eq!(marked.expect("row"), hidden, "{}", file.display());
        }
    }
}
