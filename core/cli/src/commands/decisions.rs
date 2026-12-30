//! `vapor decisions list|show|resolve`: the questions the daemon
//! parked because an irreversible action rested on ambiguous evidence.
//!
//! A decision lives in the profile's durable state DB, so this command
//! reads and answers it with or without a running daemon; the daemon
//! applies the answer on its next tick (or at its next start). A
//! `conflict` is the exception: its answer is applied here, at once.
//! App surfaces drive this command with `--json`. Design:
//! `docs/architecture/data-flow.md` §Decisions and
//! `docs/architecture/conflict-resolution.md`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use serde::Serialize;
use vapor_daemon::conflict::{self, Conflict, SecondFiles};
use vapor_daemon::decision_loss::{self, Trashes};
use vapor_daemon::decision_mark;
use vapor_daemon::one_way::{self, Read, Yes};
use vapor_daemon::profiles::resolve_profiles;
use vapor_daemon::root_identity::{AdoptedLocalRoot, LOCAL_ROOT_NOT_ADOPTED};
use vapor_daemon::state_db::{DecisionOption, DecisionRecord, DurableStateDb, StateDbError};
use vapor_daemon::trash::{Disposition, LocalTrash, Takes, TrashSettings, size_and_time};
use vapor_shared::config::{VaporConfig, VaporConfigLoadResult};
use vapor_shared::constants;
use vapor_shared::constants::decision as codes;
use vapor_shared::paths::stored_name;

use super::cloud::Ask;
use super::mirror::Mirror;
use super::refusal::Refusal;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionOptionJson {
    pub key: String,
    pub label: String,
    /// What the option loses: `none`, `trash` (an undo exists), or
    /// `permanent`, before which a surface asks for a confirmation.
    pub loss: &'static str,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionJson {
    pub profile_id: String,
    pub id: i64,
    /// Changes when the question changes, and what its options lose is
    /// a part of it. `resolve --mark` takes it.
    pub mark: String,
    pub kind: String,
    pub scope: String,
    pub path: Option<PathBuf>,
    pub question: String,
    pub options: Vec<DecisionOptionJson>,
    pub evidence: serde_json::Value,
    pub created_at_ms: u64,
    pub resolved_at_ms: Option<u64>,
    pub choice: Option<String>,
    pub applied_at_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionListReport {
    pub decisions: Vec<DecisionJson>,
    /// Profiles whose state DB could not be opened; listed so an empty
    /// result is never silently incomplete.
    pub skipped_profiles: Vec<String>,
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// `trashes` says what each side of the profile keeps now: what an
/// option loses follows the settings of this moment, not those of the
/// moment when the daemon asked.
pub(super) fn to_json(profile_id: &str, trashes: Trashes, record: DecisionRecord) -> DecisionJson {
    DecisionJson {
        profile_id: profile_id.to_string(),
        id: record.id,
        mark: decision_mark::of_question(&record, trashes),
        scope: record.scope.label().to_string(),
        path: record.path,
        question: record.question,
        options: record
            .options
            .into_iter()
            .map(|option| DecisionOptionJson {
                loss: decision_loss::of_option(
                    &record.kind,
                    &option.key,
                    &record.evidence,
                    trashes,
                )
                .as_str(),
                key: option.key,
                label: option.label,
            })
            .collect(),
        kind: record.kind,
        evidence: record.evidence,
        created_at_ms: millis(record.created_at),
        resolved_at_ms: record.resolved_at.map(millis),
        choice: record.choice,
        applied_at_ms: record.applied_at.map(millis),
    }
}

/// The state database of a profile, to read it only.
fn read_profile_db(profile_id: &str) -> Result<DurableStateDb, String> {
    profile_db(profile_id, DurableStateDb::open_read_only)
}

/// The state database of a profile, to record an answer in it.
fn open_profile_db(profile_id: &str) -> Result<DurableStateDb, String> {
    profile_db(profile_id, DurableStateDb::open_existing)
}

fn profile_db(
    profile_id: &str,
    open: fn(PathBuf) -> Result<Option<DurableStateDb>, StateDbError>,
) -> Result<DurableStateDb, String> {
    open(vapor_shared::runtime_paths::profile_database_path(
        profile_id,
    ))
    .map_err(|error| format!("profile {profile_id}: {error}"))?
    .ok_or_else(|| format!("profile {profile_id} has no state database yet"))
}

/// Every decision of every enabled profile (open ones first).
pub fn list_decisions(load: &VaporConfigLoadResult, include_closed: bool) -> DecisionListReport {
    let mut decisions = Vec::new();
    let mut skipped_profiles = Vec::new();
    for profile in resolve_profiles(&load.config)
        .into_iter()
        .filter(|profile| profile.enabled)
    {
        let path = vapor_shared::runtime_paths::profile_database_path(&profile.id);
        let trashes = Trashes::of_profile(load, &profile.id);
        match DurableStateDb::open_read_only(&path) {
            Ok(None) => {}
            Ok(Some(db)) => match db.decisions(include_closed) {
                Ok(records) => decisions.extend(
                    records
                        .into_iter()
                        .filter(|record| {
                            !is_settled_conflict(&db, profile.scope.local_root.as_deref(), record)
                        })
                        .map(|record| to_json(&profile.id, trashes, record)),
                ),
                Err(_) => skipped_profiles.push(profile.id.clone()),
            },
            Err(_) => skipped_profiles.push(profile.id.clone()),
        }
    }
    DecisionListReport {
        decisions,
        skipped_profiles,
    }
}

/// An open conflict question with no copy left (resolved in the Finder
/// while the daemon was stopped). The daemon closes it on its next
/// pass; until then a listing does not show it. In a folder that is not
/// the adopted one (a disk that left, another one in its place) no copy
/// is found either, and that settles nothing: the question is listed.
fn is_settled_conflict(
    db: &DurableStateDb,
    local_root: Option<&Path>,
    record: &DecisionRecord,
) -> bool {
    record.kind == constants::decision::KIND_CONFLICT
        && record.is_open()
        && match record.path.as_deref() {
            Some(path) => {
                SecondFiles::of(db, local_root).is_ok_and(|second| {
                    let found = Conflict::find_in(local_root, path, &second, Some(record));
                    matches!(found, Ok(None))
                }) && local_root.is_none_or(|root| {
                    AdoptedLocalRoot::recorded(db, root)
                        .is_ok_and(|adopted| adopted.is_none_or(|adopted| adopted.is_there()))
                })
            }
            None => true,
        }
}

/// One decision by id; `profile` disambiguates when several profiles
/// exist (ids are per profile).
pub fn show_decision(
    load: &VaporConfigLoadResult,
    id: i64,
    profile: Option<&str>,
) -> Result<DecisionJson, String> {
    let profile_id = pick_profile(&load.config, id, profile).map_err(|refusal| refusal.message)?;
    let db = read_profile_db(&profile_id)?;
    let record = db
        .decision(id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("no decision {id} in profile {profile_id}"))?;
    let trashes = Trashes::of_profile(load, &profile_id);
    Ok(to_json(&profile_id, trashes, record))
}

/// What the user answered.
pub struct Answer<'a> {
    pub choice: &'a str,
    /// The mark of the question, as a list gave it.
    pub mark: Option<&'a str>,
    /// Looks into an account: a yes to a mirror looks into the folder that
    /// the mirror copies from.
    pub look: &'a mut Ask<'a>,
}

/// Records the answer. The daemon applies it on its next tick; with the
/// daemon stopped, at its next start. A `conflict` answer is plain file
/// operations, so it is applied here and now: the daemon syncs the
/// result like any edit, and it works with the daemon stopped.
///
/// With a mark, the answer is for the question that had this mark in a
/// list. The question is read once, and recording the answer fails when
/// it changed after that read, so no other question gets the answer.
/// What the answer loses by that mark goes with it to the daemon, which
/// asks again when it loses more by the time it is applied.
pub fn resolve_decision(
    load: &VaporConfigLoadResult,
    id: i64,
    profile: Option<&str>,
    answer: Answer<'_>,
) -> Result<DecisionJson, Refusal> {
    let profile_id = pick_profile(&load.config, id, profile)?;
    let mut db = open_profile_db(&profile_id).map_err(failed)?;
    resolve_in(&mut db, load, &profile_id, id, answer, SystemTime::now())
}

/// [`resolve_decision`] in the state database of the profile.
pub(super) fn resolve_in(
    db: &mut DurableStateDb,
    load: &VaporConfigLoadResult,
    profile_id: &str,
    id: i64,
    answer: Answer<'_>,
    now: SystemTime,
) -> Result<DecisionJson, Refusal> {
    let Answer { choice, mark, look } = answer;
    let trashes = Trashes::of_profile(load, profile_id);
    let current = db.decision(id).map_err(refused)?.ok_or_else(|| Refusal {
        code: codes::REFUSAL_QUESTION_CLOSED,
        message: format!("no decision {id} in profile {profile_id}"),
    })?;
    if current.is_open() {
        if mark.is_some_and(|mark| mark != decision_mark::of_question(&current, trashes)) {
            return Err(refused(StateDbError::QuestionChanged(id)));
        }
        if current.options.is_empty() {
            let shown = to_json(profile_id, trashes, current);
            return Err(failed(no_answer_lines(&shown).join("\n")));
        }
    }
    let choice = option_named(&current.options, choice).map_err(failed)?;
    let record = if current.kind == codes::KIND_CONFLICT && current.is_open() {
        resolve_conflict(&load.config, profile_id, db, &current, choice, now)?;
        db.decision(id)
            .map_err(refused)?
            .ok_or_else(|| failed(format!("decision {id} vanished")))?
    } else {
        let accepted = mark
            .map(|_| decision_loss::of_option(&current.kind, choice, &current.evidence, trashes));
        let answer = |db: &mut DurableStateDb| db.answer_question(&current, choice, accepted, now);
        let is_a_yes = current.is_open()
            && current.kind == codes::KIND_ONE_WAY_MODE
            && choice == codes::OPTION_ENABLE;
        let yes = if is_a_yes {
            // A profile that is no mirror now, or that is gone, is not the
            // one of the question.
            match Mirror::of_the_profile(load, profile_id) {
                Some(mirror) => {
                    let read = Read::TheQuestion {
                        asked: &current,
                        is_named: mark.is_some(),
                    };
                    mirror.answer(db, load, read, look, now, answer)
                }
                None => Ok(Yes::Refused(one_way::NOT_THIS_MIRROR.to_string())),
            }
        } else {
            answer(db).map(Yes::Counts)
        };
        match yes.map_err(refused)? {
            Yes::Counts(record) => record,
            // The app shows the text of this code, and words of its own for
            // the other ones.
            Yes::Refused(why) => return Err(failed(why)),
            Yes::HasAnotherText => {
                return Err(Refusal {
                    code: codes::REFUSAL_VERSIONS_CHANGED,
                    message: "The question has another text now. Read it, and answer it again."
                        .to_string(),
                });
            }
        }
    };
    Ok(to_json(profile_id, trashes, record))
}

fn failed(message: String) -> Refusal {
    Refusal {
        code: codes::REFUSAL_ANSWER_FAILED,
        message,
    }
}

pub(super) fn refused(error: StateDbError) -> Refusal {
    Refusal {
        code: match error {
            StateDbError::QuestionClosed(_) => codes::REFUSAL_QUESTION_CLOSED,
            StateDbError::QuestionChanged(_) => codes::REFUSAL_VERSIONS_CHANGED,
            _ => codes::REFUSAL_ANSWER_FAILED,
        },
        message: error.to_string(),
    }
}

/// The key of the option that `choice` names. The options of a conflict
/// are file names. A `choice` that names none is left as it is, for the
/// answer to refuse.
fn option_named<'a>(options: &'a [DecisionOption], choice: &'a str) -> Result<&'a str, String> {
    stored_name(choice, options.iter().map(|option| option.key.as_str()))
        .map(|named| named.unwrap_or(choice))
        .map_err(|two| format!("the options {two}; nothing was done, keep one of them by hand"))
}

/// Applies a conflict answer with the profile's trash and this device's
/// id. The daemon never applies one, so nothing races it.
fn resolve_conflict(
    config: &VaporConfig,
    profile_id: &str,
    db: &mut DurableStateDb,
    current: &DecisionRecord,
    choice: &str,
    now: SystemTime,
) -> Result<(), Refusal> {
    let config_path = vapor_shared::runtime_paths::vapor_directory()
        .join(constants::runtime::CONFIGURATION_FILE_NAME);
    let device_id = vapor_shared::device_id::persisted(&config_path).unwrap_or_default();
    let sync_root = resolve_profiles(config)
        .into_iter()
        .find(|profile| profile.id == profile_id)
        .and_then(|profile| profile.scope.local_root);
    let adopted = match sync_root.as_deref() {
        Some(root) => AdoptedLocalRoot::recorded(db, root).map_err(refused)?,
        None => None,
    };
    // A marker that cannot be read is no folder of another profile:
    // the user reads what stops the answer.
    if let Some(reason) = adopted.as_ref().and_then(AdoptedLocalRoot::unreadable) {
        return Err(failed(format!(
            "{reason}; nothing moved, and the question stays open"
        )));
    }
    let root_is_there = || adopted.as_ref().is_none_or(AdoptedLocalRoot::is_there);
    let trash = LocalTrash::new(
        profile_id,
        vapor_shared::runtime_paths::profile_trash_directory(profile_id),
        TrashSettings::resolve(config),
        Arc::new(vapor_platform::NativeTrashBin::for_current_host()),
    )
    .with_sync_root(sync_root)
    .with_device_id(&device_id);
    answer_conflict(db, current, choice, &device_id, &trash, &root_is_there, now)
}

/// Keeps the chosen version of a conflicted file and sends the others
/// to `trash`. Refuses when the versions on disk are no longer the ones
/// the question lists, sizes and times included, so an answer never
/// reaches a version the user did not see. The answer is claimed only
/// while the question is still open; when applying it fails part way,
/// the question opens again with the versions there are then.
///
/// `root_is_there` says whether the local folder is the one that the
/// profile adopted. The answer moves files by path, and with another
/// folder at the path of the local folder (a disk that left, another
/// one in its place) the paths name files of that folder: nothing
/// moves there, and the question stays open.
pub(crate) fn answer_conflict(
    db: &mut DurableStateDb,
    current: &DecisionRecord,
    choice: &str,
    device_id: &str,
    trash: &LocalTrash,
    root_is_there: &dyn Fn() -> bool,
    now: SystemTime,
) -> Result<(), Refusal> {
    let id = current.id;
    let original = current.path.clone().unwrap_or_default();
    let in_the_adopted_root = || {
        if root_is_there() {
            return Ok(());
        }
        Err(failed(format!(
            "{LOCAL_ROOT_NOT_ADOPTED}; nothing moved, and the question stays open"
        )))
    };
    let enabled = trash.settings().enabled;
    // The versions, and the question about them. The root is looked at
    // again after both were read: a disk that leaves in that time takes
    // the versions with it, and none was settled or changed.
    let versions_now = |db: &DurableStateDb| {
        in_the_adopted_root()?;
        let second = SecondFiles::of(db, trash.sync_root()).map_err(refused)?;
        let asked = Conflict::with_its_question(
            trash.sync_root(),
            &original,
            &second,
            Some(current),
            device_id,
            enabled,
        )
        .map_err(|error| {
            failed(format!(
                "cannot read the versions of {}: {error}; the question stays open",
                original.display()
            ))
        })?;
        in_the_adopted_root()?;
        Ok(asked)
    };
    let Some((found, fresh)) = versions_now(db)? else {
        db.withdraw_decision(id, now).map_err(refused)?;
        return Err(Refusal {
            code: codes::REFUSAL_QUESTION_CLOSED,
            message: format!(
                "no two versions of {} are left, so there is nothing to decide; the question is \
                 closed",
                original.display()
            ),
        });
    };
    let keys = |options: &[DecisionOption]| {
        options
            .iter()
            .map(|option| option.key.clone())
            .collect::<Vec<_>>()
    };
    let is_current = |asked: &conflict::ConflictQuestion| {
        keys(&asked.options) == keys(&current.options) && asked.evidence == current.evidence
    };
    let changed = || Refusal {
        code: codes::REFUSAL_VERSIONS_CHANGED,
        message: format!(
            "the versions of {} changed since the question was asked; see them with \
             `vapor decisions show {id}` and answer again",
            original.display()
        ),
    };
    if !is_current(&fresh) {
        db.update_open_decision(id, &fresh.question, &fresh.options, &fresh.evidence, now)
            .map_err(refused)?;
        return Err(changed());
    }
    // The files that the answer moves. A program can save one after the
    // last look at the versions, and the user never saw that file.
    let seen: std::collections::BTreeMap<_, _> = found
        .versions
        .iter()
        .map(|version| (version.clone(), size_and_time(version)))
        .collect();
    db.answer_question(current, choice, None, now)
        .map_err(refused)?;
    // The claim waits for another process that writes, and a version can
    // change in that wait. So the versions are read again, and the files
    // move right after.
    let outcome = match versions_now(db) {
        Ok(Some((found, asked))) if is_current(&asked) => {
            conflict::keep(&found, choice, |path, recorded| {
                let judged = seen.get(recorded).copied().flatten().ok_or_else(|| {
                    std::io::Error::other("it was not there when the answer began")
                })?;
                match trash.discard_recorded_as(
                    path,
                    recorded,
                    Takes::TheJudged(judged),
                    constants::trash::REASON_CONFLICT,
                    now,
                    root_is_there,
                )? {
                    Disposition::Kept { why, .. } => {
                        Err(std::io::Error::other(why.unwrap_or_else(|| {
                            "a program saved it a moment ago".to_string()
                        })))
                    }
                    _ => Ok(()),
                }
            })
            .map_err(|error| {
                failed(format!(
                    "{error}; the question is open again with the versions there are now"
                ))
            })
        }
        Ok(_) => Err(changed()),
        Err(refusal) => Err(refusal),
    };
    if let Err(refusal) = outcome {
        // A version that could not get its name back is under a temporary
        // one. The daemon finds it there.
        vapor_daemon::executor::walk_for_what_waits_aside(db, &original, now);
        db.reopen_decision(id, now).map_err(refused)?;
        if let Ok(Some((_, asked))) = versions_now(db) {
            db.update_open_decision(id, &asked.question, &asked.options, &asked.evidence, now)
                .map_err(refused)?;
        }
        return Err(refusal);
    }
    db.mark_decision_applied(id, now).map_err(refused)
}

fn pick_profile(config: &VaporConfig, id: i64, profile: Option<&str>) -> Result<String, Refusal> {
    if let Some(profile) = profile {
        return Ok(profile.to_string());
    }
    let mut holders = Vec::new();
    let mut unread = Vec::new();
    for profile in resolve_profiles(config)
        .into_iter()
        .filter(|profile| profile.enabled)
    {
        let path = vapor_shared::runtime_paths::profile_database_path(&profile.id);
        let held = DurableStateDb::open_read_only(&path)
            .and_then(|db| db.map_or(Ok(None), |db| db.decision(id)));
        match held {
            Ok(Some(_)) => holders.push(profile.id.clone()),
            Ok(None) => {}
            Err(error) => unread.push(format!("{}: {error}", profile.id)),
        }
    }
    match holders.as_slice() {
        [one] => Ok(one.clone()),
        [] if unread.is_empty() => Err(Refusal {
            code: codes::REFUSAL_QUESTION_CLOSED,
            message: format!("no profile holds decision {id}"),
        }),
        [] => Err(failed(format!(
            "no profile that could be read holds decision {id}; not read: {}",
            unread.join("; ")
        ))),
        many => Err(failed(format!(
            "decision {id} exists in several profiles ({}); pass --profile",
            many.join(", ")
        ))),
    }
}

pub fn render_list(report: &DecisionListReport) -> String {
    let mut lines = Vec::new();
    if report.decisions.is_empty() {
        lines.push("No pending decisions.".to_string());
    }
    for decision in &report.decisions {
        let state = match (&decision.choice, decision.applied_at_ms) {
            (None, _) => "open".to_string(),
            (Some(choice), None) => format!("answered {choice}, waiting for the daemon"),
            (Some(choice), Some(_)) => format!("applied {choice}"),
        };
        lines.push(format!(
            "#{} [{}] {} ({}): {}",
            decision.id, decision.profile_id, decision.kind, state, decision.question
        ));
        if decision.choice.is_none() {
            for option in option_lines(&decision.options, true) {
                lines.push(format!("    {option}"));
            }
            if decision.options.is_empty() {
                for line in no_answer_lines(decision) {
                    lines.push(format!("    {line}"));
                }
            }
        }
    }
    for profile in &report.skipped_profiles {
        lines.push(format!("(profile {profile}: state database unreadable)"));
    }
    lines.join("\n")
}

/// What the user can do about an open question that offers no answer:
/// a missing sync root that the mode of the profile makes no folder
/// for. Vapor waits for it. The question goes by itself when the folder
/// is back, or when the profile gets another folder or another mode.
fn no_answer_lines(decision: &DecisionJson) -> Vec<String> {
    if decision.kind != constants::decision::KIND_ROOT_MISSING {
        return vec![
            "No answer to choose: the question closes by itself when what it is about changes."
                .to_string(),
        ];
    }
    let flag = match decision.evidence["side"].as_str() {
        Some("local") => "--local",
        _ => "--cloud",
    };
    let profile = &decision.profile_id;
    // The mode that keeps Vapor from making the folder can be the one of
    // another profile on it.
    let mirror = decision.evidence["mirror"].as_str().unwrap_or(profile);
    vec![
        "No answer to choose: Vapor waits for the folder.".to_string(),
        "Put the folder there, and the question closes by itself.".to_string(),
        format!("Or give the profile another folder: vapor profiles set {profile} {flag} <PATH>"),
        format!("Or another mode: vapor profiles set {mirror} --mode two-way"),
    ]
}

/// `--choose <key>  <label>`, keys padded to the longest so the labels
/// line up (a conflict's keys are file names). Under it, while the
/// question is `open`, what the option loses: the value is the one of
/// this moment, and it says nothing about an answer given before.
fn option_lines(options: &[DecisionOptionJson], open: bool) -> Vec<String> {
    let width = options
        .iter()
        .map(|option| option.key.len())
        .max()
        .unwrap_or(0);
    let mut lines = Vec::new();
    for option in options {
        lines.push(format!("--choose {:<width$}  {}", option.key, option.label));
        if open {
            lines.push(format!("    {}", loss_in_words(option.loss)));
        }
    }
    lines
}

fn loss_in_words(loss: &str) -> &'static str {
    match loss {
        constants::decision::LOSS_NONE => "Loses nothing.",
        constants::decision::LOSS_TRASH => "What it removes goes to a trash.",
        _ => "What it removes or overwrites is gone for good.",
    }
}

pub fn render_show(decision: &DecisionJson) -> String {
    let mut lines = vec![
        format!(
            "Decision #{} ({}) in profile {}",
            decision.id, decision.kind, decision.profile_id
        ),
        format!("Scope: {}", decision.scope),
    ];
    if let Some(path) = &decision.path {
        lines.push(format!("Path: {}", path.display()));
    }
    lines.push(format!("Question: {}", decision.question));
    if decision.options.is_empty() && decision.choice.is_none() {
        lines.extend(no_answer_lines(decision));
    } else {
        lines.push("Options:".to_string());
        for option in option_lines(&decision.options, decision.choice.is_none()) {
            lines.push(format!("  {option}"));
        }
    }
    match (&decision.choice, decision.applied_at_ms) {
        (None, _) => lines.push("Status: open".to_string()),
        (Some(choice), None) => lines.push(format!(
            "Status: answered {choice}; the daemon applies it on its next tick"
        )),
        (Some(choice), Some(_)) => lines.push(format!("Status: applied {choice}")),
    }
    if decision.kind == codes::KIND_FOLDER_NAMES {
        // The text of the question stops after some of them.
        lines.push("Names:".to_string());
        let names = vapor_daemon::folder_names::from_evidence(&decision.evidence);
        lines.extend(names.iter().map(|bad| format!("  {bad}")));
    } else if decision.kind == codes::KIND_FOLDER_TWINS {
        for twins in vapor_daemon::folder_twins::from_evidence(&decision.evidence) {
            lines.push(format!("{}:", twins.name));
            for (at, object) in twins.objects.iter().enumerate() {
                let size = match object.folder {
                    true => "folder".to_string(),
                    false => vapor_shared::size_text(object.size_bytes),
                };
                let changed = super::when::clock(object.modified_at_ms);
                let number = at + 1;
                lines.push(match &object.new_name {
                    None if at == 0 => format!("  {number}. {size}, changed {changed}, syncs"),
                    None => format!("  {number}. {size}, changed {changed}"),
                    Some(new) => {
                        format!("  {number}. {size}, changed {changed}, \"{new}\" with keep-both")
                    }
                });
            }
        }
    } else if !decision.evidence.is_null() {
        lines.push("Evidence:".to_string());
        for line in serde_json::to_string_pretty(&decision.evidence)
            .unwrap_or_default()
            .lines()
        {
            lines.push(format!("  {line}"));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_about_the_names_of_a_folder_shows_each_old_and_new_one() {
        let name = |name: &str, new_name: Option<&str>| {
            serde_json::json!({
                "name": name, "newName": new_name, "side": "cloud", "folder": false,
                "why": "sign", "id": "id-1",
            })
        };
        let names: Vec<_> = (0..12)
            .map(|count| name(&format!("{count}/a.txt"), Some(&format!("{count}-a.txt"))))
            .chain([name("b\n/.txt", None)])
            .collect();
        let decision = DecisionJson {
            profile_id: "main".to_string(),
            id: 7,
            mark: "mark".to_string(),
            kind: codes::KIND_FOLDER_NAMES.to_string(),
            scope: codes::SCOPE_PATH.to_string(),
            path: Some(PathBuf::from("/home/sam/Sync/Plans")),
            question: "13 names?".to_string(),
            options: Vec::new(),
            evidence: serde_json::json!({ "names": names }),
            created_at_ms: 0,
            resolved_at_ms: None,
            choice: Some("skip".to_string()),
            applied_at_ms: None,
        };
        let shown = render_show(&decision);
        for count in 0..12 {
            let line = format!("  \"{count}/a.txt\" to \"{count}-a.txt\"");
            assert!(
                shown.lines().any(|shown| shown == line),
                "{line} in {shown}"
            );
        }
        assert!(shown.ends_with("\n  \"b\\u{a}/.txt\""), "{shown}");
    }

    #[test]
    fn a_question_about_one_name_shows_the_size_and_the_date_of_each_file() {
        let object = |id: &str, size: u64, new_name: Option<&str>| {
            serde_json::json!({
                "id": id, "folder": false, "sizeBytes": size, "modifiedAtMs": 1_750_000_000_000_u64,
                "hash": "a hash", "newName": new_name,
            })
        };
        let objects = [
            object("id-1", 12_000, None),
            object("id-2", 14_000, Some("notes (2).txt")),
        ];
        let twins = serde_json::json!({ "name": "notes.txt", "objects": objects, "why": null });
        let decision = DecisionJson {
            profile_id: "main".to_string(),
            id: 7,
            mark: "mark".to_string(),
            kind: codes::KIND_FOLDER_TWINS.to_string(),
            scope: codes::SCOPE_PATH.to_string(),
            path: Some(PathBuf::from("/home/sam/Sync/Plans")),
            question: "which?".to_string(),
            options: Vec::new(),
            evidence: serde_json::json!({ "twins": [twins] }),
            created_at_ms: 0,
            resolved_at_ms: None,
            choice: Some("skip".to_string()),
            applied_at_ms: None,
        };
        let shown = render_show(&decision);
        let changed = crate::commands::when::clock(1_750_000_000_000);
        let size = vapor_shared::size_text;
        let expected = [
            "notes.txt:".to_string(),
            format!("  1. {}, changed {changed}, syncs", size(12_000)),
            format!(
                "  2. {}, changed {changed}, \"notes (2).txt\" with keep-both",
                size(14_000)
            ),
        ];
        assert!(shown.ends_with(&expected.join("\n")), "{shown}");
    }

    mod conflict_answers {
        use super::*;
        use std::fs;
        use vapor_daemon::state_db::DecisionScope;

        const THEIRS: &str = "report~conflict-other-mac-1750000000123.md";

        struct Setup {
            _temp: tempfile::TempDir,
            db: DurableStateDb,
            trash: LocalTrash,
            original: PathBuf,
            id: i64,
        }

        /// `report.md`, one copy, and the open question about them, as
        /// the daemon would have asked it.
        fn setup() -> Setup {
            let temp = tempfile::TempDir::new().expect("temp");
            let root = temp.path().join("Vapor");
            fs::create_dir_all(&root).expect("root");
            let original = root.join("report.md");
            fs::write(&original, b"the cloud's version").expect("seed");
            fs::write(root.join(THEIRS), b"the other mac's version").expect("seed");
            let mut db = DurableStateDb::open(temp.path().join("vapor.sqlite")).expect("db");
            let trash = LocalTrash::new(
                "default",
                temp.path().join("trash"),
                TrashSettings::default(),
                Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            );
            let found = Conflict::find_in(None, &original, &SecondFiles::default(), None)
                .expect("listable")
                .expect("a conflict");
            let asked = conflict::question(&found, "this-mac", true);
            let id = db
                .create_decision(
                    constants::decision::KIND_CONFLICT,
                    DecisionScope::Path,
                    Some(&original),
                    &asked.question,
                    &asked.options,
                    &asked.evidence,
                    SystemTime::now(),
                )
                .expect("ask");
            Setup {
                _temp: temp,
                db,
                trash,
                original,
                id,
            }
        }

        fn record(setup: &Setup) -> DecisionRecord {
            setup
                .db
                .decision(setup.id)
                .expect("read")
                .expect("decision")
        }

        fn answer(setup: &mut Setup, choice: &str) -> Result<(), Refusal> {
            let current = record(setup);
            answer_conflict(
                &mut setup.db,
                &current,
                choice,
                "this-mac",
                &setup.trash,
                &|| true,
                SystemTime::now(),
            )
        }

        #[test]
        fn an_answer_moves_nothing_when_the_local_folder_is_another_one() {
            let mut setup = setup();
            let current = record(&setup);
            let error = answer_conflict(
                &mut setup.db,
                &current,
                THEIRS,
                "this-mac",
                &setup.trash,
                &|| false,
                SystemTime::now(),
            )
            .expect_err("another folder is at the path");
            assert!(
                error.message.contains("the question stays open"),
                "{error:?}"
            );
            assert_eq!(
                fs::read(&setup.original).expect("read"),
                b"the cloud's version"
            );
            assert!(setup.original.with_file_name(THEIRS).exists());
            assert!(setup.trash.list().is_empty());
            assert!(record(&setup).is_open());
        }

        /// Another folder takes the path of the local folder, and the
        /// adopted one waits in the returned place.
        fn another_folder_takes_the_path(original: &Path) -> PathBuf {
            let root = original.parent().expect("the local folder");
            let away = root.with_file_name("away");
            fs::rename(root, &away).expect("the disk leaves");
            fs::create_dir(root).expect("another folder");
            away
        }

        /// The disk leaves while the answer looks at its versions, or
        /// after the answer was recorded: before a look at the root, or
        /// right after one that passed, so that the folder is read next.
        /// The other folder at the path holds no version, or versions of
        /// its own.
        #[test]
        fn a_disk_that_leaves_during_an_answer_changes_no_question() {
            for (leaves_at, seen) in [
                (1, false),
                (2, true),
                (2, false),
                (3, true),
                (3, false),
                (4, true),
            ] {
                for versions_of_its_own in [false, true] {
                    let case = format!(
                        "look {leaves_at} sees it: {seen}, own versions: {versions_of_its_own}"
                    );
                    let mut setup = setup();
                    let current = record(&setup);
                    let original = setup.original.clone();
                    let looks = std::cell::Cell::new(0);
                    let away = std::cell::RefCell::new(None);
                    let look = || {
                        looks.set(looks.get() + 1);
                        if looks.get() == leaves_at {
                            // The files went while the folder was read:
                            // what the look before this one found is of
                            // no folder of the profile.
                            *away.borrow_mut() = Some(another_folder_takes_the_path(&original));
                            if versions_of_its_own {
                                fs::write(&original, b"own").expect("own file");
                                fs::write(
                                    original.with_file_name(
                                        "report~conflict-third-mac-1750000000456.md",
                                    ),
                                    b"own copy",
                                )
                                .expect("own copy");
                            }
                        }
                        looks.get() < leaves_at || (looks.get() == leaves_at && !seen)
                    };
                    let error = answer_conflict(
                        &mut setup.db,
                        &current,
                        THEIRS,
                        "this-mac",
                        &setup.trash,
                        &look,
                        SystemTime::now(),
                    )
                    .expect_err("another folder is at the path");
                    assert!(
                        error.message.contains(LOCAL_ROOT_NOT_ADOPTED),
                        "{case}: {error:?}"
                    );
                    let after = record(&setup);
                    assert!(after.is_open(), "{case}");
                    assert_eq!(after.options, current.options, "{case}");
                    assert_eq!(after.evidence, current.evidence, "{case}");
                    let away = away.into_inner().expect("the disk left");
                    assert!(away.join("report.md").exists(), "{case}");
                    assert!(away.join(THEIRS).exists(), "{case}");
                    assert!(setup.trash.list().is_empty(), "{case}");
                }
            }
        }

        /// A listing leaves out a conflict that the user settled by hand
        /// while the daemon was stopped. With another folder at the path
        /// the versions are not found either, and the question is there.
        #[test]
        fn a_listing_leaves_out_a_conflict_only_when_the_adopted_folder_says_so() {
            let mut setup = setup();
            let root = setup
                .original
                .parent()
                .expect("the local folder")
                .to_path_buf();
            let marker =
                vapor_providers::root_marker::write_marker(&root, "this-mac", SystemTime::now())
                    .expect("the marker");
            vapor_daemon::root_identity::record_identity(
                &mut setup.db,
                vapor_daemon::root_identity::RootSide::Local,
                &marker.root_id,
                SystemTime::now(),
            )
            .expect("adopted");
            let hidden =
                |setup: &Setup| is_settled_conflict(&setup.db, Some(&root), &record(setup));
            assert!(!hidden(&setup), "the copy is there");

            let away = another_folder_takes_the_path(&setup.original);
            assert!(!hidden(&setup), "another folder is at the path");
            vapor_platform::fs_ops::remove_empty_folder(&root).expect("no folder");
            assert!(!hidden(&setup), "no folder is at the path");

            fs::rename(&away, &root).expect("the disk is back");
            fs::remove_file(root.join(THEIRS)).expect("settled by hand");
            assert!(hidden(&setup));
        }

        #[test]
        fn an_answer_keeps_the_version_and_trashes_the_rest() {
            let mut setup = setup();
            answer(&mut setup, THEIRS).expect("applied");
            assert_eq!(
                fs::read(&setup.original).expect("read"),
                b"the other mac's version"
            );
            assert!(!setup.original.with_file_name(THEIRS).exists());
            let trashed = setup.trash.list();
            assert_eq!(trashed.len(), 1);
            assert_eq!(trashed[0].reason, constants::trash::REASON_CONFLICT);
            let done = record(&setup);
            assert_eq!(done.choice.as_deref(), Some(THEIRS));
            assert!(done.applied_at.is_some());
        }

        /// The file got other capitals since the question. The user sees the name of now first,
        /// and the version that stays gets it.
        #[test]
        fn a_version_that_stays_gets_the_capitals_of_now() {
            let mut setup = setup();
            let renamed = setup.original.with_file_name("Report.md");
            fs::rename(&setup.original, &renamed).expect("other capitals");
            if !setup.original.exists() {
                return; // a case-sensitive volume holds both names
            }
            let error = answer(&mut setup, THEIRS).expect_err("refused");
            assert_eq!(error.code, codes::REFUSAL_VERSIONS_CHANGED);
            assert_eq!(record(&setup).options[0].key, "Report.md");
            answer(&mut setup, THEIRS).expect("applied");
            let folder = fs::read_dir(renamed.parent().expect("the folder")).expect("list");
            let names: Vec<_> = folder
                .map(|entry| entry.expect("an entry").file_name())
                .collect();
            assert_eq!(names, ["Report.md"]);
            let text = fs::read(&renamed).expect("read");
            assert_eq!(text, b"the other mac's version");
        }

        /// The daemon wrote down that the copy stands for a second file. No answer about
        /// versions can remove one of the two then.
        #[test]
        fn a_second_file_is_no_version_to_answer_about() {
            let mut setup = setup();
            let copy = setup.original.with_file_name(THEIRS);
            setup
                .db
                .record_name_alias("Report.md", &copy, "hash", SystemTime::now())
                .expect("the record");
            let error = answer(&mut setup, THEIRS).expect_err("refused");
            assert_eq!(error.code, codes::REFUSAL_QUESTION_CLOSED);
            assert!(setup.original.is_file() && copy.is_file());
            assert!(setup.trash.list().is_empty());
        }

        /// The daemon writes the record while the answer waits for its claim. The answer reads
        /// it right before the files move.
        #[test]
        fn a_record_that_comes_during_an_answer_counts() {
            let mut setup = setup();
            let copy = setup.original.with_file_name(THEIRS);
            let current = record(&setup);
            let path = setup.db.path().to_path_buf();
            let looks = std::cell::Cell::new(0);
            // Two looks at the root frame each read of the versions.
            let is_there = || {
                looks.set(looks.get() + 1);
                if looks.get() == 3 {
                    DurableStateDb::open(&path)
                        .and_then(|mut daemon| {
                            daemon.record_name_alias("Report.md", &copy, "hash", SystemTime::now())
                        })
                        .expect("the record");
                }
                true
            };
            answer_conflict(
                &mut setup.db,
                &current,
                THEIRS,
                "this-mac",
                &setup.trash,
                &is_there,
                SystemTime::now(),
            )
            .expect_err("the copy is another file now");
            assert!(looks.get() > 3, "{}", looks.get());
            assert!(setup.original.is_file() && copy.is_file());
            assert!(setup.trash.list().is_empty());
        }

        /// The question is about a file that is gone, and another one came under its name in
        /// other capitals. No answer reaches that one.
        #[test]
        fn another_file_in_other_capitals_is_no_version_to_answer_about() {
            let mut setup = setup();
            fs::remove_file(&setup.original).expect("it goes");
            let other = setup.original.with_file_name("REPORT.md");
            fs::write(&other, b"a file of its own, with other words").expect("another file");
            if !setup.original.exists() {
                return; // a case-sensitive volume holds both names
            }
            let error = answer(&mut setup, THEIRS).expect_err("refused");
            assert_eq!(error.code, codes::REFUSAL_QUESTION_CLOSED);
            assert!(other.is_file() && setup.original.with_file_name(THEIRS).is_file());
            assert!(setup.trash.list().is_empty());
        }

        #[test]
        fn a_version_that_changed_since_the_question_is_never_answered_blind() {
            let mut setup = setup();
            let asked = setup.db.decisions_tally().expect("tally");
            fs::write(&setup.original, b"a newer download, longer than before").expect("changes");
            let error = answer(&mut setup, THEIRS).expect_err("refused");
            assert_eq!(error.code, codes::REFUSAL_VERSIONS_CHANGED);
            assert!(record(&setup).is_open());
            // It gets other words under its number, and the status says so.
            let rewritten = setup.db.decisions_tally().expect("tally");
            assert_eq!(rewritten.open, asked.open);
            assert!(rewritten.revision > asked.revision, "{rewritten:?}");
            assert!(setup.original.with_file_name(THEIRS).exists());
            // The question now shows what is there, so the next answer
            // goes through.
            answer(&mut setup, "report.md").expect("applied");
        }

        /// With no trash a version goes for good. This test is the program
        /// that has it open.
        #[cfg(unix)]
        #[test]
        fn with_no_trash_a_version_that_a_program_has_open_stays() {
            let mut setup = setup();
            setup.trash = setup
                .trash
                .with_settings(vapor_daemon::trash::TrashSettings {
                    enabled: false,
                    ..vapor_daemon::trash::TrashSettings::default()
                });
            let program = fs::File::options()
                .append(true)
                .open(&setup.original)
                .expect("open to write");

            let error = answer(&mut setup, THEIRS).expect_err("refused");

            assert!(error.message.contains(" has "), "{}", error.message);
            assert!(error.message.contains(" open"), "{}", error.message);
            assert!(record(&setup).is_open());
            assert!(setup.original.exists());
            assert!(setup.original.with_file_name(THEIRS).exists());

            drop(program);
            answer(&mut setup, THEIRS).expect("applied");
            assert_eq!(
                fs::read(&setup.original).expect("read"),
                b"the other mac's version"
            );
            assert!(!setup.original.with_file_name(THEIRS).exists());
        }

        /// The claim can wait for the daemon to end a write, and the file
        /// is saved in that wait.
        #[test]
        fn a_version_that_changed_while_the_answer_was_recorded_stays() {
            const EDIT: &[u8] = b"saved while the answer waited for its turn";
            let mut setup = setup();
            let current = record(&setup);
            let asked = setup.db.decisions_tally().expect("tally");
            let looks = std::cell::Cell::new(0);
            let original = setup.original.clone();
            let error = answer_conflict(
                &mut setup.db,
                &current,
                THEIRS,
                "this-mac",
                &setup.trash,
                &|| {
                    looks.set(looks.get() + 1);
                    if looks.get() == 2 {
                        fs::write(&original, EDIT).expect("an edit");
                    }
                    true
                },
                SystemTime::now(),
            )
            .expect_err("nobody saw that version");
            assert_eq!(error.code, codes::REFUSAL_VERSIONS_CHANGED, "{error:?}");
            assert_eq!(fs::read(&setup.original).expect("read"), EDIT);
            assert!(setup.original.with_file_name(THEIRS).exists());
            assert!(setup.trash.list().is_empty());
            // It is open again, about the versions that are there.
            assert!(record(&setup).is_open());
            let reopened = setup.db.decisions_tally().expect("tally");
            assert_eq!(reopened.open, asked.open);
            assert!(reopened.revision > asked.revision, "{reopened:?}");
            answer(&mut setup, "report.md").expect("applied");
            assert_eq!(fs::read(&setup.original).expect("read"), EDIT);
        }

        #[test]
        fn a_question_with_no_copy_left_closes() {
            let mut setup = setup();
            fs::remove_file(setup.original.with_file_name(THEIRS)).expect("by hand");
            let error = answer(&mut setup, "report.md").expect_err("nothing to decide");
            assert_eq!(error.code, codes::REFUSAL_QUESTION_CLOSED);
            assert!(error.message.contains("nothing to decide"), "{error:?}");
            assert_eq!(record(&setup).choice.as_deref(), Some("withdrawn"));
        }

        /// A program has a version open and writes it after the answer
        /// looked at the versions for the last time. Nobody saw that
        /// file, so it stays.
        #[test]
        fn a_version_saved_after_the_last_look_goes_back_and_the_question_opens_again() {
            for (choice, name, copy) in [
                ("report.md", "the cloud's version", "a later save"),
                // The two versions have changed places by then, and they
                // change places again.
                (THEIRS, "a later save", "the other mac's version"),
            ] {
                if cfg!(windows) && choice == THEIRS {
                    // With no exchange of two files the replaced version
                    // has a temporary name by then, and not this one.
                    continue;
                }
                let mut setup = setup();
                let current = record(&setup);
                let written = setup.original.with_file_name(THEIRS);
                // Two looks at the root go with each look at the versions,
                // and the next one comes right before the move.
                let looks = std::cell::Cell::new(0);
                let look = || {
                    looks.set(looks.get() + 1);
                    if looks.get() == 5 {
                        fs::write(&written, b"a later save").expect("a program saves");
                    }
                    true
                };
                answer_conflict(
                    &mut setup.db,
                    &current,
                    choice,
                    "this-mac",
                    &setup.trash,
                    &look,
                    SystemTime::now(),
                )
                .expect_err("a version nobody saw");
                assert!(looks.get() >= 5, "{choice}: the save came too late");
                let read = |path: &Path| fs::read_to_string(path).expect("a version");
                assert_eq!(read(&setup.original), name, "{choice}");
                assert_eq!(read(&written), copy, "{choice}");
                assert!(setup.trash.list().is_empty(), "{choice}");
                assert!(record(&setup).is_open(), "{choice}");
            }
        }

        #[test]
        fn a_question_answered_meanwhile_is_not_answered_twice() {
            let mut setup = setup();
            let stale = record(&setup);
            setup
                .db
                .resolve_decision(setup.id, THEIRS, SystemTime::now())
                .expect("another answer won");
            let error = answer_conflict(
                &mut setup.db,
                &stale,
                "report.md",
                "this-mac",
                &setup.trash,
                &|| true,
                SystemTime::now(),
            )
            .expect_err("lost the claim");
            assert_eq!(error.code, codes::REFUSAL_QUESTION_CLOSED, "{error:?}");
            assert!(setup.original.exists() && setup.original.with_file_name(THEIRS).exists());
        }

        #[cfg(unix)]
        #[test]
        fn a_failure_part_way_opens_the_question_again() {
            use std::os::unix::fs::PermissionsExt;
            let mut setup = setup();
            // A trash that cannot take the file under the name.
            let trash_root = setup.trash.root().to_path_buf();
            fs::create_dir_all(&trash_root).expect("trash root");
            fs::set_permissions(&trash_root, fs::Permissions::from_mode(0o500)).expect("lock");
            let writable = fs::File::create(trash_root.join("probe")).is_ok(); // root
            let result = answer(&mut setup, THEIRS);
            fs::set_permissions(&trash_root, fs::Permissions::from_mode(0o700)).expect("unlock");
            if writable {
                return;
            }
            let error = result.expect_err("cannot trash");
            assert_eq!(error.code, codes::REFUSAL_ANSWER_FAILED);
            assert!(error.message.contains("open again"), "{error:?}");
            let reopened = record(&setup);
            assert!(reopened.is_open() && reopened.choice.is_none());
            assert_eq!(
                fs::read(&setup.original).expect("untouched"),
                b"the cloud's version"
            );
            assert!(setup.original.with_file_name(THEIRS).exists());
        }
    }

    #[test]
    fn json_shape_is_locked() {
        let report = DecisionListReport {
            decisions: vec![DecisionJson {
                profile_id: "default".into(),
                id: 7,
                mark: "9f2c4be07a1d3358".into(),
                kind: "root-missing".into(),
                scope: "profile".into(),
                path: None,
                question: "The local folder is gone. Create it again?".into(),
                options: vec![DecisionOptionJson {
                    key: "recreate".into(),
                    label: "Create the folder again".into(),
                    loss: constants::decision::LOSS_NONE,
                }],
                evidence: serde_json::json!({ "side": "local" }),
                created_at_ms: 1_700_000_000_000,
                resolved_at_ms: None,
                choice: None,
                applied_at_ms: None,
            }],
            skipped_profiles: vec![],
        };
        let rendered = serde_json::to_string_pretty(&report).expect("serialize");
        assert_eq!(
            rendered,
            r#"{
  "decisions": [
    {
      "profileId": "default",
      "id": 7,
      "mark": "9f2c4be07a1d3358",
      "kind": "root-missing",
      "scope": "profile",
      "path": null,
      "question": "The local folder is gone. Create it again?",
      "options": [
        {
          "key": "recreate",
          "label": "Create the folder again",
          "loss": "none"
        }
      ],
      "evidence": {
        "side": "local"
      },
      "createdAtMs": 1700000000000,
      "resolvedAtMs": null,
      "choice": null,
      "appliedAtMs": null
    }
  ],
  "skippedProfiles": []
}"#
        );
    }

    #[test]
    fn text_rendering_lists_options_only_while_open() {
        let mut decision = DecisionJson {
            profile_id: "default".into(),
            id: 1,
            mark: String::new(),
            kind: "type-mismatch".into(),
            scope: "path".into(),
            path: Some(PathBuf::from("/r/x")),
            question: "x is a file here and a folder in the cloud".into(),
            options: vec![DecisionOptionJson {
                key: "keep-both".into(),
                label: "Keep both".into(),
                loss: constants::decision::LOSS_NONE,
            }],
            evidence: serde_json::Value::Null,
            created_at_ms: 1,
            resolved_at_ms: None,
            choice: None,
            applied_at_ms: None,
        };
        let open = render_list(&DecisionListReport {
            decisions: vec![DecisionJson { ..decision }],
            skipped_profiles: vec![],
        });
        assert!(open.contains("--choose keep-both"));
        decision = DecisionJson {
            choice: Some("keep-both".into()),
            resolved_at_ms: Some(2),
            profile_id: "default".into(),
            id: 1,
            mark: String::new(),
            kind: "type-mismatch".into(),
            scope: "path".into(),
            path: Some(PathBuf::from("/r/x")),
            question: "x is a file here and a folder in the cloud".into(),
            options: vec![],
            evidence: serde_json::Value::Null,
            created_at_ms: 1,
            applied_at_ms: None,
        };
        let answered = render_list(&DecisionListReport {
            decisions: vec![decision],
            skipped_profiles: vec![],
        });
        assert!(answered.contains("answered keep-both, waiting for the daemon"));
    }

    #[test]
    fn each_option_of_an_open_question_says_in_words_what_it_loses() {
        use constants::decision::{LOSS_NONE, LOSS_PERMANENT, LOSS_TRASH};
        let option = |key: &str, loss| DecisionOptionJson {
            key: key.into(),
            label: format!("Label of {key}"),
            loss,
        };
        let decision = |choice: Option<&str>| DecisionJson {
            profile_id: "default".into(),
            id: 1,
            mark: String::new(),
            kind: "type-mismatch".into(),
            scope: "path".into(),
            path: None,
            question: "Which one?".into(),
            options: vec![
                option("keep", LOSS_NONE),
                option("to-the-trash", LOSS_TRASH),
                option("gone", LOSS_PERMANENT),
            ],
            evidence: serde_json::Value::Null,
            created_at_ms: 1,
            resolved_at_ms: choice.map(|_| 2),
            choice: choice.map(str::to_string),
            applied_at_ms: None,
        };
        let shown = render_show(&decision(None));
        assert!(
            shown.contains(
                "Options:
  --choose keep          Label of keep
      Loses nothing.
  --choose to-the-trash  Label of to-the-trash
      What it removes goes to a trash.
  --choose gone          Label of gone
      What it removes or overwrites is gone for good.
Status: open"
            ),
            "{shown}"
        );
        let listed = render_list(&DecisionListReport {
            decisions: vec![decision(None)],
            skipped_profiles: vec![],
        });
        assert!(
            listed.contains("What it removes or overwrites is gone for good."),
            "{listed}"
        );
        let answered = render_show(&decision(Some("gone")));
        assert!(answered.contains("--choose gone"), "{answered}");
        assert!(!answered.contains("gone for good"), "{answered}");
    }

    #[test]
    fn a_question_with_no_answer_says_what_the_user_can_do() {
        let decision = |side: &str| DecisionJson {
            profile_id: "work".into(),
            id: 3,
            mark: String::new(),
            kind: constants::decision::KIND_ROOT_MISSING.into(),
            scope: "profile".into(),
            path: None,
            question: "The root is missing.".into(),
            options: vec![],
            evidence: serde_json::json!({ "side": side }),
            created_at_ms: 1,
            resolved_at_ms: None,
            choice: None,
            applied_at_ms: None,
        };
        for (side, flag) in [("cloud", "--cloud"), ("local", "--local")] {
            let listed = render_list(&DecisionListReport {
                decisions: vec![decision(side)],
                skipped_profiles: vec![],
            });
            let shown = render_show(&decision(side));
            for text in [&listed, &shown] {
                assert!(text.contains("Vapor waits for the folder"), "{text}");
                assert!(
                    text.contains(&format!("vapor profiles set work {flag} <PATH>")),
                    "{text}"
                );
                assert!(
                    text.contains("vapor profiles set work --mode two-way"),
                    "{text}"
                );
                assert!(!text.contains("--choose"), "{text}");
            }
            assert!(!shown.contains("Options:"), "{shown}");
        }

        // The mode of another profile on the folder keeps Vapor from
        // making it.
        let mut shared = decision("local");
        shared.evidence["mirror"] = "copy".into();
        let shown = render_show(&shared);
        assert!(shown.contains("vapor profiles set copy --mode two-way"));
        assert!(!shown.contains("set work --mode"), "{shown}");
    }
}
