//! The acknowledgement a one-way mode needs before it runs.
//!
//! `pull-only` and `push-only` make one side an exact copy of the
//! other: they overwrite files that differ and remove files that the
//! source of truth does not have. A profile in such a mode holds, and
//! syncs nothing, until the user has acknowledged that for this mode
//! and this pair of roots. The acknowledgement is for the folder that
//! was there when the user gave it: the first contact compares that
//! folder with the one that it finds ([`settle_the_source`]). The question is a decision, so every
//! surface shows the same text, and a `vapor.json` edited by hand
//! cannot start a mirror on its own. A change of the mode or of a root
//! is a new mirror and asks again.

use std::path::Path;
use std::time::SystemTime;

use vapor_shared::{SyncMode, constants};

use crate::mirror_source::SourceLook;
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
    Ok(match asks_again(state_db, &mirror)? {
        Some(why) => question_that_asks_again(why, mode, local_root, cloud_root),
        None => question(mode, local_root, cloud_root),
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

/// Why a mirror asks one more time after its first contact.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AsksAgain {
    /// No file in the folder that it copies from syncs.
    NothingSyncs,
    /// The folder is not the one that the user confirmed, or it held
    /// nothing that syncs then.
    AnotherFolder,
}

impl AsksAgain {
    fn as_str(self) -> &'static str {
        match self {
            AsksAgain::NothingSyncs => "nothing-syncs",
            AsksAgain::AnotherFolder => "another-folder",
        }
    }
}

/// Compares the folder that `mirror` (its [`fingerprint`]) copies from with
/// the one that the user confirmed. It belongs in the write that adopts
/// the folder at the first contact. The confirmation stays only for the
/// same folder, with a file that syncs in it then and now. Whatever came
/// between the two does not matter, and a write that does not land leaves
/// the comparison to the next look.
pub fn settle_the_source(
    state_db: &mut DurableStateDb,
    mirror: &str,
    look: &SourceLook,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let confirmed = state_db
        .state(constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY)?
        .map(|entry| entry.value);
    state_db.delete_state(constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY)?;
    if look
        .for_a_yes()
        .is_some_and(|folder| confirmed == Some(with_a_line(mirror, folder)))
    {
        return Ok(());
    }
    let said_yes = state_db
        .state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY)?
        .is_some_and(|entry| entry.value == mirror)
        || waiting_question(state_db, mirror)?.is_some_and(|asked| !asked.is_open());
    let why = match (look.a_file_syncs, said_yes) {
        (false, _) => AsksAgain::NothingSyncs,
        (true, true) => AsksAgain::AnotherFolder,
        // Nobody confirmed the mirror, and its question is the plain one.
        (true, false) => return Ok(()),
    };
    state_db.set_state(
        constants::state::ONE_WAY_ASKS_AGAIN_KEY,
        &with_a_line(mirror, why.as_str()),
        now,
    )?;
    end_acknowledgement(state_db, now).map(|_| ())
}

/// `mirror`, which is four lines, and one line more.
fn with_a_line(mirror: &str, line: &str) -> String {
    format!("{mirror}\n{}", on_one_line(line.as_bytes()))
}

/// Why this mirror asks one more time since its first contact. `None` when
/// it does not, or when the user confirmed it since.
fn asks_again(
    state_db: &DurableStateDb,
    fingerprint: &str,
) -> Result<Option<AsksAgain>, StateDbError> {
    let Some(entry) = state_db.state(constants::state::ONE_WAY_ASKS_AGAIN_KEY)? else {
        return Ok(None);
    };
    Ok([AsksAgain::NothingSyncs, AsksAgain::AnotherFolder]
        .into_iter()
        .find(|why| entry.value == with_a_line(fingerprint, why.as_str())))
}

/// Keeps what tells the folder that `mirror` copies from, as a look found
/// it when the user confirmed the mirror (`SourceLook::for_a_yes`). It
/// belongs in the write that records the yes. `None` is a yes that no
/// folder is known for: the first contact asks.
pub fn keep_the_confirmed_source(
    state_db: &mut DurableStateDb,
    mirror: &str,
    source: Option<&str>,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let key = constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY;
    match source {
        Some(folder) => state_db
            .set_state(key, &with_a_line(mirror, folder), now)
            .map(|_| ()),
        None => state_db.delete_state(key).map(|_| ()),
    }
}

/// Records the acknowledgement of a user who read [`question`] before the
/// profile was written (`vapor profiles add` on a terminal), for the
/// folder `source` as a look found it at that yes. With no such folder
/// nothing is recorded, and the first contact asks. The same holds when
/// the daemon composed the profile before this write and asks one more
/// time: the user did not read that. Returns whether the yes counts.
pub fn acknowledge_from_a_setup(
    state_db: &mut DurableStateDb,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
    source: Option<&str>,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let mirror = fingerprint(mode, local_root, provider, cloud_root);
    state_db.in_one_write(|state_db| {
        if source.is_none() || asks_again(state_db, &mirror)?.is_some() {
            return Ok(false);
        }
        acknowledge(state_db, mode, local_root, provider, cloud_root, now)?;
        keep_the_confirmed_source(state_db, &mirror, source, now)?;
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
        state_db.delete_state(constants::state::ONE_WAY_ASKS_AGAIN_KEY)?;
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
    state_db.delete_state(constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY)?;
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
    if state_db
        .state(constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY)?
        .is_some_and(|entry| !entry.value.starts_with(&format!("{wanted}\n")))
    {
        state_db.delete_state(constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY)?;
    }
    state_db
        .withdraw_questions_with_another(DECISION_KIND, "fingerprint", &wanted, now)
        .map(|_| ())
}

/// The profile is this mirror now, or `two-way`, and no other mirror any
/// more: each yes for another mirror ends. This mode changes the two sides
/// in its own way, and it can adopt the folder that the other mirror
/// copies from, which then never compares it.
pub fn leave_the_other_mirrors(
    state_db: &mut DurableStateDb,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
    now: SystemTime,
) -> Result<(), StateDbError> {
    state_db.in_one_write(|state_db| {
        if mode == SyncMode::TwoWay {
            return end_acknowledgement(state_db, now).map(|_| ());
        }
        end_acknowledgement_of_another_mirror(state_db, mode, local_root, provider, cloud_root, now)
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

/// [`question`] for a mirror that asks one more time after its first
/// contact: it says first why. The user can put files into the folder
/// before the answer, so the text is true then too.
fn question_that_asks_again(
    why: AsksAgain,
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
    let first = match why {
        AsksAgain::NothingSyncs => format!(
            "The folder {source} was empty when Vapor first looked into it, or no file in it \
             syncs. While that is so, the mirror removes every file {side}. If your files are on \
             a disk that is not connected, or in another folder, do not confirm: connect the \
             disk, or give the profile the right folder."
        ),
        AsksAgain::AnotherFolder => format!(
            "The folder {source} is not as it was when you confirmed this mirror. Check that it \
             holds your files before you confirm again: the mirror removes every file {side} \
             that is not in it."
        ),
    };
    format!("{first} {}", question(mode, local_root, cloud_root))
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
            let source = Some("the folder");
            acknowledge_from_a_setup(state_db, mode, local, "filesystem", "/Vapor", source, at(2))
                .expect("write")
                && acknowledged(state_db, mode, local, "filesystem", "/Vapor").expect("read")
        };
        assert!(says_yes(&mut state_db));
        let mirror = fingerprint(mode, local, "filesystem", "/Vapor");
        settle_the_source(&mut state_db, &mirror, &SourceLook::default(), at(3)).expect("empty");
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
