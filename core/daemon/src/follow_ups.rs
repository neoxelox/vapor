//! The work a provider still owes after a write, kept across a stop
//! of the daemon.
//!
//! A provider can owe work for a write that landed. Google Drive reads
//! the versions of a file after a guarded overwrite of it, and copies
//! back a version that the overwrite replaced unseen. It also reads
//! the name of a file or a folder that it made, and takes its object
//! out again when another device made the same one first. The provider
//! holds that work in memory, and it gives the engine one record of
//! text for each piece. This module stores the records in the state
//! database of the profile, hands them back to the provider at the
//! next start, and removes each one when the provider says that its
//! work ended.
//!
//! The engine never reads a record. The key of its entry names the
//! provider that owes the work, and ends with a hash of the text, so
//! the same text names the same entry in every run, and no provider
//! gets a record of another kind.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::SystemTime;

use sha2::{Digest, Sha256};
use vapor_providers::{FollowUpChange, Provider, RemoteEntry, RemoteEntryKind, RemotePath};
use vapor_shared::constants;

use crate::state_db::{DurableStateDb, StateDbError};

/// Hands the stored records of `provider` to it, and forgets the ones
/// it does not take. Called one time for a provider, before its first
/// tick.
///
/// The records of another provider stay stored until the profile adopts
/// a cloud root of this one: a provider that is set back before that
/// goes on with its work.
pub(crate) fn resume(
    state_db: &mut DurableStateDb,
    provider: &dyn Provider,
) -> Result<(), StateDbError> {
    if crate::root_identity::adopted_cloud_provider(state_db)?.as_deref() == Some(provider.name()) {
        // A worker of the provider before can report its record after
        // the adoption.
        let ended = state_db.in_one_write(|state_db| {
            end_the_records_of_other_providers(state_db, provider.name())
        })?;
        log_the_end_of_records(provider.name(), ended);
    }
    let stored = state_db.states_with_prefix(&key_prefix(provider.name()))?;
    if stored.is_empty() {
        return Ok(());
    }
    let not_taken =
        provider.resume_follow_ups(stored.into_iter().map(|entry| entry.value).collect());
    for record in &not_taken {
        state_db.delete_state(&state_key(provider.name(), record))?;
    }
    if !not_taken.is_empty() {
        crate::logging::info(
            "Forgot the work of an earlier run that the provider does not take back",
            &[("records", not_taken.len().to_string())],
        );
    }
    Ok(())
}

/// Ends the work that every provider but `provider` still owes: the
/// profile adopted a cloud root of `provider`, and those records name a
/// cloud that it no longer syncs. Returns how many, for
/// [`log_the_end_of_records`] once the write holds.
pub(crate) fn end_the_records_of_other_providers(
    state_db: &mut DurableStateDb,
    provider: &str,
) -> Result<usize, StateDbError> {
    let own = key_prefix(provider);
    let mut ended = 0_usize;
    for entry in state_db.states_with_prefix(constants::provider::FOLLOW_UP_STATE_KEY_PREFIX)? {
        if !entry.key.starts_with(&own) {
            state_db.delete_state(&entry.key)?;
            ended += 1;
        }
    }
    Ok(ended)
}

/// One line for the records that an adoption of a cloud root of
/// `provider` ended, and none for none.
pub(crate) fn log_the_end_of_records(provider: &str, ended: usize) {
    if ended > 0 {
        crate::logging::warning(
            "The profile syncs with another provider now; dropped the work that the provider before it still owed",
            &[
                ("provider", provider.to_string()),
                ("records", ended.to_string()),
            ],
        );
    }
}

/// Tells `provider` of each upload that a record holds and whose
/// outcome no run stored, when the index row of its path is not newer
/// (`Provider::note_unrecorded_write`). The provider finds out itself
/// whether the write landed, and what it replaced. Called one time for a provider, at its first tick with a
/// ready cloud root, after the stored ids went back to it. A start with
/// no record calls nothing.
///
/// The record decides, and not the object at the path: another device
/// can have written over the upload since, and the content of the last
/// sync can be back. Only the newest upload of a record is told, with
/// the time when it was recorded. A path with no row is a create, which
/// the first look at the path tells the provider of.
///
/// The provider also gets the op-id of every upload in the records: the cloud can
/// still carry one out (`Provider::restore_uploads_with_no_answer`).
pub(crate) fn note_lost_uploads(
    state_db: &DurableStateDb,
    provider: &dyn Provider,
    local_root: Option<&Path>,
) -> Result<(), StateDbError> {
    let Some(local_root) = local_root else {
        return Ok(());
    };
    let records = state_db.upload_records()?;
    // A path keeps its last tries, and an object that they write into more of them.
    let mut op_ids: BTreeSet<String> = state_db.uploads_asked()?.into_iter().collect();
    let tries = records.iter().flat_map(|(_, record)| &record.uploads);
    op_ids.extend(tries.map(|(op_id, _)| op_id.clone()));
    if !op_ids.is_empty() {
        provider.restore_uploads_with_no_answer(op_ids.into_iter().collect());
    }
    let mut told = 0_usize;
    for (path, record) in records {
        let Some((op_id, sent_hash)) = record.uploads.first() else {
            continue;
        };
        let Some(row) = state_db.synced_row(&path)? else {
            continue;
        };
        // The row can still name the object that was at the path before, and hold an older
        // text than the one that the upload goes over.
        let asked = state_db.upload_asked_anywhere(op_id)?;
        let base_hash = asked
            .as_ref()
            .and_then(|(_, upload)| upload.base_hash.as_ref());
        let base_hash = base_hash.unwrap_or(&row.content_hash);
        // A row written after the record stored an outcome since.
        if row.updated_at > record.recorded_at
            || row.last_op_id == *op_id
            || base_hash.is_empty()
            || base_hash == sent_hash
        {
            continue;
        }
        let remote = match state_db.alias_remote_for_local(&path)? {
            Some(text) => RemotePath::new(text).ok(),
            None => RemotePath::from_local(local_root, &path),
        };
        let Some(remote) = remote else {
            continue;
        };
        provider.note_unrecorded_write(
            &remote,
            asked.as_ref().map(|(object, _)| object.as_str()),
            base_hash,
            sent_hash,
            op_id,
            record.left_after(op_id),
        );
        told += 1;
    }
    if told > 0 {
        crate::logging::info(
            "Told the provider of uploads whose outcome no run stored",
            &[("uploads", told.to_string())],
        );
    }
    Ok(())
}

/// Tells `provider` of each removal that was out when the daemon stopped
/// (`Provider::note_unrecorded_deletion`). Called one time in a run, at its first
/// tick with a ready cloud root. What the provider reports then is saved with that
/// tick, and so is that each of them is told.
pub(crate) fn note_lost_removals(
    state_db: &mut DurableStateDb,
    provider: &dyn Provider,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let mut told = 0_usize;
    for (id, op_id, seen) in state_db.removals_that_a_stop_cut_off(now)? {
        let Ok(path) = RemotePath::new(&seen.path) else {
            continue;
        };
        let seen = RemoteEntry {
            path,
            kind: match seen.is_folder {
                true => RemoteEntryKind::Directory,
                false => RemoteEntryKind::File,
            },
            size_bytes: seen.size,
            modified_at: SystemTime::UNIX_EPOCH,
            content_hash: seen.content_hash,
            op_id: None,
            tag_is_of_a_move: false,
            id: Some(id),
        };
        provider.note_unrecorded_deletion(&seen, &op_id);
        told += 1;
    }
    if told > 0 {
        crate::logging::info(
            "Told the provider of removals that a stop of the daemon cut off",
            &[("removals", told.to_string())],
        );
    }
    Ok(())
}

/// Tells `provider` of each move that was out when the daemon stopped
/// (`Provider::note_unrecorded_move`), as [`note_lost_removals`] does for a removal.
pub(crate) fn note_lost_moves(
    state_db: &mut DurableStateDb,
    provider: &dyn Provider,
    local_root: Option<&Path>,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let Some(local_root) = local_root else {
        return Ok(());
    };
    let mut told = 0_usize;
    for cut_off in state_db.moves_that_a_stop_cut_off(now)? {
        let in_the_cloud = |path: &Path| match state_db.alias_remote_for_local(path)? {
            Some(text) => Ok::<_, StateDbError>(RemotePath::new(text).ok()),
            None => Ok(RemotePath::from_local(local_root, path)),
        };
        if let (Some(from), Some(to)) = (in_the_cloud(&cut_off.from)?, in_the_cloud(&cut_off.to)?) {
            provider.note_unrecorded_move(&cut_off.id, &from, &to, &cut_off.op_id);
            told += 1;
        }
    }
    if told > 0 {
        crate::logging::info(
            "Told the provider of moves that a stop of the daemon cut off",
            &[("moves", told.to_string())],
        );
    }
    Ok(())
}

/// Writes what the provider reported (`Provider::take_follow_up_changes`):
/// a record that started is stored, and one that finished is removed.
/// The runtime calls it at the end of each tick, inside the batch of
/// the tick, so the record of a write is saved with the sync index row
/// of that write. `provider` is the name of the one that reported them.
pub(crate) fn store(
    state_db: &mut DurableStateDb,
    provider: &str,
    changes: Vec<FollowUpChange>,
    now: SystemTime,
) -> Result<(), StateDbError> {
    if changes.is_empty() {
        return Ok(());
    }
    let mut stored =
        state_db.count_states_with_prefix(constants::provider::FOLLOW_UP_STATE_KEY_PREFIX)?;
    let (mut too_long, mut over_the_limit) = (0_usize, 0_usize);
    for change in changes {
        match change {
            FollowUpChange::Started(record) => {
                if record.len() > constants::state::MAX_STATE_VALUE_LENGTH {
                    too_long += 1;
                } else if stored >= constants::provider::FOLLOW_UPS_STORED_MAX {
                    over_the_limit += 1;
                } else {
                    state_db.set_state(&state_key(provider, &record), &record, now)?;
                    stored += 1;
                }
            }
            FollowUpChange::Finished(record) => {
                if state_db.delete_state(&state_key(provider, &record))? {
                    stored = stored.saturating_sub(1);
                }
            }
        }
    }
    // One line for one tick, however many records it is about.
    if too_long + over_the_limit > 0 {
        crate::logging::warning(
            "Could not store work that a provider owes after a write; the work runs in this daemon, and a stop of the daemon loses it",
            &[
                ("too_long_for_an_entry", too_long.to_string()),
                ("over_the_stored_limit", over_the_limit.to_string()),
                ("stored_records", stored.to_string()),
            ],
        );
    }
    Ok(())
}

/// What the key of each record of `provider` starts with.
fn key_prefix(provider: &str) -> String {
    format!(
        "{}{provider}.",
        constants::provider::FOLLOW_UP_STATE_KEY_PREFIX
    )
}

/// The key of the entry that holds `record` of `provider`.
fn state_key(provider: &str, record: &str) -> String {
    let digest = Sha256::digest(record.as_bytes());
    let mut key = key_prefix(provider);
    for byte in &digest[..16] {
        key.push_str(&format!("{byte:02x}"));
    }
    key
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use vapor_providers::{
        ChangesPoll, DownloadRequest, ProviderCapabilities, ProviderError, RemoteEntry, RemotePath,
        TransferSession, UploadRequest,
    };

    use super::*;

    fn at(millis: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(millis)
    }

    /// A provider that owes what a test says, and takes back every
    /// record but the ones named in `refuses`. Its name is `kind`, or
    /// one that is no provider kind.
    #[derive(Default)]
    struct OwingProvider {
        changes: Mutex<Vec<FollowUpChange>>,
        resumed: Mutex<Vec<String>>,
        /// The uploads that a start said got no answer.
        no_answer: Mutex<Vec<String>>,
        /// The moves that a start said a stop cut off: the object, and both places.
        cut_off: Mutex<Vec<[String; 3]>>,
        refuses: Vec<String>,
        kind: Option<&'static str>,
    }

    impl OwingProvider {
        fn report(&self, change: FollowUpChange) {
            self.changes.lock().expect("lock").push(change);
        }
    }

    impl Provider for OwingProvider {
        fn name(&self) -> &'static str {
            self.kind.unwrap_or("owing")
        }
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::GDRIVE_MVP
        }
        fn ensure_cloud_root(&self, _cloud_root: &str) -> Result<(), ProviderError> {
            Ok(())
        }
        fn take_cloud_root(
            &self,
            _cloud_root: &str,
            _identity: Option<&str>,
        ) -> Result<Option<String>, ProviderError> {
            Ok(None)
        }
        fn enumerate(&self, _directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
            Ok(Vec::new())
        }
        fn stat(&self, _path: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
            Ok(None)
        }
        fn content_hash(&self, _path: &RemotePath) -> Result<String, ProviderError> {
            Err(ProviderError::not_found("no object"))
        }
        fn begin_upload(
            &self,
            _request: UploadRequest,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            Err(ProviderError::permanent("no uploads"))
        }
        fn begin_download(
            &self,
            _request: DownloadRequest,
        ) -> Result<Box<dyn TransferSession>, ProviderError> {
            Err(ProviderError::permanent("no downloads"))
        }
        fn delete(
            &self,
            _path: &RemotePath,
            _op_id: &str,
            _seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
            Ok(vapor_providers::DeleteOutcome::Removed)
        }
        fn poll_changes(
            &self,
            _cursor: Option<&str>,
            _max_changes: usize,
        ) -> Result<ChangesPoll, ProviderError> {
            Ok(ChangesPoll::CursorExpired)
        }
        fn take_follow_up_changes(&self) -> Vec<FollowUpChange> {
            std::mem::take(&mut self.changes.lock().expect("lock"))
        }
        fn resume_follow_ups(&self, records: Vec<String>) -> Vec<String> {
            let (refused, taken) = records
                .into_iter()
                .partition(|record| self.refuses.contains(record));
            *self.resumed.lock().expect("lock") = taken;
            refused
        }
        fn restore_uploads_with_no_answer(&self, op_ids: Vec<String>) {
            self.no_answer.lock().expect("lock").extend(op_ids);
        }
        fn note_unrecorded_move(&self, id: &str, from: &RemotePath, to: &RemotePath, _: &str) {
            let told = [id, from.as_str(), to.as_str()].map(str::to_string);
            self.cut_off.lock().expect("lock").push(told);
        }
    }

    /// Stores what `provider` reported, as the runtime does.
    fn save(
        state_db: &mut DurableStateDb,
        provider: &OwingProvider,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        store(
            state_db,
            provider.name(),
            provider.take_follow_up_changes(),
            now,
        )
    }

    fn stored(state_db: &DurableStateDb) -> Vec<String> {
        state_db
            .states_with_prefix(constants::provider::FOLLOW_UP_STATE_KEY_PREFIX)
            .expect("list")
            .into_iter()
            .map(|entry| entry.value)
            .collect()
    }

    #[test]
    fn a_start_names_every_upload_whose_outcome_no_run_stored() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let root = Path::new("/sync");
        let sent = |op_id: &str| (op_id.to_string(), format!("hash-of-{op_id}"));
        // Two tries of one file and one of another. No row: both files are new.
        for (name, uploads) in [
            ("a.txt", vec![sent("op-2"), sent("op-1")]),
            ("b.txt", vec![sent("op-3")]),
        ] {
            let kept = state_db.set_upload_record(&root.join(name), &uploads, at(10));
            assert!(kept.expect("a record"));
        }

        // An older try of the first one is on record for its object only.
        for op_id in ["op-0", "op-1"] {
            let asked = state_db.record_upload_asked("id-a", op_id, "base", "hash", at(10));
            asked.expect("a record");
        }

        let provider = OwingProvider::default();
        note_lost_uploads(&state_db, &provider, Some(root)).expect("a start");

        let told = provider.no_answer.lock().expect("lock").clone();
        assert_eq!(told, ["op-0", "op-1", "op-2", "op-3"]);
    }

    /// A file can have another name here than in the cloud. The provider makes the folder
    /// again that the path in the cloud names, so the start tells that one.
    #[test]
    fn a_start_names_a_move_by_its_places_in_the_cloud() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let root = Path::new("/sync");
        let copy = root.join("docs/readme~conflict-1.md");
        let paths = (copy.as_path(), &*root.join("old/readme.md"));
        (state_db.record_move_asked("id-a", "op-1", paths, at(10))).expect("a record");
        (state_db.record_name_alias("docs/Readme.md", &copy, "hash", at(10))).expect("an alias");

        let provider = OwingProvider::default();
        note_lost_moves(&mut state_db, &provider, Some(root), at(20)).expect("a start");

        let told = provider.cut_off.lock().expect("lock").clone();
        assert_eq!(told, [["id-a", "docs/Readme.md", "old/readme.md"]]);
    }

    #[test]
    fn a_record_is_stored_until_the_provider_reports_its_end() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let provider = OwingProvider::default();

        provider.report(FollowUpChange::Started("check a".to_string()));
        provider.report(FollowUpChange::Started("check b".to_string()));
        save(&mut state_db, &provider, at(10)).expect("store");
        assert_eq!(stored(&state_db), ["check a", "check b"]);

        // Nothing new: nothing is written, and nothing is lost.
        save(&mut state_db, &provider, at(20)).expect("store");
        assert_eq!(stored(&state_db), ["check a", "check b"]);

        provider.report(FollowUpChange::Finished("check a".to_string()));
        save(&mut state_db, &provider, at(30)).expect("store");
        assert_eq!(stored(&state_db), ["check b"]);

        // A record that starts and ends between two saves leaves
        // nothing, and the end of a record that is not stored is no
        // error.
        provider.report(FollowUpChange::Started("check c".to_string()));
        provider.report(FollowUpChange::Finished("check c".to_string()));
        provider.report(FollowUpChange::Finished("never stored".to_string()));
        save(&mut state_db, &provider, at(40)).expect("store");
        assert_eq!(stored(&state_db), ["check b"]);
    }

    #[test]
    fn a_record_that_takes_the_place_of_another_leaves_one_record_at_every_step() {
        // A provider reports a record before a write and puts another
        // one in its place when the write has an outcome: the new
        // record first, then the end of the old one. Each change is a
        // write of its own at a clean stop, so a stop between any two
        // must find a record of that write.
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let provider = OwingProvider::default();
        provider.report(FollowUpChange::Started("before the write".to_string()));
        save(&mut state_db, &provider, at(10)).expect("store");
        assert_eq!(stored(&state_db), ["before the write"]);

        provider.report(FollowUpChange::Started("with the outcome".to_string()));
        save(&mut state_db, &provider, at(20)).expect("store");
        assert_eq!(stored(&state_db), ["before the write", "with the outcome"]);
        provider.report(FollowUpChange::Finished("before the write".to_string()));
        save(&mut state_db, &provider, at(30)).expect("store");
        assert_eq!(stored(&state_db), ["with the outcome"]);

        // In one tick the three changes leave the same.
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        provider.report(FollowUpChange::Started("before the write".to_string()));
        provider.report(FollowUpChange::Started("with the outcome".to_string()));
        provider.report(FollowUpChange::Finished("before the write".to_string()));
        save(&mut state_db, &provider, at(40)).expect("store");
        assert_eq!(stored(&state_db), ["with the outcome"]);
    }

    #[test]
    fn the_stored_records_go_back_to_the_provider_and_the_ones_it_refuses_are_forgotten() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let earlier = OwingProvider::default();
        for (record, when) in [("oldest", 10), ("unreadable", 20), ("newest", 30)] {
            earlier.report(FollowUpChange::Started(record.to_string()));
            save(&mut state_db, &earlier, at(when)).expect("store");
        }

        let provider = OwingProvider {
            refuses: vec!["unreadable".to_string()],
            ..OwingProvider::default()
        };
        resume(&mut state_db, &provider).expect("resume");
        assert_eq!(
            *provider.resumed.lock().expect("lock"),
            ["oldest", "newest"],
            "oldest first"
        );
        assert_eq!(stored(&state_db), ["oldest", "newest"]);
    }

    fn owing(kind: &'static str) -> OwingProvider {
        OwingProvider {
            kind: Some(kind),
            ..OwingProvider::default()
        }
    }

    /// The profile adopts a cloud root of `kind`.
    fn adopt(state_db: &mut DurableStateDb, kind: &str, now: SystemTime) {
        let root = format!("/{kind}");
        crate::root_identity::adopt_cloud(state_db, kind, &root, &root, now).expect("adopt");
    }

    #[test]
    fn a_provider_gets_its_own_records_and_an_adoption_ends_those_of_the_one_before() {
        let (drive, disk) = (constants::provider::GDRIVE, constants::provider::FILESYSTEM);
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        adopt(&mut state_db, drive, at(5));
        let earlier = owing(drive);
        for (record, when) in [("check a", 10), ("check b", 20)] {
            earlier.report(FollowUpChange::Started(record.to_string()));
            save(&mut state_db, &earlier, at(when)).expect("store");
        }

        // The profile has another provider, which did not adopt its
        // cloud root yet, and stores work of its own before it does.
        let other = owing(disk);
        resume(&mut state_db, &other).expect("resume");
        assert!(other.resumed.lock().expect("lock").is_empty());
        other.report(FollowUpChange::Started("new root".to_string()));
        save(&mut state_db, &other, at(30)).expect("store");
        assert_eq!(stored(&state_db), ["check a", "check b", "new root"]);

        // A daemon that starts again there gives each provider its own:
        // the new one, and the one before when the user sets it back.
        let other = owing(disk);
        resume(&mut state_db, &other).expect("the next start");
        assert_eq!(*other.resumed.lock().expect("lock"), ["new root"]);
        let set_back = owing(drive);
        let mut copy = DurableStateDb::open_in_memory().expect("open");
        adopt(&mut copy, drive, at(5));
        for entry in state_db
            .states_with_prefix(constants::provider::FOLLOW_UP_STATE_KEY_PREFIX)
            .expect("list")
        {
            copy.set_state(&entry.key, &entry.value, entry.updated_at)
                .expect("copy");
        }
        resume(&mut copy, &set_back).expect("resume");
        assert_eq!(
            *set_back.resumed.lock().expect("lock"),
            ["check a", "check b"]
        );

        // The adoption ends the work of the provider before, and no
        // other.
        adopt(&mut state_db, disk, at(40));
        assert_eq!(stored(&state_db), ["new root"]);

        // So does a start, for a record that came after the adoption.
        earlier.report(FollowUpChange::Started("late".to_string()));
        save(&mut state_db, &earlier, at(50)).expect("store");
        assert_eq!(stored(&state_db), ["new root", "late"]);
        resume(&mut state_db, &owing(disk)).expect("resume");
        assert_eq!(stored(&state_db), ["new root"]);
    }

    const CHILD: &str = "follow_ups::tests::the_child_changes_the_provider";

    /// Run by the test below, in a process of its own: a profile that
    /// owes nothing changes its provider, then one that owes two
    /// records. The first try of each adoption fails.
    #[test]
    #[ignore = "the child of the test below"]
    fn the_child_changes_the_provider() {
        let (drive, disk) = (constants::provider::GDRIVE, constants::provider::FILESYSTEM);
        for records in [&[][..], &["check a", "check b"]] {
            let mut state_db = DurableStateDb::open_in_memory().expect("open");
            adopt(&mut state_db, drive, at(5));
            let earlier = owing(drive);
            for record in records {
                earlier.report(FollowUpChange::Started(record.to_string()));
            }
            save(&mut state_db, &earlier, at(10)).expect("store");
            resume(&mut state_db, &owing(disk)).expect("resume");
            // An adoption that the database does not take ends nothing,
            // and says nothing.
            state_db.fail_writes(
                "INSERT",
                "state_entries",
                &format!("NEW.key = '{}'", constants::state::CLOUD_ROOT_PATH_KEY),
            );
            crate::root_identity::adopt_cloud(&mut state_db, disk, "/disk", "id", at(15))
                .expect_err("the write fails");
            state_db.clear_write_faults();
            assert_eq!(stored(&state_db), records);
            adopt(&mut state_db, disk, at(20));
            resume(&mut state_db, &owing(disk)).expect("the next start");
        }
    }

    #[test]
    fn the_end_of_the_records_at_a_change_of_the_provider_is_one_warning_with_their_number() {
        use constants::runtime::{DAEMON_LOG_FILE_NAME, LOGS_DIRECTORY_NAME};
        let runtime = tempfile::TempDir::new().expect("runtime directory");
        let output = std::process::Command::new(std::env::current_exe().expect("this binary"))
            .args(["--ignored", "--exact", CHILD])
            .env(constants::env::VAPOR_DIR, runtime.path())
            .output()
            .expect("the child runs");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let log = runtime
            .path()
            .join(LOGS_DIRECTORY_NAME)
            .join(DAEMON_LOG_FILE_NAME);
        let log = std::fs::read_to_string(log).expect("the log of the child");
        let warnings: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("[WARNING]"))
            .collect();
        assert_eq!(warnings.len(), 1, "{log}");
        for part in ["another provider", "provider=filesystem", "records=2"] {
            assert!(warnings[0].contains(part), "no {part:?} in {}", warnings[0]);
        }
    }

    #[test]
    fn the_provider_of_a_profile_that_does_not_run_leaves_the_records_stored() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let earlier = OwingProvider::default();
        earlier.report(FollowUpChange::Started("check a".to_string()));
        save(&mut state_db, &earlier, at(10)).expect("store");

        let stand_in = vapor_providers::suspended_provider();
        resume(&mut state_db, stand_in.as_ref()).expect("resume");
        assert_eq!(stored(&state_db), ["check a"]);
    }

    #[test]
    fn the_store_is_bounded_in_count_and_in_the_length_of_a_record() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let provider = OwingProvider::default();
        for index in 0..constants::provider::FOLLOW_UPS_STORED_MAX {
            provider.report(FollowUpChange::Started(format!("check {index}")));
        }
        provider.report(FollowUpChange::Started("one too many".to_string()));
        provider.report(FollowUpChange::Started(
            "x".repeat(constants::state::MAX_STATE_VALUE_LENGTH + 1),
        ));
        save(&mut state_db, &provider, at(10)).expect("store");
        assert_eq!(
            stored(&state_db).len(),
            constants::provider::FOLLOW_UPS_STORED_MAX
        );
        assert!(!stored(&state_db).contains(&"one too many".to_string()));

        // The end of a stored record makes room for the next one.
        provider.report(FollowUpChange::Finished("check 0".to_string()));
        provider.report(FollowUpChange::Started("fits again".to_string()));
        save(&mut state_db, &provider, at(20)).expect("store");
        assert!(stored(&state_db).contains(&"fits again".to_string()));
        assert_eq!(
            stored(&state_db).len(),
            constants::provider::FOLLOW_UPS_STORED_MAX
        );
    }
}
