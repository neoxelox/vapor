//! `vapor init`: the first run of an install, from a terminal.
//!
//! One command for everything a first use needs: the profile, the
//! sign-in when the provider has an account, and the background
//! service. It asks what the onboarding of an app asks, in the same
//! order, and a change to one changes the other (`AGENTS.md` §2).
//!
//! On a terminal the last question is whether to start. Before that yes
//! a run writes the sign-in and nothing else: no profile, no folder,
//! and no service. A run that stops keeps the sign-in, and the next one
//! goes on at the folders.
//!
//! Each step reads its state from what is true on the device. So a
//! later run does only what is left, and a run on an install that is
//! set up changes nothing and says so. With no terminal nothing is
//! asked: every answer is an option of the command.

use std::fmt::{self, Display};
use std::io;
use std::path::Path;
use std::time::SystemTime;

use serde::Serialize;
use vapor_daemon::cloud_look::{CloudAnswer, CloudLook, CloudRefusal, CloudRequest, Spelling};
use vapor_daemon::profile_removal::SignInWatch;
use vapor_daemon::root_identity::RootSide;
use vapor_platform::SecretStore;
use vapor_shared::config::{VaporConfig, VaporConfigLoadResult};
use vapor_shared::constants::{self, init as names};

use super::auth::{self, Account, AuthError};
use super::browse::{self, Chosen};
use super::check::{self, CheckRequest, FolderCheck};
use super::cloud::Ask;
use super::decisions::DecisionJson;
use super::mirror::Mirror;
use super::profiles::{
    self, AddRequest, Change, Preview, ProfileRow, ProfileStorage, ProfilesError, Prompter,
    Settings,
};
use super::refusal::Refusal;

/// What `vapor init` was given on the command line.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InitRequest {
    pub name: Option<String>,
    pub provider: Option<String>,
    pub local: Option<String>,
    pub cloud: Option<String>,
    /// How the letters of `cloud` came here.
    pub spelling: Spelling,
    pub mode: Option<String>,
    /// Whether Vapor starts at login. Left out, a terminal asks and a
    /// run with no terminal takes yes.
    pub auto_launch: Option<bool>,
    /// Whether the first sync runs at full speed. Left out, a terminal asks
    /// and a run with no terminal takes yes.
    pub fast_first_sync: Option<bool>,
    /// The user's own answer about lingering, where the platform has
    /// it. Left out, the service step decides.
    pub linger: Option<bool>,
}

impl InitRequest {
    fn names_a_profile(&self) -> bool {
        self.name.is_some()
            || self.provider.is_some()
            || self.local.is_some()
            || self.cloud.is_some()
            || self.mode.is_some()
            || self.fast_first_sync.is_some()
    }
}

/// What is true of the background service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ServiceState {
    Installed,
    NotInstalled,
    /// The user turned auto-launch off.
    Off,
    /// The service cannot be installed here, and why.
    Unavailable(String),
}

/// What `vapor init` does outside `vapor.json` and the secret store.
/// The binary gives the real thing; the tests give a script.
pub trait InitHost {
    /// Whether this run has a way to sign in to `provider`: a terminal
    /// for the browser flow, or a token on stdin.
    fn can_sign_in(&self, provider: &str) -> bool;
    /// Signs in to `provider` and gives the sign-in to store.
    fn sign_in(&mut self, provider: &str) -> Result<auth::NewSignIn, Refusal>;
    /// Tells the daemon, if one runs, that the sign-in of a profile that
    /// it has changed.
    fn sign_in_changed(&mut self, profile: &str);
    /// Looks into the cloud once.
    fn look(&mut self, request: &CloudRequest) -> CloudAnswer;
    fn service(&mut self) -> ServiceState;
    /// Registers the background service and starts the daemon. `Ok`
    /// may carry a line for the user.
    fn install_service(&mut self, linger: Option<bool>) -> Result<Option<String>, String>;
    /// Records that Vapor does not start at login, and removes the
    /// jobs of this install that are registered. `Ok` may carry a line
    /// for the user: what stayed, and why.
    fn decline_service(&mut self) -> Result<Option<String>, String>;
    /// A line for the user, shown as the run goes.
    fn note(&mut self, line: &str);
}

#[derive(Debug)]
pub enum InitError {
    Profiles(ProfilesError),
    Auth(AuthError),
    Io(io::Error),
    /// `vapor.json` is not usable as it is; the text says what to fix.
    Config(String),
}

impl Display for InitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Profiles(error) => write!(f, "{error}"),
            Self::Auth(error) => write!(f, "{error}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::Config(problem) => write!(
                f,
                "vapor.json has a problem: {problem}. Fix the file, then run `vapor init` again"
            ),
        }
    }
}

impl std::error::Error for InitError {}

impl From<InitError> for Refusal {
    fn from(error: InitError) -> Self {
        let code = match error {
            InitError::Profiles(error) => return error.into(),
            InitError::Auth(error) => return error.into(),
            InitError::Io(_) => constants::profile::REFUSED_FAILED,
            InitError::Config(_) => constants::config::REFUSAL_UNREADABLE,
        };
        Self {
            code,
            message: error.to_string(),
        }
    }
}

impl From<ProfilesError> for InitError {
    fn from(error: ProfilesError) -> Self {
        Self::Profiles(error)
    }
}

impl From<AuthError> for InitError {
    fn from(error: AuthError) -> Self {
        Self::Auth(error)
    }
}

impl From<io::Error> for InitError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// One step of the first run: its name, its state (`constants::init`),
/// and what the user has to know about it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitStep {
    pub step: &'static str,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl InitStep {
    fn new(step: &'static str, state: &'static str, detail: Option<String>) -> Self {
        Self {
            step,
            state,
            detail,
        }
    }

    fn settled(&self) -> bool {
        names::SETTLED_STATES.contains(&self.state)
    }
}

/// The daemon's run state, as `vapor status` gives it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonLine {
    pub state: String,
    pub reason: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitReport {
    /// Every step is settled: `vapor init` has nothing left to do.
    pub initialized: bool,
    pub steps: Vec<InitStep>,
    pub profiles: Vec<ProfileRow>,
    /// The data-loss question of the first profile in a one-way mode
    /// that has no answer yet, as `vapor decisions list --json` gives
    /// it. The profile syncs nothing until the answer. Left out when no
    /// question waits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<DecisionJson>,
    /// Left out when no daemon answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon: Option<DaemonLine>,
}

impl InitReport {
    fn of(steps: Vec<InitStep>, profiles: Vec<ProfileRow>) -> Self {
        Self {
            initialized: steps.iter().all(InitStep::settled),
            steps,
            profiles,
            question: None,
            daemon: None,
        }
    }

    pub fn render_text(&self) -> String {
        let mut out = String::from(if self.initialized {
            "Vapor is initialized.\n"
        } else {
            "Vapor is not initialized yet. Run `vapor init` again when the steps below are settled.\n"
        });
        for step in &self.steps {
            out.push_str(&format!("  {}: {}", step.step, step.state));
            if let Some(detail) = &step.detail {
                out.push_str(&format!(" ({detail})"));
            }
            out.push('\n');
        }
        for profile in &self.profiles {
            out.push_str(&format!(
                "{}  {} -> {}  ({}, {})\n",
                profile.id,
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
            ));
        }
        match &self.daemon {
            Some(daemon) if daemon.reason.is_empty() => {
                out.push_str(&format!("daemon: {}\n", daemon.state));
            }
            Some(daemon) => {
                out.push_str(&format!("daemon: {} ({})\n", daemon.state, daemon.reason));
            }
            None => out.push_str("daemon: not running\n"),
        }
        out
    }
}

/// The secret store of this run. `problem` says why the store keeps
/// nothing past this process, when that is so: a host with no keychain
/// and no secrets command. A sign-in made there would be gone at once,
/// so the sign-in step fails with the reason and makes none.
pub struct Secrets<'a> {
    pub store: &'a dyn SecretStore,
    pub problem: Option<&'a str>,
}

/// `vapor init`. `prompter` is given on a terminal.
pub fn run(
    config_path: &Path,
    storage: &ProfileStorage,
    secrets: &Secrets<'_>,
    request: &InitRequest,
    mut prompter: Option<&mut (dyn Prompter + '_)>,
    host: &mut dyn InitHost,
    now: SystemTime,
) -> Result<InitReport, InitError> {
    let listed = profiles::list(config_path, storage);
    if !listed.problems.is_empty() {
        return Err(InitError::Config(listed.problems.join("; ")));
    }
    // The first profile gets this id, and its sign-in comes first.
    let first = constants::profile::DEFAULT_PROFILE_ID;
    if listed.profiles.is_empty() && listed.removals.iter().any(|removal| removal.id == first) {
        return Err(ProfilesError::RemovalOpen(first.to_string()).into());
    }

    let (sign_in, written) = if listed.profiles.is_empty() {
        let first = first_profile(
            config_path,
            storage,
            secrets,
            request,
            prompter.as_deref_mut(),
            host,
            now,
        )?;
        match first {
            FirstProfile::Stopped(steps) => return Ok(InitReport::of(steps, Vec::new())),
            FirstProfile::Written(written) => {
                (written.sign_in, Some((written.folder, written.service)))
            }
        }
    } else {
        if request.names_a_profile() {
            host.note(
                "A profile exists already, so the options of a new one were not used. \
                 `vapor profiles list` shows it; `vapor profiles add` adds another.",
            );
        }
        (sign_in_existing(config_path, storage, secrets, host)?, None)
    };
    let waiting = confirm_mirrors(config_path, storage, prompter.as_deref_mut(), host, now)?;
    let rows = profiles::list(config_path, storage).profiles;
    let (folder, service) = match written {
        Some((folder, service)) => (Some(folder), service),
        None => (None, plan_service(request, prompter, host)?),
    };
    let steps = vec![
        profile_step(&rows, &waiting.profiles, folder),
        sign_in,
        service_step(service, request, host),
    ];
    Ok(InitReport {
        question: waiting.question,
        ..InitReport::of(steps, rows)
    })
}

enum FirstProfile {
    /// Nothing but a sign-in was written. A sign-in that failed ends
    /// the run before a folder is asked for, and a no to the last
    /// question ends it before the profile. The next run goes on from
    /// what is there.
    Stopped(Vec<InitStep>),
    Written(Written),
}

/// What the user started.
struct Written {
    sign_in: InitStep,
    /// What is true of the cloud folder.
    folder: String,
    service: ServicePlan,
}

/// The steps of an install with no profile, in the order of the
/// onboarding: provider, sign-in, the two folders, the mode, start at
/// login, the speed of the first sync, and the start.
fn first_profile(
    config_path: &Path,
    storage: &ProfileStorage,
    secrets: &Secrets<'_>,
    request: &InitRequest,
    mut prompter: Option<&mut (dyn Prompter + '_)>,
    host: &mut dyn InitHost,
    now: SystemTime,
) -> Result<FirstProfile, InitError> {
    // The sign-in comes before the folders, so the folder step can
    // look into the account. The profile does not exist yet: the
    // sign-in is stored under the id the first profile gets.
    let id = constants::profile::DEFAULT_PROFILE_ID;
    let provider = match &request.provider {
        Some(provider) => provider.clone(),
        None => match (
            signed_in_before(config_path, secrets, id),
            prompter.as_deref_mut(),
        ) {
            (Some(provider), _) => {
                host.note(&format!(
                    "You are signed in to {}. Vapor goes on with the folders. For another \
                     provider: vapor init --provider <provider>",
                    constants::provider::display_name(&provider)
                ));
                provider
            }
            (None, Some(prompter)) => profiles::ask_provider(prompter)?,
            (None, None) => constants::provider::DEFAULT.to_string(),
        },
    };
    let account = Account {
        profile_id: id.to_string(),
        provider: profiles::known_provider(&provider)?,
    };
    let sign_in = first_sign_in(config_path, storage, secrets, host, &account)?;
    if sign_in.state == names::STATE_FAILED {
        return Ok(FirstProfile::Stopped(vec![sign_in]));
    }

    let config = vapor_shared::config::load_from(config_path).config;
    let mut profile = CheckRequest {
        id: Some(id.to_string()),
        provider: Some(account.provider.clone()),
        local: request.local.clone(),
        cloud: request.cloud.clone(),
        mode: request.mode.clone(),
        spelling: request.spelling,
        ..CheckRequest::default()
    };
    let waits_for_the_sign_in = sign_in.state == names::STATE_WAITS;
    let mut look =
        |request: &CloudRequest| look_after_the_sign_in(host, waits_for_the_sign_in, request);
    let mut chosen = None;
    if let Some(prompter) = prompter.as_deref_mut() {
        if profile.local.is_none() {
            let local = browse::local_folder(prompter, &config, &profile, &mut look)?;
            profile.local = Some(local.path);
        }
        if profile.cloud.is_none() {
            let cloud = browse::cloud_folder(prompter, &config, &profile, &mut look)?;
            profile.cloud = Some(cloud.path.clone());
            chosen = Some(cloud);
        }
    }
    let mut add = AddRequest {
        name: request.name.clone(),
        provider: Some(account.provider.clone()),
        local: profile.local.clone(),
        cloud: profile.cloud.clone(),
        mode: request.mode.clone(),
        ..AddRequest::default()
    };
    // Planned before the mode is asked for: a folder that cannot be a
    // sync root is refused here.
    profiles::preview(config_path, storage, &add)?;
    let given = chosen.is_none();
    let cloud = checked_folders(&config, &profile, chosen, &mut look)?;
    if given {
        add.cloud = Some(cloud.path);
        // On a terminal the answer comes before the next question. With
        // no terminal the report carries it.
        if prompter.is_some() {
            host.note(&cloud.remark);
        }
    }
    let mut folder = cloud.remark;

    if let Some(prompter) = prompter.as_deref_mut()
        && add.mode.is_none()
    {
        add.mode = Some(profiles::ask_mode(prompter)?);
        profile.cloud = add.cloud.clone();
        profile.mode = add.mode.clone();
        let mut look =
            |request: &CloudRequest| look_after_the_sign_in(host, waits_for_the_sign_in, request);
        match browse::source_folder_again(prompter, &config, &profile, &mut look)? {
            Some((RootSide::Local, chosen)) => add.local = Some(chosen.path),
            Some((RootSide::Cloud, chosen)) => {
                add.cloud = Some(chosen.path);
                folder = chosen.remark;
            }
            None => {}
        }
    }
    let service = plan_service(request, prompter.as_deref_mut(), host)?;
    add.fast_first_sync = request.fast_first_sync;
    if let Some(prompter) = prompter.as_deref_mut()
        && add.fast_first_sync.is_none()
    {
        add.fast_first_sync = Some(profiles::ask_yes_no(
            prompter,
            "Run the first sync at full speed, which uses more of this device until all files are there",
            true,
        )?);
    }
    if let Some(prompter) = prompter {
        // Planned again with the mode, so that a yes is to something
        // that can be written.
        let choices = profiles::preview(config_path, storage, &add)?;
        host.note(&summary(&choices, &service, add.fast_first_sync));
        if !profiles::ask_yes_no(prompter, "Start now", true)? {
            let profile = InitStep::new(
                names::STEP_PROFILE,
                names::STATE_WAITS,
                Some("nothing was started and no profile was written".to_string()),
            );
            return Ok(FirstProfile::Stopped(vec![profile, sign_in]));
        }
    }
    let outcome = profiles::add_asked_later(config_path, storage, &add, now)?;
    if let Some(note) = &outcome.note {
        host.note(note);
    }
    if let Some(left) = auth::forget_other_providers(
        secrets.store,
        &storage.state,
        &outcome.profile.id,
        &outcome.profile.provider,
    ) {
        host.note(&left);
    }
    Ok(FirstProfile::Written(Written {
        sign_in,
        folder,
        service,
    }))
}

/// The answer of the cloud, which nobody can ask before the sign-in.
fn look_after_the_sign_in(
    host: &mut dyn InitHost,
    waits_for_the_sign_in: bool,
    request: &CloudRequest,
) -> CloudAnswer {
    if waits_for_the_sign_in {
        return CloudAnswer::Refused(CloudRefusal::new(
            constants::folders::REFUSAL_SIGN_IN_REQUIRED,
            "not signed in yet",
        ));
    }
    host.look(request)
}

/// The two folders with the rules of `profiles check`: each problem
/// that it finds stops the run, but a folder that this process may not
/// read, since the system can judge the daemon in another way. A cloud
/// folder that the browser gave, `chosen`, is not asked for again.
/// Gives the cloud folder, as it is stored, and what is true of it.
fn checked_folders(
    config: &VaporConfig,
    profile: &CheckRequest,
    chosen: Option<Chosen>,
    look: &mut Ask<'_>,
) -> Result<Chosen, InitError> {
    let given = profile.cloud.clone().unwrap_or_default();
    let request = CheckRequest {
        cloud: profile.cloud.clone().filter(|_| chosen.is_none()),
        ..profile.clone()
    };
    let report = check::check(config, &request, look)?;
    let mut not_read = None;
    for problem in report.problems {
        if problem.code != constants::folders::REFUSAL_REFUSED {
            return Err(ProfilesError::Folder(problem).into());
        }
        if problem.folder == constants::folders::CLOUD {
            not_read = Some(format!("{given} was not looked up: {}", problem.message));
        }
    }
    if let Some(chosen) = chosen {
        return Ok(chosen);
    }
    let remark = not_read.unwrap_or_else(|| {
        report
            .cloud
            .as_ref()
            .map(FolderCheck::remark)
            .unwrap_or_default()
    });
    Ok(Chosen {
        path: report
            .cloud
            .map_or(given.clone(), |folder| folder.to_write(&given)),
        remark,
    })
}

/// The sign-in step of the first profile. A sign-in from an earlier run
/// can be one that the cloud takes no more. The steps after this one
/// look into the account, so it is made again here, before they ask for
/// anything.
fn first_sign_in(
    config_path: &Path,
    storage: &ProfileStorage,
    secrets: &Secrets<'_>,
    host: &mut dyn InitHost,
    account: &Account,
) -> Result<InitStep, InitError> {
    let held = auth::signed_in(secrets.store, account).unwrap_or(false);
    let accounts = std::slice::from_ref(account);
    let step = sign_in_step(config_path, storage, secrets, host, accounts, false)?;
    if !held || step.state != names::STATE_DONE {
        return Ok(step);
    }
    let answer = host.look(&CloudRequest {
        provider: account.provider.clone(),
        profile_id: account.profile_id.clone(),
        look: CloudLook::Account,
    });
    let CloudAnswer::Refused(refusal) = answer else {
        return Ok(step);
    };
    if refusal.code != constants::folders::REFUSAL_SIGN_IN_REQUIRED {
        // Nobody could look, and the next look says why.
        return Ok(step);
    }
    let provider = constants::provider::display_name(&account.provider);
    if !host.can_sign_in(&account.provider) {
        return Ok(sign_in(
            names::STATE_WAITS,
            Some(format!(
                "{provider} takes the sign-in no more: {}",
                how_to_sign_in(std::slice::from_ref(&account.profile_id))
            )),
        ));
    }
    host.note(&format!(
        "{provider} takes the sign-in no more, so Vapor signs in again."
    ));
    let made = make_sign_in(config_path, storage, secrets, host, account, false);
    Ok(match made {
        Ok(()) => sign_in(names::STATE_DONE, None),
        Err(refusal) => sign_in(
            names::STATE_FAILED,
            Some(format!("{provider}: {}", refusal.message)),
        ),
    })
}

/// The provider that an earlier run signed in to, when that run wrote
/// no profile. A store that gives no answer says nothing: the provider
/// is asked for, and the sign-in step names the problem when it
/// matters.
fn signed_in_before(config_path: &Path, secrets: &Secrets<'_>, profile_id: &str) -> Option<String> {
    let config = vapor_shared::config::load_from(config_path).config;
    auth::pending_provider(secrets.store, &config, profile_id)
        .ok()
        .flatten()
}

/// What a yes to the last question starts.
fn summary(choices: &Preview, service: &ServicePlan, fast_first_sync: Option<bool>) -> String {
    let start_at_login = match service {
        ServicePlan::Settled(step) if step.state == names::STATE_UNAVAILABLE => "not here",
        ServicePlan::Decline => "no",
        ServicePlan::Settled(_) | ServicePlan::Install => "yes",
    };
    let speed = if fast_first_sync.unwrap_or(true) {
        "at full speed"
    } else {
        "at the usual pace"
    };
    format!(
        "Vapor is ready to start:\n  on this device: {}\n  in the cloud: {} ({})\n  \
         sync mode: {}\n  start at login: {start_at_login}\n  first sync: {speed}",
        choices.local_root.display(),
        choices.cloud_root,
        constants::provider::display_name(&choices.provider),
        choices.mode.as_config_value(),
    )
}

/// The profiles that hold for the answer to the data-loss question of
/// their one-way mode, and the question of the first one.
#[derive(Default)]
struct Waiting {
    profiles: Vec<String>,
    question: Option<DecisionJson>,
}

/// Asks for the confirmation of each one-way mode that has none, when
/// there is a terminal. What gets no yes is left as an open question,
/// for `vapor decisions` and for the surface that reads the report.
fn confirm_mirrors(
    config_path: &Path,
    storage: &ProfileStorage,
    mut prompter: Option<&mut (dyn Prompter + '_)>,
    host: &mut dyn InitHost,
    now: SystemTime,
) -> Result<Waiting, InitError> {
    let load = vapor_shared::config::load_from(config_path);
    let mut waiting = Waiting::default();
    let mirrors = vapor_daemon::profiles::resolve_profiles(&load.config)
        .into_iter()
        .filter(|profile| profile.enabled && profile.invalid.is_none())
        .filter_map(|profile| Mirror::of(&profile));
    for mirror in mirrors {
        if !mirror.waits(storage) {
            continue;
        }
        let settled = match prompter.as_deref_mut() {
            Some(prompter) => {
                settle_mirror(config_path, &load, storage, &mirror, prompter, host, now)
            }
            None => Ok(false),
        };
        match settled {
            Ok(true) => continue,
            Ok(false) => {}
            // The input ended. The profile is written, so the run goes
            // on as one with no terminal does.
            Err(InitError::Io(error)) => {
                prompter = None;
                host.note(&format!(
                    "No answer came ({error}). The question stays open: vapor decisions list"
                ));
            }
            Err(error) => return Err(error),
        }
        match mirror.ask(&load, storage, None, &mut |request| host.look(request), now) {
            // Answered on another surface since the look.
            Ok(None) => continue,
            Ok(question) => waiting.question = waiting.question.or(question),
            Err(refusal) => host.note(&format!(
                "The question about profile {} cannot be written now, and the daemon asks it \
                 when it starts: {}",
                mirror.profile_id, refusal.message
            )),
        }
        waiting.profiles.push(mirror.profile_id);
    }
    Ok(waiting)
}

/// Asks about one mirror, and after a no offers the mode that loses
/// nothing. Returns whether the profile can sync now.
fn settle_mirror(
    config_path: &Path,
    load: &VaporConfigLoadResult,
    storage: &ProfileStorage,
    mirror: &Mirror,
    prompter: &mut dyn Prompter,
    host: &mut dyn InitHost,
    now: SystemTime,
) -> Result<bool, InitError> {
    let mode = mirror.mode.as_config_value();
    let asked = mirror.ask(load, storage, None, &mut |request| host.look(request), now);
    let mut question = match asked {
        Ok(Some(asked)) => asked.question,
        // Answered on another surface since the look.
        Ok(None) => return Ok(true),
        Err(_) => mirror.question_now(storage),
    };
    host.note(&question);
    while profiles::ask_yes_no(prompter, vapor_daemon::one_way::ANSWER, false)? {
        match mirror.enable(
            load,
            storage,
            &question,
            &mut |request| host.look(request),
            now,
        ) {
            Ok(None) => return Ok(true),
            // The daemon looked into the folder while the user read.
            Ok(Some(other)) => {
                host.note(&other);
                question = other;
            }
            Err(refusal) => {
                host.note(&format!(
                    "The answer cannot be written: {}",
                    refusal.message
                ));
                return Ok(false);
            }
        }
    }
    let two_way = constants::sync_mode::TWO_WAY;
    host.note(&format!(
        "Profile {} syncs nothing in {mode}. In {two_way} each side gets the changes of the \
         other, and a file that changed on both sides is kept in both versions.",
        mirror.profile_id
    ));
    if !profiles::ask_yes_no(prompter, &format!("Use {two_way}"), false)? {
        return Ok(false);
    }
    profiles::change(
        config_path,
        &mirror.profile_id,
        &Change::Set(Settings {
            mode: Some(two_way.to_string()),
            ..Settings::default()
        }),
    )?;
    // The daemon does the same when it reads the change.
    if let Err(refusal) = mirror.withdraw(storage, now) {
        host.note(&format!(
            "The question about the mirror goes when the daemon runs: {}",
            refusal.message
        ));
    }
    Ok(true)
}

/// `waiting` names the profiles that hold for their one-way question,
/// and `detail` is for a profile that this run wrote.
fn profile_step(rows: &[ProfileRow], waiting: &[String], detail: Option<String>) -> InitStep {
    let step = |state, detail| InitStep::new(names::STEP_PROFILE, state, detail);
    let problems: Vec<String> = rows
        .iter()
        .filter_map(|row| {
            row.problem
                .as_ref()
                .map(|problem| format!("{}: {problem}", row.id))
        })
        .collect();
    if !problems.is_empty() {
        return step(names::STATE_FAILED, Some(problems.join("; ")));
    }
    // Set up, and switched off: nothing here is left to do, and the
    // run must not read as "Vapor syncs now".
    if !rows.is_empty() && rows.iter().all(|row| !row.enabled) {
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        return step(
            names::STATE_WAITS,
            Some(format!(
                "every profile is disabled ({}); start one with: vapor profiles enable {}",
                ids.join(", "),
                ids[0]
            )),
        );
    }
    if !waiting.is_empty() {
        return step(
            names::STATE_WAITS,
            Some(format!(
                "{} syncs nothing until you confirm the one-way mode: vapor decisions list",
                waiting.join(", ")
            )),
        );
    }
    step(names::STATE_DONE, detail)
}

/// The sign-in step of an install that has profiles: every profile
/// whose provider has an account and that holds no sign-in.
fn sign_in_existing(
    config_path: &Path,
    storage: &ProfileStorage,
    secrets: &Secrets<'_>,
    host: &mut dyn InitHost,
) -> Result<InitStep, InitError> {
    let config = vapor_shared::config::load_from(config_path).config;
    let accounts: Vec<Account> = vapor_daemon::profiles::resolve_profiles(&config)
        .iter()
        .map(Account::of)
        .collect();
    sign_in_step(config_path, storage, secrets, host, &accounts, true)
}

fn sign_in(state: &'static str, detail: Option<String>) -> InitStep {
    InitStep::new(names::STEP_SIGN_IN, state, detail)
}

/// What to do when this run cannot sign in by itself.
fn how_to_sign_in(profiles: &[String]) -> String {
    format!(
        "sign in on a terminal with `vapor init`, or pipe a token: \
         `<command that prints the token> | vapor init --token -` (profile {})",
        profiles.join(", ")
    )
}

/// Signs in for `account`. `is_a_profile` is whether `vapor.json` named
/// it.
fn make_sign_in(
    config_path: &Path,
    storage: &ProfileStorage,
    secrets: &Secrets<'_>,
    host: &mut dyn InitHost,
    account: &Account,
    is_a_profile: bool,
) -> Result<(), Refusal> {
    let watch = SignInWatch::begin(
        &storage.state,
        config_path,
        &account.profile_id,
        is_a_profile,
    )
    .map_err(AuthError::from)?;
    let left = auth::login_with(secrets.store, account, &watch, || {
        host.sign_in(&account.provider)
    })?;
    if let Some(left) = left {
        host.note(&left);
    }
    if is_a_profile {
        host.sign_in_changed(&account.profile_id);
    }
    Ok(())
}

/// Signs in each account whose provider needs it and that holds no
/// sign-in yet. `are_profiles` is whether `vapor.json` named them.
fn sign_in_step(
    config_path: &Path,
    storage: &ProfileStorage,
    secrets: &Secrets<'_>,
    host: &mut dyn InitHost,
    accounts: &[Account],
    are_profiles: bool,
) -> Result<InitStep, InitError> {
    let store = secrets.store;
    let accounts: Vec<&Account> = accounts
        .iter()
        .filter(|account| {
            constants::provider::SIGN_IN_REQUIRED.contains(&account.provider.as_str())
        })
        .collect();
    if accounts.is_empty() {
        return Ok(sign_in(names::STATE_NOT_NEEDED, None));
    }
    let mut waiting = Vec::new();
    for account in accounts {
        let provider = &account.provider;
        if auth::signed_in(store, account)? {
            continue;
        }
        if let Some(problem) = secrets.problem {
            // Nothing here keeps a sign-in, so none is made: a browser
            // round whose token is gone when this command ends would
            // read as done and leave the daemon signed out.
            return Ok(sign_in(
                names::STATE_FAILED,
                Some(format!(
                    "{}: this host keeps no sign-in ({problem})",
                    constants::provider::display_name(provider)
                )),
            ));
        }
        if !host.can_sign_in(provider) {
            waiting.push(account.profile_id.clone());
            continue;
        }
        match make_sign_in(config_path, storage, secrets, host, account, are_profiles) {
            Ok(()) => {}
            Err(refusal) => {
                return Ok(sign_in(
                    names::STATE_FAILED,
                    Some(format!(
                        "{}: {}",
                        constants::provider::display_name(provider),
                        refusal.message
                    )),
                ));
            }
        }
    }
    Ok(if waiting.is_empty() {
        sign_in(names::STATE_DONE, None)
    } else {
        sign_in(names::STATE_WAITS, Some(how_to_sign_in(&waiting)))
    })
}

/// What the run does about the background service. It is decided with
/// the other choices, and done after the start.
enum ServicePlan {
    /// Installed already, or the platform has none.
    Settled(InitStep),
    Install,
    /// Auto-launch goes off: the key, and the jobs of this install that
    /// are registered.
    Decline,
}

fn service(state: &'static str, detail: Option<String>) -> InitStep {
    InitStep::new(names::STEP_SERVICE, state, detail)
}

fn plan_service(
    request: &InitRequest,
    prompter: Option<&mut (dyn Prompter + '_)>,
    host: &mut dyn InitHost,
) -> Result<ServicePlan, InitError> {
    if request.auto_launch == Some(false) {
        return Ok(ServicePlan::Decline);
    }
    let wanted = match host.service() {
        ServiceState::Installed => {
            return Ok(ServicePlan::Settled(service(names::STATE_DONE, None)));
        }
        ServiceState::Unavailable(reason) => {
            return Ok(ServicePlan::Settled(service(
                names::STATE_UNAVAILABLE,
                Some(reason),
            )));
        }
        // The user said no in an earlier run, and is not asked again.
        // The service follows the key; only an explicit yes changes it.
        ServiceState::Off => request.auto_launch == Some(true),
        ServiceState::NotInstalled => match (request.auto_launch, prompter) {
            (Some(answer), _) => answer,
            (None, Some(prompter)) => profiles::ask_yes_no(
                prompter,
                "Start Vapor at login and keep it running in the background",
                true,
            )?,
            (None, None) => true,
        },
    };
    Ok(if wanted {
        ServicePlan::Install
    } else {
        ServicePlan::Decline
    })
}

fn service_step(plan: ServicePlan, request: &InitRequest, host: &mut dyn InitHost) -> InitStep {
    let done = match plan {
        ServicePlan::Settled(step) => return step,
        ServicePlan::Install => host
            .install_service(request.linger)
            .map(|note| service(names::STATE_DONE, note)),
        ServicePlan::Decline => host.decline_service().map(|note| {
            let mut detail = "auto-launch is off: `vapor run` runs the daemon by hand".to_string();
            if let Some(note) = note {
                detail.push_str("; ");
                detail.push_str(&note);
            }
            service(names::STATE_OFF, Some(detail))
        }),
    };
    done.unwrap_or_else(|reason| service(names::STATE_FAILED, Some(reason)))
}

#[cfg(test)]
mod tests {
    use super::auth::tests::{Refusing, account, sign_in_of_a_browser, signed_in_as};
    use super::*;
    use std::sync::Arc;
    use tempfile::TempDir;
    use vapor_platform::InMemorySecretStore;
    use vapor_providers::folders::{DiskFolders, FolderBrowser, FolderState};

    /// The id of the first profile.
    const FIRST: &str = constants::profile::DEFAULT_PROFILE_ID;

    /// A host that answers from a script and records what it was asked.
    /// The first profile is `first` in a call.
    struct Scripted {
        /// `None` when the run has no way to sign in.
        sign_in: Option<Result<String, String>>,
        /// The sign-in of a browser, in place of `sign_in`.
        browser: Option<auth::NewSignIn>,
        /// What a look at a folder finds. `None` looks at the disk.
        folder: Option<Result<FolderState, CloudRefusal>>,
        /// The cloud takes no sign-in but one that this run makes.
        stale: bool,
        service: ServiceState,
        install: Result<Option<String>, String>,
        calls: Vec<String>,
        notes: Vec<String>,
    }

    impl Default for Scripted {
        fn default() -> Self {
            Self {
                sign_in: None,
                browser: None,
                folder: Some(Ok(FolderState::New)),
                stale: false,
                service: ServiceState::NotInstalled,
                install: Ok(None),
                calls: Vec::new(),
                notes: Vec::new(),
            }
        }
    }

    impl InitHost for Scripted {
        fn can_sign_in(&self, _: &str) -> bool {
            self.sign_in.is_some() || self.browser.is_some()
        }

        fn sign_in(&mut self, provider: &str) -> Result<auth::NewSignIn, Refusal> {
            self.calls.push(format!("sign-in {provider}"));
            self.stale = false;
            if let Some(browser) = self.browser.take() {
                return Ok(browser);
            }
            let scripted = self.sign_in.clone().expect("a way to sign in");
            scripted
                .map(auth::NewSignIn::from)
                .map_err(|message| Refusal {
                    code: constants::auth::REFUSAL_SIGN_IN_FAILED,
                    message,
                })
        }

        fn sign_in_changed(&mut self, profile: &str) {
            self.calls.push(format!("tell the daemon {profile}"));
        }

        fn look(&mut self, request: &CloudRequest) -> CloudAnswer {
            let (at, answer) = match &request.look {
                CloudLook::Account => (
                    "account",
                    Ok(CloudAnswer::Account {
                        email: None,
                        picture: None,
                    }),
                ),
                CloudLook::Source { .. } => (
                    "source",
                    Err(CloudRefusal::new(
                        constants::folders::REFUSAL_NO_ANSWER,
                        "no answer",
                    )),
                ),
                CloudLook::Level { path, .. } => {
                    let level = serde_json::json!({
                        "path": path, "parent": null, "folders": [], "truncated": false,
                    });
                    let level = serde_json::from_value(level).expect("a level");
                    ("level", Ok(CloudAnswer::Level(level)))
                }
                CloudLook::Folder { path, .. } => {
                    let path = path.clone();
                    let folder = self
                        .folder
                        .clone()
                        .unwrap_or_else(|| DiskFolders.look_at(&path).map_err(CloudRefusal::from));
                    (
                        "folder",
                        folder.map(|state| CloudAnswer::Folder { path, state }),
                    )
                }
            };
            let profile = match request.profile_id.as_str() {
                FIRST => "first",
                other => other,
            };
            self.calls
                .push(format!("{at} {} {profile}", request.provider));
            if self.stale {
                let code = constants::folders::REFUSAL_SIGN_IN_REQUIRED;
                return CloudAnswer::Refused(CloudRefusal::new(code, "expired"));
            }
            answer.unwrap_or_else(CloudAnswer::Refused)
        }

        fn service(&mut self) -> ServiceState {
            self.calls.push("service".to_string());
            self.service.clone()
        }

        fn install_service(&mut self, linger: Option<bool>) -> Result<Option<String>, String> {
            self.calls.push(format!("install {linger:?}"));
            if self.install.is_ok() {
                self.service = ServiceState::Installed;
            }
            self.install.clone()
        }

        fn decline_service(&mut self) -> Result<Option<String>, String> {
            self.calls.push("decline".to_string());
            self.service = ServiceState::Off;
            Ok(None)
        }

        fn note(&mut self, line: &str) {
            self.notes.push(line.to_string());
        }
    }

    /// Answers the questions in order; an empty answer takes the
    /// suggestion, as Enter does, and [`LEAVES`] ends the input.
    struct Answers {
        answers: Vec<&'static str>,
        asked: Vec<String>,
        shown: Vec<String>,
    }

    const LEAVES: &str = "(the user leaves)";

    impl Answers {
        fn new(answers: &[&'static str]) -> Self {
            Self {
                answers: answers.to_vec(),
                asked: Vec::new(),
                shown: Vec::new(),
            }
        }
    }

    impl Prompter for Answers {
        fn show(&mut self, text: &str) {
            self.shown.push(text.to_string());
        }

        fn ask(&mut self, question: &str, default: &str) -> io::Result<String> {
            self.asked.push(question.to_string());
            let answer = if self.answers.is_empty() {
                ""
            } else {
                self.answers.remove(0)
            };
            if answer == LEAVES {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok(if answer.is_empty() { default } else { answer }.to_string())
        }

        fn confirm(&mut self, question: &str) -> io::Result<bool> {
            self.asked.push(question.to_string());
            Ok(!self.answers.is_empty() && self.answers.remove(0) == "y")
        }
    }

    struct Install {
        temp: TempDir,
        store: Arc<InMemorySecretStore>,
    }

    impl Install {
        /// With the folder that [`Self::flags`] names on this device.
        fn fresh() -> Self {
            let temp = TempDir::new().expect("temp");
            std::fs::create_dir(temp.path().join("local")).expect("local folder");
            Self {
                temp,
                store: Arc::new(InMemorySecretStore::new()),
            }
        }

        fn config(&self) -> std::path::PathBuf {
            self.temp.path().join("vapor.json")
        }

        fn folder(&self, name: &str) -> String {
            self.temp.path().join(name).display().to_string()
        }

        /// The path of a folder as a scripted answer holds it.
        fn typed_folder(&self, name: &str) -> &'static str {
            Box::leak(self.folder(name).into_boxed_str())
        }

        /// The sign-in of a run that stopped before the profile.
        fn sign_in_before(&self) {
            signed_in_as(self.store.as_ref(), &account(FIRST, "gdrive"), "ya29.test");
        }

        fn holds_a_sign_in(&self) -> bool {
            auth::signed_in(self.store.as_ref(), &account(FIRST, "gdrive")).expect("store")
        }

        fn flags(&self) -> InitRequest {
            InitRequest {
                local: Some(self.folder("local")),
                cloud: Some(self.folder("cloud")),
                ..InitRequest::default()
            }
        }

        fn run(
            &self,
            request: &InitRequest,
            prompter: Option<&mut dyn Prompter>,
            host: &mut Scripted,
        ) -> Result<InitReport, InitError> {
            self.run_with(None, request, prompter, host)
        }

        fn state_of_the_first_profile(&self) -> vapor_daemon::state_db::DurableStateDb {
            let path =
                vapor_shared::runtime_paths::profile_database_path_in(&self.storage().state, FIRST);
            vapor_daemon::state_db::DurableStateDb::open(path).expect("state database")
        }

        fn storage(&self) -> ProfileStorage {
            ProfileStorage {
                state: self.temp.path().join("state"),
                trash: self.temp.path().join("trash"),
            }
        }

        fn run_with(
            &self,
            store_problem: Option<&str>,
            request: &InitRequest,
            prompter: Option<&mut dyn Prompter>,
            host: &mut Scripted,
        ) -> Result<InitReport, InitError> {
            run(
                &self.config(),
                &self.storage(),
                &Secrets {
                    store: self.store.as_ref(),
                    problem: store_problem,
                },
                request,
                prompter,
                host,
                SystemTime::UNIX_EPOCH,
            )
        }
    }

    fn states(report: &InitReport) -> Vec<(&'static str, &'static str)> {
        report
            .steps
            .iter()
            .map(|step| (step.step, step.state))
            .collect()
    }

    #[test]
    fn with_flags_and_no_terminal_one_run_sets_everything_up() {
        let install = Install::fresh();
        let mut host = Scripted::default();
        let report = install
            .run(&install.flags(), None, &mut host)
            .expect("init");

        assert!(report.initialized, "{report:?}");
        assert_eq!(
            states(&report),
            [
                ("profile", "done"),
                ("sign-in", "not-needed"),
                ("service", "done"),
            ]
        );
        assert_eq!(report.profiles.len(), 1);
        assert_eq!(report.profiles[0].id, FIRST);
        // No terminal: start at login is taken as yes, and the service
        // step decides about lingering.
        assert_eq!(
            host.calls,
            ["folder filesystem first", "service", "install None"]
        );
        assert_eq!(
            profiles::list(&install.config(), &install.storage())
                .profiles
                .len(),
            1
        );
    }

    #[test]
    fn a_second_run_changes_nothing_and_says_initialized() {
        let install = Install::fresh();
        let mut host = Scripted::default();
        install
            .run(&install.flags(), None, &mut host)
            .expect("first run");
        let written = std::fs::read_to_string(install.config()).expect("config");
        host.calls.clear();

        let report = install
            .run(&InitRequest::default(), None, &mut host)
            .expect("second run");
        assert!(report.initialized);
        assert_eq!(
            states(&report),
            [
                ("profile", "done"),
                ("sign-in", "not-needed"),
                ("service", "done"),
            ]
        );
        assert_eq!(host.calls, ["service"], "nothing is installed twice");
        assert_eq!(
            std::fs::read_to_string(install.config()).expect("config"),
            written
        );
        assert!(report.render_text().starts_with("Vapor is initialized.\n"));
    }

    #[test]
    fn a_run_on_an_install_whose_profiles_are_all_disabled_says_how_to_start_one() {
        let install = Install::fresh();
        let mut host = Scripted::default();
        install
            .run(&install.flags(), None, &mut host)
            .expect("first run");
        profiles::change(&install.config(), FIRST, &profiles::Change::Disable).expect("disable");

        let report = install
            .run(&InitRequest::default(), None, &mut host)
            .expect("second run");
        assert!(
            !report.initialized,
            "an install that syncs nothing is not reported as set up: {report:?}"
        );
        assert!(
            report
                .render_text()
                .contains(&format!("vapor profiles enable {FIRST}")),
            "{}",
            report.render_text()
        );
    }

    #[test]
    fn with_no_terminal_the_two_folders_have_to_be_given() {
        let install = Install::fresh();
        let mut host = Scripted::default();
        let error = install
            .run(&InitRequest::default(), None, &mut host)
            .expect_err("no folder, nobody to ask");
        assert!(
            error.to_string().contains("--local <path> --cloud <path>"),
            "{error}"
        );
        assert!(!install.config().exists(), "nothing is written");
        assert!(host.calls.is_empty(), "{:?}", host.calls);
    }

    #[test]
    fn a_terminal_asks_in_the_order_of_the_onboarding() {
        let install = Install::fresh();
        let mut host = Scripted {
            sign_in: Some(Ok("ya29.test".to_string())),
            folder: Some(Ok(FolderState::Exists)),
            ..Scripted::default()
        };
        let local = install.typed_folder("local");
        // Provider, then the two folders, then the mode, then start at
        // login, then the speed of the first sync, then the start. Empty
        // answers take the suggestion.
        let mut answers = Answers::new(&["gdrive", local, "/Vapor", "", "", "", ""]);
        let report = install
            .run(&InitRequest::default(), Some(&mut answers), &mut host)
            .expect("init");

        assert!(report.initialized, "{report:?}");
        assert_eq!(
            answers.asked,
            [
                "Provider (filesystem, gdrive)",
                "Folder on this device",
                "Folder in the cloud",
                "Sync mode (two-way, pull-only, push-only)",
                "Start Vapor at login and keep it running in the background (yes, no)",
                "Run the first sync at full speed, which uses more of this device until all files \
                 are there (yes, no)",
                "Start now (yes, no)",
            ]
        );
        // The sign-in comes before the folders, so the folders of the
        // account are there to choose from.
        assert_eq!(
            host.calls,
            [
                "sign-in gdrive",
                "level gdrive first",
                "folder gdrive first",
                "service",
                "install None",
            ]
        );
        assert_eq!(
            answers.shown.last().map(String::as_str),
            Some("/Vapor exists: Vapor syncs with what is in it")
        );
        assert_eq!(
            host.notes,
            [format!(
                "Vapor is ready to start:\n  on this device: {local}\n  in the cloud: /Vapor \
                 (Google Drive)\n  sync mode: two-way\n  start at login: yes\n  first sync: at \
                 full speed"
            )]
        );
        assert!(install.holds_a_sign_in());
    }

    /// A run that ends at any question before the yes to the start
    /// leaves the sign-in, when it was made, and nothing else.
    #[test]
    fn before_the_start_a_run_writes_the_sign_in_alone() {
        let install = Install::fresh();
        let local = install.typed_folder("local");
        let answers = ["gdrive", local, "/Vapor", "push-only", "", "no", "no"];
        for stops_at in 0..=answers.len() {
            let install = Install::fresh();
            let mut host = Scripted {
                sign_in: Some(Ok("ya29.test".to_string())),
                ..Scripted::default()
            };
            let mut given = answers[..stops_at].to_vec();
            given.push(LEAVES);
            let mut given = Answers::new(&given);
            let ended = install.run(&InitRequest::default(), Some(&mut given), &mut host);
            if stops_at < answers.len() {
                assert!(ended.is_err(), "left at question {stops_at}: {ended:?}");
            } else {
                // The no to the start is an answer, and no error.
                let report = ended.expect("a no");
                assert!(!report.initialized);
                assert_eq!(states(&report), [("profile", "waits"), ("sign-in", "done")]);
            }
            assert_eq!(given.asked.len(), answers.len().min(stops_at + 1));

            assert_eq!(install.holds_a_sign_in(), stops_at > 0);
            assert!(!install.config().exists(), "stopped at {stops_at}");
            let lock = install.config().with_extension("json.lock");
            assert!(!lock.exists(), "stopped at {stops_at}");
            assert!(!install.storage().state.exists(), "stopped at {stops_at}");
            assert!(
                !host
                    .calls
                    .iter()
                    .any(|call| call.starts_with("install") || call == "decline"),
                "stopped at {stops_at}: {:?}",
                host.calls
            );
        }
    }

    #[test]
    fn the_run_after_a_stop_goes_on_at_the_folders() {
        let install = Install::fresh();
        install.sign_in_before();
        let local = install.typed_folder("local");
        let mut host = Scripted::default();
        let mut answers = Answers::new(&[local, "/Vapor"]);
        let report = install
            .run(&InitRequest::default(), Some(&mut answers), &mut host)
            .expect("init");
        assert!(report.initialized, "{report:?}");
        assert_eq!(report.profiles[0].provider, "gdrive");
        assert_eq!(answers.asked[0], "Folder on this device");
        assert!(
            host.notes[0].starts_with("You are signed in to Google Drive."),
            "{:?}",
            host.notes
        );
    }

    #[test]
    fn a_sign_in_that_fails_ends_the_run_with_nothing_written() {
        let install = Install::fresh();
        let mut host = Scripted {
            sign_in: Some(Err("the browser gave no answer".to_string())),
            ..Scripted::default()
        };
        let request = InitRequest {
            provider: Some("gdrive".to_string()),
            ..install.flags()
        };
        let report = install.run(&request, None, &mut host).expect("init");
        assert!(!report.initialized);
        assert_eq!(states(&report), [("sign-in", "failed")]);
        assert!(!install.config().exists());
        assert_eq!(host.calls, ["sign-in gdrive"]);
    }

    #[test]
    fn the_browser_hears_whether_the_sign_in_was_stored() {
        let accounts = [account(FIRST, "gdrive")];
        let sign_in = |store: &dyn SecretStore| {
            let (browser, page) = sign_in_of_a_browser("ya29.test");
            let mut host = Scripted {
                browser: Some(browser),
                ..Scripted::default()
            };
            let secrets = Secrets {
                store,
                problem: None,
            };
            let install = Install::fresh();
            let ended = sign_in_step(
                &install.config(),
                &install.storage(),
                &secrets,
                &mut host,
                &accounts,
                false,
            )
            .expect("the step");
            // A browser that the step never took would wait for ever.
            drop(host);
            (ended, page.join().expect("browser"))
        };

        let (ended, page) = sign_in(&InMemorySecretStore::new());
        assert_eq!(ended.state, names::STATE_DONE);
        assert!(page.contains("You’re signed in"), "{page}");

        let (ended, page) = sign_in(&Refusing(InMemorySecretStore::new()));
        assert_eq!(ended.state, names::STATE_FAILED);
        let refused = ended.detail.expect("the reason");
        assert!(refused.contains("remove the item first"), "{refused}");
        assert!(page.contains("That didn’t work"), "{page}");
    }

    /// The browser of the first account can be open for minutes, and the
    /// profile of the next one can be removed meanwhile.
    #[test]
    fn a_profile_that_left_before_its_turn_gets_no_sign_in() {
        let install = Install::fresh();
        std::fs::write(install.config(), r#"{"profiles": [{"id": "home"}]}"#).expect("config");
        let accounts = [account("work", "gdrive")];
        let sign_in = |are_profiles| {
            let mut host = Scripted {
                sign_in: Some(Ok("ya29.test".to_string())),
                ..Scripted::default()
            };
            let secrets = Secrets {
                store: &*install.store,
                problem: None,
            };
            let step = sign_in_step(
                &install.config(),
                &install.storage(),
                &secrets,
                &mut host,
                &accounts,
                are_profiles,
            );
            (step.expect("the step"), host.calls)
        };
        let (ended, calls) = sign_in(true);
        assert_eq!(ended.state, names::STATE_FAILED);
        let why = ended.detail.expect("a reason");
        assert!(why.contains("was removed meanwhile"), "{why}");
        assert!(calls.is_empty(), "{calls:?}");
        assert!(install.store.list().expect("names").is_empty());

        // A profile that `init` makes is not in the file yet.
        assert_eq!(sign_in(false).0.state, names::STATE_DONE);
        assert_eq!(install.store.list().expect("names").len(), 1);
    }

    #[test]
    fn a_store_that_cannot_take_the_sign_in_fails_the_step_before_the_browser() {
        let install = Install::fresh();
        install
            .store
            .refuse_writes(Some("the login keychain is locked"));
        let mut host = Scripted {
            sign_in: Some(Ok("ya29.test".to_string())),
            ..Scripted::default()
        };
        let request = InitRequest {
            provider: Some("gdrive".to_string()),
            ..install.flags()
        };
        let report = install.run(&request, None, &mut host).expect("init");
        assert!(!report.initialized);
        assert_eq!(states(&report), [("sign-in", "failed")]);
        assert_eq!(
            report.steps[0].detail.as_deref(),
            Some(
                format!(
                    "Google Drive: the sign-in of profile '{FIRST}' cannot be stored now: the login keychain is locked"
                )
                .as_str()
            ),
            "the words of `vapor auth login`"
        );
        assert!(
            host.calls.is_empty(),
            "no browser and no token read: {:?}",
            host.calls
        );
        assert!(!install.config().exists());
    }

    #[test]
    fn with_no_way_to_sign_in_the_rest_is_set_up_and_the_sign_in_waits() {
        let install = Install::fresh();
        let mut host = Scripted::default();
        let request = InitRequest {
            provider: Some("gdrive".to_string()),
            local: Some(install.folder("local")),
            cloud: Some("/Vapor".to_string()),
            ..InitRequest::default()
        };
        let report = install.run(&request, None, &mut host).expect("init");
        assert!(!report.initialized, "a sign-in that waits is not settled");
        assert_eq!(
            states(&report),
            [
                ("profile", "done"),
                ("sign-in", "waits"),
                ("service", "done"),
            ]
        );
        // Nobody is signed in, so nobody looked into the account.
        assert_eq!(host.calls, ["service", "install None"]);
        assert_eq!(
            report.steps[0].detail.as_deref(),
            Some("/Vapor was not looked up: not signed in yet")
        );
        assert!(host.notes.is_empty(), "no terminal: the summary says it");

        // The next run does only what is left: the sign-in.
        host.calls.clear();
        host.sign_in = Some(Ok("ya29.test".to_string()));
        let report = install
            .run(&InitRequest::default(), None, &mut host)
            .expect("second run");
        assert!(report.initialized, "{report:?}");
        // A daemon that runs holds the profile for that sign-in.
        let told = format!("tell the daemon {FIRST}");
        assert_eq!(host.calls, ["sign-in gdrive", told.as_str(), "service"]);
    }

    #[test]
    fn a_sign_in_kept_from_a_run_that_stopped_is_used_and_not_asked_for_again() {
        let install = Install::fresh();
        install.sign_in_before();
        let mut host = Scripted::default();
        let request = InitRequest {
            provider: Some("gdrive".to_string()),
            local: Some(install.folder("local")),
            cloud: Some("/Vapor".to_string()),
            ..InitRequest::default()
        };
        let report = install.run(&request, None, &mut host).expect("init");
        assert!(report.initialized, "{report:?}");
        assert_eq!(
            host.calls,
            [
                "account gdrive first",
                "folder gdrive first",
                "service",
                "install None"
            ]
        );
    }

    /// The cloud can end a sign-in between two runs. A run that can sign
    /// in does it again, before it asks for a folder. One that cannot
    /// leaves the sign-in as a step that waits.
    #[test]
    fn a_sign_in_that_the_cloud_takes_no_more_is_made_again_or_waits() {
        let request = |install: &Install| InitRequest {
            provider: Some("gdrive".to_string()),
            local: Some(install.folder("local")),
            cloud: Some("/Vapor".to_string()),
            ..InitRequest::default()
        };
        let run = |sign_in: Option<Result<String, String>>| {
            let install = Install::fresh();
            install.sign_in_before();
            let mut host = Scripted {
                stale: true,
                sign_in,
                ..Scripted::default()
            };
            let report = install
                .run(&request(&install), None, &mut host)
                .expect("init");
            (install, host, report)
        };

        let (_, host, report) = run(Some(Ok("ya29.again".to_string())));
        assert!(report.initialized, "{report:?}");
        assert_eq!(
            host.calls[..3],
            [
                "account gdrive first",
                "sign-in gdrive",
                "folder gdrive first"
            ]
        );
        assert!(host.notes[0].contains("takes the sign-in no more"));

        let (_, host, report) = run(None);
        assert_eq!(states(&report)[1], ("sign-in", "waits"), "{report:?}");
        assert!(
            !host.calls.contains(&"folder gdrive first".to_string()),
            "a look that cannot succeed: {:?}",
            host.calls
        );

        let (install, _, report) = run(Some(Err("the browser gave no answer".to_string())));
        assert_eq!(states(&report), [("sign-in", "failed")]);
        assert!(!install.config().exists());
        assert!(install.holds_a_sign_in(), "nothing is taken away");
    }

    /// What a look at a given cloud folder finds decides whether the run
    /// goes on. Only a folder that no daemon could use stops it.
    #[test]
    fn a_cloud_folder_that_cannot_be_one_is_refused_before_anything_is_written() {
        use constants::folders as codes;
        let refusal = |code| Err(CloudRefusal::new(code, "the reason"));
        for (folder, ends) in [
            (Ok(FolderState::NotAFolder), Some(codes::PROBLEM_UNUSABLE)),
            (
                refusal(codes::REFUSAL_TWO_NAMES),
                Some(codes::REFUSAL_TWO_NAMES),
            ),
            (refusal(codes::REFUSAL_UNREACHABLE), None),
            (refusal(codes::REFUSAL_REFUSED), None),
        ] {
            let install = Install::fresh();
            let mut host = Scripted {
                folder: Some(folder.clone()),
                ..Scripted::default()
            };
            let ended = install.run(&install.flags(), None, &mut host);
            match ends {
                Some(code) => {
                    let refused = Refusal::from(ended.expect_err("no such folder"));
                    assert_eq!(refused.code, code);
                    assert!(!install.config().exists());
                }
                None => {
                    let report = ended.expect("init");
                    let detail = report.steps[0].detail.as_deref().unwrap_or_default();
                    assert!(
                        detail.ends_with("was not looked up: the reason"),
                        "{folder:?}: {detail}"
                    );
                }
            }
        }
    }

    /// A local folder that a file stands in the way of stops the run as
    /// a cloud folder does.
    #[test]
    fn a_local_folder_that_cannot_be_one_is_refused_before_anything_is_written() {
        let install = Install::fresh();
        let file = install.folder("notes.txt");
        std::fs::write(&file, "notes").expect("a file");
        let request = InitRequest {
            local: Some(format!("{file}/in")),
            ..install.flags()
        };
        let ended = install.run(&request, None, &mut Scripted::default());
        let refused = Refusal::from(ended.expect_err("a file on the way"));
        assert_eq!(refused.code, constants::folders::PROBLEM_UNUSABLE);
        assert!(!install.config().exists());
    }

    /// A run with no terminal and no provider takes the one that the
    /// user signed in to, and says so. Another provider has to be named.
    #[test]
    fn a_profile_for_another_provider_drops_the_sign_in_made_before_it() {
        for (named, provider) in [(None, "gdrive"), (Some("filesystem"), "filesystem")] {
            let install = Install::fresh();
            install.sign_in_before();
            let mut host = Scripted::default();
            let request = InitRequest {
                provider: named.map(str::to_string),
                ..install.flags()
            };
            let report = install.run(&request, None, &mut host).expect("init");
            assert_eq!(report.profiles[0].provider, provider);
            assert_eq!(install.holds_a_sign_in(), provider == "gdrive");
            assert_eq!(
                host.notes
                    .iter()
                    .any(|note| note.starts_with("You are signed in to Google Drive.")),
                named.is_none(),
                "{:?}",
                host.notes
            );
        }
    }

    /// The mode comes after the folders, and only the mode says that one
    /// of them has to exist: a terminal asks for that one again.
    #[test]
    fn a_mirror_of_a_folder_that_is_not_there_is_not_set_up() {
        for (mode, question, side) in [
            ("push-only", "Folder on this device", "local"),
            ("pull-only", "Folder in the cloud", "cloud"),
        ] {
            let install = Install::fresh();
            std::fs::create_dir(install.folder("files")).expect("a folder with files");
            let (there, new) = (install.typed_folder("files"), install.typed_folder("fils"));
            // The other folder can be new.
            let other = install.typed_folder("other");
            let (local, cloud) = match side {
                "local" => (new, other),
                _ => (other, new),
            };
            let on_the_disk = || Scripted {
                folder: None,
                ..Scripted::default()
            };
            let mut host = on_the_disk();
            let mut answers =
                Answers::new(&["", local, cloud, mode, new, there, "", "", "yes", "yes"]);
            let report = install
                .run(&InitRequest::default(), Some(&mut answers), &mut host)
                .expect("init");
            let times = answers.asked.iter().filter(|asked| *asked == question);
            assert_eq!(times.count(), 3, "{:?}", answers.asked);
            assert!(
                answers
                    .shown
                    .iter()
                    .any(|shown| shown.contains("fils does not exist")),
                "{:?}",
                answers.shown
            );
            // The first list offers a new folder. The one after the mode
            // does not: Vapor would not make it.
            let offers: Vec<bool> = answers
                .shown
                .iter()
                .filter(|shown| shown.starts_with("A number opens a folder"))
                .map(|shown| shown.contains("new folder"))
                .collect();
            assert_eq!(offers, [true, true, false], "{:?}", answers.shown);
            let profile = &report.profiles[0];
            let source = match side {
                "local" => profile.local_root.as_deref(),
                _ => profile.cloud_root.as_deref(),
            };
            assert!(
                source.is_some_and(|source| source.ends_with("files")),
                "{mode}: {profile:?}"
            );

            // With nobody to ask, the command says what is wrong and
            // writes nothing.
            let install = Install::fresh();
            let request = InitRequest {
                local: Some(install.folder(if side == "local" { "fils" } else { "local" })),
                cloud: Some(install.folder("cloud")),
                mode: Some(mode.to_string()),
                ..InitRequest::default()
            };
            let ended = install.run(&request, None, &mut on_the_disk());
            let refused = Refusal::from(ended.expect_err("no folder to copy from"));
            assert_eq!(refused.code, constants::folders::PROBLEM_MISSING);
            assert!(!install.config().exists(), "{mode}: nothing is written");
        }
    }

    #[test]
    fn a_terminal_asks_about_a_one_way_mode_after_the_start() {
        // The answers after the start, the mode the profile ends with,
        // and whether it syncs then.
        for (after, mode, syncs) in [
            (&["yes"][..], "push-only", true),
            (&["no", "yes"][..], "two-way", true),
            (&["no", "no"][..], "push-only", false),
            (&["maybe", "", ""][..], "push-only", false),
        ] {
            let install = Install::fresh();
            let mut host = Scripted::default();
            let mut answers = Answers::new(&["", "push-only", "", "", "yes"]);
            answers.answers.extend(after);
            let report = install
                .run(&install.flags(), Some(&mut answers), &mut host)
                .expect("init");
            let start = answers
                .asked
                .iter()
                .position(|question| question == "Start now (yes, no)")
                .expect("the start");
            assert_eq!(answers.asked[start + 1], "Replace (yes, no)");
            assert_eq!(answers.asked.len(), start + 1 + after.len());
            assert!(
                host.notes
                    .iter()
                    .any(|note| note.contains("becomes a copy") && note.contains("deleted")),
                "{:?}",
                host.notes
            );

            assert_eq!(report.profiles[0].sync_mode, mode, "{after:?}");
            assert_eq!(report.initialized, syncs, "{after:?}: {report:?}");
            assert_eq!(report.question.is_some(), !syncs);

            // The next run asks only what has no answer yet.
            let mut answers = Answers::new(&["yes"]);
            let report = install
                .run(&InitRequest::default(), Some(&mut answers), &mut host)
                .expect("second run");
            assert_eq!(answers.asked.len(), usize::from(!syncs), "{after:?}");
            assert!(report.initialized, "{after:?}: {report:?}");
            assert!(report.question.is_none());

            // A yes is the answer to one question, and nothing more: the
            // daemon alone records that the user accepted the loss.
            let state_db = install.state_of_the_first_profile();
            let asked = state_db.decisions(true).expect("questions");
            if mode == "two-way" {
                assert!(asked.iter().all(|asked| !asked.is_open()), "{after:?}");
                let reason = state_db.state(constants::state::ONE_WAY_ASKS_AGAIN_KEY);
                assert_eq!(reason.expect("read"), None, "{after:?}");
            } else {
                assert_eq!(asked.len(), 1, "{after:?}: {asked:?}");
                assert_eq!(asked[0].choice.as_deref(), Some("enable"), "{after:?}");
                assert_eq!(asked[0].applied_at, None, "{after:?}");
            }
            let acknowledged = state_db.state(constants::state::ONE_WAY_ACKNOWLEDGED_KEY);
            assert_eq!(acknowledged.expect("read"), None, "{after:?}");
        }
    }

    /// A yes on a terminal keeps what tells the folder that the mirror
    /// copies from, when a file in it syncs. After the profile adopted the
    /// folder there is nothing to compare, and the yes keeps nothing.
    #[test]
    fn a_yes_keeps_the_folder_that_was_there() {
        // An empty identity with no record of its folder is a card that
        // nothing tells from another one: nothing is adopted. A yes keeps the four lines
        // of the mirror, what the question said of the folder, and the folder.
        for (holds_a_file, adopted, keeps) in [
            (true, None, Some(None)),
            (false, None, Some(Some("nothing-syncs"))),
            (true, Some("adopted"), None),
            (true, Some(""), Some(None)),
        ] {
            let install = Install::fresh();
            let request = install.flags();
            let local = std::path::PathBuf::from(request.local.as_deref().expect("a folder"));
            std::fs::create_dir_all(&local).expect("folder");
            if holds_a_file {
                std::fs::write(local.join("mine.txt"), b"mine").expect("file");
            }
            let mut answers = Answers::new(&["", "push-only", "", "", "yes", "no", "no"]);
            install
                .run(&request, Some(&mut answers), &mut Scripted::default())
                .expect("init");
            if let Some(identity) = adopted {
                if !identity.is_empty() {
                    vapor_providers::root_marker::adopt_with_id(
                        &local,
                        identity.to_string(),
                        "testdev",
                        SystemTime::UNIX_EPOCH,
                    )
                    .expect("the marker");
                }
                install
                    .state_of_the_first_profile()
                    .set_state(
                        constants::state::LOCAL_ROOT_IDENTITY_KEY,
                        identity,
                        SystemTime::UNIX_EPOCH,
                    )
                    .expect("adopted");
            }
            install
                .run(
                    &InitRequest::default(),
                    Some(&mut Answers::new(&["yes"])),
                    &mut Scripted::default(),
                )
                .expect("the yes");
            let kept = install
                .state_of_the_first_profile()
                .state(constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY)
                .expect("read");
            let kept = kept.map(|kept| kept.value);
            let kept = kept.as_deref().map(|kept| {
                let after_the_mirror: Vec<&str> = kept.lines().skip(4).collect();
                match after_the_mirror[..] {
                    [_folder] => None,
                    [what_it_said, _folder] => Some(what_it_said),
                    _ => panic!("{kept}"),
                }
            });
            assert_eq!(kept, keeps, "{holds_a_file} {adopted:?}");
        }
    }

    /// The folder that a mirror copies from is in an account. The command
    /// looks one time, and gives what the look found or the cause of none.
    #[test]
    fn a_yes_for_a_folder_in_an_account_goes_by_its_id() {
        use constants::folders::{REFUSAL_NO_ANSWER, REFUSAL_SIGN_IN_REQUIRED};
        let folder = |id: &str| {
            CloudAnswer::Source(vapor_daemon::mirror_source::SourceLook {
                folder: Some(id.to_string()),
                root: Some(id.to_string()),
                holds: vapor_daemon::mirror_source::InTheFolder::AFileSyncs,
            })
        };
        let no = |code: &str| CloudAnswer::Refused(CloudRefusal::new(code, "the cause"));
        for (adopted, during_the_look, answer, wanted) in [
            (None, None, folder("one"), Ok(Some("one"))),
            (None, None, no(REFUSAL_NO_ANSWER), Ok(None)),
            (Some("one"), None, folder("one"), Ok(None)),
            (
                Some("two"),
                None,
                folder("one"),
                Err("is not at its path now"),
            ),
            (
                Some("one"),
                None,
                no(REFUSAL_NO_ANSWER),
                Err("Google Drive gave no answer"),
            ),
            (
                Some("one"),
                None,
                no(REFUSAL_SIGN_IN_REQUIRED),
                Err("the cause"),
            ),
            (None, Some("one"), folder("one"), Ok(None)),
            (
                None,
                Some("two"),
                folder("one"),
                Err("is not at its path now"),
            ),
        ] {
            let what = format!("{adopted:?} {during_the_look:?} {answer:?}");
            let install = Install::fresh();
            let config = serde_json::json!({
                "provider": "gdrive",
                "localRoot": install.folder("local"),
                "cloudRoot": "/Photos",
                "syncMode": "pull-only",
            });
            std::fs::write(install.config(), config.to_string()).expect("config");
            let load = vapor_shared::config::load_from(&install.config());
            let profile = vapor_daemon::profiles::resolve_profiles(&load.config).remove(0);
            let mirror = Mirror::of(&profile).expect("a mirror");
            let adopts = |identity: Option<&str>| {
                if let Some(identity) = identity {
                    install
                        .state_of_the_first_profile()
                        .set_state(
                            constants::state::CLOUD_ROOT_IDENTITY_KEY,
                            identity,
                            SystemTime::UNIX_EPOCH,
                        )
                        .expect("the daemon adopts it");
                }
            };
            adopts(adopted);
            let mut looks = Vec::new();
            let answered = mirror.enable(
                &load,
                &install.storage(),
                &mirror.question_now(&install.storage()),
                &mut |request| {
                    looks.push(request.clone());
                    adopts(during_the_look);
                    answer.clone()
                },
                SystemTime::UNIX_EPOCH,
            );
            let [
                CloudRequest {
                    provider,
                    profile_id,
                    look: CloudLook::Source { path, .. },
                },
            ] = &looks[..]
            else {
                panic!("{what}: {looks:?}");
            };
            assert_eq!((&**provider, &**profile_id), ("gdrive", FIRST));
            assert_eq!(path, "/Photos");
            assert_eq!(
                mirror.waits(&install.storage()),
                wanted.is_err(),
                "{what}: {answered:?}"
            );
            match (&answered, wanted) {
                (Ok(other_text), Ok(_)) => assert_eq!(*other_text, None, "{what}"),
                (Err(refusal), Err(words)) => {
                    assert!(refusal.message.contains(words), "{what}: {refusal:?}");
                    // The app shows its own words for the other codes.
                    assert_eq!(refusal.code, constants::decision::REFUSAL_ANSWER_FAILED);
                }
                _ => panic!("{what}: {answered:?}"),
            }
            let kept = install
                .state_of_the_first_profile()
                .state(constants::state::ONE_WAY_CONFIRMED_SOURCE_KEY)
                .expect("read")
                .map(|entry| entry.value);
            let kept = kept.as_deref().and_then(|kept| kept.lines().last());
            assert_eq!(kept, wanted.unwrap_or_default(), "{what}");
        }
    }

    /// The local root is a link, and the disk that it leads to left. The
    /// command resolves another path than the daemon did, so the profile is
    /// another mirror for it than the one of the question.
    #[cfg(unix)]
    #[test]
    fn a_yes_while_the_link_of_the_local_root_leads_nowhere_is_refused() {
        let install = Install::fresh();
        let (link, disk) = (install.folder("link"), install.folder("disk"));
        std::fs::create_dir_all(&disk).expect("disk");
        std::fs::write(Path::new(&disk).join("mine.txt"), b"mine").expect("file");
        std::os::unix::fs::symlink(&disk, &link).expect("link");
        let config = serde_json::json!({
            "provider": "filesystem",
            "localRoot": link,
            "cloudRoot": install.folder("cloud"),
            "syncMode": "push-only",
        });
        std::fs::write(install.config(), config.to_string()).expect("config");
        let load = vapor_shared::config::load_from(&install.config());
        let mirror = || Mirror::of_the_profile(&load, FIRST).expect("a mirror");
        let storage = install.storage();
        let on_the_disk = &mut |_: &CloudRequest| panic!("the folder is on this device");
        let asked = mirror().ask(&load, &storage, None, on_the_disk, SystemTime::UNIX_EPOCH);
        let id = asked.expect("ask").expect("a question").id;
        let says_yes = || {
            super::super::decisions::resolve_in(
                &mut install.state_of_the_first_profile(),
                &load,
                FIRST,
                id,
                super::super::decisions::Answer {
                    choice: constants::decision::OPTION_ENABLE,
                    mark: None,
                    look: &mut |_| panic!("the folder is on this device"),
                },
                SystemTime::UNIX_EPOCH,
            )
        };
        let away = install.folder("away");
        std::fs::rename(&disk, &away).expect("the disk leaves");
        let refusal = says_yes().expect_err("a yes for no folder");
        assert!(
            refusal.message.contains("not the ones of this question"),
            "{refusal:?}"
        );
        std::fs::rename(&away, &disk).expect("the disk is back");
        assert!(mirror().waits(&storage), "nothing is recorded");
        says_yes().expect("the yes");
        assert!(!mirror().waits(&storage));
    }

    /// The adopted folder got empty before the yes. The question gives the
    /// reason under another number, and the yes to it counts.
    #[test]
    fn a_yes_for_a_folder_that_got_empty_shows_the_question_with_the_reason() {
        let install = Install::fresh();
        let mine = Path::new(&install.folder("local")).join("mine.txt");
        std::fs::create_dir_all(mine.parent().expect("a folder")).expect("folder");
        std::fs::write(&mine, b"mine").expect("file");
        let mut answers = Answers::new(&["", "push-only", "", "", "yes", "no", "no"]);
        install
            .run(
                &install.flags(),
                Some(&mut answers),
                &mut Scripted::default(),
            )
            .expect("init");
        let load = vapor_shared::config::load_from(&install.config());
        let profile = vapor_daemon::profiles::resolve_profiles(&load.config).remove(0);
        let mirror = Mirror::of(&profile).expect("a mirror");
        let local = profile.scope.local_root.clone().expect("local root");
        vapor_providers::root_marker::adopt_with_id(
            &local,
            "adopted".to_string(),
            "testdev",
            SystemTime::UNIX_EPOCH,
        )
        .expect("the marker");
        install
            .state_of_the_first_profile()
            .set_state(
                constants::state::LOCAL_ROOT_IDENTITY_KEY,
                "adopted",
                SystemTime::UNIX_EPOCH,
            )
            .expect("adopted");
        let says_yes = |read: &str| {
            mirror
                .enable(
                    &load,
                    &install.storage(),
                    read,
                    &mut |_| panic!("the folder is on this device"),
                    SystemTime::UNIX_EPOCH,
                )
                .expect("the yes")
        };
        let read = mirror.question_now(&install.storage());
        let number = |install: &Install| {
            let asked = install.state_of_the_first_profile().decisions(false);
            asked.expect("read").first().map(|asked| asked.id)
        };
        let was_read = number(&install);
        std::fs::remove_file(&mine).expect("it gets empty");
        let with_a_reason = says_yes(&read).expect("another text");
        let asked = number(&install).expect("the question is open");
        assert_ne!(was_read, Some(asked));
        assert!(
            with_a_reason.contains("has nothing to sync."),
            "{with_a_reason}"
        );
        assert_eq!(mirror.question_now(&install.storage()), with_a_reason);
        assert!(mirror.waits(&install.storage()));
        assert_eq!(says_yes(&with_a_reason), None);
        assert!(!mirror.waits(&install.storage()));
        assert_eq!(number(&install), None, "question {asked} has its answer");
    }

    /// The daemon found the folder that the mirror copies from empty. The
    /// terminal says so before it takes a yes, also when the daemon looked
    /// while the user read the other question.
    #[test]
    fn a_terminal_says_that_the_source_was_empty_before_it_takes_a_yes() {
        let install = Install::fresh();
        let mine = Path::new(&install.folder("local")).join("mine.txt");
        std::fs::create_dir_all(mine.parent().expect("a folder")).expect("folder");
        std::fs::write(&mine, b"mine").expect("file");
        let mut answers = Answers::new(&["", "push-only", "", "", "yes", "no", "no"]);
        install
            .run(
                &install.flags(),
                Some(&mut answers),
                &mut Scripted::default(),
            )
            .expect("init");
        let load = vapor_shared::config::load_from(&install.config());
        let profile = vapor_daemon::profiles::resolve_profiles(&load.config).remove(0);
        let mirror = Mirror::of(&profile).expect("a mirror");
        let read_before = mirror.question_now(&install.storage());
        assert!(
            !read_before.contains("has nothing to sync."),
            "{read_before}"
        );

        let fingerprint = vapor_daemon::one_way::fingerprint(
            profile.scope.sync_mode,
            &vapor_shared::paths::canonicalize_ahead(
                profile.scope.local_root.as_deref().expect("local root"),
            ),
            &profile.provider_kind,
            &profile.scope.cloud_root,
        );
        std::fs::remove_file(&mine).expect("it gets empty");
        vapor_daemon::one_way::settle_the_source(
            &mut install.state_of_the_first_profile(),
            &fingerprint,
            &vapor_daemon::mirror_source::SourceLook::default(),
            SystemTime::UNIX_EPOCH,
        )
        .expect("the look of the daemon");
        // The look comes with the adoption of the folder.
        let local = profile.scope.local_root.clone().expect("local root");
        vapor_providers::root_marker::adopt_with_id(
            &local,
            "adopted".to_string(),
            "testdev",
            SystemTime::UNIX_EPOCH,
        )
        .expect("the marker");
        install
            .state_of_the_first_profile()
            .set_state(
                constants::state::LOCAL_ROOT_IDENTITY_KEY,
                "adopted",
                SystemTime::UNIX_EPOCH,
            )
            .expect("adopted");
        let other = mirror
            .enable(
                &load,
                &install.storage(),
                &read_before,
                &mut |_| panic!("the folder is on this device"),
                SystemTime::UNIX_EPOCH,
            )
            .expect("the yes")
            .expect("another question");
        assert!(other.contains("has nothing to sync."), "{other}");
        assert!(mirror.waits(&install.storage()), "no yes is recorded");

        let mut host = Scripted::default();
        let report = install
            .run(
                &InitRequest::default(),
                Some(&mut Answers::new(&["yes"])),
                &mut host,
            )
            .expect("second run");
        assert!(host.notes.contains(&other), "{:?}", host.notes);
        assert!(report.initialized, "{report:?}");
    }

    /// The user said yes to the start, so the rest of the start happens
    /// although the terminal goes away before the one-way question has
    /// an answer.
    #[test]
    fn an_input_that_ends_after_the_start_leaves_the_question_and_starts_the_service() {
        for after in [&[LEAVES][..], &["no", LEAVES][..]] {
            let install = Install::fresh();
            let mut host = Scripted::default();
            let mut answers = Answers::new(&["", "push-only", "yes", "", "yes"]);
            answers.answers.extend(after);
            let report = install
                .run(&install.flags(), Some(&mut answers), &mut host)
                .expect("init");
            assert_eq!(
                states(&report),
                [
                    ("profile", "waits"),
                    ("sign-in", "not-needed"),
                    ("service", "done")
                ],
                "{after:?}"
            );
            assert_eq!(report.profiles[0].sync_mode, "push-only", "{after:?}");
            assert!(report.question.is_some(), "{after:?}");
            assert!(
                host.notes
                    .iter()
                    .any(|note| note.contains("No answer came")),
                "{after:?}: {:?}",
                host.notes
            );
        }
    }

    #[test]
    fn a_one_way_mode_with_no_terminal_waits_until_its_question_is_answered() {
        let install = Install::fresh();
        let mut host = Scripted::default();
        let request = InitRequest {
            mode: Some("push-only".to_string()),
            ..install.flags()
        };
        let waits = |report: &InitReport| {
            !report.initialized
                && report.steps[0].state == "waits"
                && report.steps[0]
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("vapor decisions list"))
        };
        let report = install.run(&request, None, &mut host).expect("init");
        assert!(waits(&report), "{report:?}");
        // The question comes with the report, as `vapor decisions list`
        // gives it, so a surface can show it and answer it.
        let question = report.question.as_ref().expect("the question");
        assert_eq!(question.profile_id, FIRST);
        assert_eq!(question.kind, constants::decision::KIND_ONE_WAY_MODE);
        assert_eq!(question.options[0].key, "enable");
        let (id, mark) = (question.id, question.mark.clone());

        // A later run finds the profile written and still held: the
        // question has no answer, so the install is not set up.
        let report = install
            .run(&InitRequest::default(), None, &mut host)
            .expect("second run");
        assert!(waits(&report), "{report:?}");
        let again = report.question.expect("the question");
        assert_eq!(
            (again.id, again.mark),
            (id, mark),
            "one question, however many runs"
        );

        // The answer, as the daemon records it.
        let config = vapor_shared::config::load_from(&install.config()).config;
        let profile = vapor_daemon::profiles::resolve_profiles(&config).remove(0);
        let database = vapor_shared::runtime_paths::profile_database_path_in(
            &install.storage().state,
            &profile.id,
        );
        std::fs::create_dir_all(database.parent().expect("parent")).expect("mkdir");
        let mut state_db = vapor_daemon::state_db::DurableStateDb::open(&database).expect("db");
        vapor_daemon::one_way::acknowledge(
            &mut state_db,
            profile.scope.sync_mode,
            &vapor_shared::paths::canonicalize_ahead(
                profile.scope.local_root.as_deref().expect("local root"),
            ),
            &profile.provider_kind,
            &profile.scope.cloud_root,
            SystemTime::UNIX_EPOCH,
        )
        .expect("acknowledge");
        drop(state_db);

        let report = install
            .run(&InitRequest::default(), None, &mut host)
            .expect("third run");
        assert!(report.initialized, "{report:?}");
    }

    #[test]
    fn a_host_that_keeps_no_sign_in_fails_the_step_and_makes_none() {
        let install = Install::fresh();
        let mut host = Scripted {
            sign_in: Some(Ok("ya29.test".to_string())),
            ..Scripted::default()
        };
        let request = InitRequest {
            provider: Some("gdrive".to_string()),
            local: Some(install.folder("local")),
            cloud: Some("/Vapor".to_string()),
            ..InitRequest::default()
        };
        let report = install
            .run_with(Some("no secret store"), &request, None, &mut host)
            .expect("init");
        assert!(!report.initialized);
        assert_eq!(states(&report), [("sign-in", "failed")]);
        assert!(
            report.steps[0]
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("no secret store")),
            "{report:?}"
        );
        assert!(
            host.calls.is_empty(),
            "no sign-in is made: {:?}",
            host.calls
        );
        assert!(!install.config().exists());

        // A provider with no account needs no store.
        let report = install
            .run_with(Some("no secret store"), &install.flags(), None, &mut host)
            .expect("init with the filesystem provider");
        assert!(report.initialized, "{report:?}");
    }

    #[test]
    fn start_at_login_follows_the_answer_and_a_no_is_not_asked_again() {
        // The flag says no: nothing is looked at and nothing installed.
        let install = Install::fresh();
        let mut host = Scripted::default();
        let request = InitRequest {
            auto_launch: Some(false),
            ..install.flags()
        };
        let report = install.run(&request, None, &mut host).expect("init");
        assert!(report.initialized, "off is an answer: {report:?}");
        assert_eq!(report.steps[2].state, "off");
        assert_eq!(host.calls, ["folder filesystem first", "decline"]);

        // A later run on a terminal does not ask again, and the service
        // follows the key.
        host.calls.clear();
        let mut answers = Answers::new(&[]);
        let report = install
            .run(&InitRequest::default(), Some(&mut answers), &mut host)
            .expect("second run");
        assert_eq!(report.steps[2].state, "off");
        assert!(answers.asked.is_empty(), "{:?}", answers.asked);
        assert_eq!(host.calls, ["service", "decline"]);

        // An explicit yes installs.
        host.calls.clear();
        let request = InitRequest {
            auto_launch: Some(true),
            linger: Some(false),
            ..InitRequest::default()
        };
        let report = install.run(&request, None, &mut host).expect("third run");
        assert_eq!(report.steps[2].state, "done");
        assert_eq!(host.calls, ["service", "install Some(false)"]);
    }

    /// The answer is a mark in the state of the new profile, and nothing in
    /// `vapor.json`. Only a no needs one.
    #[test]
    fn the_answer_about_the_first_sync_goes_to_the_new_profile_and_into_no_setting() {
        let is_fast = |install: &Install| {
            let id = &profiles::list(&install.config(), &install.storage()).profiles[0].id;
            let path =
                vapor_shared::runtime_paths::profile_database_path_in(&install.storage().state, id);
            path.exists().then(|| {
                vapor_daemon::state_db::DurableStateDb::open(&path)
                    .and_then(|state_db| state_db.first_sync_takes_full_speed())
                    .expect("the state of the profile")
            })
        };
        for (answer, flag, expected) in [
            (Some("no"), None, Some(false)),
            (Some("yes"), None, None),
            (Some(""), None, None),
            (None, Some(false), Some(false)),
            (None, Some(true), None),
            (None, None, None),
        ] {
            let install = Install::fresh();
            let request = InitRequest {
                fast_first_sync: flag,
                ..install.flags()
            };
            let mut answers = Answers::new(&["", "", "", answer.unwrap_or_default(), ""]);
            let prompter = answer.map(|_| &mut answers as &mut dyn Prompter);
            let mut host = Scripted::default();
            let report = install.run(&request, prompter, &mut host).expect("init");
            assert!(report.initialized, "{report:?}");
            assert_eq!(is_fast(&install), expected, "{answer:?}, {flag:?}");
            let text = std::fs::read_to_string(install.config()).expect("the file");
            assert!(!text.to_lowercase().contains("firstsync"), "{text}");
        }
    }

    #[test]
    fn a_terminal_answer_of_no_records_it() {
        let install = Install::fresh();
        let mut host = Scripted::default();
        // The provider and the mode take the suggestion; the folders
        // came as options.
        let mut answers = Answers::new(&["", "", "no"]);
        let report = install
            .run(&install.flags(), Some(&mut answers), &mut host)
            .expect("init");
        assert_eq!(report.steps[2].state, "off");
        assert_eq!(
            host.calls,
            ["folder filesystem first", "service", "decline"]
        );
    }

    #[test]
    fn a_service_that_cannot_be_installed_is_a_failed_step_and_not_a_lost_profile() {
        let install = Install::fresh();
        let mut host = Scripted {
            install: Err("vapord binary not found".to_string()),
            ..Scripted::default()
        };
        let report = install
            .run(&install.flags(), None, &mut host)
            .expect("init");
        assert!(!report.initialized);
        assert_eq!(
            states(&report),
            [
                ("profile", "done"),
                ("sign-in", "not-needed"),
                ("service", "failed"),
            ]
        );
        assert_eq!(
            profiles::list(&install.config(), &install.storage())
                .profiles
                .len(),
            1
        );
    }

    #[test]
    fn a_platform_with_no_service_manager_is_settled_without_the_service() {
        let install = Install::fresh();
        let mut host = Scripted {
            service: ServiceState::Unavailable("no service manager here".to_string()),
            ..Scripted::default()
        };
        let report = install
            .run(&install.flags(), None, &mut host)
            .expect("init");
        assert!(report.initialized);
        assert_eq!(report.steps[2].state, "unavailable");
    }

    #[test]
    fn options_for_a_profile_are_not_used_when_one_exists() {
        let install = Install::fresh();
        let mut host = Scripted::default();
        install
            .run(&install.flags(), None, &mut host)
            .expect("first run");
        let request = InitRequest {
            local: Some(install.folder("another")),
            cloud: Some(install.folder("another-cloud")),
            ..InitRequest::default()
        };
        let report = install.run(&request, None, &mut host).expect("second run");
        assert_eq!(report.profiles.len(), 1, "no second profile");
        assert!(
            host.notes
                .iter()
                .any(|note| note.contains("A profile exists already")),
            "{:?}",
            host.notes
        );
    }

    #[test]
    fn a_vapor_json_the_daemon_refuses_is_refused() {
        let install = Install::fresh();
        std::fs::write(install.config(), "{ not json").expect("write");
        let mut host = Scripted::default();
        let error = install
            .run(&install.flags(), None, &mut host)
            .expect_err("a broken file");
        assert!(error.to_string().contains("vapor.json"), "{error}");
        assert!(host.calls.is_empty());
    }

    #[test]
    fn the_json_shape_is_stable() {
        let report = InitReport {
            initialized: false,
            steps: vec![
                InitStep::new(names::STEP_PROFILE, names::STATE_DONE, None),
                InitStep::new(
                    names::STEP_SIGN_IN,
                    names::STATE_WAITS,
                    Some("sign in".to_string()),
                ),
                InitStep::new(names::STEP_SERVICE, names::STATE_OFF, None),
            ],
            profiles: vec![ProfileRow {
                id: "default".to_string(),
                name: "default".to_string(),
                provider: "gdrive".to_string(),
                local_root: Some("/home/alex/Vapor".to_string()),
                cloud_root: Some("/Vapor".to_string()),
                sync_mode: "two-way".to_string(),
                enabled: true,
                resource_limits: None,
                idle_boost: None,
                problem: None,
                picture: None,
            }],
            question: None,
            daemon: Some(DaemonLine {
                state: "sign-in-required".to_string(),
                reason: "sign in again".to_string(),
            }),
        };
        assert_eq!(
            serde_json::to_string(&report).expect("json"),
            concat!(
                r#"{"initialized":false,"steps":["#,
                r#"{"step":"profile","state":"done"},"#,
                r#"{"step":"sign-in","state":"waits","detail":"sign in"},"#,
                r#"{"step":"service","state":"off"}],"#,
                r#""profiles":[{"id":"default","name":"default","provider":"gdrive","#,
                r#""localRoot":"/home/alex/Vapor","cloudRoot":"/Vapor","syncMode":"two-way","#,
                r#""enabled":true}],"#,
                r#""daemon":{"state":"sign-in-required","reason":"sign in again"}}"#
            )
        );
    }
}
