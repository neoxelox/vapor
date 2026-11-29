//! Root identity: the check that the folders a profile syncs are the
//! folders it adopted, so an unplugged volume, an empty folder at a
//! mount point, or a re-created cloud folder is never mirrored as
//! "everything was deleted".
//!
//! Each side carries an identity: the local root a hidden
//! `.vapor-root` marker, the cloud root whatever the provider offers
//! (the same marker on a filesystem-backed root, the folder id on
//! Google Drive). The profile records both at adoption and compares at
//! every start and on a cadence. A root that is missing is waited for,
//! never re-created; a root that is present without the recorded
//! identity opens a `root-replaced` decision, and the profile holds
//! until the user answers `reattach` (merge without deleting anything)
//! or the original root returns.
//!
//! Next to each identity the profile records where it adopted the
//! root. A cloud place that the configuration names later, and that
//! holds no folder, is a folder that the user set, which is not the
//! adopted root gone missing: the profile makes and adopts it. A
//! profile that takes another folder as one of its roots drops its
//! sync index, which describes the folders that it had, and a local
//! root at another path takes the queue with it. Design:
//! `docs/architecture/data-flow.md` §Root identity.

use std::path::Path;
use std::time::SystemTime;

use vapor_providers::root_marker;
use vapor_shared::constants;

use crate::state_db::{DurableStateDb, StateDbError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootStatus {
    /// Present and carrying the recorded identity (or just adopted).
    Ready,
    /// Not there. Waited for; never re-created once adopted.
    Missing,
    /// Present, but not the root the profile adopted.
    Replaced {
        expected: String,
        found: Option<String>,
    },
    /// Could not be asked (a network failure, a permission); nothing
    /// changes until it can be.
    Unreachable(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootSide {
    Local,
    Cloud,
}

impl RootSide {
    pub fn label(self) -> &'static str {
        match self {
            RootSide::Local => "local",
            RootSide::Cloud => "cloud",
        }
    }

    fn state_key(self) -> &'static str {
        match self {
            RootSide::Local => constants::state::LOCAL_ROOT_IDENTITY_KEY,
            RootSide::Cloud => constants::state::CLOUD_ROOT_IDENTITY_KEY,
        }
    }

    fn place_key(self) -> &'static str {
        match self {
            RootSide::Local => constants::state::LOCAL_ROOT_PATH_KEY,
            RootSide::Cloud => constants::state::CLOUD_ROOT_PATH_KEY,
        }
    }
}

/// The identity a profile recorded for one side. An empty string means
/// the side was adopted but offers no identity (a backend without one),
/// so no check is possible there.
pub fn recorded_identity(
    state_db: &DurableStateDb,
    side: RootSide,
) -> Result<Option<String>, StateDbError> {
    Ok(state_db.state(side.state_key())?.map(|entry| entry.value))
}

pub fn record_identity(
    state_db: &mut DurableStateDb,
    side: RootSide,
    identity: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    state_db
        .set_state(side.state_key(), identity, now)
        .map(|_| ())
}

/// Where the profile adopted `side`. `None` before an adoption, and for
/// a root that a build adopted which recorded no place: such a root
/// reads as "still at the same place".
fn recorded_place(
    state_db: &DurableStateDb,
    side: RootSide,
) -> Result<Option<String>, StateDbError> {
    Ok(state_db.state(side.place_key())?.map(|entry| entry.value))
}

/// Records where the adopted local root is: `root`, with its links
/// resolved, as the paths of the sync index and of the queue start.
/// When the profile adopted its root at another path, everything that
/// it holds about the files of that folder goes in the same write
/// ([`DurableStateDb::forget_the_local_folder`]). Returns whether it
/// did. The folder at `root` is the adopted one when this is called:
/// the user answered for it, or it carries the recorded marker.
pub fn settle_local_path(
    state_db: &mut DurableStateDb,
    root: &Path,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    // A state value is text. A root that is none has no record, and
    // reads as a root of an older build.
    let Some(text) = root.to_str() else {
        return Ok(false);
    };
    let recorded = recorded_place(state_db, RootSide::Local)?;
    // The text decides, and not whether the two name one folder: the
    // rows are keyed by the text of the path. The same folder under
    // another spelling (a root whose capitals changed on a volume that
    // folds case, a link where the folder was) leaves every row under
    // a path that nothing reads.
    let moved = recorded.as_deref().is_some_and(|recorded| recorded != text);
    state_db.in_one_write(|state_db| {
        if moved {
            let (rows, intents) = state_db.forget_the_local_folder(now)?;
            crate::logging::info(
                "The local root is at another path; dropped the sync index and the queue of the path before",
                &[
                    ("from", recorded.clone().unwrap_or_default()),
                    ("to", text.to_string()),
                    ("index_rows", rows.to_string()),
                    ("queued_intents", intents.to_string()),
                ],
            );
        } else {
            // What the profile queued while its configuration named a
            // folder that it never took.
            let strangers = state_db.discard_queued_outside(root)?;
            if strangers > 0 {
                crate::logging::info(
                    "Dropped queued intents for paths outside the local root",
                    &[
                        ("root", text.to_string()),
                        ("queued_intents", strangers.to_string()),
                    ],
                );
            }
        }
        if recorded.as_deref() != Some(text) {
            state_db.set_state(RootSide::Local.place_key(), text, now)?;
        }
        Ok(moved)
    })
}

/// The place of a cloud root as one state value: the provider on the
/// first line, then the folder path. A path alone does not say where a
/// folder is: `/Vapor` of one provider is no folder of another.
fn cloud_place(provider: &str, cloud_root: &str) -> String {
    format!("{provider}\n{cloud_root}")
}

/// Whether the record `place` names `cloud_root` of `provider`. Two
/// spellings of one path (a slash at the end) are one place.
fn is_cloud_place(place: &str, provider: &str, cloud_root: &str) -> bool {
    place
        .split_once('\n')
        .is_some_and(|(recorded_provider, recorded_root)| {
            recorded_provider == provider && Path::new(recorded_root) == Path::new(cloud_root)
        })
}

/// What a profile recorded about the cloud root that it adopted, set
/// against the cloud root that the configuration names now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdoptedCloudRoot {
    pub identity: String,
    /// The configuration names another place than the adopted one:
    /// another path, or another provider. The user set it. A root that
    /// is missing there is not the adopted root gone away.
    pub elsewhere: bool,
    /// The profile found no folder at that place a short time ago and
    /// recorded that it makes one.
    pub creation_recorded: bool,
}

pub fn adopted_cloud_root(
    state_db: &DurableStateDb,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<Option<AdoptedCloudRoot>, StateDbError> {
    let Some(identity) = recorded_identity(state_db, RootSide::Cloud)? else {
        return Ok(None);
    };
    let elsewhere = recorded_place(state_db, RootSide::Cloud)?
        .is_some_and(|place| !is_cloud_place(&place, provider, cloud_root));
    // The record is for the attempt that it was written for. A folder
    // that is at the place long after it is one that somebody else
    // made, and it asks. A clock that went back makes the record old.
    let recent = |written: SystemTime| {
        now.duration_since(written)
            .is_ok_and(|age| age.as_secs() <= constants::engine::CLOUD_ROOT_CREATION_RECORD_SECONDS)
    };
    let creation_recorded = elsewhere
        && state_db
            .state(constants::state::CLOUD_ROOT_PENDING_KEY)?
            .is_some_and(|entry| {
                is_cloud_place(&entry.value, provider, cloud_root) && recent(entry.updated_at)
            });
    Ok(Some(AdoptedCloudRoot {
        identity,
        elsewhere,
        creation_recorded,
    }))
}

/// Records that the profile makes the folder at this place, before it
/// is made. A daemon that stops after the folder is there and before
/// its adoption is recorded finds a folder with an identity that it
/// does not know. With this record, the next start takes that folder
/// as its own and does not ask about it.
pub fn record_cloud_creation(
    state_db: &mut DurableStateDb,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    state_db
        .set_state(
            constants::state::CLOUD_ROOT_PENDING_KEY,
            &cloud_place(provider, cloud_root),
            now,
        )
        .map(|_| ())
}

/// Drops the record of [`record_cloud_creation`]: the place it names
/// has a folder that the profile did not make, or the profile is back
/// at its adopted root.
pub fn forget_cloud_creation(state_db: &mut DurableStateDb) -> Result<(), StateDbError> {
    state_db
        .delete_state(constants::state::CLOUD_ROOT_PENDING_KEY)
        .map(|_| ())
}

/// Records the cloud root that the provider just adopted: its identity
/// and its place. When the profile had adopted another folder before,
/// the sync index goes in the same write, and the next whole-scope
/// scan merges the two sides. The rows describe the objects of the
/// folder before, and read against this one each of them is a file
/// that the cloud deleted. With no row, nothing is deleted on either
/// side. Returns whether the profile had another folder before.
pub fn adopt_cloud(
    state_db: &mut DurableStateDb,
    provider: &str,
    cloud_root: &str,
    identity: &str,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    state_db.in_one_write(|state_db| {
        let another_folder = recorded_identity(state_db, RootSide::Cloud)?.is_some();
        if another_folder {
            let rows = state_db.forget_the_sync_index()?;
            state_db.set_state(constants::state::MERGE_WITHOUT_DELETIONS_KEY, "1", now)?;
            crate::logging::info(
                "The cloud root is another folder; dropped the sync index of the folder before",
                &[
                    ("cloud_root", cloud_root.to_string()),
                    ("index_rows", rows.to_string()),
                ],
            );
        }
        record_identity(state_db, RootSide::Cloud, identity, now)?;
        state_db.set_state(
            RootSide::Cloud.place_key(),
            &cloud_place(provider, cloud_root),
            now,
        )?;
        forget_cloud_creation(state_db)?;
        Ok(another_folder)
    })
}

/// Records where the adopted cloud root is, when the record is missing
/// or names another place: a root that an older build adopted, and the
/// adopted folder under a path that the user gave it. The folder at
/// `cloud_root` carries the recorded identity when this is called.
pub fn note_cloud_place(
    state_db: &mut DurableStateDb,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let place = cloud_place(provider, cloud_root);
    if recorded_place(state_db, RootSide::Cloud)?.as_deref() != Some(place.as_str()) {
        state_db.set_state(RootSide::Cloud.place_key(), &place, now)?;
    }
    if state_db
        .state(constants::state::CLOUD_ROOT_PENDING_KEY)?
        .is_some()
    {
        forget_cloud_creation(state_db)?;
    }
    Ok(())
}

/// Checks the local root and adopts it when the profile has no
/// recorded identity yet (creating the directory then, and only then).
pub fn check_local_root(
    state_db: &mut DurableStateDb,
    root: &Path,
    device_id: &str,
    now: SystemTime,
) -> Result<RootStatus, StateDbError> {
    let recorded = recorded_identity(state_db, RootSide::Local)?;
    // Through a symbolic link: a root that is a link to a folder is
    // that folder.
    let present = std::fs::metadata(root).is_ok_and(|metadata| metadata.is_dir());
    match (recorded, present) {
        (None, false) => {
            if let Err(error) = std::fs::create_dir_all(root) {
                crate::logging::error(
                    "Failed to create missing local root",
                    &[
                        ("path", root.display().to_string()),
                        ("error", error.to_string()),
                    ],
                );
                return Ok(RootStatus::Missing);
            }
            crate::logging::info(
                "Created missing local root",
                &[("path", root.display().to_string())],
            );
            adopt_local(state_db, root, device_id, now)
        }
        (None, true) => adopt_local(state_db, root, device_id, now),
        (Some(_), false) => Ok(RootStatus::Missing),
        // Adopted with no identity (the folder could hold no marker):
        // there is nothing to compare, and the folder is there.
        (Some(expected), true) if expected.is_empty() => Ok(RootStatus::Ready),
        (Some(expected), true) => {
            // A marker that cannot be read (a privacy permission the
            // user refused, an I/O error) says nothing about which
            // folder this is. It is not a replacement.
            let found = match root_marker::read_marker(root) {
                Ok(marker) => marker.map(|marker| marker.root_id),
                Err(error) => {
                    return Ok(RootStatus::Unreachable(format!(
                        "cannot read {}: {error}",
                        root.display()
                    )));
                }
            };
            if found.as_deref() == Some(expected.as_str()) {
                Ok(RootStatus::Ready)
            } else {
                Ok(RootStatus::Replaced { expected, found })
            }
        }
    }
}

/// Whether the folder at `root` is the one this profile adopted, read
/// now. The daemon asks right before it acts on what it found there. A
/// file is "gone" from a root that was swapped (a volume unmounted, a
/// folder put in its place), and the user deleted nothing: the
/// periodic check has not seen the swap yet. A profile that has adopted
/// no root, or adopted one that could hold no marker, has nothing to
/// compare, and a marker that cannot be read vouches for nothing.
pub fn local_root_is_adopted(state_db: &DurableStateDb, root: &Path) -> bool {
    match recorded_identity(state_db, RootSide::Local) {
        Ok(None) => true,
        Ok(Some(expected)) if expected.is_empty() => true,
        Ok(Some(expected)) => root_marker::read_marker(root)
            .ok()
            .flatten()
            .is_some_and(|marker| marker.root_id == expected),
        Err(_) => false,
    }
}

fn adopt_local(
    state_db: &mut DurableStateDb,
    root: &Path,
    device_id: &str,
    now: SystemTime,
) -> Result<RootStatus, StateDbError> {
    match root_marker::adopt(root, device_id, now) {
        Ok(marker) => {
            record_identity(state_db, RootSide::Local, &marker.root_id, now)?;
            crate::logging::info(
                "Adopted the local root",
                &[
                    ("path", root.display().to_string()),
                    ("root_id", marker.root_id),
                ],
            );
            Ok(RootStatus::Ready)
        }
        Err(error) => {
            // A root that cannot hold a marker (read-only, an exotic
            // filesystem) is still usable; it just cannot be told apart
            // from a replacement later. Recorded as identity-less.
            crate::logging::warning(
                "Cannot write the root marker into the local root; replacement detection is off for it",
                &[
                    ("path", root.display().to_string()),
                    ("error", error.to_string()),
                ],
            );
            record_identity(state_db, RootSide::Local, "", now)?;
            Ok(RootStatus::Ready)
        }
    }
}

/// Re-adopts the local root after a `reattach` or a `recreate` answer:
/// the current folder becomes the profile's root, whatever marker it
/// carried.
///
/// The sync index goes in the same write. It describes the folder that
/// the profile had, and read against this one each row is a file that
/// this device deleted. With no row, nothing is deleted on either
/// side. A folder at another path than the adopted one takes the queue
/// with it too ([`settle_local_path`]). Returns whether the folder is
/// at another path.
pub fn reattach_local(
    state_db: &mut DurableStateDb,
    root: &Path,
    device_id: &str,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let identity = match root_marker::read_marker(root).ok().flatten() {
        Some(marker) => marker.root_id,
        None => match root_marker::write_marker(root, device_id, now) {
            Ok(marker) => marker.root_id,
            Err(error) => {
                crate::logging::warning(
                    "Cannot write the root marker into the reattached local root",
                    &[
                        ("path", root.display().to_string()),
                        ("error", error.to_string()),
                    ],
                );
                String::new()
            }
        },
    };
    // A folder whose path cannot be resolved has no place to compare:
    // it keeps the queue, as a folder at the adopted path does.
    let resolved = vapor_shared::paths::canonicalize(root).ok();
    state_db.in_one_write(|state_db| {
        record_identity(state_db, RootSide::Local, &identity, now)?;
        let moved = match &resolved {
            Some(resolved) => settle_local_path(state_db, resolved, now)?,
            None => false,
        };
        if !moved {
            let rows = state_db.forget_the_sync_index()?;
            crate::logging::info(
                "The local root is another folder; dropped the sync index of the folder before",
                &[
                    ("path", root.display().to_string()),
                    ("index_rows", rows.to_string()),
                ],
            );
        }
        Ok(moved)
    })
}

/// The writes that every answer about a root makes next to its new
/// identity: the flag for a merge with no deletion, and the end of the
/// deletions that the queue holds. A root that goes away looks like
/// deletions to a watcher, and those describe the outage, not the
/// user. Part of the one write of the answer, so no start finds the
/// new identity without them.
pub fn merge_after_an_answer(
    state_db: &mut DurableStateDb,
    now: SystemTime,
) -> Result<(), StateDbError> {
    use crate::event_intents::PendingIntentKind;
    state_db.set_state(constants::state::MERGE_WITHOUT_DELETIONS_KEY, "1", now)?;
    for kind in [
        PendingIntentKind::Delete,
        PendingIntentKind::ApplyRemoteDelete,
    ] {
        state_db.discard_queued_of_kind(kind)?;
    }
    Ok(())
}

/// Withdraws every open question about the root of `side`, and says
/// how many there were.
pub fn withdraw_questions(
    state_db: &mut DurableStateDb,
    side: RootSide,
    now: SystemTime,
) -> Result<usize, StateDbError> {
    let open: Vec<i64> = state_db
        .decisions(false)?
        .into_iter()
        .filter(|decision| {
            (decision.kind == MISSING_DECISION_KIND || decision.kind == DECISION_KIND)
                && decision.evidence["side"] == side.label()
        })
        .map(|decision| decision.id)
        .collect();
    for id in &open {
        state_db.withdraw_decision(*id, now)?;
    }
    Ok(open.len())
}

/// Compares what the provider reports for the cloud root against the
/// recorded identity. `probe` is the provider's answer:
/// `Ok(identity)` when the root is there, `Err` for a missing root.
pub fn classify_cloud_probe(
    recorded: &str,
    probe: Result<Option<String>, vapor_providers::ProviderError>,
) -> RootStatus {
    if recorded.is_empty() {
        // Adopted without an identity: nothing to compare.
        return match probe {
            Ok(_) => RootStatus::Ready,
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                RootStatus::Missing
            }
            Err(error) => RootStatus::Unreachable(error.message),
        };
    }
    match probe {
        Ok(Some(found)) if found == recorded => RootStatus::Ready,
        Ok(found) => RootStatus::Replaced {
            expected: recorded.to_string(),
            found,
        },
        Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
            RootStatus::Missing
        }
        Err(error) => RootStatus::Unreachable(error.message),
    }
}

pub use vapor_shared::constants::decision::{
    KIND_ROOT_MISSING as MISSING_DECISION_KIND, KIND_ROOT_REPLACED as DECISION_KIND,
    OPTION_REATTACH, OPTION_RECREATE,
};

/// The question a missing root asks.
pub fn missing_question(side: RootSide, root: &str) -> String {
    match side {
        RootSide::Local => format!(
            "The local root {root} is missing (a volume unplugged, a folder moved or \
             deleted). Vapor is waiting for it and will not create a folder there on its own, \
             so nothing gets deleted anywhere. Put it back and Vapor resumes on its own, or \
             re-create it empty and let the cloud fill it: nothing is deleted on either side."
        ),
        RootSide::Cloud => format!(
            "The cloud root {root} is missing (deleted, moved, or on a volume that is \
             not mounted). Vapor is waiting for it and will not create it on its own, so nothing \
             gets deleted anywhere. Restore it and Vapor resumes on its own, or re-create it \
             empty and let this device fill it: nothing is deleted on either side."
        ),
    }
}

/// The question a replaced root asks.
pub fn question(side: RootSide, root: &str, found: Option<&str>) -> String {
    let what = match found {
        Some(_) => "a different sync folder",
        None => "a folder that Vapor never adopted",
    };
    match side {
        RootSide::Local => format!(
            "The local root {root} now holds {what}. Vapor is not syncing it, so \
             nothing gets deleted anywhere. Put the original folder back and Vapor resumes on \
             its own, or reattach this folder: its files and the cloud's are merged and nothing \
             is deleted on either side."
        ),
        RootSide::Cloud => format!(
            "The cloud root {root} now holds {what}. Vapor is not syncing it, so \
             nothing gets deleted anywhere. Restore the original folder and Vapor resumes on \
             its own, or reattach this folder: its files and this device's are merged and \
             nothing is deleted on either side."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn db(temp: &TempDir) -> DurableStateDb {
        DurableStateDb::open(temp.path().join("state/vapor.sqlite")).expect("open")
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds)
    }

    #[test]
    fn a_root_adopted_with_no_marker_stays_ready_and_is_never_read_as_replaced() {
        // What a read-only folder leaves: adopted, with no identity.
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("ReadOnly");
        std::fs::create_dir_all(&root).expect("root");
        record_identity(&mut state_db, RootSide::Local, "", at(1)).expect("record");

        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(2)).expect("check"),
            RootStatus::Ready
        );
        assert!(local_root_is_adopted(&state_db, &root));
        // A folder that is gone is still waited for.
        std::fs::remove_dir(&root).expect("remove");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(3)).expect("check"),
            RootStatus::Missing
        );
    }

    #[test]
    fn a_missing_root_is_created_and_adopted_only_the_first_time() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(1)).expect("check"),
            RootStatus::Ready
        );
        assert!(root.is_dir(), "first adoption creates the folder");
        let recorded = recorded_identity(&state_db, RootSide::Local)
            .expect("read")
            .expect("recorded");
        assert_eq!(recorded.len(), 32);
        assert_eq!(
            root_marker::read_marker(&root)
                .expect("marker")
                .expect("written")
                .root_id,
            recorded
        );

        // The volume goes away: Vapor waits, and does not re-create it.
        std::fs::remove_dir_all(&root).expect("unplug");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(2)).expect("check"),
            RootStatus::Missing
        );
        assert!(!root.exists(), "a once-adopted root is never re-created");
    }

    #[cfg(unix)]
    #[test]
    fn a_root_that_is_a_link_to_a_folder_is_present_on_every_start() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let folder = temp.path().join("on-another-volume");
        std::fs::create_dir(&folder).expect("folder");
        let root = temp.path().join("Vapor");
        std::os::unix::fs::symlink(&folder, &root).expect("link");

        for start in 1..=3 {
            assert_eq!(
                check_local_root(&mut state_db, &root, "dev", at(start)).expect("check"),
                RootStatus::Ready,
                "start {start}"
            );
        }
        assert!(root_marker::read_marker(&folder).expect("marker").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_root_whose_marker_cannot_be_read_is_not_a_replacement() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        check_local_root(&mut state_db, &root, "dev", at(1)).expect("adopt");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).expect("lock");
        let status = check_local_root(&mut state_db, &root, "dev", at(2)).expect("check");
        let readable_anyway = std::fs::read_dir(&root).is_ok();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).expect("unlock");
        if readable_anyway {
            // Running as a user that permissions do not stop.
            return;
        }
        assert!(
            matches!(status, RootStatus::Unreachable(ref reason) if reason.contains("cannot read")),
            "{status:?}"
        );
    }

    #[test]
    fn a_folder_without_the_recorded_marker_is_a_replacement() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        check_local_root(&mut state_db, &root, "dev", at(1)).expect("adopt");
        let recorded = recorded_identity(&state_db, RootSide::Local)
            .expect("read")
            .expect("recorded");

        // An empty folder appears at the mount point.
        std::fs::remove_dir_all(&root).expect("unplug");
        std::fs::create_dir_all(&root).expect("empty folder at the path");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(2)).expect("check"),
            RootStatus::Replaced {
                expected: recorded.clone(),
                found: None
            }
        );

        // Another profile's root (a different marker) is a replacement too.
        root_marker::write_marker(&root, "other", at(3)).expect("foreign marker");
        let status = check_local_root(&mut state_db, &root, "dev", at(3)).expect("check");
        assert!(
            matches!(&status, RootStatus::Replaced { expected, found: Some(found) } if *expected == recorded && *found != recorded),
            "{status:?}"
        );

        // Reattaching adopts what is there now.
        reattach_local(&mut state_db, &root, "dev", at(4)).expect("reattach");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(5)).expect("check"),
            RootStatus::Ready
        );
    }

    #[test]
    fn the_original_root_returning_is_ready_again_without_an_answer() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        check_local_root(&mut state_db, &root, "dev", at(1)).expect("adopt");
        let marker = std::fs::read(root_marker::marker_path(&root)).expect("marker bytes");
        std::fs::remove_dir_all(&root).expect("unplug");
        std::fs::create_dir_all(&root).expect("empty folder");
        assert!(matches!(
            check_local_root(&mut state_db, &root, "dev", at(2)).expect("check"),
            RootStatus::Replaced { .. }
        ));
        std::fs::write(root_marker::marker_path(&root), marker).expect("the volume is back");
        assert_eq!(
            check_local_root(&mut state_db, &root, "dev", at(3)).expect("check"),
            RootStatus::Ready
        );
    }

    fn seed_index_and_queue(state_db: &mut DurableStateDb, file: &Path) {
        state_db
            .set_sync_index(file, "hash", 3, None, None, "op", at(1))
            .expect("index row");
        state_db
            .enqueue_intent(file, crate::event_intents::PendingIntentKind::Upload, at(1))
            .expect("intent");
    }

    #[test]
    fn the_adopted_local_folder_at_another_path_drops_the_index_and_the_queue() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let first = vapor_shared::paths::canonicalize(temp.path())
            .expect("canonical")
            .join("First");
        let second = first.with_file_name("Second");
        std::fs::create_dir_all(&first).expect("first");
        std::fs::create_dir_all(&second).expect("second");

        // The first record of a path drops nothing: this is the
        // adoption, and a database of an older build.
        seed_index_and_queue(&mut state_db, &first.join("a.txt"));
        assert!(!settle_local_path(&mut state_db, &first, at(2)).expect("settle"));
        assert_eq!(state_db.sync_index_count().expect("count"), 1);
        assert_eq!(state_db.queue_depth().expect("depth"), 1);

        // The same path again: nothing of the folder goes. An intent
        // for a path outside it goes, as the scan of a folder that the
        // configuration named for a while. The scan of the root itself
        // stays.
        for outside_or_root in [&second, &first] {
            state_db
                .enqueue_intent(
                    outside_or_root,
                    crate::event_intents::PendingIntentKind::ReconcileSubtree,
                    at(2),
                )
                .expect("intent");
        }
        assert_eq!(state_db.queue_depth().expect("depth"), 3);
        assert!(!settle_local_path(&mut state_db, &first, at(3)).expect("settle"));
        assert_eq!(state_db.sync_index_count().expect("count"), 1);
        assert_eq!(state_db.queue_depth().expect("depth"), 2);
        assert!(state_db.queued_kinds_at(&second).expect("queue").is_empty());

        // Another path: every row and every intent names the path
        // before, and both go in the write that records the new one.
        // So does a question about one path of that folder. A question
        // about the profile stays.
        let question = |state_db: &mut DurableStateDb, scope, path: &Path| {
            state_db
                .create_decision(
                    "any-kind",
                    scope,
                    Some(path),
                    "?",
                    &[],
                    &serde_json::json!({}),
                    at(3),
                )
                .expect("decision")
        };
        let about_a_path = question(
            &mut state_db,
            crate::state_db::DecisionScope::Path,
            &first.join("a.txt"),
        );
        let about_the_profile = question(
            &mut state_db,
            crate::state_db::DecisionScope::Profile,
            &second,
        );
        assert!(settle_local_path(&mut state_db, &second, at(4)).expect("settle"));
        assert_eq!(state_db.sync_index_count().expect("count"), 0);
        assert_eq!(state_db.queue_depth().expect("depth"), 0);
        // Another spelling of the path is another path for the rows,
        // also where the volume takes both for one folder.
        let respelled = second.with_file_name("SECOND");
        seed_index_and_queue(&mut state_db, &second.join("a.txt"));
        assert!(settle_local_path(&mut state_db, &respelled, at(5)).expect("settle"));
        assert_eq!(state_db.sync_index_count().expect("count"), 0);
        assert_eq!(state_db.queue_depth().expect("depth"), 0);
        assert!(settle_local_path(&mut state_db, &second, at(5)).expect("settle"));
        let open: Vec<i64> = state_db
            .decisions(false)
            .expect("decisions")
            .into_iter()
            .map(|decision| decision.id)
            .collect();
        assert_eq!(open, [about_the_profile]);
        assert_eq!(
            state_db
                .decision(about_a_path)
                .expect("read")
                .expect("kept in the history")
                .choice
                .as_deref(),
            Some("withdrawn")
        );
        assert!(!settle_local_path(&mut state_db, &second, at(5)).expect("settle"));
    }

    #[test]
    fn an_answer_for_another_local_folder_drops_the_index_and_keeps_the_queue_of_its_path() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let root = temp.path().join("Vapor");
        check_local_root(&mut state_db, &root, "dev", at(1)).expect("adopt");
        let resolved = vapor_shared::paths::canonicalize(&root).expect("canonical");
        settle_local_path(&mut state_db, &resolved, at(1)).expect("settle");
        seed_index_and_queue(&mut state_db, &resolved.join("a.txt"));

        // Another folder at the same path. Its files are at the paths
        // that the queue names, so the queue stays. The index says what
        // the folder before held, so it goes.
        std::fs::remove_dir_all(&root).expect("remove");
        std::fs::create_dir_all(&root).expect("another folder");
        assert!(!reattach_local(&mut state_db, &root, "dev", at(2)).expect("reattach"));
        assert_eq!(state_db.sync_index_count().expect("count"), 0);
        assert_eq!(state_db.queue_depth().expect("depth"), 1);

        // Another folder at another path: the queue goes too.
        seed_index_and_queue(&mut state_db, &resolved.join("b.txt"));
        let elsewhere = temp.path().join("Elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        assert!(reattach_local(&mut state_db, &elsewhere, "dev", at(3)).expect("reattach"));
        assert_eq!(state_db.sync_index_count().expect("count"), 0);
        assert_eq!(state_db.queue_depth().expect("depth"), 0);
        assert_eq!(
            check_local_root(&mut state_db, &elsewhere, "dev", at(4)).expect("check"),
            RootStatus::Ready
        );
    }

    #[test]
    fn a_cloud_root_is_elsewhere_only_when_the_record_names_another_place() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let adopted = |state_db: &DurableStateDb, provider: &str, root: &str| {
            adopted_cloud_root(state_db, provider, root, at(4)).expect("read")
        };
        // No root was adopted yet: the first contact.
        assert_eq!(adopted(&state_db, "filesystem", "/cloud/Vapor"), None);

        // A root that an older build adopted has an identity and no
        // place. Whatever the configuration names, it is not read as a
        // folder that the user set.
        record_identity(&mut state_db, RootSide::Cloud, "abc", at(1)).expect("record");
        for root in ["/cloud/Vapor", "/cloud/Other"] {
            assert_eq!(
                adopted(&state_db, "filesystem", root),
                Some(AdoptedCloudRoot {
                    identity: "abc".into(),
                    elsewhere: false,
                    creation_recorded: false,
                })
            );
        }

        // The first check that finds the adopted identity records the
        // place.
        note_cloud_place(&mut state_db, "filesystem", "/cloud/Vapor", at(2)).expect("note");
        let here = |root: &str| {
            !adopted(&state_db, "filesystem", root)
                .expect("adopted")
                .elsewhere
        };
        assert!(here("/cloud/Vapor"));
        assert!(here("/cloud/Vapor/"), "a slash at the end is the same path");
        assert!(!here("/cloud/Other"));
        assert!(!here("/cloud/vapor"), "a provider can hold both spellings");
        assert!(
            adopted(&state_db, "gdrive", "/cloud/Vapor")
                .expect("adopted")
                .elsewhere,
            "the same path of another provider is another place"
        );

        // The record that the profile makes a folder counts for its
        // own place only.
        record_cloud_creation(&mut state_db, "filesystem", "/cloud/Other", at(3)).expect("record");
        assert!(
            adopted(&state_db, "filesystem", "/cloud/Other")
                .expect("adopted")
                .creation_recorded
        );
        assert!(
            !adopted(&state_db, "filesystem", "/cloud/Third")
                .expect("adopted")
                .creation_recorded
        );
        assert!(
            !adopted(&state_db, "filesystem", "/cloud/Vapor")
                .expect("adopted")
                .creation_recorded,
            "the adopted root is never made again"
        );
        // The record is for the attempt that it was written for. Long
        // after it, a folder at that place is somebody else's.
        let limit = constants::engine::CLOUD_ROOT_CREATION_RECORD_SECONDS;
        let recorded_at = |seconds_later: u64| {
            adopted_cloud_root(
                &state_db,
                "filesystem",
                "/cloud/Other",
                at(3 + seconds_later),
            )
            .expect("read")
            .expect("adopted")
            .creation_recorded
        };
        assert!(recorded_at(limit));
        assert!(!recorded_at(limit + 1));
        // A clock that went back gives the record no more time.
        assert!(
            !adopted_cloud_root(&state_db, "filesystem", "/cloud/Other", at(2))
                .expect("read")
                .expect("adopted")
                .creation_recorded
        );
    }

    #[test]
    fn adopting_another_cloud_folder_drops_the_index_and_asks_for_a_merge() {
        let temp = TempDir::new().expect("temp");
        let mut state_db = db(&temp);
        let file = temp.path().join("local/a.txt");

        // The first adoption has nothing to drop and asks for no merge.
        seed_index_and_queue(&mut state_db, &file);
        assert!(
            !adopt_cloud(&mut state_db, "filesystem", "/cloud/Vapor", "abc", at(1)).expect("adopt")
        );
        assert_eq!(state_db.sync_index_count().expect("count"), 1);
        assert!(
            state_db
                .state(constants::state::MERGE_WITHOUT_DELETIONS_KEY)
                .expect("read")
                .is_none()
        );

        // Another folder: the rows describe the folder before. The
        // queue names local paths, and those did not change.
        record_cloud_creation(&mut state_db, "filesystem", "/cloud/Other", at(2)).expect("record");
        assert!(
            adopt_cloud(&mut state_db, "filesystem", "/cloud/Other", "xyz", at(3)).expect("adopt")
        );
        assert_eq!(state_db.sync_index_count().expect("count"), 0);
        assert_eq!(state_db.queue_depth().expect("depth"), 1);
        assert!(
            state_db
                .state(constants::state::MERGE_WITHOUT_DELETIONS_KEY)
                .expect("read")
                .is_some()
        );
        assert_eq!(
            adopted_cloud_root(&state_db, "filesystem", "/cloud/Other", at(3)).expect("read"),
            Some(AdoptedCloudRoot {
                identity: "xyz".into(),
                elsewhere: false,
                creation_recorded: false,
            })
        );
        assert!(
            state_db
                .state(constants::state::CLOUD_ROOT_PENDING_KEY)
                .expect("read")
                .is_none(),
            "the record of the creation goes with the adoption"
        );
    }

    #[test]
    fn cloud_probes_classify_against_the_recorded_identity() {
        assert_eq!(
            classify_cloud_probe("abc", Ok(Some("abc".into()))),
            RootStatus::Ready
        );
        assert_eq!(
            classify_cloud_probe("abc", Ok(Some("xyz".into()))),
            RootStatus::Replaced {
                expected: "abc".into(),
                found: Some("xyz".into())
            }
        );
        assert_eq!(
            classify_cloud_probe("abc", Ok(None)),
            RootStatus::Replaced {
                expected: "abc".into(),
                found: None
            }
        );
        assert_eq!(
            classify_cloud_probe(
                "abc",
                Err(vapor_providers::ProviderError::not_found("gone"))
            ),
            RootStatus::Missing
        );
        // A backend without an identity can only be present or missing.
        assert_eq!(classify_cloud_probe("", Ok(None)), RootStatus::Ready);
        assert_eq!(
            classify_cloud_probe("", Err(vapor_providers::ProviderError::not_found("gone"))),
            RootStatus::Missing
        );
        assert_eq!(
            classify_cloud_probe("abc", Err(vapor_providers::ProviderError::transient("net"))),
            RootStatus::Unreachable("net".into())
        );
    }
}
