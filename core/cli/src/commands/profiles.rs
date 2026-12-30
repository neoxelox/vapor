//! `vapor profiles`: list, add, enable, disable, rename, and remove
//! sync profiles.
//!
//! A profile is one pair of folders that Vapor keeps in sync: a local
//! root, a cloud root, a provider, and a sync mode. `add` is the setup
//! of an install: until the first profile exists the daemon syncs
//! nothing. The apps run these commands underneath their own forms, so
//! the checks live here once: a provider the daemon knows, a sync mode
//! it knows, roots that do not overlap.
//!
//! Every write goes through the configuration lock. A running daemon
//! takes a profile that was added, enabled, disabled, renamed, set, or
//! removed within a few seconds, with no restart. `remove` also deletes
//! the sync state and the sign-in of the profile. The daemon does that
//! when it runs, and the command when it does not
//! ([`vapor_daemon::profile_removal`]).

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;
use serde_json::{Map, Value, json};
use vapor_daemon::account_picture;
use vapor_daemon::cloud_look::Spelling;
use vapor_daemon::profile_removal::{self, OpenSecrets, RemovalOrder, WaitsFor};
use vapor_daemon::profiles::{
    ProfileSet, ResolvedProfile, is_valid_profile_id, profile_id_problem, resolve_entry,
};
use vapor_daemon::resource_budget::LimitsInEffect;
use vapor_daemon::root_identity::RootSide;
use vapor_daemon::singleton::{SingletonLock, SingletonLockError};
use vapor_providers::folders::nothing_is_at;
use vapor_shared::config::{
    IdleBoostOverride, ProfileConfig, ResourceLimitsOverride, VaporConfig, VaporConfigLoadResult,
};
use vapor_shared::{SyncMode, constants};

use super::browse;
use super::check::{self, CheckRequest};
use super::cloud::Ask;
use super::decisions::DecisionJson;
use super::mirror::Mirror;
use super::refusal::Refusal;
use super::trash::{Location, TrashFolder, TrashOfProfile, UnreadPlaceJson};

#[derive(Debug)]
pub enum ProfilesError {
    Io(io::Error),
    /// `vapor.json` is not a JSON object the command can edit.
    UnreadableConfig(String),
    /// What the request asks for cannot be a profile; the text says why.
    Invalid(String),
    /// A folder of the request cannot be a folder of the profile.
    Folder(FolderProblem),
    UnknownProfile {
        requested: String,
        known: Vec<String>,
    },
    /// A profile with this id was removed, and the removal is not over.
    RemovalOpen(String),
    /// The removal could not be written. The profile is whole.
    RemovalNotWritten(String),
    /// The user answered no to a confirmation.
    Declined,
}

impl From<io::Error> for ProfilesError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl std::fmt::Display for ProfilesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::UnreadableConfig(reason) => write!(
                f,
                "vapor.json cannot be edited: {reason}. Fix the file, then run the command again"
            ),
            Self::Invalid(reason) => write!(f, "{reason}"),
            Self::Folder(problem) => write!(f, "{}", problem.message),
            Self::UnknownProfile { requested, known } if known.is_empty() => {
                write!(f, "no profile '{requested}': there is no profile yet")
            }
            Self::UnknownProfile { requested, known } => write!(
                f,
                "no profile '{requested}' (profiles: {})",
                known.join(", ")
            ),
            Self::RemovalOpen(profile) => {
                f.write_str(&profile_removal::removal_open_message(profile))
            }
            Self::RemovalNotWritten(reason) => {
                write!(f, "{reason}. Nothing was removed; run the command again")
            }
            Self::Declined => write!(f, "nothing was changed"),
        }
    }
}

impl From<ProfilesError> for Refusal {
    fn from(error: ProfilesError) -> Self {
        let code = match &error {
            ProfilesError::Folder(problem) => problem.code,
            ProfilesError::UnreadableConfig(_) => constants::config::REFUSAL_UNREADABLE,
            ProfilesError::UnknownProfile { .. } => constants::profile::REFUSED_UNKNOWN,
            ProfilesError::RemovalOpen(_) => constants::profile::REFUSED_REMOVAL_OPEN,
            ProfilesError::RemovalNotWritten(_) => constants::profile::REFUSED_NOT_WRITTEN,
            ProfilesError::Io(_) => constants::profile::REFUSED_FAILED,
            ProfilesError::Invalid(_) | ProfilesError::Declined => {
                constants::auth::REFUSAL_INVALID_REQUEST
            }
        };
        Self {
            code,
            message: error.to_string(),
        }
    }
}

/// One profile as the surfaces show it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileRow {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub local_root: Option<String>,
    pub cloud_root: Option<String>,
    pub sync_mode: String,
    pub enabled: bool,
    /// The fields of `resourceLimits` that the profile sets for itself,
    /// as its entry holds them. Left out when it sets none: the profile
    /// then follows the top-level group.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_limits: Option<Map<String, Value>>,
    /// The same for `idleBoost`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_boost: Option<Map<String, Value>>,
    /// Why the profile cannot run as it is written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// The picture of the account that the profile is signed in to, a file on
    /// this device. Only the list of the profiles has it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<PathBuf>,
}

impl ProfileRow {
    /// The limits the profile sets for itself, as `key value` pairs in
    /// the order of the options, or `None` when it sets none.
    fn own_limits_text(&self) -> Option<String> {
        let pairs: Vec<String> = LimitField::ALL
            .iter()
            .filter_map(|field| {
                let (group, key) = field.place();
                let fields = if group == constants::profile::KEY_RESOURCE_LIMITS {
                    self.resource_limits.as_ref()
                } else {
                    self.idle_boost.as_ref()
                };
                fields?
                    .get(key)
                    .map(|value| format!("{} {value}", field.dotted_key()))
            })
            .collect();
        (!pairs.is_empty()).then(|| pairs.join(", "))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfilesListReport {
    pub profiles: Vec<ProfileRow>,
    /// What stops `vapor.json` from giving the profiles it means to.
    pub problems: Vec<String>,
    /// The removals that are not over. Their profiles left `vapor.json`:
    /// a profile of the list above with such an id is another one, which
    /// waits for the end of the removal.
    pub removals: Vec<OpenRemoval>,
    /// The limits that the daemon applies, merged from the global
    /// groups and those of the enabled profiles, as the daemon merges
    /// them, each with the profile it comes from.
    pub in_effect: LimitsInEffect,
}

/// A profile that was removed, and of which something is still here.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenRemoval {
    pub id: String,
    pub name: String,
    pub waits_for: WaitsFor,
}

/// Where a limit in effect comes from, in words.
fn source_text(profile: Option<&str>) -> String {
    profile.map_or_else(|| "global".to_string(), |id| format!("profile {id}"))
}

/// A value of a limit as the text forms write it.
fn limit_value_text(value: &Value) -> String {
    match value {
        // Only `concurrentTransfers` has no number: the throttle tier
        // sets it.
        Value::Null => "automatic".to_string(),
        value => value.to_string(),
    }
}

impl LimitField {
    /// The value in effect for this field and the profile it comes
    /// from, as the JSON of `vapor profiles list` gives them.
    fn in_effect(self, limits: &LimitsInEffect) -> Option<(Value, Option<String>)> {
        let (group, key) = self.place();
        let entry = serde_json::to_value(limits)
            .ok()?
            .get(group)?
            .get(key)?
            .clone();
        Some((
            entry.get("value")?.clone(),
            entry.get("profile")?.as_str().map(str::to_string),
        ))
    }
}

impl ProfilesListReport {
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        if self.profiles.is_empty() && self.problems.is_empty() {
            out.push_str("No sync profile yet. Set Vapor up with: vapor init\n");
        }
        for profile in &self.profiles {
            // The id is what every command takes. The name is shown
            // when the user gave the profile one of its own.
            let label = if profile.name == profile.id {
                profile.id.clone()
            } else {
                format!("{} \"{}\"", profile.id, profile.name)
            };
            out.push_str(&format!(
                "{}  {} -> {}  ({}, {}{})\n",
                label,
                profile
                    .local_root
                    .as_deref()
                    .unwrap_or("(local root not set)"),
                profile
                    .cloud_root
                    .as_deref()
                    .unwrap_or("(cloud root not set)"),
                constants::provider::display_name(&profile.provider),
                profile.sync_mode,
                if profile.enabled { "" } else { ", disabled" },
            ));
            if let Some(limits) = profile.own_limits_text() {
                out.push_str(&format!("    its own limits: {limits}\n"));
            }
            if let Some(problem) = &profile.problem {
                out.push_str(&format!("    cannot run: {problem}\n"));
            }
        }
        for problem in &self.problems {
            out.push_str(&format!("problem: {problem}\n"));
        }
        for removal in &self.removals {
            out.push_str(&format!(
                "{}  was removed, and the removal is not over: {}\n",
                removal.id, removal.waits_for.message
            ));
        }
        // With no limit of a profile in the merge, the lines would only
        // repeat the global values.
        let merged = self.profiles.iter().any(|profile| {
            profile.enabled && (profile.resource_limits.is_some() || profile.idle_boost.is_some())
        });
        if merged {
            out.push_str(
                "Limits in effect, the most cautious of the global values and those of the \
                 enabled profiles:\n",
            );
            for group in [
                constants::profile::KEY_RESOURCE_LIMITS,
                constants::profile::KEY_IDLE_BOOST,
            ] {
                let values: Vec<String> = LimitField::ALL
                    .iter()
                    .filter(|field| field.place().0 == group)
                    .filter_map(|field| {
                        let (value, profile) = field.in_effect(&self.in_effect)?;
                        Some(format!(
                            "{} {} ({})",
                            field.place().1,
                            limit_value_text(&value),
                            source_text(profile.as_deref())
                        ))
                    })
                    .collect();
                out.push_str(&format!("    {group}: {}\n", values.join(", ")));
            }
        }
        out
    }
}

/// The row of `profile`, with what its entry in `config` sets for
/// itself.
fn row(profile: &ResolvedProfile, config: &VaporConfig) -> ProfileRow {
    let (limits, boost) = own_limits(config, &profile.id);
    ProfileRow {
        id: profile.id.clone(),
        name: profile.name.clone(),
        provider: profile.provider_kind.clone(),
        local_root: profile
            .scope
            .local_root
            .as_ref()
            .map(|path| path.display().to_string()),
        cloud_root: Some(profile.scope.cloud_root.clone()).filter(|root| !root.is_empty()),
        sync_mode: written_sync_mode(config, &profile.id),
        enabled: profile.enabled,
        resource_limits: set_fields(&limits),
        idle_boost: set_fields(&boost),
        problem: profile.invalid.clone(),
        picture: None,
    }
}

/// The entry of a profile in the `profiles` list. The implicit profile
/// has none.
fn written_entry<'a>(config: &'a VaporConfig, profile_id: &str) -> Option<&'a ProfileConfig> {
    config
        .profiles
        .iter()
        .find(|profile| profile.id.trim() == profile_id)
}

/// The sync mode a profile is written with, as the file spells it.
fn written_sync_mode(config: &VaporConfig, profile_id: &str) -> String {
    written_entry(config, profile_id)
        .and_then(|profile| profile.sync_mode.clone())
        .unwrap_or_else(|| config.sync_mode.clone())
}

/// The two groups as the entry of a profile sets them. A group that is
/// not there and a group with no field are the same: the profile
/// follows the top-level values.
fn own_limits(
    config: &VaporConfig,
    profile_id: &str,
) -> (ResourceLimitsOverride, IdleBoostOverride) {
    let entry = written_entry(config, profile_id);
    (
        entry
            .and_then(|profile| profile.resource_limits.clone())
            .unwrap_or_default(),
        entry
            .and_then(|profile| profile.idle_boost.clone())
            .unwrap_or_default(),
    )
}

/// The fields of a group that hold a value, under their keys in
/// `vapor.json`. `None` when no field does.
fn set_fields<T: Serialize>(group: &T) -> Option<Map<String, Value>> {
    let Ok(Value::Object(fields)) = serde_json::to_value(group) else {
        return None;
    };
    let set: Map<String, Value> = fields
        .into_iter()
        .filter(|(_, value)| !value.is_null())
        .collect();
    (!set.is_empty()).then_some(set)
}

/// The ids of the profiles whose removal is not over. A new profile
/// cannot get one of them: `add` refuses it.
pub fn removal_ids(config_path: &Path, storage: &ProfileStorage) -> Vec<String> {
    let load = vapor_shared::config::load_from(config_path);
    profile_removal::open_removals(&storage.state, &load)
        .into_iter()
        .map(|order| order.profile_id)
        .collect()
}

/// `vapor profiles list`.
pub fn list(config_path: &Path, storage: &ProfileStorage) -> ProfilesListReport {
    let load = vapor_shared::config::load_from(config_path);
    let removals = profile_removal::open_removals(&storage.state, &load);
    let ProfileSet {
        profiles,
        mut problems,
        problems_of_disabled,
    } = vapor_daemon::profiles::resolve_profile_set(&load);
    problems.extend(problems_of_disabled);
    if load.empty {
        problems.extend(super::refusal::configuration_problems(&load));
    }
    ProfilesListReport {
        profiles: profiles
            .iter()
            .map(|profile| ProfileRow {
                picture: super::auth::needs_sign_in(profile.provider_kind.trim())
                    .then(|| account_picture::of(&storage.state, &profile.id))
                    .flatten(),
                ..row(profile, &load.config)
            })
            .collect(),
        problems,
        removals: removals
            .into_iter()
            .map(|order| OpenRemoval {
                name: order.name.unwrap_or_else(|| order.profile_id.clone()),
                id: order.profile_id,
                waits_for: order.waits_for.unwrap_or_else(WaitsFor::work),
            })
            .collect(),
        in_effect: LimitsInEffect::of(&load.config),
    }
}

/// Where Vapor keeps what it knows about the profiles of an install.
#[derive(Clone, Debug)]
pub struct ProfileStorage {
    /// `vapor_dir/state`.
    pub state: PathBuf,
    /// `vapor_dir/trash`.
    pub trash: PathBuf,
}

impl ProfileStorage {
    pub fn of_this_install() -> Self {
        Self {
            state: vapor_shared::runtime_paths::state_directory(),
            trash: vapor_shared::runtime_paths::trash_directory(),
        }
    }
}

/// What `vapor profiles add` was given. The two folders are the user's
/// to choose: a terminal asks for them and offers a suggestion
/// ([`ask_for_missing`]), and with no terminal both have to be given.
/// The provider and the mode take their defaults when they are left
/// out.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AddRequest {
    pub id: Option<String>,
    pub name: Option<String>,
    pub provider: Option<String>,
    pub local: Option<String>,
    pub cloud: Option<String>,
    pub mode: Option<String>,
    /// Whether the first sync of the profile runs at full speed. Left out, it
    /// does. This is no setting: the answer goes with that first sync.
    pub fast_first_sync: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddOutcome {
    pub profile: ProfileRow,
    /// The command that signs the profile in, for a provider with an
    /// account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
    /// For a one-way mode: `confirmed` when the user said yes here,
    /// `asks` when the daemon will hold the profile behind a decision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub one_way: Option<&'static str>,
    /// The question that `asks` waits for, opened here as `vapor init`
    /// opens it, so that a surface can show it at once and answer it
    /// with `vapor decisions resolve`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<DecisionJson>,
    /// Why the question could not be opened now. The daemon asks it
    /// when it starts.
    #[serde(skip)]
    pub note: Option<String>,
}

impl AddOutcome {
    pub fn render_text(&self) -> String {
        let profile = &self.profile;
        let mut out = format!(
            "Added profile {}: {} -> {} ({}, {}).\n",
            profile.id,
            profile.local_root.as_deref().unwrap_or_default(),
            profile.cloud_root.as_deref().unwrap_or_default(),
            constants::provider::display_name(&profile.provider),
            profile.sync_mode,
        );
        out.push_str("A running daemon starts it within a few seconds.\n");
        if let Some(command) = &self.sign_in {
            out.push_str(&format!(
                "Sign in to {}: {command}\n",
                constants::provider::display_name(&profile.provider)
            ));
        }
        if self.one_way == Some("asks") {
            out.push_str(
                "The profile syncs nothing until you confirm the one-way mode: vapor decisions list\n",
            );
        }
        out
    }
}

/// Asks the questions of the interactive setup. The real one talks to
/// the terminal; tests script the answers.
pub trait Prompter {
    /// Shows what the next question needs, such as a list.
    fn show(&mut self, text: &str);
    /// Asks for a value; an empty answer takes `default`.
    fn ask(&mut self, question: &str, default: &str) -> io::Result<String>;
    /// Asks a yes/no question; an empty answer is no.
    fn confirm(&mut self, question: &str) -> io::Result<bool>;
}

/// Prompts on stderr and reads stdin, so stdout carries only the result.
pub struct TerminalPrompter;

impl TerminalPrompter {
    fn read_line(prompt: &str) -> io::Result<String> {
        let mut stderr = io::stderr().lock();
        write!(stderr, "{prompt}")?;
        stderr.flush()?;
        let mut answer = String::new();
        // The end of the input is no answer, so it takes no suggestion:
        // a question can ask whether to start.
        if io::stdin().lock().read_line(&mut answer)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the input ended before an answer",
            ));
        }
        Ok(answer.trim().to_string())
    }
}

impl Prompter for TerminalPrompter {
    fn show(&mut self, text: &str) {
        eprintln!("{text}");
    }

    fn ask(&mut self, question: &str, default: &str) -> io::Result<String> {
        let answer = Self::read_line(&format!("{question} [{default}]: "))?;
        Ok(if answer.is_empty() {
            default.to_string()
        } else {
            answer
        })
    }

    fn confirm(&mut self, question: &str) -> io::Result<bool> {
        let answer = Self::read_line(&format!("{question} [y/N]: "))?;
        Ok(matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes"))
    }
}

/// An id to offer for a profile of the folder `local`: the folder's
/// name when it can be an id, a numbered one otherwise.
fn suggested_id(local: &str, taken: &[String]) -> String {
    let folder = Path::new(local.trim())
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    id_for_name(folder, taken)
}

/// An id for a new profile with the name `name`: the name in the
/// letters of an id when it can be one and no profile has it, a
/// numbered one otherwise.
pub fn id_for_name(name: &str, taken: &[String]) -> String {
    let from_name: String = name
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let from_name = from_name.trim_matches('-').to_string();
    if profile_id_problem(&from_name).is_none() && !taken.contains(&from_name) {
        return from_name;
    }
    (taken.len() + 1..)
        .map(|number| format!("profile-{number}"))
        .find(|id| !taken.contains(id))
        .unwrap_or_default()
}

/// The questions of a setup, one function each: `vapor profiles add`
/// and `vapor init` ask them in their own order, in the same words and
/// with the same suggestion.
pub fn ask_provider(prompter: &mut dyn Prompter) -> io::Result<String> {
    prompter.ask(
        &format!("Provider ({})", constants::provider::ALL.join(", ")),
        constants::provider::DEFAULT,
    )
}

pub fn ask_mode(prompter: &mut dyn Prompter) -> io::Result<String> {
    prompter.ask(
        &format!("Sync mode ({})", constants::sync_mode::ALL.join(", ")),
        constants::sync_mode::DEFAULT,
    )
}

/// Asks a question that has to be answered: anything but a yes or a no
/// asks it again.
pub fn ask_yes_no(prompter: &mut dyn Prompter, question: &str, default: bool) -> io::Result<bool> {
    let suggestion = if default { "yes" } else { "no" };
    loop {
        let answer = prompter.ask(&format!("{question} (yes, no)"), suggestion)?;
        match answer.trim().to_ascii_lowercase().as_str() {
            "yes" | "y" => return Ok(true),
            "no" | "n" => return Ok(false),
            _ => {}
        }
    }
}

/// Fills what the request leaves open by asking, with the default that
/// a plain `add` would take as the suggestion. `config` holds the
/// profiles that exist: next to one of them the new profile needs an id
/// of its own, so that is asked too, before the cloud folder: the
/// sign-in goes by the id. `removals` are the ids of the profiles whose
/// removal is not over, which a new profile cannot get either.
/// `spelling` says how the letters of a cloud folder in the request
/// came.
pub fn ask_for_missing(
    request: AddRequest,
    spelling: Spelling,
    config: &VaporConfig,
    removals: &[String],
    prompter: &mut dyn Prompter,
    ask: &mut Ask<'_>,
) -> Result<AddRequest, ProfilesError> {
    let provider = match request.provider {
        Some(provider) => provider,
        None => ask_provider(prompter)?,
    };
    let provider = known_provider(&provider)?;
    let mut profile = CheckRequest {
        id: request.id,
        provider: Some(provider.clone()),
        local: request.local,
        // A local folder is chosen next to the cloud folder that was
        // given.
        cloud: request.cloud.clone(),
        mode: request.mode.clone(),
        spelling,
        ..CheckRequest::default()
    };
    let local = match profile.local.take() {
        Some(local) => local,
        None => browse::local_folder(prompter, config, &profile, ask)?.path,
    };
    profile.local = Some(local.clone());
    let taken: Vec<String> = vapor_daemon::profiles::resolve_profiles(config)
        .into_iter()
        .map(|profile| profile.id)
        .collect();
    // With no profile the new one takes the default id, unless the
    // removal of a profile with that id is not over.
    let default_open = removals
        .iter()
        .any(|id| id == constants::profile::DEFAULT_PROFILE_ID);
    if profile.id.is_none() && (!taken.is_empty() || default_open) {
        // Asked until it is one that the profile can have: the sign-in
        // of the cloud folder step goes by it.
        let unusable: Vec<String> = taken.iter().chain(removals).cloned().collect();
        let suggestion = suggested_id(&local, &unusable);
        loop {
            let id = prompter.ask(
                "Id of the new profile (lowercase letters, digits, `-`, `_`)",
                &suggestion,
            )?;
            let id = id.trim().to_string();
            match profile_id_problem(&id) {
                Some(problem) => prompter.show(&problem),
                None if taken.contains(&id) => {
                    prompter.show(&format!("a profile with the id '{id}' exists already"));
                }
                None if removals.contains(&id) => {
                    prompter.show(&profile_removal::removal_open_message(&id));
                }
                None => {
                    profile.id = Some(id);
                    break;
                }
            }
        }
    }
    let cloud = match request.cloud {
        Some(cloud) => cloud,
        None => browse::cloud_folder(prompter, config, &profile, ask)?.path,
    };
    profile.cloud = Some(cloud);
    if profile.mode.is_none() {
        profile.mode = Some(ask_mode(prompter)?);
        match browse::source_folder_again(prompter, config, &profile, ask)? {
            Some((RootSide::Local, chosen)) => profile.local = Some(chosen.path),
            Some((RootSide::Cloud, chosen)) => profile.cloud = Some(chosen.path),
            None => {}
        }
    }
    Ok(AddRequest {
        id: profile.id,
        name: request.name,
        provider: Some(provider),
        local: profile.local,
        cloud: profile.cloud,
        mode: profile.mode,
        fast_first_sync: request.fast_first_sync,
    })
}

/// A request of `vapor profiles add` that is ready to be written.
#[derive(Debug)]
pub struct CheckedAdd {
    pub request: AddRequest,
    /// Why the cloud folder was not looked up, when it was not.
    pub note: Option<String>,
}

/// Makes a request of `vapor profiles add` whole and gives it the checks
/// of `vapor profiles check`, before anything is written. A person at a
/// terminal (`prompter`) is asked for what the request leaves open.
/// `spelling` says how the letters of a cloud folder in the request
/// came.
pub fn check_add(
    config_path: &Path,
    mut request: AddRequest,
    spelling: Spelling,
    removals: &[String],
    prompter: Option<&mut (dyn Prompter + '_)>,
    ask: &mut Ask<'_>,
) -> Result<CheckedAdd, ProfilesError> {
    // A file that cannot take one more profile is refused before a
    // folder is asked for or looked up.
    let config = editable_config(config_path)?;
    // The browser checked the cloud folder that it gave.
    let browsed = prompter.is_some() && request.cloud.is_none();
    if let Some(prompter) = prompter {
        request = ask_for_missing(request, spelling, &config, removals, prompter, ask)?;
    }
    let report = check::check(
        &config,
        &CheckRequest {
            id: request.id.clone(),
            provider: request.provider.clone(),
            local: request.local.clone(),
            cloud: request.cloud.clone().filter(|_| !browsed),
            mode: request.mode.clone(),
            spelling,
            ..CheckRequest::default()
        },
        ask,
    )?;
    // A folder that this process may not read does not stop the
    // profile: the system can judge the daemon in another way.
    if let Some(problem) = report
        .problems
        .into_iter()
        .find(|problem| problem.code != constants::folders::REFUSAL_REFUSED)
    {
        return Err(ProfilesError::Folder(problem));
    }
    let mut note = None;
    if let (Some(folder), Some(given)) = (report.cloud, request.cloud.as_mut()) {
        if let Some(refusal) = &folder.unchecked {
            note = Some(format!(
                "{given} was not looked up, so it stays as it was given: {}",
                refusal.message
            ));
        }
        *given = folder.to_write(given);
    }
    Ok(CheckedAdd { request, note })
}

/// A profile ready to be written: every field decided and checked.
#[derive(Clone, Debug, Eq, PartialEq)]
struct PlannedProfile {
    id: String,
    name: Option<String>,
    provider: String,
    local: String,
    cloud: String,
    mode: SyncMode,
    /// The roots as the daemon resolves them.
    local_resolved: PathBuf,
    cloud_resolved: String,
}

impl PlannedProfile {
    fn mirror(&self) -> Option<Mirror> {
        Mirror::new(
            &self.id,
            self.mode,
            &self.local_resolved,
            &self.provider,
            &self.cloud_resolved,
        )
    }
}

fn read_document(config_path: &Path) -> Result<Map<String, Value>, ProfilesError> {
    match vapor_shared::runtime_paths::read_config_text(config_path) {
        Ok(contents) if contents.trim().is_empty() => Ok(Map::new()),
        Ok(contents) => match serde_json::from_str::<Value>(&contents) {
            Ok(Value::Object(map)) => Ok(map),
            Ok(_) => Err(ProfilesError::UnreadableConfig(
                "it is not a JSON object".to_string(),
            )),
            Err(error) => Err(ProfilesError::UnreadableConfig(error.to_string())),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(ProfilesError::Io(error)),
    }
}

/// Why a folder cannot be a folder of the profile.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FolderProblem {
    /// One of `constants::folders`.
    pub code: &'static str,
    /// Which of the two folders to choose again.
    pub folder: &'static str,
    pub message: String,
}

/// The folders of a profile as the daemon resolves them, with each
/// reason for which it would not run the profile.
pub struct CheckedFolders {
    pub local: Option<PathBuf>,
    pub cloud: String,
    pub problems: Vec<FolderProblem>,
}

/// Runs the checks, the resolution, and the overlap rules of the daemon
/// on the folders of a profile next to `neighbours`. A folder that is
/// not chosen yet breaks no rule.
pub fn check_folders(
    neighbours: &[ResolvedProfile],
    provider: &str,
    local: Option<&str>,
    cloud: Option<&str>,
    mode: SyncMode,
) -> CheckedFolders {
    use constants::folders as names;
    use vapor_daemon::profiles::NeighbourProblem;
    use vapor_daemon::sync_directories as rules;
    let mut problems = Vec::new();
    let mut refuse = |code, folder, message| {
        problems.push(FolderProblem {
            code,
            folder,
            message,
        });
    };
    let candidate = |local: Option<&str>, cloud: Option<&str>| {
        let config = VaporConfig {
            // With no cloud folder there is no path of a provider.
            provider: cloud.map(|_| provider.to_string()).unwrap_or_default(),
            local_root: local.map(str::to_string),
            cloud_root: cloud.map(str::to_string),
            sync_mode: mode.as_config_value().to_string(),
            ..VaporConfig::default()
        };
        let scope = rules::resolve_with_config(&config);
        (config, scope)
    };
    let of_vapor = vapor_shared::runtime_paths::vapor_directory();
    for (folder, (config, scope)) in [
        (names::LOCAL, candidate(local, None)),
        (names::CLOUD, candidate(None, cloud)),
    ] {
        if let Some(reason) = rules::unusable_root(&config) {
            refuse(names::PROBLEM_UNUSABLE, folder, reason);
        } else if let Some(reason) = rules::runtime_files_overlap(&config, &scope, &of_vapor) {
            refuse(names::PROBLEM_OVERLAP, folder, reason);
        }
    }
    // A profile syncs a folder inside an account, never the account.
    if let Some(cloud) = cloud
        && provider != constants::provider::FILESYSTEM
        && cloud.trim().split('/').all(str::is_empty)
    {
        refuse(
            names::PROBLEM_UNUSABLE,
            names::CLOUD,
            format!(
                "the cloud folder has to be a folder inside {}, such as /Vapor",
                constants::provider::display_name(provider)
            ),
        );
    }
    let (_, scope) = candidate(local, cloud);
    if let (Some(raw), None) = (local, &scope.local_root) {
        refuse(
            names::PROBLEM_UNUSABLE,
            names::LOCAL,
            format!("the local folder {raw} is not usable: it has to be a folder path"),
        );
    }
    if let Some(local_root) = &scope.local_root {
        // With no cloud folder there is none to compare.
        let on_this_device = cloud.is_some() && provider == constants::provider::FILESYSTEM;
        if on_this_device
            && let Some(reason) = rules::filesystem_roots_overlap(local_root, &scope.cloud_root)
        {
            // Another folder on either side ends it, so each one has it.
            let reason = format!("invalid sync directories: {reason}");
            refuse(names::PROBLEM_OVERLAP, names::LOCAL, reason.clone());
            refuse(names::PROBLEM_OVERLAP, names::CLOUD, reason);
        }
        let neighbours = vapor_daemon::profiles::neighbour_problem(
            neighbours,
            if on_this_device { provider } else { "" },
            local_root,
            &scope.cloud_root,
            mode,
        );
        match neighbours {
            Some(NeighbourProblem::LocalFoldersOverlap(text)) => {
                refuse(names::PROBLEM_OVERLAP, names::LOCAL, text);
            }
            Some(NeighbourProblem::SharedWithPullOnly(text)) => {
                refuse(names::PROBLEM_SHARED, names::LOCAL, text);
            }
            Some(NeighbourProblem::CloudFoldersOverlap(text)) => {
                refuse(names::PROBLEM_SHARED, names::CLOUD, text);
            }
            None => {}
        }
    }
    CheckedFolders {
        local: scope.local_root,
        cloud: scope.cloud_root,
        problems,
    }
}

fn plan(
    existing: &[ResolvedProfile],
    request: &AddRequest,
) -> Result<PlannedProfile, ProfilesError> {
    let invalid = |reason: String| Err(ProfilesError::Invalid(reason));
    let id = match request.id.as_deref().map(str::trim) {
        Some(id) => id.to_string(),
        None if existing.is_empty() => constants::profile::DEFAULT_PROFILE_ID.to_string(),
        None => {
            return invalid(
                "a profile exists already; give the new one an id: --id <name>".to_string(),
            );
        }
    };
    if let Some(reason) = profile_id_problem(&id) {
        return invalid(reason);
    }
    if existing.iter().any(|profile| profile.id == id) {
        return invalid(format!("a profile with the id '{id}' exists already"));
    }
    let name = request
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .map(checked_name)
        .transpose()?;
    // The entry gets the provider and the mode it is given, or the
    // compiled defaults: a value at the top level is the default of an
    // entry that sets none, and the entry that `add` writes sets both.
    let provider = request
        .provider
        .clone()
        .unwrap_or_else(|| constants::provider::DEFAULT.to_string());
    let provider = known_provider(&provider)?;
    let mode_text = request
        .mode
        .clone()
        .unwrap_or_else(|| constants::sync_mode::DEFAULT.to_string());
    let mode = vapor_daemon::sync_directories::parse_sync_mode(&mode_text)
        .map_err(ProfilesError::Invalid)?;
    // A profile exists only when the user chose its two folders. A
    // terminal asked for them before this point. With no terminal there
    // is nobody to ask, and a suggestion that nobody saw is no choice.
    let chosen = |folder: &Option<String>| folder.clone().filter(|path| !path.trim().is_empty());
    let (Some(local), Some(cloud)) = (chosen(&request.local), chosen(&request.cloud)) else {
        return invalid(
            "a profile needs its two folders: --local <path> --cloud <path> \
             (on a terminal the command asks for them)"
                .to_string(),
        );
    };
    // A path typed in a terminal is relative to the terminal's
    // directory. The daemon has no such directory, so the full path is
    // what gets written.
    let local = full_path(&local);
    let cloud = full_cloud_path(&provider, &cloud);

    let folders = check_folders(existing, &provider, Some(&local), Some(&cloud), mode);
    if let Some(problem) = folders.problems.into_iter().next() {
        return Err(ProfilesError::Folder(problem));
    }
    let Some(local_resolved) = folders.local else {
        return invalid(format!("the local folder {local} has no full path"));
    };
    Ok(PlannedProfile {
        id,
        name,
        provider,
        local,
        cloud,
        mode,
        local_resolved,
        cloud_resolved: folders.cloud,
    })
}

/// `name` trimmed, when it can stand in a row of a list.
pub(super) fn checked_name(name: &str) -> Result<String, ProfilesError> {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(ProfilesError::Invalid(
            "a profile name has one or more characters, on one line".to_string(),
        ));
    }
    Ok(name.to_string())
}

/// `provider` trimmed, when it is a provider Vapor has.
pub fn known_provider(provider: &str) -> Result<String, ProfilesError> {
    let provider = provider.trim();
    if constants::provider::ALL.contains(&provider) {
        Ok(provider.to_string())
    } else {
        Err(ProfilesError::Invalid(format!(
            "unknown provider '{provider}'; use one of {}",
            constants::provider::ALL.join(", ")
        )))
    }
}

/// What a request would write, with nothing written: the id the
/// profile gets, its folders as the daemon resolves them, and its mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Preview {
    pub id: String,
    pub provider: String,
    pub local_root: PathBuf,
    pub cloud_root: String,
    pub mode: SyncMode,
}

/// Plans a request and writes nothing. It refuses what [`add`] refuses,
/// so a setup that asks more questions after the folders learns of a
/// bad folder before it asks them.
pub fn preview(
    config_path: &Path,
    storage: &ProfileStorage,
    request: &AddRequest,
) -> Result<Preview, ProfilesError> {
    // Read with no lock: the lock is a file, and before a person says
    // yes nothing is made. `add` plans again under the lock.
    let planned = plan_on_disk(config_path, storage, request)?.planned;
    Ok(Preview {
        id: planned.id,
        provider: planned.provider,
        local_root: planned.local_resolved,
        cloud_root: planned.cloud_resolved,
        mode: planned.mode,
    })
}

/// The profile the request gives with `vapor.json` as it is now, and
/// what writing it needs.
struct PlanOnDisk {
    planned: PlannedProfile,
    document: Map<String, Value>,
    config: VaporConfig,
}

/// `vapor.json` as `add` edits it, or why it cannot take one more
/// profile. An empty file or no file takes one.
fn read_editable(
    config_path: &Path,
) -> Result<(Map<String, Value>, VaporConfigLoadResult), ProfilesError> {
    let document = read_document(config_path)?;
    let load = vapor_shared::config::load_from(config_path);
    // A file the daemon refuses stays refused with one more profile in
    // it, and a `profiles` value of the wrong shape would be replaced.
    let problems = vapor_daemon::profiles::unusable_configuration(&load);
    if !problems.is_empty() {
        return Err(ProfilesError::UnreadableConfig(problems.join("; ")));
    }
    Ok((document, load))
}

/// The configuration that `add` would add a profile to.
pub fn editable_config(config_path: &Path) -> Result<VaporConfig, ProfilesError> {
    read_editable(config_path).map(|(_, load)| load.config)
}

/// Plans the request against the file on disk. `add` holds the
/// configuration lock; `preview` reads with none.
fn plan_on_disk(
    config_path: &Path,
    storage: &ProfileStorage,
    request: &AddRequest,
) -> Result<PlanOnDisk, ProfilesError> {
    let (document, load) = read_editable(config_path)?;
    let existing = vapor_daemon::profiles::resolve_profiles(&load.config);
    let planned = plan(&existing, request)?;
    // The removal would delete the state and the sign-in of the profile
    // that takes the id.
    if profile_removal::is_open(&storage.state, &load, &planned.id) {
        return Err(ProfilesError::RemovalOpen(planned.id));
    }
    Ok(PlanOnDisk {
        planned,
        document,
        config: load.config,
    })
}

/// `raw` as a full path: a `~` path and an absolute path stay as they
/// are; a relative path is anchored at the current directory.
pub fn full_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "~" || trimmed.starts_with("~/") || Path::new(trimmed).is_absolute() {
        return trimmed.to_string();
    }
    std::path::absolute(trimmed)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| trimmed.to_string())
}

/// `raw` as the cloud folder of a profile: a path on this device for
/// the `filesystem` provider ([`full_path`]), and as it is for a cloud.
pub fn full_cloud_path(provider: &str, raw: &str) -> String {
    if provider == constants::provider::FILESYSTEM {
        full_path(raw)
    } else {
        raw.to_string()
    }
}

fn profile_entry(profile: &PlannedProfile) -> Value {
    use constants::profile as keys;
    let mut entry = json!({
        keys::KEY_ID: profile.id,
        keys::KEY_PROVIDER: profile.provider,
        keys::KEY_LOCAL_ROOT: profile.local,
        keys::KEY_CLOUD_ROOT: profile.cloud,
        keys::KEY_SYNC_MODE: profile.mode.as_config_value(),
    });
    if let Some(name) = &profile.name {
        entry[keys::KEY_NAME] = json!(name);
    }
    entry
}

/// Writes the planned profile into the document. The first profile of
/// an install goes into the top-level keys (the implicit profile),
/// unless it has a name: those keys hold none, so it goes into the
/// `profiles` list. A profile next to others goes into the list too,
/// and an implicit profile moves into the list with it, so it stays a
/// profile.
fn write_profile(
    document: &mut Map<String, Value>,
    config: &VaporConfig,
    profile: &PlannedProfile,
) {
    use constants::config as keys;
    let has_list = !config.profiles.is_empty();
    let implicit_exists = !has_list
        && (config.configured_local_root().is_some() || config.configured_cloud_root().is_some());
    if !has_list
        && !implicit_exists
        && profile.name.is_none()
        && profile.id == constants::profile::DEFAULT_PROFILE_ID
    {
        document.insert(keys::KEY_PROVIDER.to_string(), json!(profile.provider));
        document.insert(keys::KEY_LOCAL_ROOT.to_string(), json!(profile.local));
        document.insert(keys::KEY_CLOUD_ROOT.to_string(), json!(profile.cloud));
        document.insert(
            keys::KEY_SYNC_MODE.to_string(),
            json!(profile.mode.as_config_value()),
        );
        return;
    }
    let mut list = take_profile_list(document, config);
    list.push(profile_entry(profile));
    document.insert(keys::KEY_PROFILES.to_string(), Value::Array(list));
}

/// The `profiles` list of the document, taken out of it. A file with
/// no list whose top-level roots name the implicit profile gives a list
/// with that profile in it: only an entry of the list can stand next to
/// another profile, or carry a name or an `enabled` of its own. The
/// entry takes the roots, the provider, and the mode of that profile,
/// and they leave the top level in the same write, so the entry is the
/// one place that holds them.
fn take_profile_list(document: &mut Map<String, Value>, config: &VaporConfig) -> Vec<Value> {
    use constants::config as keys;
    let mut list = match document.remove(keys::KEY_PROFILES) {
        Some(Value::Array(list)) => list,
        _ => Vec::new(),
    };
    let implicit_exists = config.profiles.is_empty()
        && (config.configured_local_root().is_some() || config.configured_cloud_root().is_some());
    if implicit_exists {
        let mut implicit = json!({
            constants::profile::KEY_ID: constants::profile::DEFAULT_PROFILE_ID,
            constants::profile::KEY_PROVIDER: config.provider,
            keys::KEY_SYNC_MODE: config.sync_mode,
        });
        if let Some(local) = config.configured_local_root() {
            implicit[keys::KEY_LOCAL_ROOT] = json!(local);
        }
        if let Some(cloud) = config.configured_cloud_root() {
            implicit[keys::KEY_CLOUD_ROOT] = json!(cloud);
        }
        list.push(implicit);
        // They belong to that profile now. Left at the top level, the
        // roots would be inherited by every profile that sets none, and
        // a provider and a mode that no profile reads would stay in the
        // file for `vapor config get` to print.
        for key in [
            keys::KEY_LOCAL_ROOT,
            keys::KEY_CLOUD_ROOT,
            keys::KEY_PROVIDER,
            keys::KEY_SYNC_MODE,
        ] {
            document.remove(key);
        }
    }
    list
}

/// Who asks about the one-way mode of `vapor profiles add`.
pub struct Asks<'a> {
    /// The user at a terminal, who answers here, so the daemon does not have to ask. With
    /// none, the question is opened as the daemon opens it, and the outcome gives it.
    pub prompter: Option<&'a mut dyn Prompter>,
    /// Looks into an account, for what the question says about the folder that the mirror
    /// copies from, and for what a yes keeps.
    pub look: &'a mut Ask<'a>,
}

/// `vapor profiles add`.
pub fn add(
    config_path: &Path,
    storage: &ProfileStorage,
    request: &AddRequest,
    asks: Asks<'_>,
    now: SystemTime,
) -> Result<AddOutcome, ProfilesError> {
    add_profile(config_path, storage, request, Some(asks), now)
}

/// Stores the answer about the first sync of a new profile. An id can have a
/// database already, of a try that wrote no profile, or of a profile that
/// somebody took out of `vapor.json`. One that does not open stops no new
/// profile: the daemon sets it aside or carries it over, and the first sync
/// runs at full speed then. Gives the text that says so to a no.
fn store_the_pace(
    storage: &ProfileStorage,
    id: &str,
    fast_first_sync: Option<bool>,
    now: SystemTime,
) -> Option<String> {
    use vapor_daemon::state_db::DurableStateDb;
    let database = vapor_shared::runtime_paths::profile_database_path_in(&storage.state, id);
    let is_fast = fast_first_sync.unwrap_or(true);
    if is_fast && !database.exists() {
        return None;
    }
    let stored = DurableStateDb::open(&database)
        .and_then(|mut state_db| state_db.run_the_first_sync(is_fast, now));
    let error = stored.err().filter(|_| !is_fast)?;
    Some(format!(
        "the first sync runs at full speed, because the answer about it cannot be stored: {error}"
    ))
}

/// [`add`] for `vapor init`, which asks about a one-way mode after the
/// start: the profile is written with no question open.
pub fn add_asked_later(
    config_path: &Path,
    storage: &ProfileStorage,
    request: &AddRequest,
    now: SystemTime,
) -> Result<AddOutcome, ProfilesError> {
    add_profile(config_path, storage, request, None, now)
}

fn add_profile(
    config_path: &Path,
    storage: &ProfileStorage,
    request: &AddRequest,
    mut asks: Option<Asks<'_>>,
    now: SystemTime,
) -> Result<AddOutcome, ProfilesError> {
    use vapor_shared::runtime_paths::with_config_lock;
    // The question waits for a person. It is asked with the lock
    // released: the app, `vapor config set`, and the daemon write the
    // same file, and each would wait for the answer.
    let mut looked_for = None;
    let mut found = None;
    let mut read = None;
    if let Some(Asks { prompter, look }) = &mut asks {
        let planned =
            with_config_lock(config_path, || plan_on_disk(config_path, storage, request))?.planned;
        if let Some(mirror) = planned.mirror() {
            // Before the question, which says what is in the folder, and before the
            // profile: a daemon that runs asks a question of its own soon after that.
            let load = vapor_shared::config::load_from(config_path);
            let mut looked = mirror.look_for_a_yes(&load, look);
            if let Some(prompter) = prompter {
                let (reason, question) = mirror.question_after(&looked);
                // The text can end with a question of its own, so the yes gets its own words.
                let question = format!("{question}\n{}", vapor_daemon::one_way::ANSWER);
                if !prompter.confirm(&question)? {
                    return Err(ProfilesError::Declined);
                }
                // A yes is for the folder that is there now: the question can have
                // brought a disk back.
                looked = mirror.look_for_a_yes(&load, look);
                read = Some(reason);
            }
            found = Some(looked);
            looked_for = Some(planned);
        }
    }
    let mut pace_note = None;
    let planned = with_config_lock(config_path, || {
        let PlanOnDisk {
            planned,
            mut document,
            config,
            ..
        } = plan_on_disk(config_path, storage, request)?;
        if read.is_some() && looked_for.as_ref() != Some(&planned) {
            // The answer was about another mirror than the file gives now.
            return Err(ProfilesError::Invalid(
                "vapor.json changed while the question was open; run the command again".to_string(),
            ));
        }
        // Before the profile: a daemon that runs begins its first sync at once.
        pace_note = store_the_pace(storage, &planned.id, request.fast_first_sync, now);
        write_profile(&mut document, &config, &planned);
        vapor_shared::runtime_paths::write_config_document(config_path, &Value::Object(document))?;
        Ok(planned)
    })?;

    // A look for another plan says nothing of this one.
    let found = found.filter(|_| looked_for.as_ref() == Some(&planned));
    let (mut question, mut note) = (None, pace_note);
    let one_way = planned.mirror().map(|mirror| {
        let load = vapor_shared::config::load_from(config_path);
        let Some(Asks { look, .. }) = asks else {
            return "asks";
        };
        // The user said yes above: record it where the daemon looks.
        if let Some(read) = read
            && let Some(found) = found.clone()
            && mirror
                .acknowledge(&load, storage, (found, read), look, now)
                .unwrap_or(false)
        {
            return "confirmed";
        }
        match mirror.ask(&load, storage, found, look, now) {
            Ok(asked) => question = asked,
            Err(refusal) => {
                let asked_later = format!(
                    "the question about the one-way mode cannot be written now, and the daemon \
                     asks it when it starts: {}",
                    refusal.message
                );
                note = Some(match note.take() {
                    Some(before) => format!("{before}; {asked_later}"),
                    None => asked_later,
                });
            }
        }
        "asks"
    });
    let sign_in = constants::provider::SIGN_IN_REQUIRED
        .contains(&planned.provider.as_str())
        .then(|| format!("vapor auth login --profile {}", planned.id));
    Ok(AddOutcome {
        profile: ProfileRow {
            id: planned.id.clone(),
            name: planned
                .name
                .clone()
                .unwrap_or_else(|| vapor_daemon::profiles::name_of_unnamed(&planned.id)),
            provider: planned.provider.clone(),
            local_root: Some(planned.local_resolved.display().to_string()),
            cloud_root: Some(planned.cloud_resolved.clone()),
            sync_mode: planned.mode.as_config_value().to_string(),
            enabled: true,
            resource_limits: None,
            idle_boost: None,
            problem: None,
            picture: None,
        },
        sign_in,
        one_way,
        question,
        note,
    })
}

/// What `enable`, `disable`, `rename`, and `set` do to a profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Change {
    Enable,
    Disable,
    Rename(String),
    Set(Settings),
}

/// What `vapor profiles set` changes: the values that `vapor profiles
/// add` takes, under the same names, and the limits of the profile. A
/// value that is not given stays as it is.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Settings {
    pub provider: Option<String>,
    pub local: Option<String>,
    pub cloud: Option<String>,
    pub mode: Option<String>,
    /// The limits to set or to take away, each with its value as it
    /// was typed.
    pub limits: Vec<(LimitField, String)>,
}

/// One field of the `resourceLimits` or the `idleBoost` group in the
/// entry of a profile. `vapor profiles set` has one option for each,
/// named as its dotted key in kebab-case.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LimitField {
    CpuPercent,
    MemoryPercent,
    BandwidthPercent,
    ConcurrentTransfers,
    BoostEnabled,
    BoostMinIdleSeconds,
    BoostCpuPercent,
    BoostMemoryPercent,
    BoostBandwidthPercent,
    BoostHeadroomCpuPercent,
    BoostRampUpSeconds,
    BoostRampDownSeconds,
}

/// The value that takes a limit away from a profile, so that the
/// profile follows the global value. `vapor config set` takes the same
/// word for one field of a group.
const FOLLOW_GLOBAL: &str = "null";

impl LimitField {
    /// Every field, in the order of `vapor profiles set --help`.
    pub const ALL: [Self; 12] = [
        Self::CpuPercent,
        Self::MemoryPercent,
        Self::BandwidthPercent,
        Self::ConcurrentTransfers,
        Self::BoostEnabled,
        Self::BoostMinIdleSeconds,
        Self::BoostCpuPercent,
        Self::BoostMemoryPercent,
        Self::BoostBandwidthPercent,
        Self::BoostHeadroomCpuPercent,
        Self::BoostRampUpSeconds,
        Self::BoostRampDownSeconds,
    ];

    /// The group in the entry of a profile, and the key in the group.
    fn place(self) -> (&'static str, &'static str) {
        use constants::{idle_boost as boost, resource_limits as limits};
        let (limits_group, boost_group) = (
            constants::profile::KEY_RESOURCE_LIMITS,
            constants::profile::KEY_IDLE_BOOST,
        );
        match self {
            Self::CpuPercent => (limits_group, limits::KEY_CPU_PERCENT),
            Self::MemoryPercent => (limits_group, limits::KEY_MEMORY_PERCENT),
            Self::BandwidthPercent => (limits_group, limits::KEY_BANDWIDTH_PERCENT),
            Self::ConcurrentTransfers => (limits_group, limits::KEY_CONCURRENT_TRANSFERS),
            Self::BoostEnabled => (boost_group, boost::KEY_ENABLED),
            Self::BoostMinIdleSeconds => (boost_group, boost::KEY_MIN_IDLE_SECONDS),
            Self::BoostCpuPercent => (boost_group, boost::KEY_CPU_PERCENT),
            Self::BoostMemoryPercent => (boost_group, boost::KEY_MEMORY_PERCENT),
            Self::BoostBandwidthPercent => (boost_group, boost::KEY_BANDWIDTH_PERCENT),
            Self::BoostHeadroomCpuPercent => (boost_group, boost::KEY_HEADROOM_CPU_PERCENT),
            Self::BoostRampUpSeconds => (boost_group, boost::KEY_RAMP_UP_SECONDS),
            Self::BoostRampDownSeconds => (boost_group, boost::KEY_RAMP_DOWN_SECONDS),
        }
    }

    /// The key as `vapor config` names it: `resourceLimits.cpuPercent`.
    pub fn dotted_key(self) -> String {
        let (group, key) = self.place();
        format!("{group}.{key}")
    }

    /// The option of `vapor profiles set`: the dotted key in
    /// kebab-case, `--resource-limits-cpu-percent`.
    pub fn flag(self) -> String {
        let mut flag = String::from("--");
        for character in self.dotted_key().chars() {
            if character == '.' {
                flag.push('-');
            } else if character.is_ascii_uppercase() {
                flag.push('-');
                flag.push(character.to_ascii_lowercase());
            } else {
                flag.push(character);
            }
        }
        flag
    }

    /// The value to write for what was typed, or `None` when it takes
    /// the field away. A value outside the range is refused here: the
    /// daemon would clamp it, and the file would then say one thing and
    /// the daemon do another.
    fn parse(self, raw: &str) -> Result<Option<Value>, ProfilesError> {
        use vapor_shared::config::{LimitRange, NULL_FOLLOWS_THE_GLOBAL_VALUE, limit_refusal};
        let raw = raw.trim();
        if raw == FOLLOW_GLOBAL {
            return Ok(None);
        }
        let (group, key) = self.place();
        let (value, takes) = match LimitRange::of(group, key) {
            Some(range) => (range.parse(raw).map(Value::from), range.describe()),
            None => (
                match raw {
                    "on" => Some(Value::Bool(true)),
                    "off" => Some(Value::Bool(false)),
                    _ => None,
                },
                "`on` or `off`".to_string(),
            ),
        };
        value.map(Some).ok_or_else(|| {
            ProfilesError::Invalid(limit_refusal(
                &self.flag(),
                &takes,
                Some(NULL_FOLLOWS_THE_GLOBAL_VALUE),
                raw,
            ))
        })
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeOutcome {
    /// The profile as it is after the command.
    pub profile: ProfileRow,
    /// `false` when the profile was already as the command asks, and
    /// nothing was written.
    pub changed: bool,
    /// The question that the profile waits for after `enable` or `set`:
    /// a one-way mode with no confirmation for these two folders.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<DecisionJson>,
    #[serde(skip)]
    change: Change,
    /// What a `set` changed: the folders, the provider, or the mode,
    /// for which the daemon starts the profile again, and the limits,
    /// which it takes while the profile runs.
    #[serde(skip)]
    scope_changed: bool,
    #[serde(skip)]
    limits_changed: bool,
    /// The provider that the profile had, when a `set` gave it another
    /// one.
    #[serde(skip)]
    provider_before: Option<String>,
    /// The limits that this `set` wrote and that the daemon does not
    /// use as written: a more cautious value holds, or a boost ceiling
    /// under its base counts as the base.
    #[serde(skip)]
    not_as_written: Vec<String>,
}

/// What `set` says about when a daemon that runs takes new limits. The
/// limits are written under `profiles`, and the class of that key in
/// `constants::config` decides.
fn limits_apply(live: bool) -> &'static str {
    if live {
        "A running daemon applies them within a few seconds, with no restart. For each \
         limit the daemon takes the most cautious value among the global one and those of \
         the enabled profiles.\n"
    } else {
        "Restart the daemon to apply them: vapor service restart\n"
    }
}

impl ChangeOutcome {
    /// The provider that the profile had, when a `set` gave it another
    /// one.
    pub fn provider_before(&self) -> Option<&str> {
        self.provider_before.as_deref()
    }

    pub fn render_text(&self) -> String {
        let profile = &self.profile;
        let id = &profile.id;
        match (&self.change, self.changed) {
            // The text says what the JSON carries: a profile that
            // cannot run as it is written does not start.
            (Change::Enable, true) => match &profile.problem {
                Some(problem) => {
                    format!("Enabled profile {id}. It cannot run as it is written: {problem}\n")
                }
                None => format!(
                    "Enabled profile {id}. A running daemon starts it within a few seconds.\n"
                ),
            },
            (Change::Enable, false) => format!("Profile {id} is enabled already.\n"),
            (Change::Disable, true) => format!(
                "Disabled profile {id}. Vapor stops syncing {} with {}. Its sync state, its \
                 sign-in, and the files on both sides stay; start it again with: \
                 vapor profiles enable {id}\n",
                profile.local_root.as_deref().unwrap_or("its local folder"),
                profile.cloud_root.as_deref().unwrap_or("its cloud folder"),
            ),
            (Change::Disable, false) => format!("Profile {id} is disabled already.\n"),
            (Change::Rename(_), true) => {
                format!("Profile {id} is now named \"{}\".\n", profile.name)
            }
            (Change::Rename(_), false) => {
                format!("Profile {id} is named \"{}\" already.\n", profile.name)
            }
            (Change::Set(_), false) => format!("Profile {id} has these values already.\n"),
            (Change::Set(_), true) => {
                let mut text = String::new();
                if self.scope_changed {
                    text.push_str(&format!(
                        "Changed profile {id}: {} syncs {} with {}, {}.\n",
                        constants::provider::display_name(&profile.provider),
                        profile.local_root.as_deref().unwrap_or("no local folder"),
                        profile.cloud_root.as_deref().unwrap_or("no cloud folder"),
                        profile.sync_mode,
                    ));
                    if let Some(problem) = &profile.problem {
                        text.push_str(&format!("It cannot run as it is written: {problem}\n"));
                    } else if profile.enabled {
                        text.push_str(
                            "A running daemon starts the profile again with these values within \
                             a few seconds. The other profiles go on.\n",
                        );
                    } else {
                        text.push_str(&format!(
                            "The profile is disabled; start it with: vapor profiles enable {id}\n"
                        ));
                    }
                    // A one-way profile asks again for each new pair of
                    // folders, also when the mode itself did not change.
                    if let Some(warning) = super::config::one_way_warning(
                        constants::config::KEY_SYNC_MODE,
                        &profile.sync_mode,
                    ) {
                        text.push_str(&warning);
                        text.push('\n');
                    }
                }
                if self.limits_changed {
                    text.push_str(&match profile.own_limits_text() {
                        Some(limits) => format!("Profile {id} sets these limits: {limits}.\n"),
                        None => format!(
                            "Profile {id} sets no limit of its own now. It follows the global \
                             values.\n"
                        ),
                    });
                    if !self.not_as_written.is_empty() {
                        text.push_str(&format!(
                            "The daemon does not use these limits as written: {}. See every \
                             limit in effect with: vapor profiles list\n",
                            self.not_as_written.join(", ")
                        ));
                    }
                    if profile.enabled {
                        text.push_str(limits_apply(
                            constants::config::LIVE_RELOAD_KEYS
                                .contains(&constants::config::KEY_PROFILES),
                        ));
                    } else {
                        // The daemon merges the limits of enabled
                        // profiles only.
                        text.push_str(&format!(
                            "The profile is disabled, so its limits do not count; start it \
                             with: vapor profiles enable {id}\n"
                        ));
                    }
                }
                text
            }
        }
    }
}

/// `vapor profiles enable|disable|rename|set`: one edit of one profile
/// in `vapor.json`. A running daemon takes it within a few seconds,
/// and the other profiles go on meanwhile. For the folders, the
/// provider, and the mode that `set` changes, the daemon ends the
/// runtime of the profile and composes it again. The limits that `set`
/// changes go into the budget of the daemon, and the profile runs on.
///
/// The id of a profile never changes: it names the sync state and the
/// sign-in of the profile. `rename` sets the name that the surfaces
/// show.
pub fn change(
    config_path: &Path,
    profile_id: &str,
    change: &Change,
) -> Result<ChangeOutcome, ProfilesError> {
    use constants::profile as keys;
    let new_name = match change {
        Change::Rename(name) => Some(checked_name(name)?),
        Change::Enable | Change::Disable | Change::Set(_) => None,
    };
    let settings = match change {
        Change::Set(settings) => Some(checked_settings(settings)?),
        _ => None,
    };
    vapor_shared::runtime_paths::with_config_lock(config_path, || {
        let mut document = read_document(config_path)?;
        let load = vapor_shared::config::load_from(config_path);
        let problems = vapor_daemon::profiles::unusable_configuration(&load);
        if !problems.is_empty() {
            return Err(ProfilesError::UnreadableConfig(problems.join("; ")));
        }
        let before = vapor_daemon::profiles::resolve_profiles(&load.config);
        let Some(current) = before.iter().find(|profile| profile.id == profile_id) else {
            return Err(ProfilesError::UnknownProfile {
                requested: profile_id.to_string(),
                known: before.iter().map(|profile| profile.id.clone()).collect(),
            });
        };
        let outcome =
            |profile: &ResolvedProfile, config: &VaporConfig, changed: bool| ChangeOutcome {
                profile: row(profile, config),
                changed,
                question: None,
                change: change.clone(),
                scope_changed: false,
                limits_changed: false,
                provider_before: None,
                not_as_written: Vec::new(),
            };
        if let Some(settings) = &settings
            && let Some(provider) = &settings.provider
            && provider != current.provider_kind.trim()
            && settings.cloud.is_none()
        {
            // `/Vapor` in a cloud account and `/Vapor` on a disk are
            // two folders: no cloud folder goes from one provider to
            // another.
            return Err(ProfilesError::Invalid(format!(
                "the cloud folder of profile {profile_id} is a folder of {}; give the one of \
                 {} with it: --provider {provider} --cloud <path>",
                constants::provider::display_name(current.provider_kind.trim()),
                constants::provider::display_name(provider)
            )));
        }
        let already = match change {
            Change::Enable => current.enabled,
            Change::Disable => !current.enabled,
            Change::Rename(_) => Some(&current.name) == new_name.as_ref(),
            // Known when the entry is edited, below.
            Change::Set(_) => false,
        };
        if already {
            return Ok(outcome(current, &load.config, false));
        }

        let mut list = take_profile_list(&mut document, &load.config);
        let entry = list
            .iter_mut()
            .find(|entry| entry[keys::KEY_ID].as_str().map(str::trim) == Some(profile_id))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| {
                ProfilesError::UnreadableConfig(format!(
                    "the entry of profile '{profile_id}' is not an object"
                ))
            })?;
        match change {
            // Enabled is what a profile is with no key, as `add` writes it.
            Change::Enable => {
                entry.remove(keys::KEY_ENABLED);
            }
            Change::Disable => {
                entry.insert(keys::KEY_ENABLED.to_string(), json!(false));
            }
            Change::Rename(_) => {
                entry.insert(keys::KEY_NAME.to_string(), json!(new_name));
            }
            Change::Set(_) => {
                let settings = settings.as_ref().expect("checked above");
                if let Some(provider) = &settings.provider {
                    entry.insert(keys::KEY_PROVIDER.to_string(), json!(provider));
                }
                if let Some(mode) = &settings.mode {
                    entry.insert(keys::KEY_SYNC_MODE.to_string(), json!(mode));
                }
                if let Some(local) = &settings.local {
                    entry.insert(keys::KEY_LOCAL_ROOT.to_string(), json!(full_path(local)));
                }
                if let Some(cloud) = &settings.cloud {
                    // A cloud folder of the filesystem provider is a
                    // path on this device, written in full as the
                    // local folder is.
                    let on_this_device = entry
                        .get(keys::KEY_PROVIDER)
                        .and_then(Value::as_str)
                        .unwrap_or(&load.config.provider)
                        == constants::provider::FILESYSTEM;
                    let cloud = if on_this_device {
                        full_path(cloud)
                    } else {
                        cloud.trim().to_string()
                    };
                    entry.insert(keys::KEY_CLOUD_ROOT.to_string(), json!(cloud));
                }
                for (field, value) in &settings.limits {
                    let (group, key) = field.place();
                    let fields = entry.get_mut(group).and_then(Value::as_object_mut);
                    match (value, fields) {
                        (Some(value), Some(fields)) => {
                            fields.insert(key.to_string(), value.clone());
                        }
                        (Some(value), None) => {
                            entry.insert(group.to_string(), json!({ key: value }));
                        }
                        (None, Some(fields)) => {
                            fields.remove(key);
                            // A group with no value says nothing. A
                            // field that a hand wrote as `null` is a
                            // field with no value.
                            if fields.values().all(Value::is_null) {
                                entry.remove(group);
                            }
                        }
                        (None, None) => {}
                    }
                }
            }
        }
        document.insert(
            constants::config::KEY_PROFILES.to_string(),
            Value::Array(list),
        );

        // The daemon decides from the whole file which profiles can
        // run next to each other. A profile that the daemon would
        // refuse once it is enabled, or that would make it refuse
        // another one, is not enabled.
        let after_config = vapor_shared::config::load_from_document(&document).config;
        let after = vapor_daemon::profiles::resolve_profiles(&after_config);
        let changed = after
            .iter()
            .find(|profile| profile.id == profile_id)
            .ok_or_else(|| {
                ProfilesError::UnreadableConfig(format!(
                    "profile '{profile_id}' is not in the edited file"
                ))
            })?;
        // First, so that a folder that cannot be one is refused with
        // the code of its problem, whichever of two profiles the daemon
        // would stop. The neighbours are the other profiles as they
        // run now.
        if matches!(change, Change::Set(_) | Change::Enable) {
            check_as_add_does(changed, &after_config, &before)?;
        }
        let new_problem = after.iter().find_map(|profile| {
            let had = before
                .iter()
                .find(|earlier| earlier.id == profile.id)
                .and_then(|earlier| earlier.invalid.as_ref());
            match (&profile.invalid, had) {
                (Some(problem), None) => Some((profile.id.clone(), problem.clone())),
                _ => None,
            }
        });
        if let Some((id, problem)) = new_problem {
            return Err(ProfilesError::Invalid(if id == profile_id {
                format!("profile {id} cannot run: {problem}")
            } else {
                format!("profile {id} could not run next to it: {problem}")
            }));
        }
        let mut scope_changed = false;
        let mut limits_changed = false;
        let before = current.provider_kind.trim();
        let provider_before = (changed.provider_kind.trim() != before).then(|| before.to_string());
        if matches!(change, Change::Set(_)) {
            // What reads the same to the daemon is no change: another
            // spelling of a path composes no profile again.
            scope_changed = provider_before.is_some()
                || changed.scope != current.scope
                || changed.invalid != current.invalid;
            limits_changed =
                own_limits(&after_config, profile_id) != own_limits(&load.config, profile_id);
            if !scope_changed && !limits_changed {
                return Ok(outcome(current, &load.config, false));
            }
            if let Some(problem) = missing_source_of(changed, current, &after) {
                return Err(ProfilesError::Folder(problem));
            }
        }
        vapor_shared::runtime_paths::write_config_document(config_path, &Value::Object(document))?;
        let not_as_written = match &settings {
            Some(settings) if limits_changed && changed.enabled => {
                not_as_written(&after_config, &settings.limits)
            }
            _ => Vec::new(),
        };
        Ok(ChangeOutcome {
            scope_changed,
            limits_changed,
            provider_before,
            not_as_written,
            ..outcome(changed, &after_config, true)
        })
    })
}

/// The question of the one-way mode of profile `profile_id`, opened
/// when the daemon did not ask it yet: `None` for a profile that does
/// not run (disabled, or with a problem), for `two-way`, and for a
/// mirror that has its confirmation. The daemon and this command ask
/// the same question, so a surface answers the one that it gets here.
pub fn open_question(
    config_path: &Path,
    storage: &ProfileStorage,
    profile_id: &str,
    look: &mut Ask<'_>,
    now: SystemTime,
) -> Result<Option<DecisionJson>, Refusal> {
    let load = vapor_shared::config::load_from(config_path);
    let mirror = vapor_daemon::profiles::resolve_profiles(&load.config)
        .into_iter()
        .find(|profile| profile.id == profile_id)
        .filter(|profile| profile.enabled && profile.invalid.is_none())
        .and_then(|profile| Mirror::of(&profile))
        .filter(|mirror| mirror.waits(storage));
    match mirror {
        Some(mirror) => mirror.ask(&load, storage, None, look, now),
        None => Ok(None),
    }
}

/// Each limit in `written` that the daemon does not use as written,
/// with the value that it uses and where that value comes from. A
/// value equal to the one in effect holds as written and needs no
/// word.
fn not_as_written(config: &VaporConfig, written: &[(LimitField, Option<Value>)]) -> Vec<String> {
    let in_effect = LimitsInEffect::of(config);
    written
        .iter()
        .filter_map(|(field, value)| {
            let value = value.as_ref()?;
            let (used, profile) = field.in_effect(&in_effect)?;
            (used != *value).then(|| {
                format!(
                    "{} {value} (it uses {}, {})",
                    field.dotted_key(),
                    limit_value_text(&used),
                    source_text(profile.as_deref())
                )
            })
        })
        .collect()
}

/// What `add` refuses in a new profile, for a profile that `set`
/// changed or `enable` turns on, whatever the profile was before and
/// whether it is enabled or not: a folder that breaks a rule of
/// `profiles check`, with the code of that rule, then a profile that
/// cannot run, a local folder that is no folder, and a provider that
/// Vapor does not have. Like `add`, it looks into no folder.
fn check_as_add_does(
    changed: &ResolvedProfile,
    config: &VaporConfig,
    profiles: &[ResolvedProfile],
) -> Result<(), ProfilesError> {
    let id = &changed.id;
    let invalid = |reason: String| Err(ProfilesError::Invalid(reason));
    if let Ok(provider) = known_provider(&changed.provider_kind) {
        let (local, cloud) = written_folders(config, id);
        let others: Vec<ResolvedProfile> = profiles
            .iter()
            .filter(|profile| profile.id != *id)
            .cloned()
            .collect();
        let folders = check_folders(
            &others,
            &provider,
            local.as_deref(),
            cloud.as_deref(),
            changed.scope.sync_mode,
        );
        if let Some(problem) = folders.problems.into_iter().next() {
            return Err(ProfilesError::Folder(problem));
        }
    }
    if let Some(problem) = &changed.invalid {
        return invalid(format!("profile {id} cannot run: {problem}"));
    }
    if changed.scope.local_root.is_none() {
        return invalid(format!(
            "the local folder of profile {id} is not usable: it has to be a folder path"
        ));
    }
    known_provider(&changed.provider_kind).map(drop)
}

/// The problem of a change that gives a mirror a folder to copy from
/// where nothing is: the mirror of `changed`, or the one of another of
/// the `profiles` with the same local folder. A cloud that is no folder
/// on this device is not asked: the daemon waits for its folder.
fn missing_source_of(
    changed: &ResolvedProfile,
    current: &ResolvedProfile,
    profiles: &[ResolvedProfile],
) -> Option<FolderProblem> {
    let neighbours: Vec<ResolvedProfile> = profiles
        .iter()
        .filter(|profile| profile.id != changed.id)
        .cloned()
        .collect();
    let mirrors = check::Mirrors {
        neighbours: &neighbours,
        own: Some(current),
    };
    let provider = changed.provider_kind.trim();
    let local = changed.scope.local_root.as_ref()?.display().to_string();
    let on_this_device = provider == constants::provider::FILESYSTEM;
    [
        (RootSide::Local, Some(local)),
        (
            RootSide::Cloud,
            on_this_device.then(|| changed.scope.cloud_root.clone()),
        ),
    ]
    .into_iter()
    .find_map(|(side, path)| {
        let path = path.filter(|path| nothing_is_at(path))?;
        mirrors.missing_source(side, changed.scope.sync_mode, provider, &path)
    })
}

/// The two folders of profile `id` as `config` holds them, with the
/// values of the top level that the profile takes, before the daemon
/// resolves them.
fn written_folders(config: &VaporConfig, id: &str) -> (Option<String>, Option<String>) {
    match config.profiles.iter().find(|entry| entry.id.trim() == id) {
        Some(entry) => (
            entry
                .local_root
                .clone()
                .or_else(|| config.local_root.clone()),
            entry
                .cloud_root
                .clone()
                .or_else(|| config.cloud_root.clone()),
        ),
        None => (config.local_root.clone(), config.cloud_root.clone()),
    }
}

/// The values of a `set` as they are written.
struct CheckedSettings {
    provider: Option<String>,
    local: Option<String>,
    cloud: Option<String>,
    mode: Option<String>,
    /// For each limit the value to write, or `None` to take the field
    /// out of the entry.
    limits: Vec<(LimitField, Option<Value>)>,
}

/// Checks the values of a `set`: a provider and a mode that Vapor
/// knows, folders that are not blank, and limits inside their ranges.
fn checked_settings(settings: &Settings) -> Result<CheckedSettings, ProfilesError> {
    let given = |value: &Option<String>, what: &str| -> Result<Option<String>, ProfilesError> {
        match value.as_deref().map(str::trim) {
            Some("") => Err(ProfilesError::Invalid(format!("{what} is empty"))),
            Some(value) => Ok(Some(value.to_string())),
            None => Ok(None),
        }
    };
    let checked = CheckedSettings {
        provider: given(&settings.provider, "the provider")?
            .map(|provider| known_provider(&provider))
            .transpose()?,
        local: given(&settings.local, "the local folder")?,
        cloud: given(&settings.cloud, "the cloud folder")?,
        mode: given(&settings.mode, "the mode")?
            .map(|mode| {
                vapor_daemon::sync_directories::parse_sync_mode(&mode)
                    .map(|mode| mode.as_config_value().to_string())
                    .map_err(ProfilesError::Invalid)
            })
            .transpose()?,
        limits: settings
            .limits
            .iter()
            .map(|(field, raw)| Ok((*field, field.parse(raw)?)))
            .collect::<Result<_, ProfilesError>>()?,
    };
    let nothing = checked.provider.is_none()
        && checked.local.is_none()
        && checked.cloud.is_none()
        && checked.mode.is_none()
        && checked.limits.is_empty();
    if nothing {
        return Err(ProfilesError::Invalid(
            "nothing to change: give --provider, --local, --cloud, --mode, or a limit \
             (vapor profiles set --help lists them)"
                .to_string(),
        ));
    }
    Ok(checked)
}

/// What `vapor profiles remove` did. The profile is out of `vapor.json`,
/// for good, whether or not the removal is over.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveOutcome {
    pub removed: String,
    pub name: String,
    /// The folders stay where they are; this names the ones that are
    /// known.
    pub local_root: Option<String>,
    pub cloud_root: Option<String>,
    /// Whether the sync state or the sign-in is still here. The daemon
    /// ends the removal, and so does the same command later.
    pub ending: bool,
    /// What the end of the removal waits for.
    pub waits_for: Option<WaitsFor>,
    /// The folders where files that Vapor removed for this profile
    /// still are. The removal takes none of them.
    pub trash: Vec<TrashFolder>,
    /// The places of its trash that could not be read, where such files
    /// can be too.
    pub unread_trash: Vec<UnreadPlaceJson>,
    /// Whether an earlier removal of the id, of another profile, was
    /// open. For the text alone.
    #[serde(skip)]
    pub ends_an_earlier_one: bool,
}

impl RemoveOutcome {
    /// `trash_at_home` is the trash of the runtime directory: the one
    /// that the daemon purges for every profile id.
    pub fn render_text(&self, trash_at_home: &Path) -> String {
        let id = &self.removed;
        let mut out = match &self.waits_for {
            None => format!("Removed profile {id}. Vapor forgot its sync state and its sign-in.\n"),
            Some(waits_for) if waits_for.code == constants::profile::REMOVAL_WAITS_FOR_WORK => {
                format!(
                    "Removed profile {id} from vapor.json. Its last work is not over; the daemon \
                     then deletes its sync state and its sign-in.\n"
                )
            }
            Some(waits_for) => format!(
                "Removed profile {id} from vapor.json, but something of it is still here: {}. \
                 Vapor tries again at the next start of the daemon, and when you run \
                 `vapor profiles remove {id}` again.\n",
                waits_for.message
            ),
        };
        if self.ends_an_earlier_one {
            out.push_str(&format!(
                "An earlier removal of {id} was not over; it ends with this one.\n"
            ));
        }
        out.push_str(&match (&self.local_root, &self.cloud_root) {
            (Some(local), Some(cloud)) => format!("The files stay: {local} and {cloud}.\n"),
            (Some(folder), None) | (None, Some(folder)) => format!("The files stay: {folder}.\n"),
            (None, None) => "The files on both sides stay.\n".to_string(),
        });
        for folder in &self.trash {
            out.push_str(&format!(
                "Files that Vapor removed for this profile are still in {}. {}\n",
                folder.path.display(),
                if folder.location == Location::Device && folder.path.starts_with(trash_at_home) {
                    "While the trash is on, Vapor deletes each one when its retention time ends; \
                     copy out what you still need."
                } else {
                    "They stay there until you delete them. While another profile uses that disk, \
                     Vapor can delete each one when its retention time ends."
                }
            ));
        }
        for place in &self.unread_trash {
            out.push_str(&format!(
                "The trash of this profile at {} could not be read ({}). Files that Vapor removed \
                 can still be there.\n",
                place.path.display(),
                place.reason
            ));
        }
        out
    }
}

/// The question `remove` asks on a terminal. An earlier removal of the
/// same id can be open while `vapor.json` names the id again, for
/// another profile: the one that goes now.
fn remove_question(profile: &ProfileRow, ends_an_earlier_one: bool) -> String {
    if profile.problem.as_deref() == Some(LEFT_THE_CONFIGURATION) {
        return format!(
            "Profile {} is not in vapor.json any more. Remove what Vapor still keeps about it \
             (its sync state and its sign-in)? No file is touched.",
            profile.id
        );
    }
    let mut question = format!(
        "Remove profile {}? Vapor stops syncing {} with {}. The files on both sides stay.",
        profile.id,
        profile.local_root.as_deref().unwrap_or("its local folder"),
        profile.cloud_root.as_deref().unwrap_or("its cloud folder"),
    );
    if ends_an_earlier_one {
        question.push_str(" An earlier removal of this id is not over; this command ends it too.");
    }
    question
}

/// What a row says about a profile that `vapor.json` no longer names
/// while its sync state is still on disk.
const LEFT_THE_CONFIGURATION: &str = "not in vapor.json; only its sync state is left";

/// The profile `profile_id` when `vapor.json` no longer names it and
/// its state is still on disk: what a hand edit of the file leaves.
fn leftover_profile(storage: &ProfileStorage, profile_id: &str) -> Option<ProfileRow> {
    let database =
        vapor_shared::runtime_paths::profile_database_path_in(&storage.state, profile_id);
    let state_is_there = if profile_id == constants::profile::DEFAULT_PROFILE_ID {
        database.exists()
    } else {
        database.parent().is_some_and(Path::exists)
    };
    state_is_there.then(|| left_the_configuration(profile_id))
}

/// The row of a profile that `vapor.json` no longer names.
fn left_the_configuration(profile_id: &str) -> ProfileRow {
    ProfileRow {
        id: profile_id.to_string(),
        name: profile_id.to_string(),
        provider: String::new(),
        local_root: None,
        cloud_root: None,
        sync_mode: String::new(),
        enabled: false,
        resource_limits: None,
        idle_boost: None,
        problem: Some(LEFT_THE_CONFIGURATION.to_string()),
        picture: None,
    }
}

/// The profile `profile_id` as a removal finds it, in this order: in
/// `vapor.json`, in the order of a removal that is not over, and in the
/// state that a hand edit of the file left.
fn removable_profile(
    config: &VaporConfig,
    storage: &ProfileStorage,
    profile_id: &str,
) -> Option<ProfileRow> {
    if !is_valid_profile_id(profile_id) {
        return None;
    }
    vapor_daemon::profiles::resolve_profiles(config)
        .iter()
        .find(|profile| profile.id == profile_id)
        .map(|profile| row(profile, config))
        // An entry whose id no profile can have is in the file too.
        .or_else(|| {
            written_entry(config, profile_id)
                .map(|entry| row(&resolve_entry(config, entry), config))
        })
        .or_else(|| {
            let order = profile_removal::read_order(&storage.state, profile_id)?;
            Some(ProfileRow {
                name: order.name.unwrap_or_else(|| profile_id.to_string()),
                provider: order.provider.unwrap_or_default(),
                local_root: order.local_root,
                cloud_root: order.cloud_root,
                ..left_the_configuration(profile_id)
            })
        })
        .or_else(|| leftover_profile(storage, profile_id))
}

/// What a removal needs from the host. A test gives its own.
pub struct RemovalHost<'a> {
    /// Asks the person the question whether the profile goes.
    pub confirm: &'a mut dyn FnMut(&str) -> io::Result<bool>,
    /// Takes the lock that a daemon holds for its whole life, so that
    /// none starts during the removal.
    pub keep_the_daemon_out: &'a dyn Fn() -> Result<SingletonLock, SingletonLockError>,
    pub open_secrets: Arc<OpenSecrets>,
    pub now: &'a dyn Fn() -> Instant,
    pub wait: &'a mut dyn FnMut(Duration),
}

/// `vapor profiles remove`: takes the profile out of `vapor.json`, and
/// has its sync state and its sign-in deleted: by the daemon when one
/// runs, and else here. No file of the user is touched and no trash.
///
/// A profile that `vapor.json` no longer names, with its state still on
/// disk or its removal not over, is removed the same way: there is
/// nothing to take out of the file.
pub fn remove(
    config_path: &Path,
    storage: &ProfileStorage,
    profile_id: &str,
    host: RemovalHost<'_>,
) -> Result<RemoveOutcome, ProfilesError> {
    let (config, profile) = find_removable(config_path, storage, profile_id)?;
    let ends_an_earlier_one = profile_removal::is_in_the_configuration(&config, &profile.id)
        && profile_removal::read_order(&storage.state, &profile.id)
            .is_some_and(|order| order.committed);
    if !(host.confirm)(&remove_question(&profile, ends_an_earlier_one))? {
        return Err(ProfilesError::Declined);
    }
    let began = (host.now)();
    // Only `vapor.json` and the state name these folders.
    let TrashOfProfile { folders, unread } = super::trash::of_profile(
        config_path,
        &config,
        storage,
        &profile,
        Duration::from_secs(constants::profile::REMOVAL_DISK_WAIT_SECONDS),
    );
    order_the_removal(config_path, storage, &profile).map_err(|error| match error {
        ProfilesError::Io(error) => ProfilesError::RemovalNotWritten(error.to_string()),
        error => error,
    })?;
    let waits_for = end_the_removal(storage, profile_id, host, began);
    Ok(RemoveOutcome {
        removed: profile.id,
        name: profile.name,
        local_root: profile.local_root,
        cloud_root: profile.cloud_root,
        ending: waits_for.is_some(),
        waits_for,
        trash: folders,
        unread_trash: unread,
        ends_an_earlier_one,
    })
}

fn find_removable(
    config_path: &Path,
    storage: &ProfileStorage,
    profile_id: &str,
) -> Result<(VaporConfig, ProfileRow), ProfilesError> {
    // With a file that cannot name profiles, "the profile is not in
    // vapor.json" is not known, and its state must not go as a leftover.
    let load = vapor_shared::config::load_from(config_path);
    let problems = super::refusal::configuration_problems(&load);
    if !problems.is_empty() {
        return Err(ProfilesError::UnreadableConfig(problems.join("; ")));
    }
    match removable_profile(&load.config, storage, profile_id) {
        Some(profile) => Ok((load.config, profile)),
        None => Err(ProfilesError::UnknownProfile {
            requested: profile_id.to_string(),
            known: vapor_daemon::profiles::resolve_profiles(&load.config)
                .into_iter()
                .map(|profile| profile.id)
                .collect(),
        }),
    }
}

/// Writes the order for the removal of `profile`, then takes the profile
/// out of `vapor.json`. The second write is the commit, and the order
/// then says so. One lock covers all of it, so a daemon that finds the
/// order meanwhile waits for it.
fn order_the_removal(
    config_path: &Path,
    storage: &ProfileStorage,
    profile: &ProfileRow,
) -> Result<(), ProfilesError> {
    vapor_shared::runtime_paths::with_config_lock(config_path, || {
        let (config, now) = find_removable(config_path, storage, &profile.id)?;
        if now != *profile {
            // The answer was about another profile than the file gives now.
            return Err(ProfilesError::RemovalNotWritten(
                "vapor.json changed while the question was open".to_string(),
            ));
        }
        let is_in_the_file = profile_removal::is_in_the_configuration(&config, &profile.id);
        // An earlier removal of the id that is not over still stands.
        let earlier = profile_removal::read_order(&storage.state, &profile.id)
            .filter(|order| order.committed);
        let mut order = RemovalOrder {
            profile_id: profile.id.clone(),
            provider: Some(profile.provider.clone()).filter(|provider| !provider.is_empty()),
            name: Some(profile.name.clone()),
            local_root: profile.local_root.clone(),
            cloud_root: profile.cloud_root.clone(),
            committed: earlier.is_some() || !is_in_the_file,
            waits_for: None,
        };
        profile_removal::write_order(&storage.state, &order)?;
        if !is_in_the_file {
            return Ok(());
        }
        let written = read_document(config_path).and_then(|mut document| {
            take_profile_out(&mut document, &profile.id);
            Ok(vapor_shared::runtime_paths::write_config_document(
                config_path,
                &Value::Object(document),
            )?)
        });
        match &written {
            // Who takes the order up writes this too, so a failure here
            // changes nothing while the file does not name the id again.
            Ok(()) => {
                order.committed = true;
                let _ = profile_removal::write_order(&storage.state, &order);
            }
            // The profile stays in the file, so the order must not name
            // it: the earlier one comes back. With no earlier one, an
            // order that is not committed and whose profile is in the
            // file orders nothing, so one that stays here does no harm.
            Err(_) => {
                let _ = match &earlier {
                    Some(earlier) => profile_removal::write_order(&storage.state, earlier),
                    None => profile_removal::delete_order(&storage.state, &profile.id),
                };
            }
        }
        written
    })
}

fn take_profile_out(document: &mut Map<String, Value>, profile_id: &str) {
    use constants::config as keys;
    let entries = match document.get(keys::KEY_PROFILES) {
        Some(Value::Array(list)) => list.clone(),
        _ => Vec::new(),
    };
    if entries.is_empty() {
        // The implicit profile: its two roots are what make it one.
        document.remove(keys::KEY_LOCAL_ROOT);
        document.remove(keys::KEY_CLOUD_ROOT);
        document.remove(keys::KEY_SYNC_MODE);
        return;
    }
    let kept: Vec<Value> = entries
        .into_iter()
        .filter(|entry| {
            entry[constants::profile::KEY_ID].as_str().map(str::trim) != Some(profile_id)
        })
        .collect();
    if kept.is_empty() {
        document.remove(keys::KEY_PROFILES);
        // With no list, these two would make a profile that nobody
        // asked for.
        document.remove(keys::KEY_LOCAL_ROOT);
        document.remove(keys::KEY_CLOUD_ROOT);
    } else {
        document.insert(keys::KEY_PROFILES.to_string(), Value::Array(kept));
    }
}

/// Waits until the daemon carried the order out, or carries it out here
/// when no daemon runs. Returns what the removal still waits for when it
/// is not over. The command `began` before its look at the trash, and
/// every limit counts from there.
///
/// A daemon that dies meanwhile leaves the order behind. Its service
/// starts the next one at once, so the lock is asked for once a second
/// and not at each look.
fn end_the_removal(
    storage: &ProfileStorage,
    profile_id: &str,
    host: RemovalHost<'_>,
    began: Instant,
) -> Option<WaitsFor> {
    let mut asks_for_the_lock_at = began;
    loop {
        let now = (host.now)();
        let mut lock = None;
        if now >= asks_for_the_lock_at {
            asks_for_the_lock_at = now + Duration::from_secs(1);
            match (host.keep_the_daemon_out)() {
                Ok(taken) => lock = Some(taken),
                Err(SingletonLockError::AlreadyRunning(_)) => {}
                Err(error) => return Some(WaitsFor::state(&error)),
            }
        }
        // Read with the lock held: a daemon that just ended can have
        // carried it out.
        let order = profile_removal::read_order(&storage.state, profile_id)?;
        if let Some(waits_for) = order.waits_for {
            return Some(waits_for);
        }
        let elapsed = now.saturating_duration_since(began);
        if let Some(lock) = lock {
            let left = Duration::from_secs(constants::profile::REMOVAL_ANSWER_SECONDS)
                .saturating_sub(elapsed);
            return carry_out_here(&storage.state, order, host.open_secrets, lock, left);
        }
        if elapsed >= Duration::from_secs(constants::profile::REMOVAL_WAIT_SECONDS) {
            return Some(WaitsFor::work());
        }
        (host.wait)(Duration::from_millis(
            constants::profile::REMOVAL_LOOK_MILLIS,
        ));
    }
}

/// Carries `order` out on a thread that holds the lock of the daemon: a
/// disk or a secret store can take longer than `limit`. Such a thread
/// ends with the command, and the order stays for the next daemon.
fn carry_out_here(
    state_directory: &Path,
    order: RemovalOrder,
    open_secrets: Arc<OpenSecrets>,
    lock: SingletonLock,
    limit: Duration,
) -> Option<WaitsFor> {
    // A pause of it that stays would hold a later profile with its id.
    if let Err(error) = vapor_daemon::kept_pause::forget(state_directory, &order.profile_id) {
        return Some(WaitsFor::state(&error));
    }
    let (done, ended) = mpsc::channel();
    let profile_id = order.profile_id.clone();
    let state = state_directory.to_path_buf();
    let worker = std::thread::Builder::new()
        .name("vapor-profile-removal".to_string())
        .spawn(move || {
            let outcome = profile_removal::carry_out(&state, &order, &*open_secrets);
            drop(lock);
            let _ = done.send(outcome);
        });
    if let Err(error) = worker {
        return Some(WaitsFor::state(&error));
    }
    match ended.recv_timeout(limit) {
        Ok(outcome) => outcome.err().map(|failed| failed.waits_for),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Some(WaitsFor::longer(state_directory, &profile_id))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Some(WaitsFor::state(&"the removal stopped with a fault"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use vapor_daemon::cloud_look::{CloudAnswer, CloudLook, CloudRefusal, CloudRequest};

    /// The id of the first profile.
    const FIRST: &str = constants::profile::DEFAULT_PROFILE_ID;

    fn config_path(temp: &TempDir) -> PathBuf {
        temp.path().join("vapor.json")
    }

    fn storage(temp: &TempDir) -> ProfileStorage {
        ProfileStorage {
            state: temp.path().join("state"),
            trash: temp.path().join("trash"),
        }
    }

    /// [`super::list`] for the install of `path`.
    fn list(path: &Path) -> ProfilesListReport {
        let install = path.parent().expect("a folder");
        super::list(
            path,
            &ProfileStorage {
                state: install.join("state"),
                trash: install.join("trash"),
            },
        )
    }

    /// An install whose profiles are removed, with a secret store of its
    /// own.
    struct Removing {
        temp: TempDir,
        secrets: Arc<vapor_platform::InMemorySecretStore>,
        /// The questions that were asked.
        asked: std::cell::RefCell<Vec<String>>,
        answer: std::cell::Cell<bool>,
    }

    impl Removing {
        fn new() -> Self {
            Self {
                temp: TempDir::new().expect("temp"),
                secrets: Arc::new(vapor_platform::InMemorySecretStore::new()),
                asked: std::cell::RefCell::default(),
                answer: std::cell::Cell::new(true),
            }
        }

        fn path(&self) -> PathBuf {
            config_path(&self.temp)
        }

        fn state(&self) -> PathBuf {
            storage(&self.temp).state
        }

        /// The lock that a daemon holds for its whole life.
        fn daemon_lock(&self) -> Result<SingletonLock, SingletonLockError> {
            SingletonLock::acquire(self.temp.path().join("vapord.lock"))
        }

        fn sign_in(&self, profile: &str) {
            use vapor_platform::SecretStore as _;
            self.secrets
                .set(
                    &vapor_daemon::profiles::secret_key(profile, "gdrive", "token"),
                    "ya29.test",
                )
                .expect("sign in");
        }

        /// The profiles that are signed in.
        fn signed_in(&self) -> Vec<String> {
            use vapor_platform::SecretStore as _;
            self.secrets.list().expect("names")
        }

        fn write_state(&self, profile: &str) -> PathBuf {
            let state = self.state().join("profiles").join(profile);
            std::fs::create_dir_all(&state).expect("state");
            std::fs::write(state.join("vapor.sqlite"), b"state").expect("state");
            state
        }

        /// Removes `profile` with no daemon.
        fn remove(&self, profile: &str) -> Result<RemoveOutcome, ProfilesError> {
            self.remove_while(profile, &mut |_| {
                panic!("no daemon runs, so nothing is waited for")
            })
        }

        /// Removes `profile`; `wait` stands for the time between two
        /// looks.
        fn remove_while(
            &self,
            profile: &str,
            wait: &mut dyn FnMut(Duration),
        ) -> Result<RemoveOutcome, ProfilesError> {
            let secrets = self.secrets.clone();
            let began = Instant::now();
            let waited = std::cell::Cell::new(Duration::ZERO);
            remove(
                &self.path(),
                &storage(&self.temp),
                profile,
                RemovalHost {
                    confirm: &mut |question| {
                        self.asked.borrow_mut().push(question.to_string());
                        Ok(self.answer.get())
                    },
                    keep_the_daemon_out: &|| self.daemon_lock(),
                    open_secrets: Arc::new(move || {
                        Ok(secrets.clone() as Arc<dyn vapor_platform::SecretStore>)
                    }),
                    now: &|| began + waited.get(),
                    wait: &mut |time| {
                        waited.set(waited.get() + time);
                        wait(time);
                    },
                },
            )
        }
    }

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_750_000_000)
    }

    /// A terminal that needs no look into an account.
    fn at_the_terminal(prompter: &mut dyn Prompter) -> Asks<'_> {
        Asks {
            prompter: Some(prompter),
            ..with_no_terminal()
        }
    }

    fn with_no_terminal<'a>() -> Asks<'a> {
        Asks {
            prompter: None,
            look: Box::leak(Box::new(|_: &CloudRequest| {
                panic!("the folder is on this device")
            })),
        }
    }

    /// Makes the folder at `path`, with a file that syncs in it.
    fn write_into(path: Option<&str>) {
        let folder = Path::new(path.expect("a path"));
        std::fs::create_dir_all(folder).expect("folder");
        std::fs::write(folder.join("mine.txt"), b"mine").expect("file");
    }

    /// A request for a filesystem profile under `temp`.
    fn request(temp: &TempDir, name: &str) -> AddRequest {
        AddRequest {
            local: Some(
                temp.path()
                    .join(format!("{name}-local"))
                    .display()
                    .to_string(),
            ),
            cloud: Some(
                temp.path()
                    .join(format!("{name}-cloud"))
                    .display()
                    .to_string(),
            ),
            ..AddRequest::default()
        }
    }

    struct Scripted {
        answers: Vec<&'static str>,
        asked: Vec<String>,
    }

    impl Scripted {
        fn new(answers: &[&'static str]) -> Self {
            Self {
                answers: answers.to_vec(),
                asked: Vec::new(),
            }
        }
    }

    impl Prompter for Scripted {
        fn show(&mut self, _: &str) {}

        fn ask(&mut self, question: &str, default: &str) -> io::Result<String> {
            self.asked.push(question.to_string());
            let answer = self.answers.remove(0);
            Ok(if answer.is_empty() {
                default.to_string()
            } else {
                answer.to_string()
            })
        }

        fn confirm(&mut self, question: &str) -> io::Result<bool> {
            self.asked.push(question.to_string());
            Ok(self.answers.remove(0) == "y")
        }
    }

    #[test]
    fn a_fresh_install_lists_no_profile_and_names_the_command() {
        let temp = TempDir::new().expect("temp");
        let report = list(&config_path(&temp));
        assert!(report.profiles.is_empty());
        assert!(report.problems.is_empty());
        assert!(report.render_text().contains("vapor init"));
    }

    /// A picture that is left of an earlier account stands for no profile.
    #[test]
    fn the_list_has_the_picture_of_an_account_that_the_profile_can_have() {
        let temp = TempDir::new().expect("temp");
        let entries = [("work", "gdrive"), ("home", "filesystem")]
            .map(|(id, provider)| serde_json::json!({ "id": id, "provider": provider }));
        let file = serde_json::json!({ "profiles": entries }).to_string();
        std::fs::write(config_path(&temp), file).expect("vapor.json");
        for id in ["work", "home"] {
            let state = storage(&temp).state;
            let mark = account_picture::begin_a_look(&state, id).expect("a mark");
            account_picture::keep(&state, id, &mark, b"\xff\xd8\xff").expect("keep");
        }
        let rows = list(&config_path(&temp)).profiles;
        assert!(rows[0].picture.as_ref().is_some_and(|file| file.is_file()));
        assert_eq!(rows[1].picture, None);
        let shown = serde_json::to_value(&rows).expect("json");
        assert!(shown[0]["picture"].is_string() && shown[1].get("picture").is_none());
    }

    #[test]
    fn the_first_add_writes_the_top_level_scope() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let outcome = add(
            &path,
            &storage(&temp),
            &request(&temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("add");
        assert_eq!(outcome.profile.id, FIRST);
        assert_eq!(outcome.sign_in, None);
        assert_eq!(outcome.one_way, None);

        let document: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(document["provider"], "filesystem");
        assert_eq!(document["syncMode"], "two-way");
        assert!(
            document["localRoot"]
                .as_str()
                .expect("root")
                .ends_with("home-local")
        );
        assert!(document.get("profiles").is_none());

        let listed = list(&path);
        assert_eq!(listed.profiles.len(), 1);
        assert_eq!(listed.profiles[0].problem, None);
        assert!(
            !temp.path().join("home-local").exists(),
            "adding a profile creates no folder; the daemon adopts the roots"
        );
    }

    #[test]
    fn the_first_add_keeps_the_name_it_is_given() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let first = AddRequest {
            name: Some("Work files".to_string()),
            ..request(&temp, "home")
        };
        let outcome = add(&path, &storage(&temp), &first, with_no_terminal(), now()).expect("add");
        assert_eq!(outcome.profile.id, FIRST);
        assert_eq!(outcome.profile.name, "Work files");

        let listed = list(&path);
        assert_eq!(listed.profiles.len(), 1, "{listed:?}");
        assert_eq!(
            listed.profiles[0], outcome.profile,
            "the daemon reads the profile that add reported"
        );
    }

    #[test]
    fn add_refuses_a_name_of_two_lines_as_rename_does() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let named = |name: &str| AddRequest {
            name: Some(name.to_string()),
            ..request(&temp, "home")
        };
        let refused = add(
            &path,
            &storage(&temp),
            &named("Work\nfiles"),
            with_no_terminal(),
            now(),
        )
        .expect_err("refused");
        assert!(refused.to_string().contains("on one line"), "{refused}");
        assert!(!path.exists(), "a refused profile writes nothing");

        let added = add(
            &path,
            &storage(&temp),
            &named("  Work "),
            with_no_terminal(),
            now(),
        )
        .expect("add");
        assert_eq!(added.profile.name, "Work");
    }

    #[test]
    fn a_second_profile_keeps_the_first_one() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(
            &path,
            &storage(&temp),
            &request(&temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("first");
        let needs_id = add(
            &path,
            &storage(&temp),
            &request(&temp, "work"),
            with_no_terminal(),
            now(),
        )
        .expect_err("no id");
        assert!(needs_id.to_string().contains("--id"), "{needs_id}");

        let second = AddRequest {
            id: Some("work".to_string()),
            name: Some("Work files".to_string()),
            ..request(&temp, "work")
        };
        let outcome =
            add(&path, &storage(&temp), &second, with_no_terminal(), now()).expect("second");
        assert_eq!(outcome.profile.name, "Work files");

        let listed = list(&path);
        let ids: Vec<&str> = listed.profiles.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec![FIRST, "work"], "the first profile stays");
        assert!(
            listed.profiles.iter().all(|p| p.problem.is_none()),
            "{listed:?}"
        );
        assert!(
            listed.profiles[0]
                .local_root
                .as_deref()
                .is_some_and(|root| root.ends_with("home-local"))
        );
        let document: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        for key in ["localRoot", "cloudRoot", "provider", "syncMode"] {
            assert!(
                document.get(key).is_none(),
                "{key} moved into the entry of the first profile: {document}"
            );
        }
        assert_eq!(document["profiles"][0]["provider"], "filesystem");
        assert_eq!(document["profiles"][0]["syncMode"], "two-way");
    }

    /// The command that moves the first profile into the list takes its
    /// provider and its mode with it: the entry is the one place that
    /// holds them, the profile stays as it was, and `vapor config get`
    /// says that no profile uses the value it prints.
    #[test]
    fn the_move_into_the_list_takes_the_provider_and_the_mode_out_of_the_top_level() {
        let moves: [fn(&Path, &TempDir); 4] = [
            |path, _| {
                change(path, FIRST, &Change::Disable).expect("disable");
            },
            |path, _| {
                change(path, FIRST, &Change::Rename("Home".to_string())).expect("rename");
            },
            |path, _| {
                let limits = Settings {
                    limits: vec![(LimitField::CpuPercent, "5".to_string())],
                    ..Settings::default()
                };
                change(path, FIRST, &Change::Set(limits)).expect("set");
            },
            |path, temp| {
                let second = AddRequest {
                    id: Some("work".to_string()),
                    ..request(temp, "work")
                };
                add(path, &storage(temp), &second, with_no_terminal(), now()).expect("second add");
            },
        ];
        let cases = [constants::provider::FILESYSTEM, constants::provider::GDRIVE]
            .into_iter()
            .flat_map(|provider| {
                moves
                    .into_iter()
                    .enumerate()
                    .map(move |each| (provider, each))
            });
        for (provider, (index, move_into_the_list)) in cases {
            let temp = TempDir::new().expect("temp");
            let path = config_path(&temp);
            let first = AddRequest {
                provider: Some(provider.to_string()),
                mode: Some("push-only".to_string()),
                ..request(&temp, "home")
            };
            add(&path, &storage(&temp), &first, with_no_terminal(), now()).expect("first");
            let before = vapor_daemon::profiles::resolve_profiles(
                &vapor_shared::config::load_from(&path).config,
            );

            move_into_the_list(&path, &temp);

            let document = document(&path);
            for key in ["localRoot", "cloudRoot", "provider", "syncMode"] {
                assert!(
                    document.get(key).is_none(),
                    "move {index}: {key} left the top level: {document}"
                );
            }
            let entry = &document["profiles"][0];
            assert_eq!(entry["provider"], provider, "move {index}");
            assert_eq!(entry["syncMode"], "push-only", "move {index}");
            let after = vapor_daemon::profiles::resolve_profiles(
                &vapor_shared::config::load_from(&path).config,
            );
            assert_eq!(
                (&after[0].provider_kind, &after[0].scope),
                (&before[0].provider_kind, &before[0].scope),
                "move {index}: the profile syncs what it synced"
            );
            assert_eq!(
                crate::commands::config::get(&path, "syncMode").expect("get"),
                Some("two-way".to_string()),
                "move {index}: the value of a profile that sets none"
            );
            let note = crate::commands::config::get_hint(&path, "syncMode").expect("a note");
            assert!(
                note.contains("no profile uses this value"),
                "move {index}: {note}"
            );
        }
    }

    /// A value at the top level that a user wrote next to a list is the
    /// default of an entry that sets none, and `add` leaves it. The
    /// entry that `add` writes sets the provider it is given, or the
    /// compiled default, as it does for the mode.
    #[test]
    fn a_top_level_value_written_by_hand_stays_and_add_takes_the_compiled_default() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let home = request(&temp, "home");
        std::fs::write(
            &path,
            serde_json::json!({
                "provider": "gdrive",
                "syncMode": "pull-only",
                "profiles": [{
                    "id": "home",
                    "provider": "filesystem",
                    "localRoot": home.local,
                    "cloudRoot": home.cloud,
                }],
            })
            .to_string(),
        )
        .expect("seed");
        let second = AddRequest {
            id: Some("work".to_string()),
            ..request(&temp, "work")
        };
        let outcome = add(&path, &storage(&temp), &second, with_no_terminal(), now()).expect("add");
        assert_eq!(outcome.profile.provider, "filesystem");
        assert_eq!(outcome.profile.sync_mode, "two-way");

        let document = document(&path);
        assert_eq!(document["provider"], "gdrive", "{document}");
        assert_eq!(document["syncMode"], "pull-only", "{document}");
        let listed = list(&path);
        assert_eq!(
            listed.profiles[0].sync_mode, "pull-only",
            "the entry that sets no mode takes the one at the top level"
        );
    }

    #[test]
    fn add_refuses_what_the_daemon_would_refuse() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let base = request(&temp, "home");
        let cases = [
            (
                AddRequest {
                    provider: Some("dropbox".to_string()),
                    ..base.clone()
                },
                "unknown provider 'dropbox'",
            ),
            (
                AddRequest {
                    mode: Some("mirror".to_string()),
                    ..base.clone()
                },
                "unknown syncMode \"mirror\"",
            ),
            (
                AddRequest {
                    id: Some("Not A Slug".to_string()),
                    ..base.clone()
                },
                "is not a profile id",
            ),
            (
                AddRequest {
                    id: Some(constants::timeline::INSTALL_PROFILE_ID.to_string()),
                    ..base.clone()
                },
                "'daemon' is the id of the events of Vapor itself",
            ),
            (
                AddRequest {
                    cloud: Some(format!("{}/inside", base.local.clone().unwrap())),
                    ..base.clone()
                },
                "invalid sync directories",
            ),
        ];
        for (request, expected) in cases {
            let error = add(&path, &storage(&temp), &request, with_no_terminal(), now())
                .expect_err(expected);
            assert!(error.to_string().contains(expected), "{error}");
        }
        assert!(!path.exists(), "a refused add writes nothing");
    }

    #[test]
    fn add_refuses_a_local_folder_inside_the_folder_of_another_profile() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let first = request(&temp, "home");
        add(&path, &storage(&temp), &first, with_no_terminal(), now()).expect("first");
        let before = std::fs::read_to_string(&path).expect("read");

        let nested = AddRequest {
            id: Some("work".to_string()),
            local: Some(format!("{}/work", first.local.clone().unwrap())),
            ..request(&temp, "work")
        };
        let error = add(&path, &storage(&temp), &nested, with_no_terminal(), now())
            .expect_err("a folder inside another profile's folder");
        assert!(error.to_string().contains("overlaps"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            before,
            "a refused add writes nothing"
        );

        // The same folder as a pull-only mirror of another cloud would
        // remove the files of the first profile.
        let mirror = AddRequest {
            id: Some("mirror".to_string()),
            local: first.local.clone(),
            mode: Some("pull-only".to_string()),
            ..request(&temp, "mirror")
        };
        let error = add(&path, &storage(&temp), &mirror, with_no_terminal(), now())
            .expect_err("a pull-only profile on a shared folder");
        assert!(error.to_string().contains("`pull-only`"), "{error}");

        // The same folder for a cloud folder inside the first one would
        // copy each file without end.
        let inside = AddRequest {
            id: Some("inside".to_string()),
            local: first.local.clone(),
            cloud: Some(format!("{}/sub", first.cloud.clone().unwrap())),
            ..request(&temp, "inside")
        };
        let error = add(&path, &storage(&temp), &inside, with_no_terminal(), now())
            .expect_err("a cloud folder inside the other cloud folder");
        assert!(
            error.to_string().contains("cloud folders overlap"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            before,
            "a refused add writes nothing"
        );

        // The same folder for a second cloud is allowed.
        let shared = AddRequest {
            id: Some("backup".to_string()),
            local: first.local.clone(),
            ..request(&temp, "backup")
        };
        add(&path, &storage(&temp), &shared, with_no_terminal(), now()).expect("the same folder");
    }

    #[test]
    fn a_relative_folder_is_written_as_a_full_path() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let outcome = add(
            &path,
            &storage(&temp),
            &AddRequest {
                local: Some("vapor-test-relative-local".to_string()),
                cloud: Some(temp.path().join("cloud").display().to_string()),
                ..AddRequest::default()
            },
            with_no_terminal(),
            now(),
        )
        .expect("add");
        let written = outcome.profile.local_root.expect("local root");
        assert!(Path::new(&written).is_absolute(), "{written}");
        assert!(written.ends_with("vapor-test-relative-local"), "{written}");
        let listed = list(&path);
        assert_eq!(listed.profiles[0].problem, None, "{listed:?}");

        // A relative root written by hand is a profile that cannot run,
        // and the list says why.
        std::fs::write(
            &path,
            r#"{ "localRoot": "photos", "cloudRoot": "/tmp/vapor-test-cloud" }"#,
        )
        .expect("write");
        let listed = list(&path);
        assert!(
            listed.profiles[0]
                .problem
                .as_deref()
                .is_some_and(|problem| problem.contains("relative path")),
            "{listed:?}"
        );
    }

    #[test]
    fn a_provider_with_an_account_names_the_sign_in_command() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let outcome = add(
            &path,
            &storage(&temp),
            &AddRequest {
                provider: Some("gdrive".to_string()),
                local: Some(temp.path().join("drive").display().to_string()),
                cloud: Some("/Vapor".to_string()),
                ..AddRequest::default()
            },
            with_no_terminal(),
            now(),
        )
        .expect("add");
        assert_eq!(outcome.profile.cloud_root.as_deref(), Some("/Vapor"));
        assert_eq!(
            outcome.sign_in.as_deref(),
            Some(format!("vapor auth login --profile {FIRST}").as_str())
        );
    }

    #[test]
    fn with_no_terminal_both_folders_have_to_be_given() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let both = request(&temp, "home");
        for incomplete in [
            AddRequest::default(),
            AddRequest {
                cloud: None,
                ..both.clone()
            },
            AddRequest {
                local: None,
                ..both.clone()
            },
            AddRequest {
                local: Some("  ".to_string()),
                ..both.clone()
            },
        ] {
            let refused = add(
                &path,
                &storage(&temp),
                &incomplete,
                with_no_terminal(),
                now(),
            )
            .expect_err("a suggestion that nobody saw is no choice");
            assert!(
                refused
                    .to_string()
                    .contains("--local <path> --cloud <path>"),
                "{refused}"
            );
            assert!(!path.exists(), "nothing is written");
        }
        add(&path, &storage(&temp), &both, with_no_terminal(), now()).expect("both folders given");
    }

    /// A file that cannot take a profile is refused before anything is
    /// asked or looked up, and each cloud folder is looked at once.
    #[test]
    fn add_reads_the_file_first_and_looks_at_a_cloud_folder_once() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let looked = std::cell::Cell::new(0);
        let mut ask = |request: &CloudRequest| match &request.look {
            CloudLook::Folder { path, .. } => {
                looked.set(looked.get() + 1);
                CloudAnswer::Folder {
                    path: path.clone(),
                    state: vapor_providers::folders::FolderState::New,
                }
            }
            _ => CloudAnswer::Refused(CloudRefusal::new("unreachable", "no list")),
        };
        let given = AddRequest {
            provider: Some("gdrive".to_string()),
            local: Some(temp.path().join("home").display().to_string()),
            cloud: Some("/Photos".to_string()),
            ..AddRequest::default()
        };

        std::fs::write(&path, r#"{ "profiles": [ { "id": "work", "#).expect("write");
        let refused = check_add(&path, given.clone(), Spelling::Typed, &[], None, &mut ask)
            .expect_err("the file cannot take a profile");
        assert!(
            matches!(refused, ProfilesError::UnreadableConfig(_)),
            "{refused}"
        );
        let mut prompter = Scripted::new(&[]);
        let browsed = AddRequest {
            cloud: None,
            ..given.clone()
        };
        let refused = check_add(
            &path,
            browsed.clone(),
            Spelling::Exact,
            &[],
            Some(&mut prompter),
            &mut ask,
        )
        .expect_err("the file cannot take a profile");
        assert!(
            matches!(refused, ProfilesError::UnreadableConfig(_)),
            "{refused}"
        );
        assert!(prompter.asked.is_empty(), "{:?}", prompter.asked);
        assert_eq!(looked.get(), 0, "no cloud folder is looked up");

        // An empty file takes the profile.
        std::fs::write(&path, "").expect("write");
        let checked =
            check_add(&path, given.clone(), Spelling::Typed, &[], None, &mut ask).expect("checked");
        assert_eq!(checked.request.cloud.as_deref(), Some("/Photos"));
        assert_eq!(checked.note, None);
        assert_eq!(looked.get(), 1);

        // The browser looked at the folder that it gave.
        let mut prompter = Scripted::new(&["", ""]);
        let checked = check_add(
            &path,
            browsed,
            Spelling::Exact,
            &[],
            Some(&mut prompter),
            &mut ask,
        )
        .expect("checked");
        assert_eq!(checked.request.cloud.as_deref(), Some("/Vapor"));
        assert_eq!(looked.get(), 2, "one look for the folder chosen");

        // A cloud folder that nobody could look at stays as given.
        let mut away =
            |_: &CloudRequest| CloudAnswer::Refused(CloudRefusal::new("unreachable", "no network"));
        let checked =
            check_add(&path, given, Spelling::Typed, &[], None, &mut away).expect("checked");
        assert_eq!(checked.request.cloud.as_deref(), Some("/Photos"));
        assert_eq!(
            checked.note.as_deref(),
            Some("/Photos was not looked up, so it stays as it was given: no network")
        );
    }

    #[test]
    fn with_no_flags_the_setup_asks_and_an_empty_answer_takes_the_suggestion() {
        // A cloud with no folder in it.
        let mut asked_as = Vec::new();
        let mut ask = |request: &CloudRequest| {
            asked_as.push(request.profile_id.clone());
            match &request.look {
                CloudLook::Folder { path, .. } => CloudAnswer::Folder {
                    path: path.clone(),
                    state: vapor_providers::folders::FolderState::New,
                },
                _ => CloudAnswer::Refused(CloudRefusal::new("unreachable", "no list")),
            }
        };
        let temp = TempDir::new().expect("temp");
        let local: &'static str = temp.path().join("Work Files").display().to_string().leak();
        std::fs::create_dir(local).expect("the folder that push-only copies from");
        let none = VaporConfig::default();
        let mut prompter = Scripted::new(&["", local, "", "push-only"]);
        let filled = ask_for_missing(
            AddRequest::default(),
            Spelling::Exact,
            &none,
            &[],
            &mut prompter,
            &mut ask,
        )
        .expect("answers");
        assert_eq!(filled.id, None, "the first profile needs no id");
        assert_eq!(filled.provider.as_deref(), Some("filesystem"));
        assert_eq!(filled.local.as_deref(), Some(local));
        assert_eq!(filled.cloud.as_deref(), Some("~/cloud/Vapor"));
        assert_eq!(filled.mode.as_deref(), Some("push-only"));
        assert_eq!(prompter.asked.len(), 4);

        // A flag that was given is not asked again.
        let given = AddRequest {
            provider: Some("gdrive".to_string()),
            local: Some(local.to_string()),
            ..AddRequest::default()
        };
        let mut prompter = Scripted::new(&["", ""]);
        let filled = ask_for_missing(
            given.clone(),
            Spelling::Exact,
            &none,
            &[],
            &mut prompter,
            &mut ask,
        )
        .expect("answers");
        assert_eq!(
            filled.cloud.as_deref(),
            Some("/Vapor"),
            "the provider's suggestion"
        );
        assert_eq!(prompter.asked.len(), 2);

        // With no profile the new one takes the default id, unless the
        // removal of that id is not over: then the id is asked, with the
        // folder's name as the suggestion.
        let mut prompter = Scripted::new(&["", "", ""]);
        let filled = ask_for_missing(
            given.clone(),
            Spelling::Exact,
            &none,
            &[FIRST.to_string()],
            &mut prompter,
            &mut ask,
        )
        .expect("answers");
        assert_eq!(filled.id.as_deref(), Some("work-files"));
        assert!(prompter.asked[0].contains("Id of the new profile"));
        assert_eq!(prompter.asked.len(), 3);

        // Next to a profile that exists, the new one needs an id, and
        // the folder's name is the suggestion. It is asked before the
        // cloud folder, because the sign-in goes by it.
        let taken = [FIRST.to_string()];
        let existing = VaporConfig {
            local_root: Some(temp.path().join("first").display().to_string()),
            cloud_root: Some(temp.path().join("first-cloud").display().to_string()),
            ..VaporConfig::default()
        };
        let mut prompter = Scripted::new(&["", "", ""]);
        let filled = ask_for_missing(
            given.clone(),
            Spelling::Exact,
            &existing,
            &[],
            &mut prompter,
            &mut ask,
        )
        .expect("answers");
        assert_eq!(filled.id.as_deref(), Some("work-files"));
        assert!(prompter.asked[0].contains("Id of the new profile"));
        assert_eq!(prompter.asked.len(), 3, "the folder was given");
        assert_eq!(suggested_id(&format!("/tmp/{FIRST}"), &taken), "profile-2");
        assert_eq!(suggested_id("/", &taken), "profile-2");
        assert_eq!(suggested_id("/tmp/daemon", &taken), "profile-2");

        // An id that no profile can have, or that one has, is asked
        // again before the cloud folder.
        let mut prompter = Scripted::new(&["Not An Id", FIRST, "", "", ""]);
        let filled = ask_for_missing(
            given.clone(),
            Spelling::Exact,
            &existing,
            &[],
            &mut prompter,
            &mut ask,
        )
        .expect("answers");
        assert_eq!(filled.id.as_deref(), Some("work-files"));
        assert_eq!(prompter.asked.len(), 5);

        // An id whose removal is not over is not the suggestion, and
        // it is asked again when typed: `add` refuses it.
        let removals = ["work-files".to_string()];
        let mut prompter = Scripted::new(&["work-files", "", "", ""]);
        let filled = ask_for_missing(
            given.clone(),
            Spelling::Exact,
            &existing,
            &removals,
            &mut prompter,
            &mut ask,
        )
        .expect("answers");
        assert_eq!(filled.id.as_deref(), Some("profile-3"));
        assert_eq!(prompter.asked.len(), 4);

        // An id that was given is not asked.
        let mut prompter = Scripted::new(&["", ""]);
        let given = AddRequest {
            id: Some("work".to_string()),
            ..given
        };
        let filled = ask_for_missing(
            given,
            Spelling::Exact,
            &existing,
            &[],
            &mut prompter,
            &mut ask,
        )
        .expect("answers");
        assert_eq!(filled.id.as_deref(), Some("work"));
        assert_eq!(prompter.asked.len(), 2);
        assert_eq!(asked_as.first().map(String::as_str), Some(FIRST));
        assert!(asked_as.contains(&"work-files".to_string()));
        assert_eq!(asked_as.last().map(String::as_str), Some("work"));
    }

    /// The question asks for the disk, and the user connects it before the yes. The yes is
    /// for the folder that is there then: the empty one of before asks again when it is
    /// back at the first contact.
    #[cfg(unix)]
    #[test]
    fn a_yes_of_a_setup_is_for_the_folder_that_is_there_after_the_question() {
        struct ConnectsTheDisk {
            local: PathBuf,
            asked: Vec<String>,
        }
        impl Prompter for ConnectsTheDisk {
            fn show(&mut self, _: &str) {}
            fn ask(&mut self, _: &str, default: &str) -> io::Result<String> {
                Ok(default.to_string())
            }
            fn confirm(&mut self, question: &str) -> io::Result<bool> {
                self.asked.push(question.to_string());
                std::fs::rename(&self.local, self.local.with_extension("empty"))?;
                std::fs::create_dir(&self.local)?;
                std::fs::write(self.local.join("mine.txt"), b"mine")?;
                Ok(true)
            }
        }
        let temp = TempDir::new().expect("temp");
        let one_way = AddRequest {
            mode: Some("push-only".to_string()),
            ..request(&temp, "mirror")
        };
        let local = PathBuf::from(one_way.local.clone().expect("a path"));
        std::fs::create_dir_all(&local).expect("folder");
        let mut prompter = ConnectsTheDisk {
            local: local.clone(),
            asked: Vec::new(),
        };
        let (path, storage) = (config_path(&temp), storage(&temp));
        let asks = at_the_terminal(&mut prompter);
        let added = add(&path, &storage, &one_way, asks, now()).expect("add");
        assert_eq!(added.one_way, Some("confirmed"));
        assert!(prompter.asked[0].contains("has nothing to sync."));

        let load = vapor_shared::config::load_from(&path);
        let look = || {
            Mirror::of_the_profile(&load, FIRST)
                .expect("a mirror")
                .look_for_a_yes(&load, with_no_terminal().look)
                .expect("a folder")
        };
        let database = vapor_shared::runtime_paths::profile_database_path_in(&storage.state, FIRST);
        let state_db = vapor_daemon::state_db::DurableStateDb::open(database).expect("state");
        let kept = state_db
            .state(constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY)
            .expect("read")
            .expect("kept")
            .value;
        let connected = look().folder.expect("something tells it");
        assert!(kept.ends_with(&format!("\n{connected}")), "{kept}");
        std::fs::rename(&local, local.with_extension("full")).expect("the disk leaves");
        std::fs::rename(local.with_extension("empty"), &local).expect("the empty folder");
        assert_ne!(look().folder, Some(connected));
    }

    /// A try that wrote no profile, or a profile that somebody took out of
    /// `vapor.json`, leaves its database.
    #[test]
    fn an_old_database_takes_the_new_answer_about_the_first_sync_and_stops_no_profile() {
        use vapor_daemon::state_db::DurableStateDb;
        let temp = TempDir::new().expect("temp dir");
        let (path, storage) = (config_path(&temp), storage(&temp));
        let database = vapor_shared::runtime_paths::profile_database_path_in(&storage.state, FIRST);
        let add_with = |answer| {
            let asked = AddRequest {
                fast_first_sync: answer,
                ..request(&temp, "work")
            };
            let _ = std::fs::remove_file(&path);
            add(&path, &storage, &asked, with_no_terminal(), now()).expect("a profile")
        };
        let is_fast = || {
            let state_db = DurableStateDb::open(&database).expect("state");
            state_db.first_sync_takes_full_speed().expect("read")
        };
        assert_eq!(add_with(Some(false)).note, None);
        assert!(!is_fast());
        add_with(None);
        assert!(is_fast(), "a yes takes the older no away");

        std::fs::write(
            &database,
            b"no database at all, and long enough to be read as one",
        )
        .expect("damage");
        assert_eq!(add_with(None).note, None, "a yes needs no database");
        let note = add_with(Some(false)).note.expect("a note");
        assert!(note.contains("runs at full speed"), "{note}");
    }

    #[test]
    fn the_one_way_question_is_asked_with_the_configuration_lock_released() {
        /// Says yes after it took the configuration lock itself, the
        /// way the app or `vapor config set` would while the question
        /// is open.
        struct TakesTheLock {
            config_path: PathBuf,
            took_it: bool,
        }
        impl Prompter for TakesTheLock {
            fn show(&mut self, _: &str) {}
            fn ask(&mut self, _: &str, default: &str) -> io::Result<String> {
                Ok(default.to_string())
            }
            fn confirm(&mut self, _: &str) -> io::Result<bool> {
                let (sender, receiver) = std::sync::mpsc::channel();
                let config_path = self.config_path.clone();
                std::thread::spawn(move || {
                    let taken = vapor_shared::runtime_paths::with_config_lock(&config_path, || {
                        Ok::<(), io::Error>(())
                    });
                    let _ = sender.send(taken.is_ok());
                });
                self.took_it = receiver
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap_or(false);
                Ok(true)
            }
        }
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let mut prompter = TakesTheLock {
            config_path: path.clone(),
            took_it: false,
        };
        let one_way = AddRequest {
            mode: Some("push-only".to_string()),
            ..request(&temp, "mirror")
        };
        write_into(one_way.local.as_deref());
        let outcome = add(
            &path,
            &storage(&temp),
            &one_way,
            at_the_terminal(&mut prompter),
            now(),
        )
        .expect("add");
        assert!(
            prompter.took_it,
            "another writer of vapor.json does not wait for the answer"
        );
        assert_eq!(outcome.one_way, Some("confirmed"));
    }

    #[test]
    fn a_file_the_daemon_refuses_is_neither_added_to_nor_removed_from() {
        let install = Removing::new();
        let (temp, path) = (&install.temp, install.path());
        let work_state = install.write_state("work");
        let wrong_shape = r#"{ "profiles": { "id": "work", "localRoot": "/tmp/vapor-test-w" } }"#;
        let not_json = r#"{ "profiles": [ { "id": "work", "#;

        for contents in [wrong_shape, not_json] {
            std::fs::write(&path, contents).expect("write");
            let refused = add(
                &path,
                &storage(temp),
                &request(temp, "home"),
                with_no_terminal(),
                now(),
            )
            .expect_err("the file names no profile the daemon would run");
            assert!(
                matches!(refused, ProfilesError::UnreadableConfig(_)),
                "{refused}"
            );
            assert_eq!(
                std::fs::read_to_string(&path).expect("read"),
                contents,
                "the file is the user's to fix"
            );

            // `work` may still be in the file. Its state is not a
            // leftover, and nothing of it goes.
            let refused = install
                .remove("work")
                .expect_err("the file cannot say whether it names the profile");
            assert!(
                matches!(refused, ProfilesError::UnreadableConfig(_)),
                "{refused}"
            );
            assert!(work_state.join("vapor.sqlite").exists());
        }

        // An empty file lost the profiles that it held. `add` repairs
        // it, and then `work` is known to be a leftover.
        std::fs::write(&path, "").expect("write");
        let refused = install.remove("work").expect_err("the file is empty");
        assert!(
            matches!(refused, ProfilesError::UnreadableConfig(_)),
            "{refused}"
        );
        assert!(work_state.join("vapor.sqlite").exists());
        add(
            &path,
            &storage(temp),
            &request(temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("repaired");
        install.remove("work").expect("the leftover goes");
        assert!(!work_state.exists());
    }

    /// The folder that a mirror copies from has nothing to sync. The question says so from
    /// the start, and the yes of a caller that names it is kept for exactly that folder.
    /// The yes of any other caller is kept as one for a folder that nobody read about.
    #[test]
    fn a_setup_says_at_once_that_the_source_has_nothing_to_sync() {
        for mode in ["pull-only", "push-only"] {
            for is_named in [true, false] {
                let temp = TempDir::new().expect("temp");
                let path = config_path(&temp);
                let one_way = AddRequest {
                    mode: Some(mode.to_string()),
                    ..request(&temp, "mirror")
                };
                for folder in [&one_way.local, &one_way.cloud] {
                    std::fs::create_dir_all(folder.as_deref().expect("a path")).expect("folder");
                }
                let added = add(&path, &storage(&temp), &one_way, with_no_terminal(), now());
                let question = added.expect("add").question.expect("the question");
                assert_eq!(question.evidence["asksAgain"], "nothing-syncs");
                assert!(
                    question.question.contains("has nothing to sync."),
                    "{mode}: {}",
                    question.question
                );

                let load = vapor_shared::config::load_from(&path);
                let database = vapor_shared::runtime_paths::profile_database_path_in(
                    &storage(&temp).state,
                    FIRST,
                );
                let mut state_db =
                    vapor_daemon::state_db::DurableStateDb::open(database).expect("state");
                super::super::decisions::resolve_in(
                    &mut state_db,
                    &load,
                    FIRST,
                    question.id,
                    super::super::decisions::Answer {
                        choice: constants::decision::OPTION_ENABLE,
                        mark: is_named.then_some(&question.mark),
                        look: with_no_terminal().look,
                    },
                    now(),
                )
                .expect("the yes");
                let kept = state_db
                    .state(constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY)
                    .expect("read")
                    .expect("kept")
                    .value;
                let after_the_mirror: Vec<&str> = kept.lines().skip(4).collect();
                match is_named {
                    true => assert_eq!(after_the_mirror[0], "nothing-syncs", "{mode}"),
                    false => assert_eq!(
                        after_the_mirror,
                        [vapor_daemon::mirror_source::NOTHING_SYNCED],
                        "{mode}"
                    ),
                }
            }
        }

        // On a terminal the question says it too, and its yes is enough.
        let temp = TempDir::new().expect("temp");
        let one_way = AddRequest {
            mode: Some("push-only".to_string()),
            ..request(&temp, "mirror")
        };
        std::fs::create_dir_all(one_way.local.as_deref().expect("a path")).expect("folder");
        let mut yes = Scripted::new(&["y"]);
        let asks = at_the_terminal(&mut yes);
        let added = add(&config_path(&temp), &storage(&temp), &one_way, asks, now());
        assert_eq!(added.expect("add").one_way, Some("confirmed"));
        assert!(
            yes.asked[0].contains("has nothing to sync.") && yes.asked[0].ends_with("\nReplace"),
            "{:?}",
            yes.asked
        );
    }

    #[test]
    fn a_one_way_profile_asks_on_a_terminal_and_gives_its_question_elsewhere() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let one_way = AddRequest {
            mode: Some("pull-only".to_string()),
            ..request(&temp, "mirror")
        };

        // No terminal: the profile is written, and its question comes
        // with the answer, as `vapor init` gives it, so a surface can
        // show it at once and answer it.
        let outcome =
            add(&path, &storage(&temp), &one_way, with_no_terminal(), now()).expect("add");
        assert_eq!(outcome.one_way, Some("asks"));
        assert!(outcome.render_text().contains("vapor decisions list"));
        let question = outcome.question.as_ref().expect("the question");
        assert_eq!(question.profile_id, FIRST);
        assert_eq!(question.kind, constants::decision::KIND_ONE_WAY_MODE);
        assert_eq!(question.options[0].key, "enable");
        // The daemon finds the same question open, and asks no other.
        let load = vapor_shared::config::load_from(&path);
        let profile = vapor_daemon::profiles::resolve_profiles(&load.config).remove(0);
        let mirror = Mirror::of(&profile).expect("a mirror");
        let again = mirror
            .ask(&load, &storage(&temp), None, with_no_terminal().look, now())
            .expect("ask")
            .expect("still open");
        assert_eq!((again.id, again.mark), (question.id, question.mark.clone()));
        std::fs::remove_file(&path).expect("reset");

        // On a terminal a "no" writes nothing.
        let mut no = Scripted::new(&["n"]);
        let declined = add(
            &path,
            &storage(&temp),
            &one_way,
            at_the_terminal(&mut no),
            now(),
        )
        .expect_err("declined");
        assert!(matches!(declined, ProfilesError::Declined));
        assert!(no.asked[0].contains("Its other files are deleted"));
        assert!(!path.exists());

        // A "yes" for a folder that is not there counts for none: the
        // question stays open, and the outcome gives it.
        let mut yes = Scripted::new(&["y"]);
        let outcome = add(
            &path,
            &storage(&temp),
            &one_way,
            at_the_terminal(&mut yes),
            now(),
        )
        .expect("add");
        assert_eq!(outcome.one_way, Some("asks"));
        assert!(outcome.question.is_some());
        std::fs::remove_file(&path).expect("reset");
        std::fs::remove_dir_all(storage(&temp).state).expect("no state");

        // A "yes" is recorded where the daemon looks, so it does not ask.
        write_into(one_way.cloud.as_deref());
        let mut yes = Scripted::new(&["y"]);
        let outcome = add(
            &path,
            &storage(&temp),
            &one_way,
            at_the_terminal(&mut yes),
            now(),
        )
        .expect("add");
        assert_eq!(outcome.one_way, Some("confirmed"));
        let state_db = vapor_daemon::state_db::DurableStateDb::open(
            vapor_shared::runtime_paths::profile_database_path_in(&storage(&temp).state, FIRST),
        )
        .expect("state");
        // The daemon asks with the canonical form of the folder, which
        // it creates. The confirmation has to be for that path.
        let local = PathBuf::from(one_way.local.as_deref().expect("local"));
        std::fs::create_dir_all(&local).expect("the daemon creates the folder");
        assert!(
            vapor_daemon::one_way::acknowledged(
                &state_db,
                SyncMode::PullOnly,
                &vapor_shared::paths::canonicalize(&local).expect("canonical"),
                constants::provider::FILESYSTEM,
                outcome.profile.cloud_root.as_deref().expect("cloud"),
            )
            .expect("read")
        );
    }

    #[test]
    fn remove_takes_the_profile_out_and_never_touches_the_folders() {
        let install = Removing::new();
        let (temp, path) = (&install.temp, install.path());
        add(
            &path,
            &storage(temp),
            &request(temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("first");
        let work_local = temp.path().join("work-local");
        add(
            &path,
            &storage(temp),
            &AddRequest {
                id: Some("work".to_string()),
                provider: Some("gdrive".to_string()),
                local: Some(work_local.display().to_string()),
                cloud: Some("/Work".to_string()),
                ..AddRequest::default()
            },
            with_no_terminal(),
            now(),
        )
        .expect("second");
        std::fs::create_dir_all(&work_local).expect("folder");
        std::fs::write(work_local.join("keep.txt"), b"mine").expect("file");

        for profile in ["work", FIRST] {
            install.sign_in(profile);
        }
        let work_state = install.write_state("work");
        let work_trash = storage(temp).trash.join("work");
        let discarded = work_local.join("old.txt");
        std::fs::write(&discarded, b"old").expect("file");
        vapor_daemon::trash::LocalTrash::open("work", work_trash.clone())
            .discard(&discarded, "cloud-delete", SystemTime::now(), &|| true)
            .expect("in the trash");

        let unknown = install.remove("play").expect_err("unknown");
        assert!(
            unknown.to_string().contains(&format!("{FIRST}, work")),
            "{unknown}"
        );
        install.answer.set(false);
        assert!(matches!(
            install.remove("work"),
            Err(ProfilesError::Declined)
        ));
        assert_eq!(list(&path).profiles.len(), 2, "a no changes nothing");
        assert!(work_state.exists(), "a no changes nothing");
        assert!(!install.state().join("removals").exists());

        install.answer.set(true);
        let outcome = install.remove("work").expect("remove");
        assert_eq!(outcome.removed, "work");
        assert!(!outcome.ending, "{outcome:?}");
        assert!(work_local.join("keep.txt").exists(), "the files stay");
        assert!(!work_state.exists(), "the sync state goes");
        assert_eq!(
            install.signed_in(),
            [vapor_daemon::profiles::secret_key(FIRST, "gdrive", "token")],
            "the profile's sign-in goes; another profile's stays"
        );
        assert_eq!(
            outcome.trash,
            [TrashFolder {
                location: Location::Device,
                path: work_trash.clone(),
            }],
            "the trash stays and the outcome names it"
        );
        assert!(work_trash.exists());
        let text = outcome.render_text(&storage(temp).trash);
        assert!(text.contains("retention time ends"), "{text}");
        let ids: Vec<String> = list(&path).profiles.into_iter().map(|p| p.id).collect();
        assert_eq!(ids, vec![FIRST]);

        // The first profile syncs with a plain folder now. A sign-in
        // from a provider that it had before goes with it.
        let outcome = install.remove(FIRST).expect("remove the last one");
        assert_eq!(outcome.trash, []);
        assert!(install.signed_in().is_empty());
        let report = list(&path);
        assert!(
            report.profiles.is_empty() && report.problems.is_empty(),
            "{report:?}"
        );
    }

    #[test]
    fn a_profile_that_left_the_file_by_hand_can_still_be_removed() {
        let install = Removing::new();
        let path = install.path();
        add(
            &path,
            &storage(&install.temp),
            &request(&install.temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("first");
        // What a hand edit leaves: state and a sign-in for a profile
        // that the file no longer names.
        let old_state = install.write_state("old");
        install.sign_in("old");
        let before = std::fs::read_to_string(&path).expect("config");

        let outcome = install.remove("old").expect("remove the leftover");
        assert_eq!(outcome.removed, "old");
        assert!(
            install.asked.borrow()[0].contains("not in vapor.json any more"),
            "{:?}",
            install.asked.borrow()
        );
        assert!(!old_state.exists(), "the state goes");
        assert!(install.signed_in().is_empty(), "the sign-in goes");
        assert_eq!(
            std::fs::read_to_string(&path).expect("config"),
            before,
            "the profile that is in the file keeps its configuration"
        );

        // A name with nothing behind it is still unknown.
        let unknown = install.remove("never").expect_err("unknown");
        assert!(matches!(unknown, ProfilesError::UnknownProfile { .. }));
    }

    #[test]
    fn a_profile_whose_id_is_taken_by_vapor_can_still_be_removed() {
        let install = Removing::new();
        let (temp, path) = (&install.temp, install.path());
        for id in ["work", "old"] {
            let request = AddRequest {
                id: Some(id.to_string()),
                ..request(temp, id)
            };
            add(&path, &storage(temp), &request, with_no_terminal(), now()).expect("add");
        }
        // An install from before the id was taken.
        let taken = constants::timeline::INSTALL_PROFILE_ID;
        let mut before = document(&path);
        before["profiles"][1]["id"] = json!(taken);
        std::fs::write(&path, before.to_string()).expect("write");
        let state = install.write_state(taken);

        let outcome = install.remove(taken).expect("remove");
        let asked = install.asked.borrow()[0].clone();
        assert!(
            asked.contains("Vapor stops syncing") && asked.contains("old-local"),
            "{asked}"
        );
        assert_eq!(outcome.removed, taken);
        assert!(!state.exists(), "the state goes");
        let report = list(&path);
        assert!(report.problems.is_empty(), "{report:?}");
        assert_eq!(report.profiles.len(), 1);
        assert_eq!(report.profiles[0].id, "work");
    }

    /// An install with one profile, `work`, that has state and a
    /// sign-in, and a second one.
    fn one_to_remove() -> Removing {
        let install = Removing::new();
        for id in ["work", "home"] {
            let request = AddRequest {
                id: Some(id.to_string()),
                provider: Some("gdrive".to_string()),
                cloud: Some(format!("/{id}")),
                ..request(&install.temp, id)
            };
            add(
                &install.path(),
                &storage(&install.temp),
                &request,
                with_no_terminal(),
                now(),
            )
            .expect("add");
            install.write_state(id);
            install.sign_in(id);
        }
        install
    }

    #[test]
    fn a_daemon_that_runs_carries_the_removal_out_and_the_command_waits_for_it() {
        let install = one_to_remove();
        let daemon = install.daemon_lock().expect("the lock");
        let mut waited = Duration::ZERO;
        let outcome = install
            .remove_while("work", &mut |time| {
                waited += time;
                assert_eq!(list(&install.path()).profiles.len(), 1);
                assert!(install.state().join("profiles/work").exists());
                if waited >= Duration::from_secs(2) {
                    profile_removal::delete_order(&install.state(), "work").expect("the daemon");
                }
            })
            .expect("remove");
        assert!(
            !outcome.ending && outcome.waits_for.is_none(),
            "{outcome:?}"
        );
        assert_eq!(waited, Duration::from_secs(2), "no longer than it takes");
        drop(daemon);
    }

    #[test]
    fn the_command_ends_a_removal_itself_when_the_daemon_dies_meanwhile() {
        let install = one_to_remove();
        // The user paused it: a later profile with this id is another one.
        let pause = install.state().join("pause.json");
        std::fs::write(&pause, r#"{"all": false, "profiles": ["work"]}"#).expect("a pause");
        let mut daemon = Some(install.daemon_lock().expect("the lock"));
        let mut looks = 0;
        let outcome = install
            .remove_while("work", &mut |_| {
                looks += 1;
                if looks == 5 {
                    daemon.take();
                }
            })
            .expect("remove");
        assert!(!outcome.ending, "{outcome:?}");
        assert_eq!(looks, 10, "the lock is asked for once a second");
        assert!(!install.state().join("profiles/work").exists());
        assert!(!pause.exists());
        assert_eq!(install.signed_in().len(), 1);
    }

    #[test]
    fn the_command_answers_after_its_limit_and_the_removal_stays_open() {
        let install = one_to_remove();
        let daemon = install.daemon_lock().expect("the lock");
        let mut waited = Duration::ZERO;
        let outcome = install
            .remove_while("work", &mut |time| waited += time)
            .expect("remove");
        assert_eq!(
            waited,
            Duration::from_secs(constants::profile::REMOVAL_WAIT_SECONDS)
        );
        assert!(outcome.ending);
        assert_eq!(outcome.waits_for, Some(WaitsFor::work()));
        let text = outcome.render_text(Path::new("/trash"));
        assert!(text.contains("Its last work is not over"), "{text}");
        let removals = list(&install.path()).removals;
        assert_eq!(removals.len(), 1);
        assert_eq!(removals[0].id, "work");
        let order = profile_removal::read_order(&install.state(), "work").expect("the order");
        assert!(order.committed, "{order:?}");
        assert!(
            list(&install.path())
                .render_text()
                .contains("work  was removed, and the removal is not over"),
        );

        // Its id is not free yet, for a profile and for `vapor init`.
        let again = AddRequest {
            id: Some("work".to_string()),
            ..request(&install.temp, "again")
        };
        let (path, storage) = (install.path(), storage(&install.temp));
        for refused in [
            add(&path, &storage, &again, with_no_terminal(), now()).map(|_| ()),
            preview(&path, &storage, &again).map(|_| ()),
        ] {
            let refusal = Refusal::from(refused.expect_err("refused"));
            assert_eq!(refusal.code, constants::profile::REFUSED_REMOVAL_OPEN);
        }

        // The daemon that could not end it says why, and that ends the
        // wait of the next command at once.
        let outcome = install
            .remove_while("work", &mut |_| {
                let mut order =
                    profile_removal::read_order(&install.state(), "work").expect("the order");
                order.waits_for = Some(WaitsFor {
                    code: constants::profile::REMOVAL_WAITS_FOR_SIGN_IN.to_string(),
                    message: "the keychain is locked".to_string(),
                });
                profile_removal::write_order(&install.state(), &order).expect("the daemon");
            })
            .expect("remove");
        let text = outcome.render_text(Path::new("/trash"));
        assert!(text.contains("the keychain is locked"), "{text}");
        assert_eq!(
            list(&install.path()).removals[0].waits_for.message,
            "the keychain is locked"
        );

        // With no daemon the command ends it.
        drop(daemon);
        assert!(!install.remove("work").expect("remove").ending);
        assert!(list(&install.path()).removals.is_empty());
        add(&path, &storage, &again, with_no_terminal(), now()).expect("the id is free");
    }

    #[test]
    fn a_removal_that_is_asked_for_again_names_what_vapor_json_forgot() {
        let install = one_to_remove();
        let path = install.path();
        change(&path, "work", &Change::Rename("Work".to_string())).expect("rename");
        let before = list(&path).profiles[0].clone();
        let folders = (before.local_root.clone(), before.cloud_root.clone());
        assert!(folders.0.is_some() && folders.1.is_some(), "{before:?}");

        let daemon = install.daemon_lock().expect("the lock");
        let open = install.remove_while("work", &mut |_| {}).expect("remove");
        assert!(open.ending);
        assert_eq!(list(&path).removals[0].name, "Work");
        drop(daemon);
        let over = install.remove("work").expect("remove");
        assert!(!over.ending);
        for outcome in [&open, &over] {
            assert_eq!(outcome.name, "Work");
            assert_eq!(
                (outcome.local_root.clone(), outcome.cloud_root.clone()),
                folders
            );
        }

        // An order that does not name everything: the text names the
        // folder that is known, and no other.
        let orders = install.state().join("removals");
        let cloud = install.temp.path().join("work-cloud").display().to_string();
        for (order, says) in [
            (
                json!({ "provider": "filesystem", "cloudRoot": cloud, "committed": true }),
                format!("The files stay: {cloud}.\n"),
            ),
            (
                json!({ "committed": true }),
                "The files on both sides stay.\n".to_string(),
            ),
        ] {
            std::fs::write(orders.join("work.json"), order.to_string()).expect("order");
            assert_eq!(list(&path).removals[0].name, "work");
            let outcome = install.remove("work").expect("remove");
            assert_eq!(
                (outcome.name.as_str(), outcome.local_root.as_ref()),
                ("work", None)
            );
            let text = outcome.render_text(Path::new("/trash"));
            assert!(text.contains(&says), "{text}");
        }
    }

    #[test]
    fn a_profile_that_takes_the_id_of_an_open_removal_can_be_removed_too() {
        let install = one_to_remove();
        let path = install.path();
        let entry = document(&path)["profiles"][0].clone();
        assert_eq!(entry["id"], "work");
        let daemon = install.daemon_lock().expect("the lock");
        assert!(
            install
                .remove_while("work", &mut |_| {})
                .expect("remove")
                .ending
        );

        // An edit by hand knows of no open removal.
        let mut edited = document(&path);
        edited["profiles"]
            .as_array_mut()
            .expect("a list")
            .push(entry);
        std::fs::write(&path, edited.to_string()).expect("write");
        let report = list(&path);
        assert_eq!(report.profiles.len(), 2);
        assert_eq!(report.removals.len(), 1, "the removal still stands");

        drop(daemon);
        let outcome = install.remove("work").expect("remove");
        assert!(!outcome.ending);
        // The question is about the profile in the file, and it and the
        // text say that the earlier removal ends too.
        let (first, second) = {
            let asked = install.asked.borrow();
            (asked[0].clone(), asked[1].clone())
        };
        assert!(!first.contains("earlier removal"), "{first}");
        assert!(second.starts_with("Remove profile work?"), "{second}");
        assert!(second.contains("An earlier removal of this id"), "{second}");
        let text = outcome.render_text(Path::new("/trash"));
        assert!(text.contains("An earlier removal of work"), "{text}");
        let report = list(&path);
        assert_eq!(report.profiles.len(), 1);
        assert_eq!(report.profiles[0].id, "home");
        assert!(report.removals.is_empty());
        assert!(!install.state().join("profiles/work").exists());
    }

    #[test]
    fn a_profile_that_cannot_leave_the_file_does_not_take_over_an_open_removal() {
        let install = one_to_remove();
        let _daemon = install.daemon_lock().expect("the lock");
        let mut entry = document(&install.path())["profiles"][0].clone();
        let open = install.remove_while("work", &mut |_| {}).expect("remove");
        assert!(open.ending);
        let before = profile_removal::read_order(&install.state(), "work").expect("the order");

        // An edit by hand gives the id to another profile, in a file whose
        // name leaves no room for the one of its temporary copy, so the
        // file cannot be written.
        entry["name"] = json!("Another");
        entry["localRoot"] = json!(install.temp.path().join("another").display().to_string());
        let path = install.temp.path().join("v".repeat(250));
        std::fs::write(&path, json!({ "profiles": [entry] }).to_string()).expect("write");
        let storage = storage(&install.temp);
        let (_, another) = find_removable(&path, &storage, "work").expect("in the file");
        assert_eq!(another.name, "Another");
        order_the_removal(&path, &storage, &another).expect_err("the file cannot be written");

        assert_eq!(document(&path)["profiles"][0]["name"], "Another");
        assert_eq!(
            profile_removal::read_order(&install.state(), "work"),
            Some(before)
        );
    }

    #[test]
    fn the_last_profile_leaves_no_folders_that_make_another_one() {
        let install = one_to_remove();
        let path = install.path();
        let mut edited = document(&path);
        edited["profiles"].as_array_mut().expect("a list").pop();
        edited["localRoot"] = json!("/somewhere");
        edited["cloudRoot"] = json!("/Somewhere");
        edited["syncMode"] = json!("two-way");
        std::fs::write(&path, edited.to_string()).expect("write");
        assert_eq!(list(&path).profiles.len(), 1);

        assert!(!install.remove("work").expect("remove").ending);
        let report = list(&path);
        assert!(report.profiles.is_empty(), "{report:?}");
        assert!(report.problems.is_empty(), "{report:?}");
        assert_eq!(
            document(&path)["syncMode"],
            "two-way",
            "a default of the next profile stays"
        );
    }

    #[test]
    fn a_lock_that_cannot_be_asked_for_is_no_daemon_that_runs() {
        let install = one_to_remove();
        // A folder where the file of the lock would be.
        std::fs::create_dir(install.temp.path().join("vapord.lock")).expect("in the way");
        let outcome = install.remove("work").expect("remove");
        let waits_for = outcome.waits_for.expect("not over");
        assert_eq!(waits_for.code, constants::profile::REMOVAL_WAITS_FOR_STATE);
        assert!(waits_for.message.contains("lock"), "{waits_for:?}");
    }

    #[test]
    fn a_store_that_does_not_answer_does_not_hold_the_command() {
        let install = one_to_remove();
        let state = install.state();
        let order = RemovalOrder {
            profile_id: "work".to_string(),
            provider: Some("gdrive".to_string()),
            committed: true,
            ..RemovalOrder::default()
        };
        profile_removal::write_order(&state, &order).expect("order");
        assert_eq!(
            WaitsFor::longer(&state, "work").code,
            constants::profile::REMOVAL_WAITS_FOR_STATE
        );
        std::fs::remove_dir_all(state.join("profiles/work")).expect("the state went");

        let (asked, is_asked) = mpsc::channel();
        let (_silent, silence) = mpsc::channel::<()>();
        let silence = std::sync::Mutex::new(silence);
        let waits_for = carry_out_here(
            &state,
            order,
            Arc::new(move || {
                asked.send(()).expect("asked");
                let _ = silence.lock().expect("lock").recv();
                panic!("nobody waits for the answer");
            }),
            install.daemon_lock().expect("the lock"),
            Duration::ZERO,
        )
        .expect("not over");
        assert_eq!(
            waits_for.code,
            constants::profile::REMOVAL_WAITS_FOR_SIGN_IN
        );
        is_asked.recv().expect("the store was asked");
        assert!(
            install.daemon_lock().is_err(),
            "no daemon starts while the thread still works"
        );
        assert!(profile_removal::read_order(&state, "work").is_some());
    }

    #[test]
    fn a_removal_that_cannot_be_written_leaves_the_profile_whole() {
        let install = one_to_remove();
        let before = std::fs::read_to_string(install.path()).expect("config");
        // A file where the directory of the orders would be.
        std::fs::write(install.state().join("removals"), b"").expect("in the way");
        let refused = install.remove("work").expect_err("refused");
        let refusal = Refusal::from(refused);
        assert_eq!(refusal.code, constants::profile::REFUSED_NOT_WRITTEN);
        assert_eq!(
            std::fs::read_to_string(install.path()).expect("config"),
            before
        );
        assert!(install.state().join("profiles/work").exists());
        assert_eq!(install.signed_in().len(), 2);

        // The file changed while the question was open.
        std::fs::remove_file(install.state().join("removals")).expect("out of the way");
        let refused = remove(
            &install.path(),
            &storage(&install.temp),
            "work",
            RemovalHost {
                confirm: &mut |_| {
                    change(&install.path(), "work", &Change::Disable).expect("another command");
                    Ok(true)
                },
                keep_the_daemon_out: &|| panic!("nothing was ordered"),
                open_secrets: Arc::new(|| panic!("nothing was ordered")),
                now: &Instant::now,
                wait: &mut |_| panic!("nothing was ordered"),
            },
        )
        .expect_err("refused");
        assert!(refused.to_string().contains("changed while"), "{refused}");
        assert_eq!(list(&install.path()).profiles.len(), 2);
        assert!(!install.state().join("removals").exists());
    }

    fn document(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json")
    }

    #[test]
    fn disable_enable_and_rename_edit_one_profile_and_keep_the_rest_of_the_file() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(
            &path,
            &storage(&temp),
            &request(&temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("first");
        let work = AddRequest {
            id: Some("work".to_string()),
            ..request(&temp, "work")
        };
        add(&path, &storage(&temp), &work, with_no_terminal(), now()).expect("second");
        let mut with_setting = document(&path);
        with_setting["timelineLimit"] = json!(77);
        std::fs::write(&path, with_setting.to_string()).expect("write");

        let disabled = change(&path, "work", &Change::Disable).expect("disable");
        assert!(disabled.changed);
        assert!(!disabled.profile.enabled);
        assert!(
            disabled
                .render_text()
                .contains("vapor profiles enable work"),
            "{}",
            disabled.render_text()
        );
        let listed = list(&path);
        assert!(
            listed.profiles[0].enabled,
            "the other profile is not touched"
        );
        assert!(!listed.profiles[1].enabled);
        assert_eq!(document(&path)["timelineLimit"], 77);

        let before = std::fs::read_to_string(&path).expect("read");
        let again = change(&path, "work", &Change::Disable).expect("disable again");
        assert!(!again.changed);
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            before,
            "a profile that is disabled already writes nothing"
        );

        let enabled = change(&path, "work", &Change::Enable).expect("enable");
        assert!(enabled.changed && enabled.profile.enabled);
        assert!(
            enabled
                .render_text()
                .contains("starts it within a few seconds"),
            "{}",
            enabled.render_text()
        );
        let mut cannot_run = enabled.clone();
        cannot_run.profile.problem = Some("`cloudRoot` is not set".to_string());
        assert_eq!(
            cannot_run.render_text(),
            "Enabled profile work. It cannot run as it is written: `cloudRoot` is not set\n"
        );
        let entry = document(&path)["profiles"][1].clone();
        assert!(
            entry.get("enabled").is_none(),
            "an enabled profile is written as `add` writes it: {entry}"
        );

        let renamed =
            change(&path, "work", &Change::Rename("  Work files ".to_string())).expect("rename");
        assert!(renamed.changed);
        assert_eq!(renamed.profile.id, "work", "the id never changes");
        assert_eq!(renamed.profile.name, "Work files");
        assert_eq!(list(&path).profiles[1].name, "Work files");
        let text = list(&path).render_text();
        assert!(
            text.contains("work \"Work files\"  "),
            "the list shows the name next to the id: {text}"
        );
        let same = change(&path, "work", &Change::Rename("Work files".to_string())).expect("same");
        assert!(!same.changed);

        for bad in ["", "   ", "two\nlines"] {
            let refused = change(&path, "work", &Change::Rename(bad.to_string()))
                .expect_err("a name that is no name");
            assert!(matches!(refused, ProfilesError::Invalid(_)), "{refused}");
        }
        let unknown = change(&path, "nope", &Change::Disable).expect_err("unknown");
        assert_eq!(
            unknown.to_string(),
            format!("no profile 'nope' (profiles: {FIRST}, work)")
        );
    }

    #[test]
    fn set_changes_what_it_is_given_in_one_profile_and_keeps_the_rest() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(
            &path,
            &storage(&temp),
            &request(&temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("first");
        let work = AddRequest {
            id: Some("work".to_string()),
            ..request(&temp, "work")
        };
        add(&path, &storage(&temp), &work, with_no_terminal(), now()).expect("second");
        let home_entry = document(&path)["profiles"][0].clone();
        let work_before = list(&path).profiles[1].clone();

        let moved = temp.path().join("work-moved").display().to_string();
        std::fs::create_dir(&moved).expect("the folder that push-only copies from");
        let set = |settings: Settings| change(&path, "work", &Change::Set(settings));
        let outcome = set(Settings {
            local: Some(moved.clone()),
            mode: Some("push-only".to_string()),
            ..Settings::default()
        })
        .expect("set");
        assert!(outcome.changed);
        assert_eq!(outcome.profile.local_root.as_deref(), Some(moved.as_str()));
        assert_eq!(outcome.profile.sync_mode, "push-only");
        assert_eq!(
            outcome.profile.cloud_root, work_before.cloud_root,
            "a value that is not given stays"
        );
        let text = outcome.render_text();
        assert!(text.contains("within a few seconds"), "{text}");
        assert!(
            text.contains("vapor decisions list"),
            "a one-way mode says that the daemon asks first: {text}"
        );
        assert_eq!(
            document(&path)["profiles"][0],
            home_entry,
            "the other profile is not touched"
        );

        let before = std::fs::read_to_string(&path).expect("read");
        let same = set(Settings {
            mode: Some("push-only".to_string()),
            ..Settings::default()
        })
        .expect("the same value");
        assert!(!same.changed);
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            before,
            "a value that the profile has already writes nothing"
        );

        // What the daemon would refuse is refused here, and nothing is
        // written: a provider and a mode that Vapor does not know, no
        // value at all, a folder that another profile syncs, and a
        // local folder that is the cloud folder.
        let home_local = list(&path).profiles[0].local_root.clone();
        for (settings, code, says) in [
            (
                Settings {
                    provider: Some("dropbox".to_string()),
                    ..Settings::default()
                },
                constants::auth::REFUSAL_INVALID_REQUEST,
                "dropbox",
            ),
            (
                Settings {
                    mode: Some("mirror".to_string()),
                    ..Settings::default()
                },
                constants::auth::REFUSAL_INVALID_REQUEST,
                "mirror",
            ),
            (
                Settings::default(),
                constants::auth::REFUSAL_INVALID_REQUEST,
                "nothing to change",
            ),
            (
                Settings {
                    local: Some("  ".to_string()),
                    ..Settings::default()
                },
                constants::auth::REFUSAL_INVALID_REQUEST,
                "the local folder is empty",
            ),
            (
                Settings {
                    local: home_local.map(|home| format!("{home}/inside")),
                    ..Settings::default()
                },
                constants::folders::PROBLEM_OVERLAP,
                "home",
            ),
            (
                Settings {
                    cloud: Some(moved.clone()),
                    ..Settings::default()
                },
                constants::folders::PROBLEM_OVERLAP,
                "invalid sync directories",
            ),
        ] {
            // A folder that breaks a rule of `profiles check` has the
            // code of that rule.
            let refused = Refusal::from(set(settings.clone()).expect_err("refused"));
            assert!(
                refused.code == code && refused.message.contains(says),
                "{settings:?}: {refused:?}"
            );
        }
        assert_eq!(std::fs::read_to_string(&path).expect("read"), before);

        let unknown = change(
            &path,
            "nope",
            &Change::Set(Settings {
                mode: Some("two-way".to_string()),
                ..Settings::default()
            }),
        )
        .expect_err("unknown");
        assert!(matches!(unknown, ProfilesError::UnknownProfile { .. }));
    }

    #[test]
    fn set_checks_the_profile_as_add_does_whatever_it_was_before() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(
            &path,
            &storage(&temp),
            &request(&temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("first");
        let work = AddRequest {
            id: Some("work".to_string()),
            mode: Some("push-only".to_string()),
            ..request(&temp, "work")
        };
        add(&path, &storage(&temp), &work, with_no_terminal(), now()).expect("second");
        let set = |settings: Settings| change(&path, "work", &Change::Set(settings));
        let work_local = list(&path).profiles[1].local_root.clone().expect("local");
        let home_local = list(&path).profiles[0].local_root.clone().expect("local");
        let a_file = temp.path().join("a-file");
        std::fs::write(&a_file, b"no folder").expect("a file");

        // The same folder under another spelling of its path: nothing
        // is written, and the daemon has no profile to compose again.
        let before = std::fs::read_to_string(&path).expect("read");
        let same = set(Settings {
            local: Some(format!("{work_local}/")),
            ..Settings::default()
        })
        .expect("the same folder");
        assert!(!same.changed);
        assert_eq!(std::fs::read_to_string(&path).expect("read"), before);

        let refused = |settings: Settings, code: &str, says: &str| {
            let error = Refusal::from(set(settings.clone()).expect_err("refused"));
            assert!(
                error.code == code && error.message.contains(says),
                "{settings:?}: {error:?}"
            );
            assert_eq!(std::fs::read_to_string(&path).expect("read"), before);
        };
        // What `add` refuses with the code of a folder, `set` refuses
        // with the same code: a local folder that is a file, and the top
        // of a Google Drive account.
        refused(
            Settings {
                local: Some(a_file.display().to_string()),
                ..Settings::default()
            },
            constants::folders::PROBLEM_UNUSABLE,
            "not usable",
        );
        refused(
            Settings {
                provider: Some("gdrive".to_string()),
                cloud: Some("/".to_string()),
                ..Settings::default()
            },
            constants::folders::PROBLEM_UNUSABLE,
            "a folder inside Google Drive",
        );
        // Another provider with the cloud folder of this one.
        refused(
            Settings {
                provider: Some("gdrive".to_string()),
                ..Settings::default()
            },
            constants::auth::REFUSAL_INVALID_REQUEST,
            "--provider gdrive --cloud <path>",
        );
        // A profile that is disabled is checked like one that runs.
        change(&path, "work", &Change::Disable).expect("disable");
        let before = std::fs::read_to_string(&path).expect("read");
        let refused = |settings: Settings, code: &str, says: &str| {
            let error = Refusal::from(set(settings.clone()).expect_err("refused"));
            assert!(
                error.code == code && error.message.contains(says),
                "{settings:?}: {error:?}"
            );
            assert_eq!(std::fs::read_to_string(&path).expect("read"), before);
        };
        refused(
            Settings {
                local: Some(format!("{home_local}/inside")),
                ..Settings::default()
            },
            constants::folders::PROBLEM_OVERLAP,
            &format!("overlaps the one of profile `{FIRST}`"),
        );

        // A file that was written by hand is checked too: a local
        // folder that is a file stays refused when another file takes
        // its place, and so does a provider that Vapor does not have.
        let by_hand = |key: &str, value: &str| {
            let mut written = document(&path);
            written["profiles"][1][key] = json!(value);
            std::fs::write(&path, written.to_string()).expect("edit by hand");
        };
        let another_file = temp.path().join("another-file");
        std::fs::write(&another_file, b"no folder").expect("a file");
        let good_local = document(&path)["profiles"][1]["localRoot"].clone();
        by_hand("localRoot", &a_file.display().to_string());
        let error = set(Settings {
            local: Some(another_file.display().to_string()),
            ..Settings::default()
        })
        .expect_err("a file for a file");
        assert!(error.to_string().contains("not usable"), "{error}");
        by_hand("localRoot", good_local.as_str().expect("a path"));
        by_hand("provider", "s3");
        let error = set(Settings {
            mode: Some("two-way".to_string()),
            ..Settings::default()
        })
        .expect_err("a provider that Vapor does not have");
        assert!(
            error.to_string().contains("unknown provider 's3'"),
            "{error}"
        );
        by_hand("provider", "filesystem");

        // A one-way profile that gets another cloud folder is asked
        // again by the daemon, and the command says so with no `--mode`.
        let moved = set(Settings {
            cloud: Some(temp.path().join("another-cloud").display().to_string()),
            ..Settings::default()
        })
        .expect("another cloud folder");
        assert!(moved.changed);
        let text = moved.render_text();
        assert!(text.contains("vapor decisions list"), "{text}");
    }

    /// A folder that the system keeps this process out of: `add` writes
    /// the profile, since the system can let the daemon in, and `set`
    /// writes it too.
    #[cfg(unix)]
    #[test]
    fn set_writes_a_folder_that_the_system_keeps_out_as_add_does() {
        use std::os::unix::fs::PermissionsExt;
        use vapor_providers::folders::{DiskFolders, FolderBrowser};
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let kept_out = |name: &str| {
            let folder = temp.path().join(name);
            std::fs::create_dir(&folder).expect("folder");
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000))
                .expect("keep out");
            folder
        };
        let (first, second) = (kept_out("first"), kept_out("second"));
        let look = DiskFolders
            .look_at(&first.display().to_string())
            .expect_err("a folder that the system keeps out");
        assert_eq!(
            CloudRefusal::from(look).code,
            constants::folders::REFUSAL_REFUSED
        );

        let kept = AddRequest {
            local: Some(first.display().to_string()),
            ..request(&temp, "kept")
        };
        add(&path, &storage(&temp), &kept, with_no_terminal(), now()).expect("add writes it");
        let moved = change(
            &path,
            FIRST,
            &Change::Set(Settings {
                local: Some(second.display().to_string()),
                ..Settings::default()
            }),
        )
        .expect("set writes it");
        assert!(moved.changed);
        let written = list(&path).profiles[0].local_root.clone();
        assert!(
            written
                .as_deref()
                .is_some_and(|local| Path::new(local).ends_with("second")),
            "{written:?}"
        );
        for folder in [first, second] {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755))
                .expect("let in again");
        }
    }

    #[test]
    fn set_changes_the_first_profile_of_an_install_and_writes_a_relative_folder_in_full() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(
            &path,
            &storage(&temp),
            &request(&temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("first");
        assert!(
            document(&path).get("profiles").is_none(),
            "the first profile is the top-level keys"
        );

        let outcome = change(
            &path,
            FIRST,
            &Change::Set(Settings {
                cloud: Some("relative/cloud".to_string()),
                ..Settings::default()
            }),
        )
        .expect("set");
        assert!(outcome.changed);
        let expected = std::path::absolute("relative/cloud")
            .expect("absolute")
            .display()
            .to_string();
        assert_eq!(
            document(&path)["profiles"][0]["cloudRoot"],
            json!(expected),
            "a cloud folder of the filesystem provider is a path on this device"
        );
        assert_eq!(
            outcome.profile.cloud_root.as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(list(&path).profiles.len(), 1, "still one profile");

        // A disabled profile takes the change when it is enabled.
        change(&path, FIRST, &Change::Disable).expect("disable");
        let disabled = change(
            &path,
            FIRST,
            &Change::Set(Settings {
                mode: Some("two-way".to_string()),
                provider: Some("gdrive".to_string()),
                cloud: Some("/Vapor".to_string()),
                ..Settings::default()
            }),
        )
        .expect("set");
        assert_eq!(disabled.profile.provider, "gdrive");
        assert_eq!(disabled.profile.cloud_root.as_deref(), Some("/Vapor"));
        let text = disabled.render_text();
        assert!(
            text.contains(&format!("vapor profiles enable {FIRST}")),
            "{text}"
        );
        assert!(!text.contains("within a few seconds"), "{text}");
    }

    fn limits(pairs: &[(LimitField, &str)]) -> Settings {
        Settings {
            limits: pairs
                .iter()
                .map(|(field, value)| (*field, value.to_string()))
                .collect(),
            ..Settings::default()
        }
    }

    /// The budget that the daemon resolves from the file as it is now.
    fn budget(path: &Path) -> vapor_daemon::resource_budget::EffectiveBudgetConfig {
        vapor_daemon::resource_budget::EffectiveBudgetConfig::resolve(
            &vapor_shared::config::load_from(path).config,
        )
    }

    /// A change that makes a missing folder the source of a mirror is
    /// refused. A folder that is the source already can be on a disk that
    /// is away, and the rest of the profile changes meanwhile.
    #[test]
    fn set_gives_no_mirror_a_folder_to_copy_from_that_is_not_there() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let AddRequest { local, cloud, .. } = request(&temp, "home");
        let (local, cloud) = (local.expect("local"), cloud.expect("cloud"));
        add(
            &path,
            &storage(&temp),
            &request(&temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("add");
        let set = |settings: Settings| change(&path, FIRST, &Change::Set(settings));
        let mode = |mode: &str| Settings {
            mode: Some(mode.to_string()),
            ..Settings::default()
        };
        let refused = |settings: Settings, folder: &str| {
            let before = std::fs::read_to_string(&path).expect("read");
            let refusal = Refusal::from(set(settings).expect_err("refused"));
            assert_eq!(refusal.code, constants::folders::PROBLEM_MISSING);
            let named = format!("{folder} does not exist");
            assert!(refusal.message.contains(&named), "{}", refusal.message);
            assert_eq!(std::fs::read_to_string(&path).expect("read"), before);
        };

        refused(mode("push-only"), &local);
        refused(mode("pull-only"), &cloud);
        std::fs::create_dir_all(&local).expect("local folder");
        std::fs::create_dir_all(&cloud).expect("cloud folder");
        assert!(set(mode("push-only")).expect("the folder is there").changed);
        let elsewhere = Settings {
            local: Some(temp.path().join("elsewhere").display().to_string()),
            ..Settings::default()
        };
        refused(elsewhere, "elsewhere");

        std::fs::remove_dir_all(&local).expect("the disk is away");
        assert!(
            set(limits(&[(LimitField::CpuPercent, "5")]))
                .expect("a limit")
                .changed
        );
        let other_cloud = Settings {
            cloud: Some(temp.path().join("other-cloud").display().to_string()),
            ..Settings::default()
        };
        assert!(set(other_cloud).expect("the side that Vapor makes").changed);

        // The folder is the source of this profile. Another one gets it
        // only once it is there.
        let second = AddRequest {
            id: Some("work".to_string()),
            ..request(&temp, "work")
        };
        add(&path, &storage(&temp), &second, with_no_terminal(), now()).expect("add");
        let onto_it = || Settings {
            local: Some(local.clone()),
            ..Settings::default()
        };
        let before = std::fs::read_to_string(&path).expect("read");
        let refusal = change(&path, "work", &Change::Set(onto_it())).expect_err("refused");
        let refusal = Refusal::from(refusal);
        assert_eq!(refusal.code, constants::folders::PROBLEM_MISSING);
        assert!(refusal.message.contains(FIRST), "{}", refusal.message);
        assert_eq!(std::fs::read_to_string(&path).expect("read"), before);
        std::fs::create_dir_all(&local).expect("the disk is back");
        let changed = change(&path, "work", &Change::Set(onto_it())).expect("it is there");
        assert!(changed.changed);
    }

    #[test]
    fn set_changes_the_limits_of_one_profile_and_takes_them_away_again() {
        use LimitField::*;
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(
            &path,
            &storage(&temp),
            &request(&temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("first");
        let work = AddRequest {
            id: Some("work".to_string()),
            ..request(&temp, "work")
        };
        add(&path, &storage(&temp), &work, with_no_terminal(), now()).expect("second");
        let home_entry = document(&path)["profiles"][0].clone();
        let set = |settings: Settings| change(&path, "work", &Change::Set(settings));
        let work_entry = || document(&path)["profiles"][1].clone();
        std::fs::create_dir_all(work.local.as_deref().expect("local"))
            .expect("the folder that push-only copies from");

        // Limits of both groups and the mode, in one call and one write.
        let outcome = set(Settings {
            mode: Some("push-only".to_string()),
            ..limits(&[
                (CpuPercent, "5"),
                (ConcurrentTransfers, "2"),
                (BoostEnabled, "off"),
                (BoostMinIdleSeconds, "600"),
            ])
        })
        .expect("set");
        assert!(outcome.changed);
        assert_eq!(work_entry()["syncMode"], "push-only");
        assert_eq!(
            work_entry()["resourceLimits"],
            json!({ "cpuPercent": 5, "concurrentTransfers": 2 })
        );
        assert_eq!(
            work_entry()["idleBoost"],
            json!({ "enabled": false, "minIdleSeconds": 600 })
        );
        assert_eq!(
            document(&path)["profiles"][0],
            home_entry,
            "the other profile is not touched"
        );
        assert_eq!(
            serde_json::to_value(&outcome.profile).expect("json")["resourceLimits"],
            json!({ "cpuPercent": 5, "concurrentTransfers": 2 }),
            "the row shows what the profile sets itself"
        );
        // The daemon reads the fields that the command wrote.
        let resolved = budget(&path);
        assert_eq!(resolved.cpu_percent, 5);
        assert_eq!(resolved.concurrent_transfers, Some(2));
        assert!(!resolved.boost_enabled);
        assert_eq!(resolved.min_idle, std::time::Duration::from_secs(600));
        let text = outcome.render_text();
        assert!(
            text.contains("starts the profile again") && text.contains("vapor decisions list"),
            "the new mode starts the profile again, and a mirror asks first: {text}"
        );
        assert!(
            text.contains(
                "Profile work sets these limits: resourceLimits.cpuPercent 5, \
                 resourceLimits.concurrentTransfers 2, idleBoost.enabled false, \
                 idleBoost.minIdleSeconds 600."
            ) && text.contains("with no restart"),
            "{text}"
        );
        assert!(
            list(&path).render_text().contains(
                "    its own limits: resourceLimits.cpuPercent 5, resourceLimits.concurrentTransfers 2"
            ),
            "{}",
            list(&path).render_text()
        );

        let before = std::fs::read_to_string(&path).expect("read");
        let same = set(limits(&[(CpuPercent, "5"), (BoostEnabled, "off")])).expect("the same");
        assert!(!same.changed);
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            before,
            "limits that the profile has already write nothing"
        );

        // A limit alone: the profile is the same one to the daemon, so
        // nothing starts again and a mirror does not ask again.
        let only = set(limits(&[(MemoryPercent, "8")])).expect("one limit");
        assert!(only.changed);
        let text = only.render_text();
        assert!(
            !text.contains("starts the profile again") && !text.contains("vapor decisions list"),
            "{text}"
        );
        assert!(text.contains("with no restart"), "{text}");

        // A value outside its range is refused with the range, and a
        // good value next to it is not written either.
        let before = std::fs::read_to_string(&path).expect("read");
        for (pairs, says) in [
            (
                vec![(CpuPercent, "0")],
                "--resource-limits-cpu-percent takes a whole number from 1 to 100, or `null` \
                 to follow the global value; got '0'",
            ),
            (
                vec![(BoostBandwidthPercent, "101")],
                "--idle-boost-bandwidth-percent takes a whole number from 1 to 100",
            ),
            (
                vec![(ConcurrentTransfers, "17")],
                "--resource-limits-concurrent-transfers takes a whole number from 1 to 16",
            ),
            (
                vec![(BoostEnabled, "maybe")],
                "--idle-boost-enabled takes `on` or `off`",
            ),
            (
                vec![(BoostMinIdleSeconds, "-1")],
                "--idle-boost-min-idle-seconds takes a whole number of seconds, 0 or more",
            ),
            (
                vec![(BoostRampUpSeconds, "0")],
                "--idle-boost-ramp-up-seconds takes a whole number of seconds, 1 or more",
            ),
            (
                vec![(BoostRampDownSeconds, "soon")],
                "--idle-boost-ramp-down-seconds takes a whole number of seconds, 1 or more",
            ),
            (vec![(BoostHeadroomCpuPercent, "")], "from 1 to 100"),
            (
                vec![(BoostCpuPercent, "40"), (BoostMemoryPercent, "0")],
                "--idle-boost-memory-percent takes a whole number from 1 to 100",
            ),
        ] {
            let refused = set(limits(&pairs)).expect_err("refused");
            assert!(
                matches!(refused, ProfilesError::Invalid(_)) && refused.to_string().contains(says),
                "{pairs:?}: {refused}"
            );
            assert_eq!(std::fs::read_to_string(&path).expect("read"), before);
        }

        // `null` takes a value away: the field leaves the entry, and a
        // group with no field leaves it too.
        let fewer = set(limits(&[
            (ConcurrentTransfers, "null"),
            (BoostEnabled, "null"),
            (BoostMinIdleSeconds, "null"),
        ]))
        .expect("take away");
        assert!(fewer.changed);
        assert_eq!(
            work_entry()["resourceLimits"],
            json!({ "cpuPercent": 5, "memoryPercent": 8 })
        );
        assert!(work_entry().get("idleBoost").is_none(), "{}", work_entry());
        assert_eq!(fewer.profile.idle_boost, None);
        assert!(budget(&path).boost_enabled);

        let none = set(limits(&[(CpuPercent, "null"), (MemoryPercent, "null")])).expect("none");
        assert!(none.changed);
        assert!(
            work_entry().get("resourceLimits").is_none(),
            "{}",
            work_entry()
        );
        assert!(
            none.render_text()
                .contains("sets no limit of its own now. It follows the global values."),
            "{}",
            none.render_text()
        );
        assert_eq!(
            budget(&path).cpu_percent,
            constants::resource_limits::DEFAULT_CPU_PERCENT,
            "the profile follows the global value again"
        );

        let before = std::fs::read_to_string(&path).expect("read");
        let nothing = set(limits(&[(CpuPercent, "null")])).expect("not there");
        assert!(!nothing.changed, "a value that is not there cannot leave");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), before);

        // A group that a hand left with a `null` field: when its last
        // value leaves, the group leaves too. What stays in the file
        // is what the command and the list report.
        let mut by_hand = document(&path);
        by_hand["profiles"][1]["resourceLimits"] =
            json!({ "cpuPercent": 5, "memoryPercent": null });
        std::fs::write(&path, by_hand.to_string()).expect("edit by hand");
        let emptied = set(limits(&[(CpuPercent, "null")])).expect("the last value");
        assert!(emptied.changed);
        assert_eq!(emptied.profile.resource_limits, None);
        assert!(
            work_entry().get("resourceLimits").is_none(),
            "{}",
            work_entry()
        );
    }

    #[test]
    fn a_limit_moves_the_first_profile_of_an_install_into_the_list() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(
            &path,
            &storage(&temp),
            &request(&temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("first");
        let before = list(&path).profiles[0].clone();
        let set = |settings: Settings| change(&path, FIRST, &Change::Set(settings));

        let nothing = set(limits(&[(LimitField::CpuPercent, "null")])).expect("not there");
        assert!(!nothing.changed);
        assert!(
            document(&path).get("profiles").is_none(),
            "nothing changed, so the profile stays the top-level keys"
        );

        let outcome = set(limits(&[(LimitField::CpuPercent, "4")])).expect("set");
        assert!(outcome.changed);
        assert_eq!(
            document(&path)["profiles"][0]["resourceLimits"],
            json!({ "cpuPercent": 4 })
        );
        let after = list(&path).profiles[0].clone();
        assert_eq!(
            ProfileRow {
                resource_limits: None,
                ..after
            },
            before,
            "the profile is the same one, with the same folders"
        );
        assert_eq!(budget(&path).cpu_percent, 4);

        // The daemon merges the limits of enabled profiles only, and
        // the command says so.
        change(&path, FIRST, &Change::Disable).expect("disable");
        let disabled = set(limits(&[(LimitField::CpuPercent, "3")])).expect("set");
        let text = disabled.render_text();
        assert!(
            text.contains("is disabled, so its limits do not count")
                && text.contains(&format!("vapor profiles enable {FIRST}")),
            "{text}"
        );
        assert_eq!(
            budget(&path).cpu_percent,
            constants::resource_limits::DEFAULT_CPU_PERCENT
        );
    }

    #[test]
    fn each_limit_has_the_option_that_its_key_names_in_kebab_case() {
        let flags: Vec<String> = LimitField::ALL.iter().map(|field| field.flag()).collect();
        assert_eq!(
            flags,
            [
                "--resource-limits-cpu-percent",
                "--resource-limits-memory-percent",
                "--resource-limits-bandwidth-percent",
                "--resource-limits-concurrent-transfers",
                "--idle-boost-enabled",
                "--idle-boost-min-idle-seconds",
                "--idle-boost-cpu-percent",
                "--idle-boost-memory-percent",
                "--idle-boost-bandwidth-percent",
                "--idle-boost-headroom-cpu-percent",
                "--idle-boost-ramp-up-seconds",
                "--idle-boost-ramp-down-seconds",
            ]
        );
        // A field that a group gets later needs its option: the two
        // groups have no field that no option sets.
        let placed: Vec<(&str, &str)> = LimitField::ALL.iter().map(|field| field.place()).collect();
        for (group, keys) in [
            (
                constants::profile::KEY_RESOURCE_LIMITS,
                constants::resource_limits::ALL_KEYS,
            ),
            (
                constants::profile::KEY_IDLE_BOOST,
                constants::idle_boost::ALL_KEYS,
            ),
        ] {
            for key in keys {
                assert!(
                    placed.contains(&(group, *key)),
                    "no option sets {group}.{key}"
                );
            }
        }
    }

    #[test]
    fn the_class_of_the_key_decides_what_set_says_about_a_restart() {
        assert!(limits_apply(true).contains("with no restart"));
        assert!(limits_apply(false).contains("vapor service restart"));
        // Every option of `set` writes under `profiles`.
        assert!(constants::config::LIVE_RELOAD_KEYS.contains(&constants::config::KEY_PROFILES));
    }

    #[test]
    fn the_first_profile_of_an_install_can_be_disabled_and_renamed_too() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(
            &path,
            &storage(&temp),
            &request(&temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("first");
        assert!(document(&path).get("profiles").is_none());
        let before = list(&path).profiles[0].clone();

        let disabled = change(&path, FIRST, &Change::Disable).expect("disable");
        assert_eq!(disabled.profile.id, FIRST);
        assert!(!disabled.profile.enabled);
        let written = document(&path);
        assert!(
            written.get("localRoot").is_none() && written.get("cloudRoot").is_none(),
            "the roots moved into the profile entry: {written}"
        );
        let after = list(&path).profiles[0].clone();
        assert_eq!(
            ProfileRow {
                enabled: true,
                ..after
            },
            before,
            "the profile is the same one, with the same folders"
        );

        change(&path, FIRST, &Change::Rename("Home".to_string())).expect("rename");
        change(&path, FIRST, &Change::Enable).expect("enable");
        let listed = list(&path);
        assert_eq!(listed.profiles.len(), 1);
        assert_eq!(listed.profiles[0].name, "Home");
        assert!(listed.profiles[0].enabled);
        assert!(listed.problems.is_empty(), "{listed:?}");
    }

    #[test]
    fn a_profile_that_cannot_run_next_to_the_others_is_not_enabled() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let outer = temp.path().join("outer");
        // `inner` was written while it was disabled: its local folder
        // lies inside the folder of the profile that runs.
        std::fs::write(
            &path,
            json!({ "profiles": [
                { "id": "outer", "provider": "filesystem",
                  "localRoot": outer, "cloudRoot": temp.path().join("outer-cloud") },
                { "id": "inner", "provider": "filesystem", "enabled": false,
                  "localRoot": outer.join("sub"), "cloudRoot": temp.path().join("inner-cloud") },
            ] })
            .to_string(),
        )
        .expect("write");
        let before = std::fs::read_to_string(&path).expect("read");
        // The refusal is the one that `add` gives for these folders.
        let refused = Refusal::from(change(&path, "inner", &Change::Enable).expect_err("overlap"));
        assert_eq!(
            refused.code,
            constants::folders::PROBLEM_OVERLAP,
            "{refused:?}"
        );
        assert!(
            refused
                .message
                .contains("overlaps the one of profile `outer`"),
            "{refused:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).expect("read"), before);
    }

    /// `inEffect` of `vapor profiles list` with every limit at its
    /// default from the global groups, and then each `(group.key,
    /// value, profile)` of `changes`.
    fn in_effect(changes: &[(&str, Value, Option<&str>)]) -> Value {
        use constants::{idle_boost as boost, resource_limits as limits};
        let global = |value: Value| json!({ "value": value, "profile": null });
        let mut in_effect = json!({
            "resourceLimits": {
                "cpuPercent": global(json!(limits::DEFAULT_CPU_PERCENT)),
                "memoryPercent": global(json!(limits::DEFAULT_MEMORY_PERCENT)),
                "bandwidthPercent": global(json!(limits::DEFAULT_BANDWIDTH_PERCENT)),
                "concurrentTransfers": global(Value::Null)
            },
            "idleBoost": {
                "enabled": global(json!(boost::DEFAULT_ENABLED)),
                "minIdleSeconds": global(json!(boost::DEFAULT_MIN_IDLE_SECONDS)),
                "cpuPercent": global(json!(boost::DEFAULT_CPU_PERCENT)),
                "memoryPercent": global(json!(boost::DEFAULT_MEMORY_PERCENT)),
                "bandwidthPercent": global(json!(boost::DEFAULT_BANDWIDTH_PERCENT)),
                "headroomCpuPercent": global(json!(boost::DEFAULT_HEADROOM_CPU_PERCENT)),
                "rampUpSeconds": global(json!(boost::DEFAULT_RAMP_UP_SECONDS)),
                "rampDownSeconds": global(json!(boost::DEFAULT_RAMP_DOWN_SECONDS))
            }
        });
        for (key, value, profile) in changes {
            let (group, field) = key.split_once('.').expect("group.key");
            in_effect[group][field] = json!({ "value": value, "profile": profile });
        }
        in_effect
    }

    #[test]
    fn set_says_which_limit_does_not_hold_as_written_and_list_says_what_holds() {
        use LimitField::*;
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(
            &path,
            &storage(&temp),
            &request(&temp, "home"),
            with_no_terminal(),
            now(),
        )
        .expect("first");
        let work = AddRequest {
            id: Some("work".to_string()),
            ..request(&temp, "work")
        };
        add(&path, &storage(&temp), &work, with_no_terminal(), now()).expect("second");
        assert!(
            !list(&path).render_text().contains("Limits in effect"),
            "with no limit of a profile the global values need no lines"
        );
        change(&path, FIRST, &Change::Set(limits(&[(CpuPercent, "5")]))).expect("home");

        // A ceiling above the one in effect, and a boost ceiling under
        // its base, do not hold as written; a lower transfer ceiling
        // does.
        let outcome = change(
            &path,
            "work",
            &Change::Set(limits(&[
                (CpuPercent, "50"),
                (BoostCpuPercent, "3"),
                (ConcurrentTransfers, "4"),
            ])),
        )
        .expect("work");
        let text = outcome.render_text();
        assert!(
            text.contains(&format!(
                "The daemon does not use these limits as written: resourceLimits.cpuPercent 50 \
                 (it uses 5, profile {FIRST}), idleBoost.cpuPercent 3 (it uses 5, profile \
                 {FIRST}). See every limit in effect with: vapor profiles list\n"
            )),
            "{text}"
        );
        let report = list(&path);
        let text = report.render_text();
        assert!(
            text.contains(&format!(
                "Limits in effect, the most cautious of the global values and those of the \
                 enabled profiles:\n    resourceLimits: cpuPercent 5 (profile {FIRST}), \
                 memoryPercent 10 (global), bandwidthPercent 25 (global), \
                 concurrentTransfers 4 (profile work)\n    idleBoost: enabled true (global), \
                 minIdleSeconds 300 (global), cpuPercent 5 (profile {FIRST}), memoryPercent"
            )),
            "{text}"
        );
        assert_eq!(
            serde_json::to_value(&report.in_effect).expect("json"),
            in_effect(&[
                ("resourceLimits.cpuPercent", json!(5), Some(FIRST)),
                ("resourceLimits.concurrentTransfers", json!(4), Some("work")),
                ("idleBoost.cpuPercent", json!(5), Some(FIRST)),
            ])
        );

        // A value equal to the one in effect needs no word.
        let same = change(
            &path,
            "work",
            &Change::Set(limits(&[(MemoryPercent, "10")])),
        )
        .expect("same as global");
        assert!(
            !same.render_text().contains("as written"),
            "{}",
            same.render_text()
        );

        // A profile that relaxes its own limit moves the value in
        // effect, to a value that is not the one written.
        let relaxed =
            change(&path, FIRST, &Change::Set(limits(&[(CpuPercent, "40")]))).expect("relax");
        assert!(
            relaxed.render_text().contains(
                "The daemon does not use these limits as written: resourceLimits.cpuPercent 40 \
                 (it uses 15, global)."
            ),
            "{}",
            relaxed.render_text()
        );

        // A disabled profile counts for nothing: the boost ceiling of
        // work is under the global base, which holds.
        change(&path, FIRST, &Change::Disable).expect("disable");
        assert_eq!(
            serde_json::to_value(&list(&path).in_effect).expect("json"),
            in_effect(&[
                ("resourceLimits.concurrentTransfers", json!(4), Some("work")),
                ("idleBoost.cpuPercent", json!(15), None),
            ])
        );
    }

    #[test]
    fn the_json_shapes_are_stable() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        // What the command writes for this folder: the path itself where
        // it is absolute, and with the drive on a host that needs one.
        let local = full_path("/tmp/vapor-shape-local");
        let outcome = add(
            &path,
            &storage(&temp),
            &AddRequest {
                provider: Some("gdrive".to_string()),
                local: Some("/tmp/vapor-shape-local".to_string()),
                cloud: Some("/Shape".to_string()),
                mode: Some("push-only".to_string()),
                ..AddRequest::default()
            },
            with_no_terminal(),
            now(),
        )
        .expect("add");
        let mut added = serde_json::to_value(&outcome).expect("json");
        // The question has the shape of `vapor decisions list --json`,
        // which its own test locks.
        let question = added
            .as_object_mut()
            .and_then(|added| added.remove("question"))
            .expect("the question");
        assert_eq!(question["kind"], constants::decision::KIND_ONE_WAY_MODE);
        assert_eq!(question["profileId"], FIRST);
        assert_eq!(
            added,
            json!({
                "profile": {
                    "id": FIRST,
                    "name": constants::profile::DEFAULT_PROFILE_NAME,
                    "provider": "gdrive",
                    "localRoot": local,
                    "cloudRoot": "/Shape",
                    "syncMode": "push-only",
                    "enabled": true
                },
                "signIn": format!("vapor auth login --profile {FIRST}"),
                "oneWay": "asks"
            })
        );
        assert_eq!(
            serde_json::to_value(list(&path)).expect("json"),
            json!({
                "profiles": [{
                    "id": FIRST,
                    "name": constants::profile::DEFAULT_PROFILE_NAME,
                    "provider": "gdrive",
                    "localRoot": local,
                    "cloudRoot": "/Shape",
                    "syncMode": "push-only",
                    "enabled": true
                }],
                "problems": [],
                "removals": [],
                "inEffect": in_effect(&[])
            })
        );
        assert_eq!(
            serde_json::to_value(
                change(&path, FIRST, &Change::Rename("Shape".to_string())).expect("rename")
            )
            .expect("json"),
            json!({
                "profile": {
                    "id": FIRST,
                    "name": "Shape",
                    "provider": "gdrive",
                    "localRoot": local,
                    "cloudRoot": "/Shape",
                    "syncMode": "push-only",
                    "enabled": true
                },
                "changed": true
            })
        );
        // The limits that a profile sets itself, and no key for a
        // group with none.
        let with_limits = json!({
            "id": FIRST,
            "name": "Shape",
            "provider": "gdrive",
            "localRoot": local,
            "cloudRoot": "/Shape",
            "syncMode": "push-only",
            "enabled": true,
            "resourceLimits": { "cpuPercent": 5, "concurrentTransfers": 2 },
            "idleBoost": { "enabled": false, "rampUpSeconds": 45 }
        });
        assert_eq!(
            serde_json::to_value(
                change(
                    &path,
                    FIRST,
                    &Change::Set(limits(&[
                        (LimitField::CpuPercent, "5"),
                        (LimitField::ConcurrentTransfers, "2"),
                        (LimitField::BoostEnabled, "off"),
                        (LimitField::BoostRampUpSeconds, "45"),
                    ]))
                )
                .expect("set")
            )
            .expect("json"),
            json!({ "profile": with_limits, "changed": true })
        );
        assert_eq!(
            serde_json::to_value(list(&path)).expect("json"),
            json!({
                "profiles": [with_limits],
                "problems": [],
                "removals": [],
                "inEffect": in_effect(&[
                    ("resourceLimits.cpuPercent", json!(5), Some(FIRST)),
                    ("resourceLimits.concurrentTransfers", json!(2), Some(FIRST)),
                    ("idleBoost.enabled", json!(false), Some(FIRST)),
                    ("idleBoost.rampUpSeconds", json!(45), Some(FIRST)),
                ])
            })
        );
        let lock = temp.path().join("vapord.lock");
        let remove = || {
            let began = Instant::now();
            let waited = std::cell::Cell::new(Duration::ZERO);
            let outcome = remove(
                &path,
                &storage(&temp),
                FIRST,
                RemovalHost {
                    confirm: &mut |_| Ok(true),
                    keep_the_daemon_out: &|| SingletonLock::acquire(&lock),
                    open_secrets: Arc::new(|| {
                        Ok(Arc::new(vapor_platform::InMemorySecretStore::new()))
                    }),
                    now: &|| began + waited.get(),
                    wait: &mut |time| waited.set(waited.get() + time),
                },
            );
            serde_json::to_value(outcome.expect("remove")).expect("json")
        };
        let waits_for = json!({
            "code": "work",
            "message": "the last work of the profile is not over"
        });
        let daemon = SingletonLock::acquire(&lock).expect("the lock");
        assert_eq!(
            remove(),
            json!({
                "removed": FIRST,
                "name": "Shape",
                "localRoot": local,
                "cloudRoot": "/Shape",
                "ending": true,
                "waitsFor": waits_for,
                "trash": [],
                "unreadTrash": []
            })
        );
        drop(daemon);
        assert_eq!(
            serde_json::to_value(list(&path)).expect("json"),
            json!({
                "profiles": [],
                "problems": [],
                "removals": [{ "id": FIRST, "name": "Shape", "waitsFor": waits_for }],
                "inEffect": in_effect(&[])
            })
        );
        // Asked for again, it ends here, and the answer still names what
        // `vapor.json` no longer does.
        assert_eq!(
            remove(),
            json!({
                "removed": FIRST,
                "name": "Shape",
                "localRoot": local,
                "cloudRoot": "/Shape",
                "ending": false,
                "waitsFor": null,
                "trash": [],
                "unreadTrash": []
            })
        );
        assert_eq!(
            serde_json::to_value([
                TrashFolder {
                    location: Location::Device,
                    path: "/trash/default".into(),
                },
                TrashFolder {
                    location: Location::Cloud,
                    path: "/cloud/.vapor/cloud-trash".into(),
                },
            ])
            .expect("json"),
            json!([
                { "location": "device", "path": "/trash/default" },
                { "location": "cloud", "path": "/cloud/.vapor/cloud-trash" },
            ])
        );
        assert_eq!(
            serde_json::to_value(UnreadPlaceJson {
                profile_id: FIRST.to_string(),
                location: Location::Cloud,
                path: "/cloud".into(),
                code: super::super::trash::UnreadCode::Away,
                reason: "the folder is not there".to_string(),
            })
            .expect("json"),
            json!({
                "profileId": FIRST,
                "location": "cloud",
                "path": "/cloud",
                "code": "away",
                "reason": "the folder is not there"
            })
        );
        // The refusals that are about a profile.
        let refused = |error: ProfilesError| {
            let message = error.to_string();
            let refusal = serde_json::to_value(Refusal::from(error)).expect("json");
            assert_eq!(refusal["message"], json!(message));
            refusal["code"].clone()
        };
        assert_eq!(
            refused(ProfilesError::UnknownProfile {
                requested: "work".to_string(),
                known: Vec::new(),
            }),
            "profile-unknown"
        );
        assert_eq!(
            refused(ProfilesError::UnreadableConfig("it is empty".to_string())),
            "configuration-unreadable"
        );
        assert_eq!(
            refused(ProfilesError::RemovalNotWritten("no space".to_string())),
            "removal-not-written"
        );
        assert_eq!(
            refused(ProfilesError::RemovalOpen("work".to_string())),
            "removal-open"
        );
    }
}
