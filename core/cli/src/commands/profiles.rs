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
//! takes a profile that was added, enabled, disabled, renamed, or set
//! within a few seconds, with no restart. `remove` deletes the sync
//! state of a profile, so the daemon has to be stopped for it.

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use serde::Serialize;
use serde_json::{Map, Value, json};
use vapor_daemon::profiles::{
    ProfileSet, ResolvedProfile, is_valid_profile_id, profile_id_problem, resolve_entry,
};
use vapor_daemon::resource_budget::LimitsInEffect;
use vapor_shared::config::{IdleBoostOverride, ProfileConfig, ResourceLimitsOverride, VaporConfig};
use vapor_shared::{SyncMode, constants};

#[derive(Debug)]
pub enum ProfilesError {
    Io(io::Error),
    /// `vapor.json` is not a JSON object the command can edit.
    UnreadableConfig(String),
    /// What the request asks for cannot be a profile; the text says why.
    Invalid(String),
    UnknownProfile {
        requested: String,
        known: Vec<String>,
    },
    /// The daemon holds the profile's state; it has to stop first.
    DaemonRunning,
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
            Self::UnknownProfile { requested, known } if known.is_empty() => {
                write!(f, "no profile '{requested}': there is no profile yet")
            }
            Self::UnknownProfile { requested, known } => write!(
                f,
                "no profile '{requested}' (profiles: {})",
                known.join(", ")
            ),
            Self::DaemonRunning => write!(
                f,
                "the daemon is running and holds the profile's sync state; stop it first \
                 (vapor service stop), remove the profile, then start it again"
            ),
            Self::Declined => write!(f, "nothing was changed"),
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
    /// The limits that the daemon applies, merged from the global
    /// groups and those of the enabled profiles, as the daemon merges
    /// them, each with the profile it comes from.
    pub in_effect: LimitsInEffect,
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
                profile.provider,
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
    }
}

/// The entry of a profile in the `profiles` list. The implicit
/// `default` profile has none.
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

/// `vapor profiles list`.
pub fn list(config_path: &Path) -> ProfilesListReport {
    let load = vapor_shared::config::load_from(config_path);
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
            .map(|profile| row(profile, &load.config))
            .collect(),
        problems,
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
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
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
}

impl AddOutcome {
    pub fn render_text(&self) -> String {
        let profile = &self.profile;
        let mut out = format!(
            "Added profile {}: {} -> {} ({}, {}).\n",
            profile.id,
            profile.local_root.as_deref().unwrap_or_default(),
            profile.cloud_root.as_deref().unwrap_or_default(),
            profile.provider,
            profile.sync_mode,
        );
        out.push_str("A running daemon starts it within a few seconds.\n");
        if let Some(command) = &self.sign_in {
            out.push_str(&format!("Sign in to {}: {command}\n", profile.provider));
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
        io::stdin().lock().read_line(&mut answer)?;
        Ok(answer.trim().to_string())
    }
}

impl Prompter for TerminalPrompter {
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

/// The ids of the profiles that `vapor.json` names now.
pub fn profile_ids(config_path: &Path) -> Vec<String> {
    list(config_path)
        .profiles
        .into_iter()
        .map(|profile| profile.id)
        .collect()
}

/// An id to offer for a profile of the folder `local`: the folder's
/// name when it can be an id, a numbered one otherwise.
fn suggested_id(local: &str, taken: &[String]) -> String {
    let from_folder: String = Path::new(local.trim())
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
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
    let from_folder = from_folder.trim_matches('-').to_string();
    if profile_id_problem(&from_folder).is_none() && !taken.contains(&from_folder) {
        return from_folder;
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

pub fn ask_local(prompter: &mut dyn Prompter) -> io::Result<String> {
    prompter.ask(
        "Folder on this device",
        constants::filtering::DEFAULT_LOCAL_ROOT,
    )
}

pub fn ask_cloud(prompter: &mut dyn Prompter, provider: &str) -> io::Result<String> {
    prompter.ask(
        "Folder in the cloud",
        constants::filtering::default_cloud_root(provider),
    )
}

pub fn ask_mode(prompter: &mut dyn Prompter) -> io::Result<String> {
    prompter.ask(
        &format!("Sync mode ({})", constants::sync_mode::ALL.join(", ")),
        constants::sync_mode::DEFAULT,
    )
}

/// Fills what the request leaves open by asking, with the default that
/// a plain `add` would take as the suggestion. `taken` holds the ids of
/// the profiles that exist: next to one of them the new profile needs
/// an id of its own, so that is asked too.
pub fn ask_for_missing(
    request: AddRequest,
    taken: &[String],
    prompter: &mut dyn Prompter,
) -> Result<AddRequest, ProfilesError> {
    let provider = match request.provider {
        Some(provider) => provider,
        None => ask_provider(prompter)?,
    };
    let local = match request.local {
        Some(local) => local,
        None => ask_local(prompter)?,
    };
    let cloud = match request.cloud {
        Some(cloud) => cloud,
        None => ask_cloud(prompter, &provider)?,
    };
    let mode = match request.mode {
        Some(mode) => mode,
        None => ask_mode(prompter)?,
    };
    let id = match request.id {
        Some(id) => Some(id),
        None if taken.is_empty() => None,
        None => Some(prompter.ask(
            "Id of the new profile (lowercase letters, digits, `-`, `_`)",
            &suggested_id(&local, taken),
        )?),
    };
    Ok(AddRequest {
        id,
        provider: Some(provider),
        local: Some(local),
        cloud: Some(cloud),
        mode: Some(mode),
        ..request
    })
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
    /// The local root as the daemon holds it: canonical. A one-way
    /// question and its confirmation are about exactly that path.
    fn local_as_the_daemon_holds_it(&self) -> PathBuf {
        vapor_shared::paths::canonicalize_ahead(&self.local_resolved)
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
    let cloud = if provider == constants::provider::FILESYSTEM {
        full_path(&cloud)
    } else {
        cloud
    };

    // The same checks, the same resolution, and the same overlap rule
    // the daemon runs.
    let candidate = VaporConfig {
        provider: provider.clone(),
        local_root: Some(local.clone()),
        cloud_root: Some(cloud.clone()),
        sync_mode: mode_text,
        ..VaporConfig::default()
    };
    let scope = vapor_daemon::sync_directories::resolve_with_config(&candidate);
    if let Some(problem) = vapor_daemon::profiles::scope_problem(&candidate, &scope) {
        return invalid(problem);
    }
    let Some(local_resolved) = scope.local_root else {
        return invalid(format!(
            "the local folder {local} is not usable: it has to be a folder path"
        ));
    };
    if provider == constants::provider::FILESYSTEM
        && let Some(reason) = vapor_daemon::sync_directories::filesystem_roots_overlap(
            &local_resolved,
            &scope.cloud_root,
        )
    {
        return invalid(format!("invalid sync directories: {reason}"));
    }
    if let Some(problem) = vapor_daemon::profiles::neighbour_problem(
        existing,
        &provider,
        &local_resolved,
        &scope.cloud_root,
        scope.sync_mode,
    ) {
        return invalid(problem);
    }
    Ok(PlannedProfile {
        id,
        name,
        provider,
        local,
        cloud,
        mode,
        local_resolved,
        cloud_resolved: scope.cloud_root,
    })
}

/// `name` trimmed, when it can stand in a row of a list.
fn checked_name(name: &str) -> Result<String, ProfilesError> {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(ProfilesError::Invalid(
            "a profile name has one or more characters, on one line".to_string(),
        ));
    }
    Ok(name.to_string())
}

/// Whether a one-way profile still waits for the answer to its
/// data-loss question. The daemon holds such a profile, so a setup that
/// called it done would report a sync that does not run. No state
/// database means nobody was asked yet. A database that cannot be read
/// says nothing, and `vapor status` stays the place that tells.
pub fn one_way_waits(storage: &ProfileStorage, profile: &ResolvedProfile) -> bool {
    let mode = profile.scope.sync_mode;
    let Some(local_root) = profile.scope.local_root.as_deref() else {
        return false;
    };
    if mode == SyncMode::TwoWay {
        return false;
    }
    let database =
        vapor_shared::runtime_paths::profile_database_path_in(&storage.state, &profile.id);
    if !database.exists() {
        return true;
    }
    vapor_daemon::state_db::DurableStateDb::open(&database)
        .and_then(|state_db| {
            vapor_daemon::one_way::acknowledged(
                &state_db,
                mode,
                &vapor_shared::paths::canonicalize_ahead(local_root),
                &profile.scope.cloud_root,
            )
        })
        .is_ok_and(|acknowledged| !acknowledged)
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
/// profile gets and its cloud folder as the daemon resolves it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Preview {
    pub id: String,
    pub provider: String,
    pub cloud_root: String,
}

/// Plans a request and writes nothing. It refuses what [`add`] refuses,
/// so a setup that asks more questions after the folders learns of a
/// bad folder before it asks them.
pub fn preview(config_path: &Path, request: &AddRequest) -> Result<Preview, ProfilesError> {
    use vapor_shared::runtime_paths::with_config_lock;
    let planned = with_config_lock(config_path, || plan_on_disk(config_path, request))?.planned;
    Ok(Preview {
        id: planned.id,
        provider: planned.provider,
        cloud_root: planned.cloud_resolved,
    })
}

/// The profile the request gives with `vapor.json` as it is now, and
/// what writing it needs.
struct PlanOnDisk {
    planned: PlannedProfile,
    document: Map<String, Value>,
    config: VaporConfig,
}

/// Plans the request against the file on disk. The caller holds the
/// configuration lock.
fn plan_on_disk(config_path: &Path, request: &AddRequest) -> Result<PlanOnDisk, ProfilesError> {
    let document = read_document(config_path)?;
    let load = vapor_shared::config::load_from(config_path);
    // A file the daemon refuses stays refused with one more profile in
    // it, and a `profiles` value of the wrong shape would be replaced.
    let problems = vapor_daemon::profiles::unusable_configuration(&load);
    if !problems.is_empty() {
        return Err(ProfilesError::UnreadableConfig(problems.join("; ")));
    }
    let existing = vapor_daemon::profiles::resolve_profiles(&load.config);
    let planned = plan(&existing, request)?;
    Ok(PlanOnDisk {
        planned,
        document,
        config: load.config,
    })
}

/// `raw` as a full path: a `~` path and an absolute path stay as they
/// are; a relative path is anchored at the current directory.
fn full_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "~" || trimmed.starts_with("~/") || Path::new(trimmed).is_absolute() {
        return trimmed.to_string();
    }
    std::path::absolute(trimmed)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| trimmed.to_string())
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
/// an install goes into the top-level keys (the implicit `default`
/// profile), unless it has a name: those keys hold none, so it goes
/// into the `profiles` list. A profile next to others goes into the
/// list too, and an implicit profile moves into the list with it, so it
/// stays a profile.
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
/// no list whose top-level roots name the implicit `default` profile
/// gives a list with that profile in it: only an entry of the list can
/// stand next to another profile, or carry a name or an `enabled` of
/// its own. The entry takes the roots, the provider, and the mode of
/// that profile, and they leave the top level in the same write, so the
/// entry is the one place that holds them.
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

/// `vapor profiles add`. `prompter` is given on a terminal: it confirms
/// a one-way mode here, so the daemon does not have to ask.
pub fn add(
    config_path: &Path,
    storage: &ProfileStorage,
    request: &AddRequest,
    prompter: Option<&mut dyn Prompter>,
    now: SystemTime,
) -> Result<AddOutcome, ProfilesError> {
    use vapor_shared::runtime_paths::with_config_lock;
    // The question waits for a person. It is asked with the lock
    // released: the app, `vapor config set`, and the daemon write the
    // same file, and each would wait for the answer.
    let mut confirmed = None;
    if let Some(prompter) = prompter {
        let planned = with_config_lock(config_path, || plan_on_disk(config_path, request))?.planned;
        if planned.mode != SyncMode::TwoWay {
            let question = vapor_daemon::one_way::question(
                planned.mode,
                &planned.local_as_the_daemon_holds_it(),
                &planned.cloud_resolved,
            );
            if !prompter.confirm(&question)? {
                return Err(ProfilesError::Declined);
            }
            confirmed = Some(planned);
        }
    }
    let planned = with_config_lock(config_path, || {
        let PlanOnDisk {
            planned,
            mut document,
            config,
            ..
        } = plan_on_disk(config_path, request)?;
        if confirmed.as_ref().is_some_and(|asked| *asked != planned) {
            // The answer was about another mirror than the file gives now.
            return Err(ProfilesError::Invalid(
                "vapor.json changed while the question was open; run the command again".to_string(),
            ));
        }
        write_profile(&mut document, &config, &planned);
        vapor_shared::runtime_paths::write_config_document(config_path, &Value::Object(document))?;
        Ok(planned)
    })?;

    let one_way = if planned.mode == SyncMode::TwoWay {
        None
    } else if confirmed.is_some() {
        // The user said yes above: record it where the daemon looks.
        let database =
            vapor_shared::runtime_paths::profile_database_path_in(&storage.state, &planned.id);
        match vapor_daemon::state_db::DurableStateDb::open(&database) {
            Ok(mut state_db) => vapor_daemon::one_way::acknowledge(
                &mut state_db,
                planned.mode,
                &planned.local_as_the_daemon_holds_it(),
                &planned.cloud_resolved,
                now,
            )
            .map(|()| Some("confirmed"))
            .unwrap_or(Some("asks")),
            Err(_) => Some("asks"),
        }
    } else {
        Some("asks")
    };
    let sign_in = constants::provider::SIGN_IN_REQUIRED
        .contains(&planned.provider.as_str())
        .then(|| format!("vapor auth login --profile {}", planned.id));
    Ok(AddOutcome {
        profile: ProfileRow {
            id: planned.id.clone(),
            name: planned.name.clone().unwrap_or_else(|| planned.id.clone()),
            provider: planned.provider.clone(),
            local_root: Some(planned.local_resolved.display().to_string()),
            cloud_root: Some(planned.cloud_resolved.clone()),
            sync_mode: planned.mode.as_config_value().to_string(),
            enabled: true,
            resource_limits: None,
            idle_boost: None,
            problem: None,
        },
        sign_in,
        one_way,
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

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeOutcome {
    /// The profile as it is after the command.
    pub profile: ProfileRow,
    /// `false` when the profile was already as the command asks, and
    /// nothing was written.
    pub changed: bool,
    #[serde(skip)]
    change: Change,
    /// What a `set` changed: the folders, the provider, or the mode,
    /// for which the daemon starts the profile again, and the limits,
    /// which it takes while the profile runs.
    #[serde(skip)]
    scope_changed: bool,
    #[serde(skip)]
    limits_changed: bool,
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
                        profile.provider,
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
                change: change.clone(),
                scope_changed: false,
                limits_changed: false,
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
                 {provider} with it: --provider {provider} --cloud <path>",
                current.provider_kind.trim()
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
        let changed = after
            .iter()
            .find(|profile| profile.id == profile_id)
            .ok_or_else(|| {
                ProfilesError::UnreadableConfig(format!(
                    "profile '{profile_id}' is not in the edited file"
                ))
            })?;
        let mut scope_changed = false;
        let mut limits_changed = false;
        if matches!(change, Change::Set(_)) {
            check_as_add_does(changed, &after)?;
            // What reads the same to the daemon is no change: another
            // spelling of a path composes no profile again.
            scope_changed = changed.provider_kind.trim() != current.provider_kind.trim()
                || changed.scope != current.scope
                || changed.invalid != current.invalid;
            limits_changed =
                own_limits(&after_config, profile_id) != own_limits(&load.config, profile_id);
            if !scope_changed && !limits_changed {
                return Ok(outcome(current, &load.config, false));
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
            not_as_written,
            ..outcome(changed, &after_config, true)
        })
    })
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
/// changed, whatever the profile was before the change and whether it
/// is enabled or not: a profile that cannot run, a local folder that is
/// no folder, a provider that Vapor does not have, two folders of the
/// `filesystem` provider that overlap, and a folder that cannot stand
/// next to the one of another profile.
fn check_as_add_does(
    changed: &ResolvedProfile,
    profiles: &[ResolvedProfile],
) -> Result<(), ProfilesError> {
    let id = &changed.id;
    let invalid = |reason: String| Err(ProfilesError::Invalid(reason));
    if let Some(problem) = &changed.invalid {
        return invalid(format!("profile {id} cannot run: {problem}"));
    }
    let Some(local) = &changed.scope.local_root else {
        return invalid(format!(
            "the local folder of profile {id} is not usable: it has to be a folder path"
        ));
    };
    let provider = known_provider(&changed.provider_kind)?;
    let provider = provider.as_str();
    if provider == constants::provider::FILESYSTEM
        && let Some(reason) = vapor_daemon::sync_directories::filesystem_roots_overlap(
            local,
            &changed.scope.cloud_root,
        )
    {
        return invalid(format!("invalid sync directories: {reason}"));
    }
    let others: Vec<ResolvedProfile> = profiles
        .iter()
        .filter(|profile| profile.id != *id)
        .cloned()
        .collect();
    match vapor_daemon::profiles::neighbour_problem(
        &others,
        provider,
        local,
        &changed.scope.cloud_root,
        changed.scope.sync_mode,
    ) {
        Some(problem) => invalid(format!("profile {id} cannot run: {problem}")),
        None => Ok(()),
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

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveOutcome {
    pub removed: String,
    /// The folders stay where they are; this names them.
    pub local_root: Option<String>,
    pub cloud_root: Option<String>,
    /// Where the files Vapor removed for this profile still are, when
    /// its trash holds any. The daemon deletes each one when its
    /// retention time ends, as it does for a profile that runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trash: Option<String>,
}

impl RemoveOutcome {
    pub fn render_text(&self) -> String {
        let mut out = format!(
            "Removed profile {}. Vapor forgot its sync state and its sign-in. \
             The files stay: {} and {}.\n",
            self.removed,
            self.local_root.as_deref().unwrap_or("(no local folder)"),
            self.cloud_root.as_deref().unwrap_or("(no cloud folder)"),
        );
        if let Some(trash) = &self.trash {
            out.push_str(&format!(
                "Files that Vapor removed for this profile are still in {trash}. \
                 Vapor deletes each one when its trash retention time ends; \
                 copy out what you still need.\n"
            ));
        }
        out
    }
}

/// The question `remove` asks on a terminal.
pub fn remove_question(profile: &ProfileRow) -> String {
    if profile.problem.as_deref() == Some(LEFT_THE_CONFIGURATION) {
        return format!(
            "Profile {} is not in vapor.json any more. Remove what Vapor still keeps about it \
             (its sync state and its sign-in)? No file is touched.",
            profile.id
        );
    }
    format!(
        "Remove profile {}? Vapor stops syncing {} with {}. The files on both sides stay.",
        profile.id,
        profile.local_root.as_deref().unwrap_or("its local folder"),
        profile.cloud_root.as_deref().unwrap_or("its cloud folder"),
    )
}

/// What a row says about a profile that `vapor.json` no longer names
/// while its sync state is still on disk.
const LEFT_THE_CONFIGURATION: &str = "not in vapor.json; only its sync state is left";

/// The profile `profile_id` when `vapor.json` no longer names it and
/// its state is still on disk: what a hand edit of the file leaves.
fn leftover_profile(storage: &ProfileStorage, profile_id: &str) -> Option<ProfileRow> {
    if !is_valid_profile_id(profile_id) {
        return None;
    }
    let database =
        vapor_shared::runtime_paths::profile_database_path_in(&storage.state, profile_id);
    let state_is_there = if profile_id == constants::profile::DEFAULT_PROFILE_ID {
        database.exists()
    } else {
        database.parent().is_some_and(Path::exists)
    };
    state_is_there.then(|| ProfileRow {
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
    })
}

/// `vapor profiles remove`: takes the profile out of `vapor.json` and
/// deletes its sync state and its credentials. The user's folders are
/// never touched. The daemon has to be stopped: it holds the state.
///
/// A profile that `vapor.json` no longer names, with its state still on
/// disk, is removed the same way: there is nothing to take out of the
/// file, and the state and the credentials go.
///
/// `open_secrets` is called only when the profile can own a credential:
/// its provider has an account, or the provider is not known any more.
pub fn remove(
    config_path: &Path,
    storage: &ProfileStorage,
    profile_id: &str,
    daemon_running: bool,
    open_secrets: &dyn Fn() -> Arc<dyn vapor_platform::SecretStore>,
    confirm: &mut dyn FnMut(&ProfileRow) -> io::Result<bool>,
) -> Result<RemoveOutcome, ProfilesError> {
    use constants::config as keys;
    // With a file that cannot name profiles, "the profile is not in
    // vapor.json" is not known, and its state must not go as a leftover.
    let load = vapor_shared::config::load_from(config_path);
    let problems = vapor_daemon::profiles::unusable_configuration(&load);
    if !problems.is_empty() {
        return Err(ProfilesError::UnreadableConfig(problems.join("; ")));
    }
    let report = list(config_path);
    let configured = report
        .profiles
        .iter()
        .find(|profile| profile.id == profile_id)
        .cloned()
        // An entry whose id no profile can have is in the file too.
        .or_else(|| {
            written_entry(&load.config, profile_id)
                .filter(|_| is_valid_profile_id(profile_id))
                .map(|entry| row(&resolve_entry(&load.config, entry), &load.config))
        });
    let in_configuration = configured.is_some();
    let Some(profile) = configured.or_else(|| leftover_profile(storage, profile_id)) else {
        return Err(ProfilesError::UnknownProfile {
            requested: profile_id.to_string(),
            known: report.profiles.iter().map(|p| p.id.clone()).collect(),
        });
    };
    if daemon_running {
        return Err(ProfilesError::DaemonRunning);
    }
    if !confirm(&profile)? {
        return Err(ProfilesError::Declined);
    }
    if in_configuration {
        vapor_shared::runtime_paths::with_config_lock(config_path, || {
            let mut document = read_document(config_path)?;
            let list_entries = match document.get(keys::KEY_PROFILES) {
                Some(Value::Array(list)) => list.clone(),
                _ => Vec::new(),
            };
            if list_entries.is_empty() {
                // The implicit profile: its two roots are what make it one.
                document.remove(keys::KEY_LOCAL_ROOT);
                document.remove(keys::KEY_CLOUD_ROOT);
                document.remove(keys::KEY_SYNC_MODE);
            } else {
                let kept: Vec<Value> = list_entries
                    .into_iter()
                    .filter(|entry| {
                        entry[constants::profile::KEY_ID].as_str().map(str::trim)
                            != Some(profile_id)
                    })
                    .collect();
                if kept.is_empty() {
                    document.remove(keys::KEY_PROFILES);
                } else {
                    document.insert(keys::KEY_PROFILES.to_string(), Value::Array(kept));
                }
            }
            vapor_shared::runtime_paths::write_config_document(
                config_path,
                &Value::Object(document),
            )
            .map_err(ProfilesError::Io)
        })?;
    }
    let may_hold_a_credential = !in_configuration
        || constants::provider::SIGN_IN_REQUIRED.contains(&profile.provider.as_str());
    let secrets = may_hold_a_credential.then(open_secrets);
    vapor_daemon::profiles::forget_profile(&storage.state, profile_id, secrets.as_deref())?;
    let trash = storage.trash.join(profile_id);
    let trash_holds_files = std::fs::read_dir(&trash)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false);
    Ok(RemoveOutcome {
        removed: profile.id,
        local_root: profile.local_root,
        cloud_root: profile.cloud_root,
        trash: trash_holds_files.then(|| trash.display().to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn config_path(temp: &TempDir) -> PathBuf {
        temp.path().join("vapor.json")
    }

    fn storage(temp: &TempDir) -> ProfileStorage {
        ProfileStorage {
            state: temp.path().join("state"),
            trash: temp.path().join("trash"),
        }
    }

    /// The secret store of a profile that must have none.
    fn no_secrets() -> Arc<dyn vapor_platform::SecretStore> {
        panic!("a profile whose provider has no account must not open the secret store")
    }

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_750_000_000)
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

    #[test]
    fn the_first_add_writes_the_top_level_scope() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let outcome =
            add(&path, &storage(&temp), &request(&temp, "home"), None, now()).expect("add");
        assert_eq!(outcome.profile.id, "default");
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
        let outcome = add(&path, &storage(&temp), &first, None, now()).expect("add");
        assert_eq!(outcome.profile.id, "default");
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
        let refused =
            add(&path, &storage(&temp), &named("Work\nfiles"), None, now()).expect_err("refused");
        assert!(refused.to_string().contains("on one line"), "{refused}");
        assert!(!path.exists(), "a refused profile writes nothing");

        let added = add(&path, &storage(&temp), &named("  Work "), None, now()).expect("add");
        assert_eq!(added.profile.name, "Work");
    }

    #[test]
    fn a_second_profile_keeps_the_first_one() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(&path, &storage(&temp), &request(&temp, "home"), None, now()).expect("first");
        let needs_id =
            add(&path, &storage(&temp), &request(&temp, "work"), None, now()).expect_err("no id");
        assert!(needs_id.to_string().contains("--id"), "{needs_id}");

        let second = AddRequest {
            id: Some("work".to_string()),
            name: Some("Work files".to_string()),
            ..request(&temp, "work")
        };
        let outcome = add(&path, &storage(&temp), &second, None, now()).expect("second");
        assert_eq!(outcome.profile.name, "Work files");

        let listed = list(&path);
        let ids: Vec<&str> = listed.profiles.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["default", "work"], "the first profile stays");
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
                change(path, "default", &Change::Disable).expect("disable");
            },
            |path, _| {
                change(path, "default", &Change::Rename("Home".to_string())).expect("rename");
            },
            |path, _| {
                let limits = Settings {
                    limits: vec![(LimitField::CpuPercent, "5".to_string())],
                    ..Settings::default()
                };
                change(path, "default", &Change::Set(limits)).expect("set");
            },
            |path, temp| {
                let second = AddRequest {
                    id: Some("work".to_string()),
                    ..request(temp, "work")
                };
                add(path, &storage(temp), &second, None, now()).expect("second add");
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
            add(&path, &storage(&temp), &first, None, now()).expect("first");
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
        let outcome = add(&path, &storage(&temp), &second, None, now()).expect("add");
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
            let error = add(&path, &storage(&temp), &request, None, now()).expect_err(expected);
            assert!(error.to_string().contains(expected), "{error}");
        }
        assert!(!path.exists(), "a refused add writes nothing");
    }

    #[test]
    fn add_refuses_a_local_folder_inside_the_folder_of_another_profile() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let first = request(&temp, "home");
        add(&path, &storage(&temp), &first, None, now()).expect("first");
        let before = std::fs::read_to_string(&path).expect("read");

        let nested = AddRequest {
            id: Some("work".to_string()),
            local: Some(format!("{}/work", first.local.clone().unwrap())),
            ..request(&temp, "work")
        };
        let error = add(&path, &storage(&temp), &nested, None, now())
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
        let error = add(&path, &storage(&temp), &mirror, None, now())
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
        let error = add(&path, &storage(&temp), &inside, None, now())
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
        add(&path, &storage(&temp), &shared, None, now()).expect("the same folder");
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
            None,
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
            None,
            now(),
        )
        .expect("add");
        assert_eq!(outcome.profile.cloud_root.as_deref(), Some("/Vapor"));
        assert_eq!(
            outcome.sign_in.as_deref(),
            Some("vapor auth login --profile default")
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
            let refused = add(&path, &storage(&temp), &incomplete, None, now())
                .expect_err("a suggestion that nobody saw is no choice");
            assert!(
                refused
                    .to_string()
                    .contains("--local <path> --cloud <path>"),
                "{refused}"
            );
            assert!(!path.exists(), "nothing is written");
        }
        add(&path, &storage(&temp), &both, None, now()).expect("both folders given");
    }

    #[test]
    fn with_no_flags_the_setup_asks_and_an_empty_answer_takes_the_suggestion() {
        let mut prompter = Scripted::new(&["", "/tmp/vapor-test-local", "", "push-only"]);
        let filled = ask_for_missing(AddRequest::default(), &[], &mut prompter).expect("answers");
        assert_eq!(filled.id, None, "the first profile needs no id");
        assert_eq!(filled.provider.as_deref(), Some("filesystem"));
        assert_eq!(filled.local.as_deref(), Some("/tmp/vapor-test-local"));
        assert_eq!(filled.cloud.as_deref(), Some("~/cloud/Vapor"));
        assert_eq!(filled.mode.as_deref(), Some("push-only"));
        assert_eq!(prompter.asked.len(), 4);

        // A flag that was given is not asked again.
        let mut prompter = Scripted::new(&["", "", ""]);
        let filled = ask_for_missing(
            AddRequest {
                provider: Some("gdrive".to_string()),
                ..AddRequest::default()
            },
            &[],
            &mut prompter,
        )
        .expect("answers");
        assert_eq!(
            filled.cloud.as_deref(),
            Some("/Vapor"),
            "the provider's suggestion"
        );
        assert_eq!(prompter.asked.len(), 3);

        // Next to a profile that exists, the new one needs an id: it is
        // asked, and the folder's name is the suggestion.
        let taken = ["default".to_string()];
        let mut prompter = Scripted::new(&["", "", "", "", ""]);
        let filled = ask_for_missing(
            AddRequest {
                local: Some("/tmp/vapor-test/Work Files".to_string()),
                ..AddRequest::default()
            },
            &taken,
            &mut prompter,
        )
        .expect("answers");
        assert_eq!(filled.id.as_deref(), Some("work-files"));
        assert!(
            prompter
                .asked
                .last()
                .expect("asked")
                .contains("Id of the new profile")
        );
        assert_eq!(prompter.asked.len(), 4, "the folder was given");
        assert_eq!(suggested_id("/tmp/default", &taken), "profile-2");
        assert_eq!(suggested_id("/", &taken), "profile-2");
        assert_eq!(suggested_id("/tmp/daemon", &taken), "profile-2");

        // An id that was given is not asked.
        let mut prompter = Scripted::new(&["", "", "", ""]);
        let filled = ask_for_missing(
            AddRequest {
                id: Some("work".to_string()),
                ..AddRequest::default()
            },
            &taken,
            &mut prompter,
        )
        .expect("answers");
        assert_eq!(filled.id.as_deref(), Some("work"));
        assert_eq!(prompter.asked.len(), 4);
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
        let outcome = add(
            &path,
            &storage(&temp),
            &AddRequest {
                mode: Some("push-only".to_string()),
                ..request(&temp, "mirror")
            },
            Some(&mut prompter),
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
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let work_state = storage(&temp).state.join("profiles").join("work");
        std::fs::create_dir_all(&work_state).expect("state");
        std::fs::write(work_state.join("vapor.sqlite"), b"state").expect("state");
        let mut yes = |_: &ProfileRow| Ok(true);
        let wrong_shape = r#"{ "profiles": { "id": "work", "localRoot": "/tmp/vapor-test-w" } }"#;
        let not_json = r#"{ "profiles": [ { "id": "work", "#;

        for contents in [wrong_shape, not_json] {
            std::fs::write(&path, contents).expect("write");
            let refused = add(&path, &storage(&temp), &request(&temp, "home"), None, now())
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
            let refused = remove(&path, &storage(&temp), "work", false, &no_secrets, &mut yes)
                .expect_err("the file cannot say whether it names the profile");
            assert!(
                matches!(refused, ProfilesError::UnreadableConfig(_)),
                "{refused}"
            );
            assert!(work_state.join("vapor.sqlite").exists());
        }
    }

    #[test]
    fn a_one_way_profile_asks_on_a_terminal_and_leaves_it_to_the_daemon_elsewhere() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let one_way = AddRequest {
            mode: Some("pull-only".to_string()),
            ..request(&temp, "mirror")
        };

        // No terminal: the profile is written, and the daemon will ask.
        let outcome = add(&path, &storage(&temp), &one_way, None, now()).expect("add");
        assert_eq!(outcome.one_way, Some("asks"));
        assert!(outcome.render_text().contains("vapor decisions list"));
        std::fs::remove_file(&path).expect("reset");

        // On a terminal a "no" writes nothing.
        let mut no = Scripted::new(&["n"]);
        let declined =
            add(&path, &storage(&temp), &one_way, Some(&mut no), now()).expect_err("declined");
        assert!(matches!(declined, ProfilesError::Declined));
        assert!(no.asked[0].contains("removes each file that is only on this device"));
        assert!(!path.exists());

        // A "yes" is recorded where the daemon looks, so it does not ask.
        let mut yes = Scripted::new(&["y"]);
        let outcome = add(&path, &storage(&temp), &one_way, Some(&mut yes), now()).expect("add");
        assert_eq!(outcome.one_way, Some("confirmed"));
        let state_db = vapor_daemon::state_db::DurableStateDb::open(
            vapor_shared::runtime_paths::profile_database_path_in(&storage(&temp).state, "default"),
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
                outcome.profile.cloud_root.as_deref().expect("cloud"),
            )
            .expect("read")
        );
    }

    #[test]
    fn remove_takes_the_profile_out_and_never_touches_the_folders() {
        use vapor_platform::SecretStore;
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(&path, &storage(&temp), &request(&temp, "home"), None, now()).expect("first");
        let work_local = temp.path().join("work-local");
        add(
            &path,
            &storage(&temp),
            &AddRequest {
                id: Some("work".to_string()),
                provider: Some("gdrive".to_string()),
                local: Some(work_local.display().to_string()),
                cloud: Some("/Work".to_string()),
                ..AddRequest::default()
            },
            None,
            now(),
        )
        .expect("second");
        std::fs::create_dir_all(&work_local).expect("folder");
        std::fs::write(work_local.join("keep.txt"), b"mine").expect("file");

        // What Vapor keeps about the two profiles, and a sign-in under
        // the default profile's name that this install does not own.
        let secrets = Arc::new(vapor_platform::InMemorySecretStore::new());
        for profile in ["work", "default"] {
            secrets
                .set(
                    &vapor_daemon::profiles::secret_key(profile, "gdrive", "token"),
                    "ya29.test",
                )
                .expect("seed");
        }
        let open_secrets = || -> Arc<dyn SecretStore> { secrets.clone() };
        let work_state = storage(&temp).state.join("profiles").join("work");
        std::fs::create_dir_all(&work_state).expect("state");
        std::fs::write(work_state.join("vapor.sqlite"), b"state").expect("state");
        let work_trash = storage(&temp).trash.join("work");
        std::fs::create_dir_all(work_trash.join("entry-1")).expect("trash");
        let mut yes = |_: &ProfileRow| Ok(true);
        let mut no = |_: &ProfileRow| Ok(false);

        let running = remove(
            &path,
            &storage(&temp),
            "work",
            true,
            &open_secrets,
            &mut yes,
        )
        .expect_err("daemon runs");
        assert!(matches!(running, ProfilesError::DaemonRunning));
        let unknown = remove(
            &path,
            &storage(&temp),
            "play",
            false,
            &open_secrets,
            &mut yes,
        )
        .expect_err("unknown");
        assert!(unknown.to_string().contains("default, work"), "{unknown}");
        assert!(matches!(
            remove(
                &path,
                &storage(&temp),
                "work",
                false,
                &open_secrets,
                &mut no
            ),
            Err(ProfilesError::Declined)
        ));
        assert_eq!(list(&path).profiles.len(), 2, "a no changes nothing");
        assert!(work_state.exists(), "a no changes nothing");

        let outcome = remove(
            &path,
            &storage(&temp),
            "work",
            false,
            &open_secrets,
            &mut yes,
        )
        .expect("remove");
        assert_eq!(outcome.removed, "work");
        assert!(work_local.join("keep.txt").exists(), "the files stay");
        assert!(!work_state.exists(), "the sync state goes");
        assert_eq!(
            secrets.list().expect("list"),
            vec![vapor_daemon::profiles::secret_key(
                "default", "gdrive", "token"
            )],
            "the profile's sign-in goes; another profile's stays"
        );
        assert_eq!(
            outcome.trash.as_deref(),
            Some(work_trash.display().to_string().as_str()),
            "the trash stays and the outcome names it"
        );
        assert!(work_trash.join("entry-1").exists());
        let ids: Vec<String> = list(&path).profiles.into_iter().map(|p| p.id).collect();
        assert_eq!(ids, vec!["default"]);

        // The default profile syncs with a plain folder: it has no
        // sign-in, so the secret store is not opened at all.
        let outcome = remove(
            &path,
            &storage(&temp),
            "default",
            false,
            &no_secrets,
            &mut yes,
        )
        .expect("remove the last one");
        assert_eq!(outcome.trash, None);
        let report = list(&path);
        assert!(
            report.profiles.is_empty() && report.problems.is_empty(),
            "{report:?}"
        );
    }

    #[test]
    fn a_profile_that_left_the_file_by_hand_can_still_be_removed() {
        use vapor_platform::SecretStore;
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(&path, &storage(&temp), &request(&temp, "home"), None, now()).expect("first");
        // What a hand edit leaves: state and a sign-in for a profile
        // that the file no longer names.
        let old_state = storage(&temp).state.join("profiles").join("old");
        std::fs::create_dir_all(&old_state).expect("state");
        std::fs::write(old_state.join("vapor.sqlite"), b"state").expect("state");
        let secrets = Arc::new(vapor_platform::InMemorySecretStore::new());
        secrets
            .set(
                &vapor_daemon::profiles::secret_key("old", "gdrive", "token"),
                "ya29.test",
            )
            .expect("seed");
        let open_secrets = || -> Arc<dyn SecretStore> { secrets.clone() };
        let before = std::fs::read_to_string(&path).expect("config");

        let asked = std::cell::RefCell::new(Vec::new());
        let mut yes = |profile: &ProfileRow| {
            asked.borrow_mut().push(remove_question(profile));
            Ok(true)
        };
        let outcome = remove(
            &path,
            &storage(&temp),
            "old",
            false,
            &open_secrets,
            &mut yes,
        )
        .expect("remove the leftover");
        assert_eq!(outcome.removed, "old");
        assert!(
            asked.borrow()[0].contains("not in vapor.json any more"),
            "{:?}",
            asked.borrow()
        );
        assert!(!old_state.exists(), "the state goes");
        assert!(secrets.list().expect("list").is_empty(), "the sign-in goes");
        assert_eq!(
            std::fs::read_to_string(&path).expect("config"),
            before,
            "the profile that is in the file keeps its configuration"
        );

        // A name with nothing behind it is still unknown.
        let unknown = remove(
            &path,
            &storage(&temp),
            "never",
            false,
            &open_secrets,
            &mut yes,
        )
        .expect_err("unknown");
        assert!(matches!(unknown, ProfilesError::UnknownProfile { .. }));
    }

    #[test]
    fn a_profile_whose_id_is_taken_by_vapor_can_still_be_removed() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        for id in ["work", "old"] {
            let request = AddRequest {
                id: Some(id.to_string()),
                ..request(&temp, id)
            };
            add(&path, &storage(&temp), &request, None, now()).expect("add");
        }
        // An install from before the id was taken.
        let taken = constants::timeline::INSTALL_PROFILE_ID;
        let mut before = document(&path);
        before["profiles"][1]["id"] = json!(taken);
        std::fs::write(&path, before.to_string()).expect("write");
        let state = storage(&temp).state.join("profiles").join(taken);
        std::fs::create_dir_all(&state).expect("state");

        let asked = std::cell::RefCell::new(String::new());
        let outcome = remove(
            &path,
            &storage(&temp),
            taken,
            false,
            &no_secrets,
            &mut |profile| {
                *asked.borrow_mut() = remove_question(profile);
                Ok(true)
            },
        )
        .expect("remove");
        assert!(
            asked.borrow().contains("Vapor stops syncing") && asked.borrow().contains("old-local"),
            "{}",
            asked.borrow()
        );
        assert_eq!(outcome.removed, taken);
        assert!(!state.exists(), "the state goes");
        let report = list(&path);
        assert!(report.problems.is_empty(), "{report:?}");
        assert_eq!(report.profiles.len(), 1);
        assert_eq!(report.profiles[0].id, "work");
    }

    fn document(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json")
    }

    #[test]
    fn disable_enable_and_rename_edit_one_profile_and_keep_the_rest_of_the_file() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(&path, &storage(&temp), &request(&temp, "home"), None, now()).expect("first");
        let work = AddRequest {
            id: Some("work".to_string()),
            ..request(&temp, "work")
        };
        add(&path, &storage(&temp), &work, None, now()).expect("second");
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
            "no profile 'nope' (profiles: default, work)"
        );
    }

    #[test]
    fn set_changes_what_it_is_given_in_one_profile_and_keeps_the_rest() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(&path, &storage(&temp), &request(&temp, "home"), None, now()).expect("first");
        let work = AddRequest {
            id: Some("work".to_string()),
            ..request(&temp, "work")
        };
        add(&path, &storage(&temp), &work, None, now()).expect("second");
        let home_entry = document(&path)["profiles"][0].clone();
        let work_before = list(&path).profiles[1].clone();

        let moved = temp.path().join("work-moved").display().to_string();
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
        for (settings, says) in [
            (
                Settings {
                    provider: Some("dropbox".to_string()),
                    ..Settings::default()
                },
                "dropbox",
            ),
            (
                Settings {
                    mode: Some("mirror".to_string()),
                    ..Settings::default()
                },
                "mirror",
            ),
            (Settings::default(), "nothing to change"),
            (
                Settings {
                    local: Some("  ".to_string()),
                    ..Settings::default()
                },
                "the local folder is empty",
            ),
            (
                Settings {
                    local: home_local.map(|home| format!("{home}/inside")),
                    ..Settings::default()
                },
                "home",
            ),
            (
                Settings {
                    cloud: Some(moved.clone()),
                    ..Settings::default()
                },
                "invalid sync directories",
            ),
        ] {
            let refused = set(settings.clone()).expect_err("refused");
            assert!(
                matches!(refused, ProfilesError::Invalid(_)) && refused.to_string().contains(says),
                "{settings:?}: {refused}"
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
        add(&path, &storage(&temp), &request(&temp, "home"), None, now()).expect("first");
        let work = AddRequest {
            id: Some("work".to_string()),
            mode: Some("push-only".to_string()),
            ..request(&temp, "work")
        };
        add(&path, &storage(&temp), &work, None, now()).expect("second");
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

        let refused = |settings: Settings, says: &str| {
            let error = set(settings.clone()).expect_err("refused");
            assert!(
                matches!(error, ProfilesError::Invalid(_)) && error.to_string().contains(says),
                "{settings:?}: {error}"
            );
            assert_eq!(std::fs::read_to_string(&path).expect("read"), before);
        };
        // A local folder that is a file.
        refused(
            Settings {
                local: Some(a_file.display().to_string()),
                ..Settings::default()
            },
            "not usable",
        );
        // Another provider with the cloud folder of this one.
        refused(
            Settings {
                provider: Some("gdrive".to_string()),
                ..Settings::default()
            },
            "--provider gdrive --cloud <path>",
        );
        // A profile that is disabled is checked like one that runs.
        change(&path, "work", &Change::Disable).expect("disable");
        let before = std::fs::read_to_string(&path).expect("read");
        let refused = |settings: Settings, says: &str| {
            let error = set(settings.clone()).expect_err("refused");
            assert!(
                matches!(error, ProfilesError::Invalid(_)) && error.to_string().contains(says),
                "{settings:?}: {error}"
            );
            assert_eq!(std::fs::read_to_string(&path).expect("read"), before);
        };
        refused(
            Settings {
                local: Some(format!("{home_local}/inside")),
                ..Settings::default()
            },
            "overlaps the one of profile `default`",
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

    #[test]
    fn set_changes_the_first_profile_of_an_install_and_writes_a_relative_folder_in_full() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(&path, &storage(&temp), &request(&temp, "home"), None, now()).expect("first");
        assert!(
            document(&path).get("profiles").is_none(),
            "the first profile is the top-level keys"
        );

        let outcome = change(
            &path,
            "default",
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
        change(&path, "default", &Change::Disable).expect("disable");
        let disabled = change(
            &path,
            "default",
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
        assert!(text.contains("vapor profiles enable default"), "{text}");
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

    #[test]
    fn set_changes_the_limits_of_one_profile_and_takes_them_away_again() {
        use LimitField::*;
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        add(&path, &storage(&temp), &request(&temp, "home"), None, now()).expect("first");
        let work = AddRequest {
            id: Some("work".to_string()),
            ..request(&temp, "work")
        };
        add(&path, &storage(&temp), &work, None, now()).expect("second");
        let home_entry = document(&path)["profiles"][0].clone();
        let set = |settings: Settings| change(&path, "work", &Change::Set(settings));
        let work_entry = || document(&path)["profiles"][1].clone();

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
        add(&path, &storage(&temp), &request(&temp, "home"), None, now()).expect("first");
        let before = list(&path).profiles[0].clone();
        let set = |settings: Settings| change(&path, "default", &Change::Set(settings));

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
        change(&path, "default", &Change::Disable).expect("disable");
        let disabled = set(limits(&[(LimitField::CpuPercent, "3")])).expect("set");
        let text = disabled.render_text();
        assert!(
            text.contains("is disabled, so its limits do not count")
                && text.contains("vapor profiles enable default"),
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
        add(&path, &storage(&temp), &request(&temp, "home"), None, now()).expect("first");
        assert!(document(&path).get("profiles").is_none());
        let before = list(&path).profiles[0].clone();

        let disabled = change(&path, "default", &Change::Disable).expect("disable");
        assert_eq!(disabled.profile.id, "default");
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

        change(&path, "default", &Change::Rename("Home".to_string())).expect("rename");
        change(&path, "default", &Change::Enable).expect("enable");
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
        let refused = change(&path, "inner", &Change::Enable).expect_err("overlap");
        assert!(
            refused
                .to_string()
                .starts_with("profile inner cannot run: "),
            "{refused}"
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
        add(&path, &storage(&temp), &request(&temp, "home"), None, now()).expect("first");
        let work = AddRequest {
            id: Some("work".to_string()),
            ..request(&temp, "work")
        };
        add(&path, &storage(&temp), &work, None, now()).expect("second");
        assert!(
            !list(&path).render_text().contains("Limits in effect"),
            "with no limit of a profile the global values need no lines"
        );
        change(&path, "default", &Change::Set(limits(&[(CpuPercent, "5")]))).expect("home");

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
            text.contains(
                "The daemon does not use these limits as written: resourceLimits.cpuPercent 50 \
                 (it uses 5, profile default), idleBoost.cpuPercent 3 (it uses 5, profile \
                 default). See every limit in effect with: vapor profiles list\n"
            ),
            "{text}"
        );
        let report = list(&path);
        let text = report.render_text();
        assert!(
            text.contains(
                "Limits in effect, the most cautious of the global values and those of the \
                 enabled profiles:\n    resourceLimits: cpuPercent 5 (profile default), \
                 memoryPercent 10 (global), bandwidthPercent 25 (global), \
                 concurrentTransfers 4 (profile work)\n    idleBoost: enabled true (global), \
                 minIdleSeconds 300 (global), cpuPercent 5 (profile default), memoryPercent"
            ),
            "{text}"
        );
        assert_eq!(
            serde_json::to_value(&report.in_effect).expect("json"),
            in_effect(&[
                ("resourceLimits.cpuPercent", json!(5), Some("default")),
                ("resourceLimits.concurrentTransfers", json!(4), Some("work")),
                ("idleBoost.cpuPercent", json!(5), Some("default")),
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
        let relaxed = change(
            &path,
            "default",
            &Change::Set(limits(&[(CpuPercent, "40")])),
        )
        .expect("relax");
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
        change(&path, "default", &Change::Disable).expect("disable");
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
            None,
            now(),
        )
        .expect("add");
        assert_eq!(
            serde_json::to_value(&outcome).expect("json"),
            json!({
                "profile": {
                    "id": "default",
                    "name": "default",
                    "provider": "gdrive",
                    "localRoot": local,
                    "cloudRoot": "/Shape",
                    "syncMode": "push-only",
                    "enabled": true
                },
                "signIn": "vapor auth login --profile default",
                "oneWay": "asks"
            })
        );
        assert_eq!(
            serde_json::to_value(list(&path)).expect("json"),
            json!({
                "profiles": [{
                    "id": "default",
                    "name": "default",
                    "provider": "gdrive",
                    "localRoot": local,
                    "cloudRoot": "/Shape",
                    "syncMode": "push-only",
                    "enabled": true
                }],
                "problems": [],
                "inEffect": in_effect(&[])
            })
        );
        assert_eq!(
            serde_json::to_value(
                change(&path, "default", &Change::Rename("Shape".to_string())).expect("rename")
            )
            .expect("json"),
            json!({
                "profile": {
                    "id": "default",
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
            "id": "default",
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
                    "default",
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
                "inEffect": in_effect(&[
                    ("resourceLimits.cpuPercent", json!(5), Some("default")),
                    ("resourceLimits.concurrentTransfers", json!(2), Some("default")),
                    ("idleBoost.enabled", json!(false), Some("default")),
                    ("idleBoost.rampUpSeconds", json!(45), Some("default")),
                ])
            })
        );
        let mut yes = |_: &ProfileRow| Ok(true);
        assert_eq!(
            serde_json::to_value(
                remove(
                    &path,
                    &storage(&temp),
                    "default",
                    false,
                    &|| -> Arc<dyn vapor_platform::SecretStore> {
                        Arc::new(vapor_platform::InMemorySecretStore::new())
                    },
                    &mut yes
                )
                .expect("remove")
            )
            .expect("json"),
            json!({
                "removed": "default",
                "localRoot": local,
                "cloudRoot": "/Shape"
            })
        );
    }
}
