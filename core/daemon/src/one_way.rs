//! The acknowledgement a one-way mode needs before it runs.
//!
//! `pull-only` and `push-only` make one side an exact copy of the
//! other: they overwrite files that differ and remove files that the
//! source of truth does not have. A profile in such a mode holds, and
//! syncs nothing, until the user has acknowledged that for this mode
//! and this pair of roots. The question is a decision, so every
//! surface shows the same text, and a `vapor.json` edited by hand
//! cannot start a mirror on its own. A change of the mode or of a root
//! is a new mirror and asks again.

use std::path::Path;
use std::time::SystemTime;

use vapor_shared::{SyncMode, constants};

use crate::state_db::{
    DecisionOption, DecisionRecord, DecisionScope, DurableStateDb, StateDbError,
};

pub const DECISION_KIND: &str = constants::decision::KIND_ONE_WAY_MODE;
pub const OPTION_ENABLE: &str = constants::decision::OPTION_ENABLE;

/// What an acknowledgement is for: the mode, the local root, the
/// provider, and the cloud root, one on each line. One path can name a
/// folder in two clouds. The state entry holds it; a profile whose scope gives
/// another value was not acknowledged. Two mirrors never have one value:
/// a line break in a path would let the parts of one read as the parts
/// of another, so it is escaped.
pub fn fingerprint(mode: SyncMode, local_root: &Path, provider: &str, cloud_root: &str) -> String {
    format!(
        "{}\n{}\n{}\n{}",
        mode.as_config_value(),
        on_one_line(local_root.as_os_str().as_encoded_bytes()),
        on_one_line(provider.as_bytes()),
        on_one_line(cloud_root.as_bytes())
    )
}

/// A path as one line of text that no other path has. A path of plain
/// text stays as it is. A byte that is no text, which a file name on
/// Linux can hold, is written by its number.
fn on_one_line(path: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut line = String::with_capacity(path.len());
    for chunk in path.utf8_chunks() {
        for character in chunk.valid().chars() {
            match character {
                '\\' => line.push_str("\\\\"),
                '\n' => line.push_str("\\n"),
                character => line.push(character),
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(line, "\\x{byte:02x}");
        }
    }
    line
}

/// Whether the user acknowledged this mode for these two roots.
pub fn acknowledged(
    state_db: &DurableStateDb,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
) -> Result<bool, StateDbError> {
    let wanted = fingerprint(mode, local_root, provider, cloud_root);
    Ok(state_db
        .state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY)?
        .is_some_and(|entry| entry.value == wanted))
}

/// The text of the question about this mirror: of the one that waits, or
/// of the one that [`ask`] would open now.
pub fn question_now(
    state_db: &DurableStateDb,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
) -> Result<String, StateDbError> {
    let mirror = fingerprint(mode, local_root, provider, cloud_root);
    if let Some(waits) = waiting_question(state_db, &mirror)? {
        return Ok(waits.question);
    }
    Ok(if source_is_empty(state_db, &mirror)? {
        question_about_an_empty_source(mode, local_root, cloud_root)
    } else {
        question(mode, local_root, cloud_root)
    })
}

/// The question about this mirror that waits: for the user, or for the
/// daemon to apply the answer.
fn waiting_question(
    state_db: &DurableStateDb,
    fingerprint: &str,
) -> Result<Option<DecisionRecord>, StateDbError> {
    Ok(state_db
        .decisions(false)?
        .into_iter()
        .chain(state_db.resolved_unapplied_decisions()?)
        .find(|asked| {
            asked.kind == DECISION_KIND
                && asked.evidence["fingerprint"].as_str() == Some(fingerprint)
        }))
}

/// Whether the user said yes to this mirror: the acknowledgement is
/// there, or the answer waits for the daemon to apply it.
pub fn confirmed(
    state_db: &DurableStateDb,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
) -> Result<bool, StateDbError> {
    let wanted = fingerprint(mode, local_root, provider, cloud_root);
    Ok(
        acknowledged(state_db, mode, local_root, provider, cloud_root)?
            || waiting_question(state_db, &wanted)?.is_some_and(|asked| !asked.is_open()),
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    pub question: DecisionRecord,
    /// This call opened it.
    pub opened: bool,
}

/// Finds the question about this mirror, or opens it. `None` when the
/// user acknowledged the mirror. The daemon and a setup command both
/// ask, and can do it at the same moment for a profile that was just
/// written: the look and the write are one, so the user reads one
/// question. An answer that the daemon did not apply yet is an answer,
/// and opens no other question.
pub fn ask(
    state_db: &mut DurableStateDb,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<Option<Asked>, StateDbError> {
    let wanted = fingerprint(mode, local_root, provider, cloud_root);
    state_db.in_one_write(|state_db| {
        if acknowledged(state_db, mode, local_root, provider, cloud_root)? {
            return Ok(None);
        }
        if let Some(question) = waiting_question(state_db, &wanted)? {
            return Ok(Some(Asked {
                question,
                opened: false,
            }));
        }
        let question = question_now(state_db, mode, local_root, provider, cloud_root)?;
        let id = state_db.create_decision(
            DECISION_KIND,
            DecisionScope::Profile,
            Some(local_root),
            &question,
            &options(mode),
            &serde_json::json!({
                "mode": mode.as_config_value(),
                "localRoot": local_root.display().to_string(),
                "provider": provider,
                "cloudRoot": cloud_root,
                "fingerprint": wanted,
            }),
            now,
        )?;
        let question = state_db
            .decision(id)?
            .ok_or_else(|| StateDbError::InvalidStateValue(format!("decision {id} vanished")))?;
        Ok(Some(Asked {
            question,
            opened: true,
        }))
    })
}

/// Ends the acknowledgement of `mirror` (its [`fingerprint`]), which just
/// adopted an empty folder to copy from. It belongs in the write of that
/// adoption: whatever happened to the folder before, and whoever said yes
/// when, a mirror never starts from an empty folder unasked, and a write
/// that does not land leaves the folder to the next look.
pub fn end_for_an_empty_source(
    state_db: &mut DurableStateDb,
    mirror: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    state_db.set_state(constants::state::ONE_WAY_SOURCE_EMPTY_KEY, mirror, now)?;
    end_acknowledgement(state_db, now).map(|_| ())
}

/// Whether this mirror adopted an empty folder to copy from, and the user
/// did not confirm it since.
fn source_is_empty(state_db: &DurableStateDb, fingerprint: &str) -> Result<bool, StateDbError> {
    Ok(state_db
        .state(constants::state::ONE_WAY_SOURCE_EMPTY_KEY)?
        .is_some_and(|entry| entry.value == fingerprint))
}

/// Records the acknowledgement of a user who read [`question`] before the
/// profile was written (`vapor profiles add` on a terminal). The daemon
/// can compose the profile before this write, and find the folder that
/// the mirror copies from empty. The user did not read that, so nothing
/// is recorded then, and the question of the daemon stays. Returns
/// whether the yes counts.
pub fn acknowledge_from_a_setup(
    state_db: &mut DurableStateDb,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let mirror = fingerprint(mode, local_root, provider, cloud_root);
    state_db.in_one_write(|state_db| {
        if source_is_empty(state_db, &mirror)? {
            return Ok(false);
        }
        acknowledge(state_db, mode, local_root, provider, cloud_root, now)?;
        Ok(true)
    })
}

/// Records the acknowledgement: the user answered the open question with
/// `enable`.
pub fn acknowledge(
    state_db: &mut DurableStateDb,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let mirror = fingerprint(mode, local_root, provider, cloud_root);
    state_db.in_one_write(|state_db| {
        state_db.delete_state(constants::state::ONE_WAY_SOURCE_EMPTY_KEY)?;
        state_db
            .set_state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY, &mirror, now)
            .map(|_| ())
    })
}

/// Ends the acknowledgement. Every write that adopts another folder as
/// a root calls it, in that write: another folder is another pair of
/// roots, and a mirror over it would overwrite and remove what that
/// folder or the other side holds. The question about the pair before
/// goes too, and so does an answer to it that was not applied yet: it
/// was given for the folder before. The profile then holds behind a new
/// question. Returns how many questions went.
pub fn end_acknowledgement(
    state_db: &mut DurableStateDb,
    now: SystemTime,
) -> Result<usize, StateDbError> {
    state_db.delete_state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY)?;
    state_db.withdraw_questions_of_kind(DECISION_KIND, now)
}

/// Ends the acknowledgement, each question, and each answer that was not
/// applied yet, when it is for another mirror than this one: the profile
/// left the folder that it was for, and can come back to that path while
/// another folder is there. What the user confirmed for this mirror
/// stays.
pub fn end_acknowledgement_of_another_mirror(
    state_db: &mut DurableStateDb,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    if !acknowledged(state_db, mode, local_root, provider, cloud_root)? {
        state_db.delete_state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY)?;
    }
    let wanted = fingerprint(mode, local_root, provider, cloud_root);
    state_db
        .withdraw_questions_with_another(DECISION_KIND, "fingerprint", &wanted, now)
        .map(|_| ())
}

/// Records that the first contact of this mirror found no folder at the
/// path that it copies from, and ends the acknowledgement: the user gave
/// it for a folder that was not there, and a folder that comes there
/// later can be another disk, or an empty one. Returns how many
/// questions went.
pub fn note_missing_source(
    state_db: &mut DurableStateDb,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<usize, StateDbError> {
    let mirror = fingerprint(mode, local_root, provider, cloud_root);
    state_db.in_one_write(|state_db| {
        state_db.set_state(constants::state::ONE_WAY_SOURCE_MISSING_KEY, &mirror, now)?;
        end_acknowledgement(state_db, now)
    })
}

/// The profile is this mirror now, or `two-way`, and no other mirror any
/// more. The record of a missing source goes, and in the same write each
/// yes for another mirror: this mode can adopt an empty folder, or make
/// one, that a return to the other mirror would copy from, and with the
/// folder adopted no look at it comes any more.
pub fn leave_the_other_mirrors(
    state_db: &mut DurableStateDb,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    state_db.in_one_write(|state_db| {
        state_db.delete_state(constants::state::ONE_WAY_SOURCE_MISSING_KEY)?;
        if mode == SyncMode::TwoWay {
            return end_acknowledgement(state_db, now).map(|_| ());
        }
        end_acknowledgement_of_another_mirror(state_db, mode, local_root, provider, cloud_root, now)
    })
}

/// Whether this mirror waits for the folder that it copies from since
/// its first contact ([`note_missing_source`]).
pub fn source_was_missing(
    state_db: &DurableStateDb,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
) -> Result<bool, StateDbError> {
    let mirror = fingerprint(mode, local_root, provider, cloud_root);
    Ok(state_db
        .state(constants::state::ONE_WAY_SOURCE_MISSING_KEY)?
        .is_some_and(|entry| entry.value == mirror))
}

/// The folder that this mirror waited for is there. An acknowledgement
/// that came while it was missing ends too.
pub fn note_found_source(
    state_db: &mut DurableStateDb,
    now: SystemTime,
) -> Result<usize, StateDbError> {
    state_db.in_one_write(|state_db| {
        state_db.delete_state(constants::state::ONE_WAY_SOURCE_MISSING_KEY)?;
        end_acknowledgement(state_db, now)
    })
}

/// The question, in the words every surface shows. It says which side
/// is made to match which, what is overwritten, what is removed, and
/// what has no undo.
pub fn question(mode: SyncMode, local_root: &Path, cloud_root: &str) -> String {
    let local = local_root.display();
    match mode {
        SyncMode::PullOnly => format!(
            "This profile is set to pull-only. Vapor makes {local} an exact copy of the cloud \
             folder {cloud_root}. It overwrites each file that differs on this device, and it \
             removes each file that is only on this device. A removed file goes to the Vapor \
             trash for the retention time, or until a transfer needs its room. With the trash \
             turned off, Vapor keeps no copy of it. An overwritten file has no undo. Enable \
             pull-only for these two folders?"
        ),
        SyncMode::PushOnly => format!(
            "This profile is set to push-only. Vapor makes the cloud folder {cloud_root} an \
             exact copy of {local}. It overwrites each file that differs in the cloud, and it \
             removes each file that is only in the cloud. A removed file goes to the trash of \
             the provider for a limited time. With the trash turned off, a cloud folder on a \
             disk keeps no copy of it. An overwritten file has no undo. Enable push-only for \
             these two folders?"
        ),
        SyncMode::TwoWay => String::new(),
    }
}

/// [`question`] for a mirror that adopted an empty folder to copy from: it
/// says first what that does to the other side. The user can put files
/// into the folder before the answer, so the text is true then too.
pub fn question_about_an_empty_source(
    mode: SyncMode,
    local_root: &Path,
    cloud_root: &str,
) -> String {
    let local = local_root.display().to_string();
    let (source, side) = match mode {
        SyncMode::PushOnly => (local.as_str(), "in the cloud folder"),
        SyncMode::PullOnly => (cloud_root, "in the folder on this device"),
        SyncMode::TwoWay => return String::new(),
    };
    format!(
        "The folder {source} was empty when Vapor first looked into it. While it is empty, the \
         mirror removes every file {side}. If your files are on a disk that is not connected, or \
         in another folder, do not confirm: connect the disk, or give the profile the right \
         folder. {}",
        question(mode, local_root, cloud_root)
    )
}

pub fn options(mode: SyncMode) -> [DecisionOption; 1] {
    [DecisionOption {
        key: OPTION_ENABLE.to_string(),
        label: format!("Enable {} for These Two Folders", mode_title(mode)),
    }]
}

/// A mode in the label of an answer, which has the capitals of a title.
/// A sentence names the mode as `vapor.json` does.
pub fn mode_title(mode: SyncMode) -> &'static str {
    match mode {
        SyncMode::TwoWay => "Two-Way",
        SyncMode::PullOnly => "Pull-Only",
        SyncMode::PushOnly => "Push-Only",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn two_mirrors_never_have_one_fingerprint() {
        let of = |local: &str, cloud: &str| {
            fingerprint(SyncMode::PushOnly, Path::new(local), "filesystem", cloud)
        };
        // The text that the state of a confirmed profile holds.
        assert_eq!(
            of("/Users/sam/My Photos", "/Vapor/Photos"),
            "push-only\n/Users/sam/My Photos\nfilesystem\n/Vapor/Photos"
        );
        // A line break moves a part of one path into the other one, and
        // an escaped line break is not the two characters that show it.
        let mirrors = [
            of("/a\n/b", "/c"),
            of("/a", "/b\n/c"),
            of("/a\\n/b", "/c"),
            of("/a\\\n/b", "/c"),
            of("/a", "/b\\n/c"),
        ];
        for (index, mirror) in mirrors.iter().enumerate() {
            assert_eq!(mirror.lines().count(), 4, "{mirror:?}");
            assert!(!mirrors[..index].contains(mirror), "{mirror:?}");
        }
    }

    /// `/Vapor` can be a folder on a disk and one in an account. A yes for
    /// the one is none for the other, also before the profile adopted a
    /// folder in either.
    #[test]
    fn a_yes_is_for_one_provider() {
        let temp = tempfile::TempDir::new().expect("temp");
        let mut state_db = DurableStateDb::open(temp.path().join("vapor.sqlite")).expect("open");
        let (mode, local) = (SyncMode::PullOnly, Path::new("/home"));
        acknowledge(&mut state_db, mode, local, "filesystem", "/Vapor", at(1)).expect("yes");
        let says_yes =
            |provider| acknowledged(&state_db, mode, local, provider, "/Vapor").expect("read");
        assert!(says_yes("filesystem"));
        assert!(!says_yes("gdrive"));
        let asked = ask(&mut state_db, mode, local, "gdrive", "/Vapor", at(2))
            .expect("ask")
            .expect("a question");
        assert_eq!(asked.question.evidence["provider"], "gdrive");
    }

    /// The user reads the plain question of a setup, and the daemon finds
    /// the folder empty before the yes is written.
    #[test]
    fn a_yes_of_a_setup_does_not_count_for_a_source_that_was_found_empty() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let (mode, local) = (SyncMode::PushOnly, Path::new("/home"));
        let says_yes = |state_db: &mut DurableStateDb| {
            acknowledge_from_a_setup(state_db, mode, local, "filesystem", "/Vapor", at(2))
                .expect("write")
                && acknowledged(state_db, mode, local, "filesystem", "/Vapor").expect("read")
        };
        assert!(says_yes(&mut state_db));
        let mirror = fingerprint(mode, local, "filesystem", "/Vapor");
        end_for_an_empty_source(&mut state_db, &mirror, at(3)).expect("empty");
        assert!(!says_yes(&mut state_db));
        let asked = ask(&mut state_db, mode, local, "filesystem", "/Vapor", at(4))
            .expect("ask")
            .expect("a question");
        assert!(asked.question.question.contains("was empty"));
    }

    /// Two folders whose names are no text show as one text.
    #[cfg(unix)]
    #[test]
    fn two_folders_whose_names_are_no_text_have_two_fingerprints() {
        use std::os::unix::ffi::OsStrExt;
        let of = |name: &[u8]| {
            fingerprint(
                SyncMode::PushOnly,
                Path::new(std::ffi::OsStr::from_bytes(name)),
                "filesystem",
                "/cloud",
            )
        };
        assert_ne!(of(b"/a/\xff"), of(b"/a/\xfe"));
        assert_ne!(of(b"/a/\xff"), of(b"/a/\\xff"));
    }

    #[test]
    fn an_acknowledgement_covers_one_mode_and_one_pair_of_roots() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let local = Path::new("/home/sam/Photos");
        let cloud = "/Photos";
        assert!(
            !acknowledged(&state_db, SyncMode::PullOnly, local, "filesystem", cloud).expect("read")
        );

        acknowledge(
            &mut state_db,
            SyncMode::PullOnly,
            local,
            "filesystem",
            cloud,
            at(1),
        )
        .expect("ack");
        assert!(
            acknowledged(&state_db, SyncMode::PullOnly, local, "filesystem", cloud).expect("read")
        );

        // The other mirror, another local folder, another cloud folder:
        // each is a new mirror that was not acknowledged.
        assert!(
            !acknowledged(&state_db, SyncMode::PushOnly, local, "filesystem", cloud).expect("read")
        );
        assert!(
            !acknowledged(
                &state_db,
                SyncMode::PullOnly,
                Path::new("/home/sam/Other"),
                "filesystem",
                cloud
            )
            .expect("read")
        );
        assert!(
            !acknowledged(
                &state_db,
                SyncMode::PullOnly,
                local,
                "filesystem",
                "/Archive"
            )
            .expect("read")
        );
    }

    #[test]
    fn a_mirror_is_asked_about_once_whoever_asks() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let database = temp.path().join("vapor.sqlite");
        let local = Path::new("/home/sam/Photos");
        let mirror = (SyncMode::PullOnly, local, "/Photos");
        let ask_at = |state_db: &mut DurableStateDb, seconds| {
            ask(
                state_db,
                mirror.0,
                mirror.1,
                "filesystem",
                mirror.2,
                at(seconds),
            )
            .expect("ask")
        };
        drop(DurableStateDb::open(&database).expect("make"));

        // The daemon and a setup command, each with a connection of its
        // own, ask in the same moment.
        let together = std::sync::Barrier::new(2);
        let asked: Vec<Asked> = std::thread::scope(|scope| {
            let askers: Vec<_> = [1, 2]
                .map(|seconds| {
                    let (database, together) = (&database, &together);
                    scope.spawn(move || {
                        let mut state_db = DurableStateDb::open(database).expect("open");
                        together.wait();
                        ask_at(&mut state_db, seconds).expect("not acknowledged")
                    })
                })
                .into_iter()
                .collect();
            askers
                .into_iter()
                .map(|asker| asker.join().expect("asker"))
                .collect()
        });
        assert_eq!(asked[0].question, asked[1].question);
        assert!(asked[0].opened != asked[1].opened, "{asked:?}");
        let mut state_db = DurableStateDb::open(&database).expect("open");
        assert_eq!(state_db.decisions(true).expect("all").len(), 1);

        // Another mode is another question.
        let other = ask(
            &mut state_db,
            SyncMode::PushOnly,
            local,
            "filesystem",
            "/Photos",
            at(3),
        )
        .expect("ask")
        .expect("not acknowledged");
        assert!(other.opened && other.question.id != asked[0].question.id);

        // An answer that waits for the daemon is an answer.
        let confirmed = |state_db: &DurableStateDb| {
            confirmed(state_db, mirror.0, mirror.1, "filesystem", mirror.2)
        };
        assert!(!confirmed(&state_db).expect("read"));
        state_db
            .answer_question(&asked[0].question, OPTION_ENABLE, None, at(4))
            .expect("answer");
        let answered = ask_at(&mut state_db, 5).expect("not applied");
        assert_eq!(
            (answered.question.id, answered.opened),
            (asked[0].question.id, false)
        );
        assert!(confirmed(&state_db).expect("read"));
        assert!(
            !acknowledged(
                &state_db,
                SyncMode::PullOnly,
                local,
                "filesystem",
                "/Photos"
            )
            .expect("read")
        );

        acknowledge(
            &mut state_db,
            SyncMode::PullOnly,
            local,
            "filesystem",
            "/Photos",
            at(6),
        )
        .expect("acknowledge");
        assert_eq!(ask_at(&mut state_db, 7), None);
    }

    #[test]
    fn the_question_names_the_side_that_is_overwritten() {
        let local = Path::new("/home/sam/Photos");
        let pull = question(SyncMode::PullOnly, local, "/Photos");
        assert!(pull.contains("makes /home/sam/Photos an exact copy of the cloud folder /Photos"));
        assert!(pull.contains("removes each file that is only on this device"));
        let push = question(SyncMode::PushOnly, local, "/Photos");
        assert!(push.contains("makes the cloud folder /Photos an exact copy of /home/sam/Photos"));
        assert!(push.contains("removes each file that is only in the cloud"));
        assert_eq!(options(SyncMode::PushOnly)[0].key, "enable");
    }
}
