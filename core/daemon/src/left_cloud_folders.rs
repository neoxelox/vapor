//! The cloud folders on a disk that a profile left.
//!
//! A compared deletion in a cloud folder on a disk takes its file into
//! the hidden comparing area first, and a stop can leave the file
//! there. The next run of the profile puts it back, in the folder that
//! the profile syncs. A profile that gets another cloud folder, or
//! another provider, has no such run in the folder before. So the write
//! that adopts the new folder notes the one before, and a worker looks
//! there: soon after the change, at each start, and at a slow pace
//! while the folder is away. The note goes when nothing of the profile
//! waits there any more, when the profile adopts that folder again, and
//! with the first look that finds the folder away
//! `LEFT_CLOUD_FOLDER_RETENTION_MILLIS` after the change.
//!
//! A look acts only in a folder that carries the marker of the note, so
//! another disk at the same path gets nothing. It makes no folder there
//! and no marker.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest, Sha256};
use vapor_providers::filesystem::LeftFolder;
use vapor_providers::{Provider, ProviderError};
use vapor_shared::{ProviderErrorKind, constants};

use crate::logging;
use crate::provider_jobs::{ProviderCall, ProviderCallMode};
use crate::state_db::{DurableStateDb, StateDbError, StateEntry};

/// A cloud folder on a disk that the profile adopted: its path as the
/// configuration gave it, and the identity in its marker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DiskFolder {
    pub cloud_root: String,
    pub identity: String,
}

/// Notes the cloud folder that the profile has, when it is on a disk
/// and `cloud_root` of `provider` is another place. The write that
/// adopts that place, a folder with `identity`, calls it before it
/// records the new folder. A note about the adopted folder goes: the
/// profile looks there itself again. A folder that another one replaced
/// at the same path has no place that a look could go to.
pub(crate) fn note_the_one_before(
    state_db: &mut DurableStateDb,
    provider: &str,
    cloud_root: &str,
    identity: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    state_db.delete_state(&note_key(identity))?;
    let Some(before) = crate::root_identity::adopted_disk_folder(state_db)? else {
        return Ok(());
    };
    let is_the_same_place = provider == constants::provider::FILESYSTEM
        && Path::new(&before.cloud_root) == Path::new(cloud_root);
    let note = format!("{}\n{}", before.identity, before.cloud_root);
    if is_the_same_place
        || before.identity == identity
        || note.len() > constants::state::MAX_STATE_VALUE_LENGTH
    {
        return Ok(());
    }
    state_db.set_state(&note_key(&before.identity), &note, now)?;
    Ok(())
}

fn note_key(identity: &str) -> String {
    let digest = Sha256::digest(identity.as_bytes());
    let mut key = constants::state::LEFT_CLOUD_FOLDER_KEY_PREFIX.to_string();
    for byte in &digest[..16] {
        key.push_str(&format!("{byte:02x}"));
    }
    key
}

fn notes(state_db: &DurableStateDb) -> Result<Vec<(StateEntry, DiskFolder)>, StateDbError> {
    let entries = state_db.states_with_prefix(constants::state::LEFT_CLOUD_FOLDER_KEY_PREFIX)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| {
            let (identity, cloud_root) = entry.value.split_once('\n')?;
            let folder = DiskFolder {
                cloud_root: cloud_root.to_string(),
                identity: identity.to_string(),
            };
            Some((entry, folder))
        })
        .collect())
}

/// The folders on a disk where something of the profile can wait: the
/// one that it has, and each one that it left. `configured` is its cloud
/// folder in the configuration, when that is on a disk. The user can
/// have moved the adopted folder there with no run of the profile since,
/// so it counts too, and only as the adopted folder.
pub(crate) fn every_disk_folder(
    state_db: &DurableStateDb,
    configured: Option<&str>,
) -> Result<Vec<DiskFolder>, StateDbError> {
    let adopted = crate::root_identity::adopted_disk_folder(state_db)?;
    let moved = adopted.as_ref().and_then(|adopted| {
        configured
            .filter(|path| Path::new(path) != Path::new(&adopted.cloud_root))
            .map(|path| DiskFolder {
                cloud_root: path.to_string(),
                identity: adopted.identity.clone(),
            })
    });
    let left = notes(state_db)?.into_iter().map(|(_, folder)| folder);
    Ok(adopted.into_iter().chain(moved).chain(left).collect())
}

/// What a look into one folder came to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Look {
    /// Nothing of the profile waits there.
    Over,
    /// No folder is at the path, or another one. A later look can find
    /// the folder there.
    NoFolder(String),
    /// The folder is away, or something there is not over: a later look
    /// can end it.
    Later(String),
    /// The disk does not answer, or it refuses to give the file back.
    /// The next look comes with the next start of the profile.
    NextStart(String),
    /// Nobody looked: no thread started for it.
    NotReached(String),
}

impl Look {
    fn of(put_back: Result<bool, ProviderError>) -> Self {
        match put_back {
            Ok(true) => Self::Over,
            Ok(false) => Self::Later("a deletion there is not over".to_string()),
            Err(error) => match error.kind {
                ProviderErrorKind::NotFound => Self::NoFolder(error.message),
                ProviderErrorKind::Permanent => Self::NextStart(error.message),
                _ => Self::Later(error.message),
            },
        }
    }
}

/// Puts back what stopped deletions of the profile took out in each of
/// `folders`, and waits for all of them for `wait` at the most. Each
/// folder has a thread of its own, so a disk that hangs keeps its own
/// thread and holds up no other folder. `looks_again` says of a folder
/// whether a later look follows one that can end by itself: the last look
/// names each file that stays.
pub(crate) fn look_into(
    profile_id: &str,
    folders: &[DiskFolder],
    wait: Duration,
    looks_again: impl Fn(&DiskFolder) -> bool + Send + Sync + 'static,
) -> Vec<Look> {
    let profile_id = profile_id.to_string();
    look_with(
        folders,
        wait,
        move |folder| {
            LeftFolder::take(&profile_id, &folder.cloud_root, &folder.identity)
                .map(|left| (left.root().to_path_buf(), (left, looks_again(folder))))
        },
        |(left, looks_again)| left.put_back(*looks_again),
    )
}

/// `take` finds a folder and says where it is, with its links resolved,
/// and `put_back` moves files in it. Two paths can lead to one folder, so
/// only one thread at a time is in `put_back` for one place.
fn look_with<Taken: 'static>(
    folders: &[DiskFolder],
    wait: Duration,
    take: impl Fn(&DiskFolder) -> Result<(PathBuf, Taken), ProviderError> + Send + Sync + 'static,
    put_back: impl Fn(&Taken) -> Result<bool, ProviderError> + Send + Sync + 'static,
) -> Vec<Look> {
    let deadline = Instant::now() + wait;
    let turns: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::default();
    let steps = Arc::new((take, put_back, turns));
    let (answer, answers) = mpsc::channel();
    for (at, folder) in folders.iter().enumerate() {
        let (steps, answer_of_the_thread) = (steps.clone(), answer.clone());
        let folder = folder.clone();
        let started = std::thread::Builder::new()
            .name("vapor-left-folder".to_string())
            .spawn(move || {
                let (take, put_back, turns) = &*steps;
                let put_back = take(&folder).and_then(|(place, taken)| {
                    let turn = lock(turns).entry(place).or_default().clone();
                    let _turn = lock(&turn);
                    put_back(&taken)
                });
                let _ = answer_of_the_thread.send((at, Look::of(put_back)));
            });
        if let Err(error) = started {
            let why = format!("cannot start the look: {error}");
            let _ = answer.send((at, Look::NotReached(why)));
        }
    }
    drop(answer);
    let mut looks: Vec<Option<Look>> = vec![None; folders.len()];
    let mut why = "the disk does not answer";
    while looks.iter().any(Option::is_none) {
        match answers.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((at, look)) => looks[at] = Some(look),
            Err(mpsc::RecvTimeoutError::Timeout) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                why = "the look failed";
                break;
            }
        }
    }
    looks
        .into_iter()
        .map(|look| look.unwrap_or_else(|| Look::NextStart(why.to_string())))
        .collect()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The path of each folder in which something can still wait after
/// `looks`, and why nobody knows. The user can have moved a folder, so it
/// is looked for at two paths: a path with no folder, or with another
/// one, says nothing when the folder was found at the other path.
pub(crate) fn still_open<'a>(
    folders: &'a [DiskFolder],
    looks: &'a [Look],
) -> Vec<(&'a str, &'a str)> {
    let found_elsewhere = |identity: &str| {
        folders
            .iter()
            .zip(looks)
            .any(|(folder, look)| folder.identity == identity && *look == Look::Over)
    };
    folders
        .iter()
        .zip(looks)
        .filter_map(|(folder, look)| match look {
            Look::Over => None,
            Look::NoFolder(_) if found_elsewhere(&folder.identity) => None,
            Look::NoFolder(why)
            | Look::Later(why)
            | Look::NextStart(why)
            | Look::NotReached(why) => Some((folder.cloud_root.as_str(), why.as_str())),
        })
        .collect()
}

type Looks = Vec<(StateEntry, DiskFolder, Look)>;

/// The folders of `due` that a look at `now` is the last one for, by their
/// identities. A file that such a look leaves there is named as one that
/// nobody comes back for.
fn last_looks(due: &[(StateEntry, DiskFolder)], now: SystemTime) -> BTreeSet<String> {
    due.iter()
        .filter(|(entry, _)| is_old(entry, now))
        .map(|(_, folder)| folder.identity.clone())
        .collect()
}

/// Whether a look at `now` is the last one for the note `entry`.
fn is_old(entry: &StateEntry, now: SystemTime) -> bool {
    let kept = Duration::from_millis(constants::state::LEFT_CLOUD_FOLDER_RETENTION_MILLIS);
    now.duration_since(entry.updated_at)
        .is_ok_and(|since| since >= kept)
}

/// The looks of a running profile into the folders that it left.
#[derive(Default)]
pub(crate) struct LeftCloudFolders {
    last_look: Option<Instant>,
    /// The look that is out, and when it started.
    look: Option<(SystemTime, ProviderCall<Looks>)>,
    /// The notes that this run looked at in vain and said so.
    said: BTreeSet<String>,
    /// The notes that wait for the next start.
    not_in_this_run: BTreeSet<String>,
}

impl LeftCloudFolders {
    /// The profile left a folder: the next tick looks there.
    pub(crate) fn look_soon(&mut self) {
        self.last_look = None;
    }

    /// Takes the end of a look, and starts the next one when it is due.
    /// The worker holds `provider`, so the profile is in use until it
    /// ends, and a removal of the profile looks after it.
    pub(crate) fn tick(
        &mut self,
        state_db: &mut DurableStateDb,
        profile_id: &str,
        provider: &Arc<dyn Provider>,
        mode: &ProviderCallMode,
        (now, now_inst): (SystemTime, Instant),
    ) -> Result<(), StateDbError> {
        let ended = self.look.as_mut().and_then(|(started_at, look)| {
            let looks = look.take()?;
            Some((*started_at, looks))
        });
        if let Some((started_at, looks)) = ended {
            self.look = None;
            match looks {
                // The look and its end agree on whether it was the last.
                Ok(looks) => self.settle(state_db, profile_id, looks, started_at)?,
                Err(panic) => logging::warning(
                    "The look into the cloud folders that a profile left failed; it runs again at the next interval",
                    &[("profile_id", profile_id.to_string()), ("error", panic)],
                ),
            }
        }
        let interval =
            Duration::from_secs(constants::state::LEFT_CLOUD_FOLDER_LOOK_INTERVAL_SECONDS);
        if self.look.is_some()
            || self
                .last_look
                .is_some_and(|last| now_inst.saturating_duration_since(last) < interval)
        {
            return Ok(());
        }
        self.last_look = Some(now_inst);
        let due = self.due(state_db)?;
        if due.is_empty() {
            return Ok(());
        }
        let provider = provider.clone();
        let profile_id = profile_id.to_string();
        let look = ProviderCall::start(mode, "left-folders", move || {
            let _in_use = provider;
            let folders: Vec<DiskFolder> = due.iter().map(|(_, folder)| folder.clone()).collect();
            let last_ones = last_looks(&due, now);
            let wait = Duration::from_secs(constants::state::LEFT_CLOUD_FOLDER_WAIT_SECONDS);
            let looks = look_into(&profile_id, &folders, wait, move |folder| {
                !last_ones.contains(&folder.identity)
            });
            due.into_iter()
                .zip(looks)
                .map(|((entry, folder), look)| (entry, folder, look))
                .collect()
        });
        self.look = Some((now, look));
        Ok(())
    }

    /// The notes that this run still looks at.
    fn due(
        &self,
        state_db: &DurableStateDb,
    ) -> Result<Vec<(StateEntry, DiskFolder)>, StateDbError> {
        let mut due = notes(state_db)?;
        due.retain(|(entry, _)| !self.not_in_this_run.contains(&entry.key));
        Ok(due)
    }

    /// Takes what the looks that started at `started_at` came to.
    fn settle(
        &mut self,
        state_db: &mut DurableStateDb,
        profile_id: &str,
        looks: Looks,
        started_at: SystemTime,
    ) -> Result<(), StateDbError> {
        for (entry, folder, look) in looks {
            // The profile can have had the folder again meanwhile, and
            // left it again.
            if state_db.state(&entry.key)?.as_ref() != Some(&entry) {
                self.look_soon();
                continue;
            }
            let fields = |reason: String| {
                [
                    ("profile_id", profile_id.to_string()),
                    ("cloud_root", folder.cloud_root.clone()),
                    ("reason", reason),
                ]
            };
            let (reason, looked) = match look {
                Look::Over => {
                    state_db.delete_state(&entry.key)?;
                    continue;
                }
                Look::NoFolder(reason) | Look::Later(reason) => (reason, true),
                Look::NextStart(reason) => {
                    self.not_in_this_run.insert(entry.key.clone());
                    (reason, true)
                }
                Look::NotReached(reason) => (reason, false),
            };
            if looked && is_old(&entry, started_at) {
                state_db.delete_state(&entry.key)?;
                logging::info(
                    "Stopped looking into a cloud folder that the profile left long ago; a file that a stopped deletion took out there to compare stays in .vapor/cloud-trash/comparing of that folder",
                    &fields(reason),
                );
            } else if self.said.insert(entry.key) {
                logging::info(
                    "Could not end a look into a cloud folder that the profile left; a file that a stopped deletion took out there to compare waits for a later look",
                    &fields(reason),
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::root_identity::adopt_cloud;

    const DISK: &str = constants::provider::FILESYSTEM;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds)
    }

    fn folder(cloud_root: &str, identity: &str) -> DiskFolder {
        DiskFolder {
            cloud_root: cloud_root.to_string(),
            identity: identity.to_string(),
        }
    }

    #[test]
    fn a_folder_on_a_disk_is_noted_when_the_profile_leaves_it() {
        let mut state_db = DurableStateDb::open_in_memory().expect("db");
        let mut adopt = |provider: &str, cloud_root: &str, identity: &str, seconds| {
            adopt_cloud(&mut state_db, provider, cloud_root, identity, at(seconds)).expect("adopt");
            let left: Vec<DiskFolder> = notes(&state_db)
                .expect("notes")
                .into_iter()
                .map(|(_, folder)| folder)
                .collect();
            (left, every_disk_folder(&state_db, None).expect("folders"))
        };
        let (a, b) = (folder("/disk/a", "id-a"), folder("/disk/b", "id-b"));

        assert_eq!(adopt(DISK, "/disk/a", "id-a", 0), (vec![], vec![a.clone()]));
        // Another folder on a disk, then another provider.
        assert_eq!(
            adopt(DISK, "/disk/b", "id-b", 1),
            (vec![a.clone()], vec![b.clone(), a.clone()])
        );
        assert_eq!(
            adopt("gdrive", "/disk/b", "id-drive", 2),
            (vec![a.clone(), b.clone()], vec![a.clone(), b.clone()])
        );
        // A folder that the profile has again is its own to look into,
        // and one of Google Drive needs no look.
        assert_eq!(
            adopt(DISK, "/disk/a", "id-a", 3),
            (vec![b.clone()], vec![a, b.clone()])
        );
        // Another folder took the path: the one before has no place.
        assert_eq!(
            adopt(DISK, "/disk/a/", "id-new", 4),
            (vec![b.clone()], vec![folder("/disk/a/", "id-new"), b])
        );
    }

    #[test]
    fn a_folder_with_no_identity_is_not_noted() {
        let mut state_db = DurableStateDb::open_in_memory().expect("db");
        adopt_cloud(&mut state_db, DISK, "/disk/a", "", at(0)).expect("adopt");
        adopt_cloud(&mut state_db, DISK, "/disk/b", "id-b", at(1)).expect("adopt");
        let every = |configured| every_disk_folder(&state_db, configured).expect("folders");
        assert_eq!(every(None), [folder("/disk/b", "id-b")]);
        assert_eq!(every(Some("/disk/b/")), [folder("/disk/b", "id-b")]);
        // The user moved the folder, and no run of the profile saw it.
        assert_eq!(
            every(Some("/disk/moved")),
            [folder("/disk/b", "id-b"), folder("/disk/moved", "id-b")]
        );
    }

    /// One note about `/disk/a`, left at 0, and its entry.
    fn one_note() -> (DurableStateDb, StateEntry, DiskFolder) {
        let mut state_db = DurableStateDb::open_in_memory().expect("db");
        adopt_cloud(&mut state_db, DISK, "/disk/a", "id-a", at(0)).expect("adopt");
        adopt_cloud(&mut state_db, "gdrive", "/b", "id-b", at(0)).expect("adopt");
        let (entry, folder) = notes(&state_db).expect("notes").remove(0);
        (state_db, entry, folder)
    }

    #[test]
    fn the_end_of_a_look_that_is_out_of_date_changes_no_note() {
        let (mut state_db, entry, folder) = one_note();
        // The profile had the folder again and left it while the look
        // was out.
        adopt_cloud(&mut state_db, DISK, "/disk/a", "id-a", at(10)).expect("adopt");
        adopt_cloud(&mut state_db, "gdrive", "/b", "id-b", at(20)).expect("adopt");
        let mut looks = LeftCloudFolders {
            last_look: Some(Instant::now()),
            ..LeftCloudFolders::default()
        };
        let ended = vec![(entry, folder, Look::Over)];
        looks
            .settle(&mut state_db, "main", ended, at(21))
            .expect("settle");
        assert_eq!(notes(&state_db).expect("notes").len(), 1);
        assert_eq!(looks.last_look, None, "the next tick looks again");
    }

    #[test]
    fn a_note_waits_or_ends_by_what_its_look_came_to() {
        let kept = constants::state::LEFT_CLOUD_FOLDER_RETENTION_MILLIS / 1_000;
        let why = || "why".to_string();
        for (look, age, stays, due_in_this_run) in [
            (Look::Over, 1, false, false),
            (Look::Later(why()), kept - 1, true, true),
            (Look::Later(why()), kept, false, false),
            (Look::NoFolder(why()), kept - 1, true, true),
            (Look::NoFolder(why()), kept, false, false),
            (Look::NextStart(why()), kept - 1, true, false),
            (Look::NextStart(why()), kept, false, false),
            // Nobody looked, so nothing says that the disk is away.
            (Look::NotReached(why()), kept, true, true),
        ] {
            let (mut state_db, entry, folder) = one_note();
            let mut looks = LeftCloudFolders::default();
            let ended = vec![(entry, folder, look.clone())];
            looks
                .settle(&mut state_db, "main", ended, at(age))
                .expect("settle");
            let left = notes(&state_db).expect("notes").len();
            let due = looks.due(&state_db).expect("due").len();
            assert_eq!(
                (left == 1, due == 1),
                (stays, due_in_this_run),
                "{look:?} after {age} s"
            );
        }
    }

    #[test]
    fn a_look_at_an_old_note_is_the_last_one_and_the_note_ends_after_it() {
        let kept = constants::state::LEFT_CLOUD_FOLDER_RETENTION_MILLIS / 1_000;
        for (started, is_the_last) in [(kept - 1, false), (kept, true)] {
            let (mut state_db, entry, folder) = one_note();
            let due = vec![(entry.clone(), folder.clone())];
            assert_eq!(
                last_looks(&due, at(started)).contains("id-a"),
                is_the_last,
                "{started} s"
            );
            // The look takes its time. When it started decides.
            let ended = vec![(entry, folder, Look::NextStart("why".to_string()))];
            LeftCloudFolders::default()
                .settle(&mut state_db, "main", ended, at(started))
                .expect("settle");
            assert_eq!(notes(&state_db).expect("notes").is_empty(), is_the_last);
        }
    }

    /// A wait that no test uses up: it is for a host that hangs.
    const LONG: Duration = Duration::from_secs(60);

    fn named(names: &[&str]) -> Vec<DiskFolder> {
        names
            .iter()
            .map(|name| folder(&format!("/{name}"), name))
            .collect()
    }

    #[test]
    fn a_look_says_when_the_next_one_can_help() {
        let folders = named(&["over", "busy", "gone", "away", "refuses"]);
        let looks = look_with(
            &folders,
            LONG,
            |folder| match folder.identity.as_str() {
                "gone" => Err(ProviderError::not_found("gone")),
                "away" => Err(ProviderError::cloud_root_unavailable("away")),
                name => Ok((PathBuf::from(name), name.to_string())),
            },
            |name| match name.as_str() {
                "over" => Ok(true),
                "busy" => Ok(false),
                _ => Err(ProviderError::permanent("refused")),
            },
        );
        assert_eq!(
            looks,
            [
                Look::Over,
                Look::Later("a deletion there is not over".to_string()),
                Look::NoFolder("gone".to_string()),
                Look::Later("away".to_string()),
                Look::NextStart("refused".to_string()),
            ]
        );
    }

    #[test]
    fn a_folder_that_is_slow_holds_up_no_other_one() {
        // The second folder is a copy of the first one with the same
        // marker. It is found once files move in the first one, which
        // ends only after the second one did.
        let (first_moves, first_moved) = mpsc::channel::<()>();
        let (second_is_over, waits) = mpsc::channel::<()>();
        let (first_moves, first_moved) = (Mutex::new(first_moves), Mutex::new(first_moved));
        let (second_is_over, waits) = (Mutex::new(second_is_over), Mutex::new(waits));
        let looks = look_with(
            &[folder("first", "id"), folder("second", "id")],
            LONG,
            move |folder| {
                if folder.cloud_root == "second" {
                    lock(&first_moved).recv().expect("the first one");
                }
                let place = PathBuf::from(&folder.cloud_root);
                Ok((place, folder.cloud_root.clone()))
            },
            move |name| {
                if name == "first" {
                    lock(&first_moves).send(()).expect("sent");
                    lock(&waits).recv().expect("the second one");
                } else {
                    lock(&second_is_over).send(()).expect("sent");
                }
                Ok(true)
            },
        );
        assert_eq!(looks, [Look::Over, Look::Over]);
    }

    #[test]
    fn two_paths_of_one_folder_never_move_files_at_the_same_time() {
        let found = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let found_by_both = found.clone();
        let inside = Mutex::new(());
        let looks = look_with(
            &[folder("/before", "id"), folder("/moved", "id")],
            LONG,
            move |_| {
                found.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok((PathBuf::from("/moved"), ()))
            },
            move |()| {
                let Ok(_inside) = inside.try_lock() else {
                    return Ok(false);
                };
                // The other one is at the door, and gets many turns to
                // come in.
                while found_by_both.load(std::sync::atomic::Ordering::SeqCst) < 2 {
                    std::thread::yield_now();
                }
                (0..10_000).for_each(|_| std::thread::yield_now());
                Ok(true)
            },
        );
        assert_eq!(looks, [Look::Over, Look::Over]);
    }

    #[test]
    fn a_folder_is_open_unless_it_was_found_at_its_other_path() {
        let folders = [folder("/moved", "id"), folder("/before", "id")];
        let open = |looks: [Look; 2]| {
            still_open(&folders, &looks)
                .into_iter()
                .map(|(path, _)| path.to_string())
                .collect::<Vec<_>>()
        };
        let why = || "why".to_string();
        let none: [&str; 0] = [];
        assert_eq!(open([Look::Over, Look::Over]), none);
        assert_eq!(open([Look::Over, Look::NoFolder(why())]), none);
        assert_eq!(open([Look::NoFolder(why()), Look::Over]), none);
        assert_eq!(
            open([Look::NoFolder(why()), Look::NoFolder(why())]),
            ["/moved", "/before"]
        );
        // The other path is a copy with the same marker, and the folder
        // of before keeps what it has.
        for look in [
            Look::Later(why()),
            Look::NextStart(why()),
            Look::NotReached(why()),
        ] {
            assert_eq!(open([Look::Over, look]), ["/before"]);
        }
    }

    #[test]
    fn a_disk_that_hangs_ends_the_look_at_its_wait() {
        let (hang, hangs) = mpsc::channel::<()>();
        let hangs = Mutex::new(hangs);
        // The look never answers, so no wait is too short.
        let looks = look_with(
            &named(&["hangs"]),
            Duration::ZERO,
            move |_| {
                let _ = hangs.lock().expect("lock").recv();
                Ok((PathBuf::new(), ()))
            },
            |()| Ok(true),
        );
        assert_eq!(
            looks,
            [Look::NextStart("the disk does not answer".to_string())]
        );
        drop(hang);
    }

    #[test]
    fn a_look_that_fails_is_no_fault_of_the_disk() {
        let looks = look_with(
            &named(&["fails"]),
            LONG,
            |_| -> Result<(PathBuf, ()), ProviderError> { panic!("a fault of a look") },
            |()| Ok(true),
        );
        assert_eq!(looks, [Look::NextStart("the look failed".to_string())]);
    }
}
