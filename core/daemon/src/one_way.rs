//! The acknowledgement a one-way mode needs before it runs.
//!
//! `pull-only` and `push-only` make one side an exact copy of the
//! other: they overwrite files that differ and remove files that the
//! source of truth does not have. A profile in such a mode holds, and
//! syncs nothing, until the user has acknowledged that for this mode
//! and this pair of roots. The acknowledgement is for the folder that
//! was there when the user gave it: a yes compares it with the folder
//! that the profile adopted ([`take_a_yes`]), and the first contact with
//! the one that it finds ([`settle_the_source`]). A surface that asks looks
//! into that folder first, so the question says when nothing in it syncs
//! ([`say_what_a_look_found`]). The question is a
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
    Ok(question_for(why, mode, local_root, provider, cloud_root))
}

/// The text of the question that gives `why`; the plain one with `None`.
pub fn question_for(
    why: Option<AsksAgain>,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
) -> String {
    match why {
        Some(why) => question_that_asks_again(why, mode, local_root, provider, cloud_root),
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
        let why = asks_again(state_db, &wanted)?;
        let id = state_db.create_decision(
            DECISION_KIND,
            DecisionScope::Profile,
            Some(local_root),
            &question_for(why, mode, local_root, provider, cloud_root),
            &options(),
            &serde_json::json!({
                "mode": mode.as_config_value(),
                "localRoot": local_root.display().to_string(),
                "provider": provider,
                "cloudRoot": cloud_root,
                "fingerprint": wanted,
                REASON: why.map(AsksAgain::as_str),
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

/// A surface that asks about `mirror`, which nobody confirmed, looked into the folder that
/// it copies from. The question says from now on what the look found. After the first
/// contact the look has to find the adopted folder, and a file in it does not end the
/// doubt whether that is the folder of the user.
pub fn say_what_a_look_found(
    state_db: &mut DurableStateDb,
    mirror: MirrorRoots<'_>,
    found: &SourceLook,
    now: SystemTime,
) -> Result<(), StateDbError> {
    let MirrorRoots {
        mode,
        local_root,
        provider,
        cloud_root,
    } = mirror;
    let Some(side) = source_of_the_mirror(mode) else {
        return Ok(());
    };
    let why = AsksAgain::for_what_is_in(found.holds);
    state_db.in_one_write(|state_db| {
        if confirmed(state_db, mode, local_root, provider, cloud_root)? {
            return Ok(());
        }
        if has_adopted(state_db, side)? {
            let is_in_doubt = matches!(
                asks_again(state_db, &mirror.fingerprint())?,
                Some(AsksAgain::AnotherFolder | AsksAgain::CannotTell)
            );
            if why.is_none() && is_in_doubt || !is_the_adopted_root(state_db, side, found)? {
                return Ok(());
            }
        }
        ask_with(state_db, mirror, why, now)
    })
}

/// The question about `mirror` has the text for `why` from now on. An open one with that
/// text stays. One with another text goes, and the new one has another number: a user can
/// have read the text before, and answer by the number alone.
fn ask_with(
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
    let name = mirror.fingerprint();
    let key = constants::state::ONE_WAY_ASKS_AGAIN_KEY;
    match why {
        Some(why) => {
            state_db.set_state(key, &with_a_line(&name, why.as_str()), now)?;
        }
        None => {
            state_db.delete_state(key)?;
        }
    }
    let text = question_for(why, mode, local_root, provider, cloud_root);
    if let Some(asked) = waiting_question(state_db, &name)?.filter(|asked| asked.question != text) {
        state_db.withdraw_decision(asked.id, now)?;
    }
    ask(state_db, mode, local_root, provider, cloud_root, now).map(|_| ())
}

/// Whether the question about `mirror` is open and gives `why`.
fn is_open_with(
    state_db: &DurableStateDb,
    mirror: &str,
    why: AsksAgain,
) -> Result<bool, StateDbError> {
    let open = waiting_question(state_db, mirror)?.filter(DecisionRecord::is_open);
    Ok(open.is_some_and(|asked| asked.evidence[REASON].as_str() == Some(why.as_str())))
}

/// The key of [`AsksAgain`] in the evidence of a question, for a surface that says it in
/// words of its own. It is `null` for the plain question.
const REASON: &str = "asksAgain";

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

    /// What the question about a folder has to say that a look found so.
    pub fn for_what_is_in(folder: InTheFolder) -> Option<Self> {
        match folder {
            InTheFolder::AFileSyncs => None,
            InTheFolder::NothingSyncs => Some(AsksAgain::NothingSyncs),
            InTheFolder::NotAllRead => Some(AsksAgain::NotAllRead),
        }
    }
}

/// Compares the folder that `mirror` (its [`fingerprint`]) copies from with
/// the one that the user confirmed. It belongs in the write that adopts
/// the folder at the first contact. The confirmation stays only for the
/// same folder, with a file that syncs in it then and now, or with what the
/// question of that yes said about it ([`is_what_the_user_read_about`]).
/// Whatever came between the two does not matter, and a write that does not
/// land leaves the comparison to the next look.
///
/// A question that is open and says already what is found stays: a user can be
/// reading it. One with another text goes, and the next one has another number.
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
    if look.holds == InTheFolder::AFileSyncs && found.is_some() && found == confirmed
        || confirmed
            .as_deref()
            .is_some_and(|kept| is_what_the_user_read_about(mirror, kept, look))
    {
        return Ok(());
    }
    let said_yes = state_db
        .state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY)?
        .is_some_and(|entry| entry.value == mirror)
        || waiting_question(state_db, mirror)?.is_some_and(|asked| !asked.is_open());
    let why = match look.holds {
        InTheFolder::NothingSyncs => AsksAgain::NothingSyncs,
        InTheFolder::NotAllRead => AsksAgain::NotAllRead,
        // Nobody confirmed the mirror, and its question is the plain one. A look before
        // this one can have found nothing that syncs, and the question then says so.
        InTheFolder::AFileSyncs if !said_yes => {
            if asks_again(state_db, mirror)?.is_some() {
                state_db.delete_state(constants::state::ONE_WAY_ASKS_AGAIN_KEY)?;
                state_db.withdraw_open_questions_of_kind(DECISION_KIND, now)?;
            }
            return Ok(());
        }
        InTheFolder::AFileSyncs if confirmed.is_none() || found.is_none() => AsksAgain::CannotTell,
        InTheFolder::AFileSyncs => AsksAgain::AnotherFolder,
    };
    match is_open_with(state_db, mirror, why)? {
        true => state_db.delete_state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY)?,
        false => end_acknowledgement(state_db, now)? > 0,
    };
    state_db
        .set_state(
            constants::state::ONE_WAY_ASKS_AGAIN_KEY,
            &with_a_line(mirror, why.as_str()),
            now,
        )
        .map(|_| ())
}

/// Whether `kept`, what a yes to `mirror` kept, says that the user read about the folder
/// of `look` what the look found in it. The yes to such a question is for exactly this
/// folder: as the question said, or with a file that syncs in it by now.
fn is_what_the_user_read_about(mirror: &str, kept: &str, look: &SourceLook) -> bool {
    let Some(folder) = look.folder.as_deref() else {
        return false;
    };
    let read = |why| kept == a_reason_that_was_read(mirror, why, folder);
    match AsksAgain::for_what_is_in(look.holds) {
        Some(why) => read(why),
        None => AsksAgain::ALL.into_iter().any(read),
    }
}

/// What a yes to the question with `why` about `folder` keeps. One line more than any
/// other yes keeps, so none reads as the other.
fn a_reason_that_was_read(mirror: &str, why: AsksAgain, folder: &str) -> String {
    with_a_line(&with_a_line(mirror, why.as_str()), folder)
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

impl MirrorRoots<'_> {
    fn fingerprint(&self) -> String {
        fingerprint(self.mode, self.local_root, self.provider, self.cloud_root)
    }
}

/// What the user read before a yes.
#[derive(Clone, Copy, Debug)]
pub enum Read<'a> {
    /// The question that is open.
    TheQuestion {
        asked: &'a DecisionRecord,
        /// The caller named the text that the user read. With no such word nobody knows
        /// it, and at the first contact the yes counts for no folder in which nothing syncs.
        is_named: bool,
    },
    /// The question of a setup, which asks before it writes the profile, with this reason
    /// in its text.
    BeforeTheProfile(Option<AsksAgain>),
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
/// - With a folder adopted, the look has to find that folder.
/// - The profile can adopt the folder during the look. Then a second look
///   has to find the same folder, with the same in it.
///
/// When no file in the folder syncs, or a part of it could not be read, the
/// user has to have read that in the question. The question has to be the one
/// that is there now.
/// `mirror` is what the profile is now. `look` runs before the write,
/// because it can take seconds. `record` writes the yes in the write that
/// compares.
pub fn take_a_yes<T>(
    state_db: &mut DurableStateDb,
    mirror: MirrorRoots<'_>,
    read_from: Read<'_>,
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
    let name = mirror.fingerprint();
    let (read, is_named) = match read_from {
        Read::TheQuestion { asked, is_named } => {
            if asked.evidence["fingerprint"].as_str() != Some(name.as_str()) {
                return Ok(Yes::Refused(NOT_THIS_MIRROR.to_string()));
            }
            (reason_in(&asked.question, mirror), is_named)
        }
        Read::BeforeTheProfile(why) => (why, true),
    };
    let is_a_setup = matches!(read_from, Read::BeforeTheProfile(_));
    let first = look();
    let mut second = None;
    loop {
        let taken = state_db.in_one_write(|state_db| {
            // The question can go during the look, as when the profile leaves the mirror.
            // The record then says so.
            if let Read::TheQuestion { asked, .. } = read_from
                && !(state_db.decision(asked.id)?).is_some_and(|asked| asked.is_open())
            {
                return record(state_db).map(|recorded| Some(Yes::Counts(recorded)));
            }
            let is_adopted = has_adopted(state_db, side)?;
            // Answered on another surface: the record says so.
            if is_adopted && confirmed(state_db, mode, local_root, provider, cloud_root)? {
                return record(state_db).map(|recorded| Some(Yes::Counts(recorded)));
            }
            let why = asks_again(state_db, &name)?;
            // Nobody asked yet while a setup did.
            if why != read && !(is_a_setup && why.is_none()) {
                ask_with(state_db, mirror, why, now)?;
                return Ok(Some(Yes::HasAnotherText));
            }
            if !is_adopted {
                let Ok(found) = &first else {
                    keep_the_confirmed_source(state_db, &name, None, now)?;
                    return record(state_db).map(|recorded| Some(Yes::Counts(recorded)));
                };
                let why = AsksAgain::for_what_is_in(found.holds);
                if let Some(why) = why.filter(|why| read != Some(*why)) {
                    ask_with(state_db, mirror, Some(why), now)?;
                    return Ok(Some(Yes::HasAnotherText));
                }
                match (why, &found.folder) {
                    (Some(why), Some(folder)) if is_named => {
                        state_db.set_state(
                            constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY,
                            &a_reason_that_was_read(&name, why, folder),
                            now,
                        )?;
                    }
                    _ => keep_the_confirmed_source(state_db, &name, found.for_a_yes(), now)?,
                }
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
                    first.folder.is_some()
                        && (&first.folder, first.holds) == (&found.folder, found.holds)
                });
                if !is_the_first_one {
                    return Ok(Some(Yes::Refused(ADOPTED_MEANWHILE.to_string())));
                }
            }
            let why = AsksAgain::for_what_is_in(found.holds);
            match why.filter(|why| read != Some(*why)) {
                None => record(state_db).map(|recorded| Some(Yes::Counts(recorded))),
                Some(why) => {
                    ask_with(state_db, mirror, Some(why), now)?;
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

/// The reason in the text of a question about `mirror` that a user read.
fn reason_in(question: &str, mirror: MirrorRoots<'_>) -> Option<AsksAgain> {
    let MirrorRoots {
        mode,
        local_root,
        provider,
        cloud_root,
    } = mirror;
    AsksAgain::ALL.into_iter().find(|why| {
        question == question_that_asks_again(*why, mode, local_root, provider, cloud_root)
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
/// goes too, with its reason, and so does an answer to it that was not
/// applied yet: it was given for the folder before. The profile then holds
/// behind a new question. Returns how many questions went.
pub fn end_acknowledgement(
    state_db: &mut DurableStateDb,
    now: SystemTime,
) -> Result<usize, StateDbError> {
    state_db.delete_state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY)?;
    state_db.delete_state(constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY)?;
    state_db.delete_state(constants::state::ONE_WAY_ASKS_AGAIN_KEY)?;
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
    for key in [
        constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY,
        constants::state::ONE_WAY_ASKS_AGAIN_KEY,
    ] {
        if state_db
            .state(key)?
            .is_some_and(|entry| !entry.value.starts_with(&format!("{wanted}\n")))
        {
            state_db.delete_state(key)?;
        }
    }
    state_db
        .withdraw_questions_with_another(DECISION_KIND, "fingerprint", &wanted, now)
        .map(|_| ())
}

/// The profile is this mirror now, or `two-way`, and no other mirror any
/// more: each yes for another mirror ends, and so does what a look found for
/// one. This mode changes the two sides in its own way, and it can adopt the
/// folder that the other mirror copies from, which then never compares it.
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

/// The question, in the words every surface shows: which folder becomes a copy of which,
/// what that does to its files, and that it cannot be undone. What a trash keeps of them,
/// and for how long, is in `docs/architecture/sync-modes.md`.
pub fn question(mode: SyncMode, local_root: &Path, cloud_root: &str) -> String {
    let Some(Sides { source, target }) = Sides::of(mode, local_root, cloud_root) else {
        return String::new();
    };
    format!(
        "Replace {target}? It becomes a copy of {source}. Its other files are deleted, and you \
         can't undo this."
    )
}

/// The two folders of a mirror, as a question names them.
struct Sides {
    source: String,
    target: String,
}

impl Sides {
    /// `None` for `two-way`, which is no mirror.
    fn of(mode: SyncMode, local_root: &Path, cloud_root: &str) -> Option<Self> {
        let here = format!("the folder {} on this device", local_root.display());
        let there = format!("the folder {cloud_root} in the cloud");
        match mode {
            SyncMode::PullOnly => Some(Self {
                source: there,
                target: here,
            }),
            SyncMode::PushOnly => Some(Self {
                source: here,
                target: there,
            }),
            SyncMode::TwoWay => None,
        }
    }
}

/// [`question`] with a reason: it says first what a look found in the folder that the
/// mirror copies from, or why nobody can tell that folder.
fn question_that_asks_again(
    why: AsksAgain,
    mode: SyncMode,
    local_root: &Path,
    provider: &str,
    cloud_root: &str,
) -> String {
    let Some(Sides { source, target }) = Sides::of(mode, local_root, cloud_root) else {
        return String::new();
    };
    let becomes = with_a_capital(&format!("{target} becomes a copy of it"));
    // A disk that is not connected can leave an empty folder at its place.
    let is_on_a_disk = mode == SyncMode::PushOnly || provider == constants::provider::FILESYSTEM;
    match why {
        // It can hold files that a rule hides.
        AsksAgain::NothingSyncs => format!(
            "{} has nothing to sync. {becomes}, so all its files are deleted, and you can't \
             undo this. {}",
            with_a_capital(&source),
            match is_on_a_disk {
                true => "Is the right disk connected?",
                false => "Is it the right folder?",
            }
        ),
        AsksAgain::NotAllRead => format!(
            "Vapor could not read all of {source}, and found nothing to sync in it. {becomes}: \
             its other files are deleted, and you can't undo this. Is it the right folder?"
        ),
        AsksAgain::AnotherFolder => format!(
            "{} is not the one that you confirmed, or it had nothing to sync then. {becomes}: \
             its other files are deleted, and you can't undo this. Is it the right folder?",
            with_a_capital(&source)
        ),
        AsksAgain::CannotTell => format!(
            "Vapor cannot tell whether {source} is the one that you confirmed. {becomes}: its \
             other files are deleted, and you can't undo this. Is it the right folder?"
        ),
    }
}

fn with_a_capital(sentence: &str) -> String {
    let mut letters = sentence.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

pub fn options() -> [DecisionOption; 1] {
    [DecisionOption {
        key: OPTION_ENABLE.to_string(),
        label: ANSWER.to_string(),
    }]
}

/// The label of the one answer, and what `vapor init` asks for.
pub const ANSWER: &str = "Replace";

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

    /// A number stands for one text. A user can read a question, and answer it later by
    /// its number alone: that is no yes to a text that says more. While the text stays,
    /// the number stays too, also over the first contact.
    #[test]
    fn a_question_that_says_more_has_another_number() {
        let mut state_db = DurableStateDb::open_in_memory().expect("open");
        let mirror = MirrorRoots {
            mode: SyncMode::PullOnly,
            local_root: Path::new("/home/sam/Photos"),
            provider: "filesystem",
            cloud_root: "/Photos",
        };
        let found = |holds| SourceLook {
            folder: Some("one".to_string()),
            root: None,
            holds,
        };
        let open = |state_db: &DurableStateDb| {
            let mut open = state_db.decisions(false).expect("read");
            assert!(open.len() <= 1, "{open:?}");
            open.pop()
                .map(|asked| (asked.id, asked.evidence[REASON].clone()))
        };
        ask(
            &mut state_db,
            mirror.mode,
            mirror.local_root,
            mirror.provider,
            mirror.cloud_root,
            at(1),
        )
        .expect("ask");
        let (plain, reason) = open(&state_db).expect("a question");
        assert!(reason.is_null());

        let look = |state_db: &mut DurableStateDb, holds, seconds| {
            say_what_a_look_found(state_db, mirror, &found(holds), at(seconds)).expect("said");
        };
        look(&mut state_db, InTheFolder::NothingSyncs, 2);
        let (empty, reason) = open(&state_db).expect("a question");
        assert!(empty != plain && reason == "nothing-syncs", "{reason}");

        look(&mut state_db, InTheFolder::NothingSyncs, 3);
        let name = mirror.fingerprint();
        let nothing = found(InTheFolder::NothingSyncs);
        settle_the_source(&mut state_db, &name, &nothing, at(4)).expect("the first contact");
        assert_eq!(open(&state_db), Some((empty, reason)));

        let not_all = found(InTheFolder::NotAllRead);
        settle_the_source(&mut state_db, &name, &not_all, at(5)).expect("another finding");
        assert_eq!(open(&state_db), None, "the daemon asks with another number");
    }

    /// What a look found for a mirror is over when the profile is another one: the folder
    /// can fill up before the user asks for the mirror again.
    #[test]
    fn a_reason_goes_when_the_profile_leaves_its_mirror() {
        for next in [SyncMode::TwoWay, SyncMode::PullOnly] {
            let mut state_db = DurableStateDb::open_in_memory().expect("open");
            let mirror = MirrorRoots {
                mode: SyncMode::PushOnly,
                local_root: Path::new("/home/sam/Photos"),
                provider: "filesystem",
                cloud_root: "/Photos",
            };
            let empty = SourceLook {
                folder: Some("one".to_string()),
                root: None,
                holds: InTheFolder::NothingSyncs,
            };
            say_what_a_look_found(&mut state_db, mirror, &empty, at(1)).expect("said");
            let is_the_mirror = |state_db: &mut DurableStateDb, mode, seconds| {
                let (local, provider, cloud) =
                    (mirror.local_root, mirror.provider, mirror.cloud_root);
                leave_the_other_mirrors(state_db, mode, local, provider, cloud, at(seconds))
                    .expect("it is this one now");
            };
            is_the_mirror(&mut state_db, mirror.mode, 2);
            let reason = |state_db: &DurableStateDb| {
                asks_again(state_db, &mirror.fingerprint()).expect("read")
            };
            assert_eq!(reason(&state_db), Some(AsksAgain::NothingSyncs));
            is_the_mirror(&mut state_db, next, 3);
            assert_eq!(reason(&state_db), None, "{next:?}");
            assert_eq!(state_db.decisions(false).expect("read"), [], "{next:?}");
        }
    }

    /// The look of a yes can take seconds. The profile leaves the mirror in that time, and
    /// nobody could answer a question that opened after it.
    #[test]
    fn a_yes_opens_no_question_for_a_mirror_that_the_profile_left() {
        let temp = tempfile::TempDir::new().expect("temp");
        let database = temp.path().join("vapor.sqlite");
        let mut state_db = DurableStateDb::open(&database).expect("open");
        let mirror = MirrorRoots {
            mode: SyncMode::PullOnly,
            local_root: Path::new("/home/sam/Photos"),
            provider: "gdrive",
            cloud_root: "/Photos",
        };
        let (mode, local, cloud) = (mirror.mode, mirror.local_root, mirror.cloud_root);
        let empty = || SourceLook {
            folder: Some("one".to_string()),
            root: None,
            holds: InTheFolder::NothingSyncs,
        };
        for says_that_it_is_empty in [true, false] {
            if says_that_it_is_empty {
                say_what_a_look_found(&mut state_db, mirror, &empty(), at(1)).expect("said");
            }
            let asked = ask(&mut state_db, mode, local, mirror.provider, cloud, at(2))
                .expect("ask")
                .expect("a question")
                .question;
            let yes = take_a_yes(
                &mut state_db,
                mirror,
                Read::TheQuestion {
                    asked: &asked,
                    is_named: true,
                },
                &mut || {
                    let mut elsewhere = DurableStateDb::open(&database).expect("open");
                    leave_the_other_mirrors(
                        &mut elsewhere,
                        SyncMode::TwoWay,
                        local,
                        mirror.provider,
                        cloud,
                        at(3),
                    )
                    .expect("two-way");
                    Ok(empty())
                },
                at(4),
                |state_db| state_db.answer_question(&asked, OPTION_ENABLE, None, at(4)),
            );
            assert!(
                matches!(yes, Err(StateDbError::QuestionClosed(_))),
                "{yes:?}"
            );
            assert_eq!(state_db.decisions(false).expect("read"), []);
        }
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
        assert_eq!(
            question(SyncMode::PullOnly, local, "/Photos"),
            "Replace the folder /home/sam/Photos on this device? It becomes a copy of the folder \
             /Photos in the cloud. Its other files are deleted, and you can't undo this."
        );
        assert_eq!(
            question(SyncMode::PushOnly, local, "/Photos"),
            "Replace the folder /Photos in the cloud? It becomes a copy of the folder \
             /home/sam/Photos on this device. Its other files are deleted, and you can't undo this."
        );
        // Only a folder on a disk is empty because the disk is away.
        let empty = |mode, provider| {
            question_that_asks_again(AsksAgain::NothingSyncs, mode, local, provider, "/Photos")
        };
        assert_eq!(
            empty(SyncMode::PullOnly, "gdrive"),
            "The folder /Photos in the cloud has nothing to sync. The folder /home/sam/Photos on \
             this device becomes a copy of it, so all its files are deleted, and you can't undo \
             this. Is it the right folder?"
        );
        for (mode, provider) in [
            (SyncMode::PullOnly, "filesystem"),
            (SyncMode::PushOnly, "gdrive"),
        ] {
            let text = empty(mode, provider);
            assert!(text.ends_with("Is the right disk connected?"), "{text}");
        }
        // Each one says what goes, and names both folders.
        for mode in [SyncMode::PullOnly, SyncMode::PushOnly] {
            for why in AsksAgain::ALL {
                let text = question_that_asks_again(why, mode, local, "filesystem", "/Photos");
                for part in ["/home/sam/Photos", " /Photos ", "files are deleted"] {
                    assert!(text.contains(part), "{why:?}: {text}");
                }
            }
        }
        assert_eq!(options()[0].key, "enable");
    }
}
