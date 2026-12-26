//! The acknowledgement a one-way mode needs before it runs.
//!
//! `pull-only` and `push-only` make one side an exact copy of the
//! other: they overwrite files that differ and remove files that the
//! source of truth does not have. A profile in such a mode holds, and
//! syncs nothing, until the user has acknowledged that for this mode
//! and this pair of roots. The acknowledgement is for the folder that
//! was there when the user gave it: a yes compares it with the folder
//! that the profile adopted ([`take_a_yes`]), and the first contact with
//! the one that it finds ([`settle_the_source`]). The question is a
//! decision, so every surface shows the same text, and a `vapor.json`
//! edited by hand cannot start a mirror on its own. A change of the mode
//! or of a root is a new mirror and asks again.

use std::path::Path;
use std::time::SystemTime;

use vapor_shared::{SyncMode, constants};

use crate::mirror_source::{InTheFolder, NoLook, SourceLook};
use crate::root_identity::{has_adopted, is_the_adopted_root, source_of_the_mirror};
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
    let why = asks_again(state_db, &mirror)?;
    Ok(question_for(why, mode, local_root, cloud_root))
}

/// The text of the question that gives `why`; the plain one with `None`.
fn question_for(
    why: Option<AsksAgain>,
    mode: SyncMode,
    local_root: &Path,
    cloud_root: &str,
) -> String {
    match why {
        Some(why) => question_that_asks_again(why, mode, local_root, cloud_root),
        None => question(mode, local_root, cloud_root),
    }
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

/// Why a mirror asks with a reason in its question.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AsksAgain {
    /// No file in the folder that it copies from syncs.
    NothingSyncs,
    /// The folder is not the one that the user confirmed, or it held
    /// nothing that syncs then.
    AnotherFolder,
    /// The yes kept nothing to compare the folder with, or nothing tells
    /// the folder that is there now.
    CannotTell,
    /// The look found no file that syncs in the part that it read.
    NotAllRead,
}

impl AsksAgain {
    const ALL: [Self; 4] = [
        AsksAgain::NothingSyncs,
        AsksAgain::AnotherFolder,
        AsksAgain::CannotTell,
        AsksAgain::NotAllRead,
    ];

    fn as_str(self) -> &'static str {
        match self {
            AsksAgain::NothingSyncs => "nothing-syncs",
            AsksAgain::AnotherFolder => "another-folder",
            AsksAgain::CannotTell => "cannot-tell",
            AsksAgain::NotAllRead => "not-all-read",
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
        .map(|entry| entry.value)
        .filter(|kept| kept.starts_with(&format!("{mirror}\n")));
    state_db.delete_state(constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY)?;
    let found = look.for_a_yes().map(|folder| with_a_line(mirror, folder));
    if look.holds == InTheFolder::AFileSyncs && found.is_some() && found == confirmed {
        return Ok(());
    }
    let said_yes = state_db
        .state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY)?
        .is_some_and(|entry| entry.value == mirror)
        || waiting_question(state_db, mirror)?.is_some_and(|asked| !asked.is_open());
    let why = match look.holds {
        InTheFolder::NothingSyncs => AsksAgain::NothingSyncs,
        InTheFolder::NotAllRead => AsksAgain::NotAllRead,
        // Nobody confirmed the mirror, and its question is the plain one.
        InTheFolder::AFileSyncs if !said_yes => return Ok(()),
        InTheFolder::AFileSyncs if confirmed.is_none() || found.is_none() => AsksAgain::CannotTell,
        InTheFolder::AFileSyncs => AsksAgain::AnotherFolder,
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

/// The reason that the question about this mirror gives. `None` when it is
/// the plain one, or when the user confirmed the mirror since.
fn asks_again(
    state_db: &DurableStateDb,
    fingerprint: &str,
) -> Result<Option<AsksAgain>, StateDbError> {
    let Some(entry) = state_db.state(constants::state::ONE_WAY_ASKS_AGAIN_KEY)? else {
        return Ok(None);
    };
    Ok(AsksAgain::ALL
        .into_iter()
        .find(|why| entry.value == with_a_line(fingerprint, why.as_str())))
}

/// Keeps what a look at the folder that `mirror` copies from found when the
/// user confirmed the mirror (`SourceLook::for_a_yes`). It belongs in the
/// write that records the yes. `None` is a yes that no folder is known
/// for: the first contact asks.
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

/// The mirror that a yes is about.
#[derive(Clone, Copy, Debug)]
pub struct MirrorRoots<'a> {
    pub mode: SyncMode,
    pub local_root: &'a Path,
    pub provider: &'a str,
    pub cloud_root: &'a str,
}

/// What became of a yes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Yes<T> {
    /// It is recorded, with what the record gave.
    Counts(T),
    /// Nothing is recorded, and the open question has another text now than
    /// the user read.
    HasAnotherText,
    /// Nothing is recorded, and the question stays as it is. The text says
    /// why, and what the user can do.
    Refused(String),
}

/// Takes the yes to `mirror`. It counts for the folder that is at the path
/// of the source when the user gives it, and only when that is the folder
/// that the profile adopts later, or adopted before:
///
/// - With no folder adopted, the yes keeps what the look found, and
///   [`settle_the_source`] compares it at the first contact.
/// - With a folder adopted, the look has to find that folder. When no file
///   in it syncs, or a part of it could not be read, the user has to have
///   read that in the question.
/// - The profile can adopt the folder during the look. Then a second look
///   has to find the same folder, with a file that syncs both times.
///
/// The question has to be the one that the user read: `question`, or with
/// `None` the plain one, which a setup asks before it writes the profile.
/// `mirror` is what the profile is now. `look` runs before the write,
/// because it can take seconds. `record` writes the yes in the write that
/// compares.
pub fn take_a_yes<T>(
    state_db: &mut DurableStateDb,
    mirror: MirrorRoots<'_>,
    question: Option<&DecisionRecord>,
    look: &mut dyn FnMut() -> Result<SourceLook, NoLook>,
    now: SystemTime,
    record: impl Fn(&mut DurableStateDb) -> Result<T, StateDbError>,
) -> Result<Yes<T>, StateDbError> {
    let MirrorRoots {
        mode,
        local_root,
        provider,
        cloud_root,
    } = mirror;
    let Some(side) = source_of_the_mirror(mode) else {
        return record(state_db).map(Yes::Counts);
    };
    let name = fingerprint(mode, local_root, provider, cloud_root);
    if question.is_some_and(|asked| asked.evidence["fingerprint"].as_str() != Some(name.as_str())) {
        return Ok(Yes::Refused(NOT_THIS_MIRROR.to_string()));
    }
    let read = question.and_then(|asked| reason_in(&asked.question, mirror));
    let first = look();
    let mut second = None;
    loop {
        let taken = state_db.in_one_write(|state_db| {
            let is_adopted = has_adopted(state_db, side)?;
            // Answered on another surface: the record says so.
            if is_adopted && confirmed(state_db, mode, local_root, provider, cloud_root)? {
                return record(state_db).map(|recorded| Some(Yes::Counts(recorded)));
            }
            let why = asks_again(state_db, &name)?;
            if why != read {
                rewrite_the_question(state_db, mirror, why, now)?;
                return Ok(Some(Yes::HasAnotherText));
            }
            if !is_adopted {
                let kept = first.as_ref().ok().and_then(SourceLook::for_a_yes);
                keep_the_confirmed_source(state_db, &name, kept, now)?;
                return record(state_db).map(|recorded| Some(Yes::Counts(recorded)));
            }
            let found = match second.as_ref().unwrap_or(&first) {
                Ok(found) => found,
                Err(no_look) => return Ok(Some(Yes::Refused(not_recorded(no_look)))),
            };
            if !is_the_adopted_root(state_db, side, found)? {
                // An adoption gives a folder on a disk its marker.
                if second.is_none() && found.root.is_none() {
                    return Ok(None);
                }
                return Ok(Some(Yes::Refused(NOT_AT_ITS_PATH.to_string())));
            }
            if second.is_some() {
                let is_the_first_one = first.as_ref().is_ok_and(|first| {
                    first.found_a_source() && found.found_a_source() && first.folder == found.folder
                });
                if !is_the_first_one {
                    return Ok(Some(Yes::Refused(ADOPTED_MEANWHILE.to_string())));
                }
            }
            let why = match found.holds {
                InTheFolder::AFileSyncs => None,
                InTheFolder::NothingSyncs => Some(AsksAgain::NothingSyncs),
                InTheFolder::NotAllRead => Some(AsksAgain::NotAllRead),
            };
            match why.filter(|why| read != Some(*why)) {
                None => record(state_db).map(|recorded| Some(Yes::Counts(recorded))),
                Some(why) => {
                    ask_with_a_reason(state_db, mirror, why, now)?;
                    Ok(Some(Yes::HasAnotherText))
                }
            }
        })?;
        match taken {
            Some(yes) => return Ok(yes),
            None => second = Some(look()),
        }
    }
}

/// The refusal of a yes to a question about another mirror than the profile
/// is now.
pub const NOT_THIS_MIRROR: &str = "The folders or the mode of this profile are not the ones of \
     this question now, so the yes is not recorded. Put the folder back, or read the question \
     again.";
const NOT_AT_ITS_PATH: &str = "The folder that this profile copies from is not at its path now, \
     so the yes is not recorded. Put it back, or answer the question about the folder first.";
const ADOPTED_MEANWHILE: &str = "Vapor started to use the folder that this mirror copies from \
     while it looked into it, and cannot tell that it is the folder of your yes, so the yes is \
     not recorded. Check that the folder holds your files, and answer the question again.";

fn not_recorded(no_look: &NoLook) -> String {
    match no_look {
        NoLook::NoFolder => NOT_AT_ITS_PATH.to_string(),
        NoLook::NoAnswer(provider) => {
            format!(
                "{provider} gave no answer, so the yes is not recorded. Answer the question again."
            )
        }
        NoLook::Cannot(cause) => format!(
            "Vapor cannot look into the folder that this profile copies from, so the yes is not \
             recorded: {cause}."
        ),
    }
}

/// The open question about `mirror` says `why` from now on, under its
/// number, and so does one that opens later.
fn ask_with_a_reason(
    state_db: &mut DurableStateDb,
    mirror: MirrorRoots<'_>,
    why: AsksAgain,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let MirrorRoots {
        mode,
        local_root,
        provider,
        cloud_root,
    } = mirror;
    let name = fingerprint(mode, local_root, provider, cloud_root);
    state_db.set_state(
        constants::state::ONE_WAY_ASKS_AGAIN_KEY,
        &with_a_line(&name, why.as_str()),
        now,
    )?;
    rewrite_the_question(state_db, mirror, Some(why), now)
}

/// Gives the open question about `mirror` the text for `why`, under its
/// number. A question can have another one: the state holds the reason of
/// one mirror, and a build before this one had other words.
fn rewrite_the_question(
    state_db: &mut DurableStateDb,
    mirror: MirrorRoots<'_>,
    why: Option<AsksAgain>,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let MirrorRoots {
        mode,
        local_root,
        provider,
        cloud_root,
    } = mirror;
    let name = fingerprint(mode, local_root, provider, cloud_root);
    if let Some(open) = waiting_question(state_db, &name)? {
        state_db.update_open_decision(
            open.id,
            &question_for(why, mode, local_root, cloud_root),
            &options(mode),
            &open.evidence,
            now,
        )?;
    }
    Ok(())
}

/// The reason in the text of a question about `mirror` that a user read.
fn reason_in(question: &str, mirror: MirrorRoots<'_>) -> Option<AsksAgain> {
    AsksAgain::ALL.into_iter().find(|why| {
        question
            == question_that_asks_again(*why, mirror.mode, mirror.local_root, mirror.cloud_root)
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
            "This profile is set to pull-only. Vapor makes the folder {local} on this \
             device an exact copy of the folder {cloud_root} in the cloud. It overwrites each file that differs on this device, and it \
             removes each file that is only on this device. A removed file goes to the Vapor \
             trash for the retention time, or until a transfer needs its room. With the trash \
             turned off, Vapor keeps no copy of it. An overwritten file has no undo. Enable \
             pull-only for these two folders?"
        ),
        SyncMode::PushOnly => format!(
            "This profile is set to push-only. Vapor makes the folder {cloud_root} in the \
             cloud an exact copy of the folder {local} on this device. It overwrites each file that differs in the cloud, and it \
             removes each file that is only in the cloud. A removed file goes to the trash of \
             the provider for a limited time. With the trash turned off, a folder on a \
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
        SyncMode::PushOnly => (local.as_str(), "in the folder in the cloud"),
        SyncMode::PullOnly => (cloud_root, "in the folder on this device"),
        SyncMode::TwoWay => return String::new(),
    };
    let first = match why {
        AsksAgain::NothingSyncs => format!(
            "The folder {source} was empty when Vapor looked into it, or no file in it syncs. \
             While that is so, the mirror removes every file {side}. If your files are on \
             a disk that is not connected, or in another folder, do not confirm: connect the \
             disk, or give the profile the right folder."
        ),
        AsksAgain::AnotherFolder => format!(
            "The folder {source} is not as it was when you confirmed this mirror. Check that it \
             holds your files before you confirm again: the mirror removes every file {side} \
             that is not in it."
        ),
        AsksAgain::NotAllRead => format!(
            "Vapor found no file that syncs in the part of the folder {source} that it could \
             read. Check that it holds your files before you confirm: the mirror removes every \
             file {side} that is not in it."
        ),
        AsksAgain::CannotTell => format!(
            "Vapor cannot tell whether the folder {source} is the one that was there when you \
             confirmed this mirror. Check that it holds your files before you confirm again: the \
             mirror removes every file {side} that is not in it."
        ),
    };
    format!("{first} {}", question(mode, local_root, cloud_root))
}

pub fn options(mode: SyncMode) -> [DecisionOption; 1] {
    [DecisionOption {
        key: OPTION_ENABLE.to_string(),
        label: format!("Enable {}", mode_title(mode)),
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
        assert!(pull.contains(
            "makes the folder /home/sam/Photos on this device an exact copy of the folder /Photos in \
             the cloud"
        ));
        assert!(pull.contains("removes each file that is only on this device"));
        let push = question(SyncMode::PushOnly, local, "/Photos");
        assert!(push.contains(
            "makes the folder /Photos in the cloud an exact copy of the folder /home/sam/Photos on \
             this device"
        ));
        assert!(push.contains("removes each file that is only in the cloud"));
        assert_eq!(options(SyncMode::PushOnly)[0].key, "enable");
    }
}
