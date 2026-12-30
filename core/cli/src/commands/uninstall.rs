//! `vapor uninstall`: removes Vapor, and never a synced folder or a file
//! in one.
//!
//! The command has one of two scopes ([`scope_of`]). The CLI of the
//! installed app removes the whole install of the account: the
//! background jobs, the sign-ins, the runtime directory, the preferences
//! of the app, the record of the installer, the `vapor` command, and the
//! app. With another runtime directory than the default one it removes
//! that directory, its sign-ins, and its jobs, and no app.
//!
//! The order keeps each step able to do its work, and a second run able
//! to finish: everything is looked at and every refusal comes first,
//! then the question, then the administrator rights, all with nothing
//! changed. The jobs go before what a daemon writes, the sign-ins before
//! the app (on macOS the daemon binary inside it deletes them), and
//! `vapor.json`, which says where the trash is, after the trash. The
//! command stops at the first step that fails, and a step with nothing
//! left to remove is `absent` in the next run. The record, the command,
//! and the app go last, and each of them is tried.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use vapor_daemon::files_aside::end_what_a_stop_left;
use vapor_daemon::profiles::{cloud_folders_on_a_disk, resolve_profiles};
use vapor_daemon::singleton::{SingletonLock, SingletonLockError};
use vapor_daemon::trash_copies::TrashCopies;
use vapor_lifecycle::JobOwner;
use vapor_platform::app_install::{
    AppProcess, AskAt, AuthorizedRemoval, Command as CommandAt, Look as AppLook,
};
use vapor_platform::fs_ops;
use vapor_platform::{
    AppInstall, AppInstallError, SecretStore, SecretStoreError, ServiceInstaller, ServiceStatus,
};
use vapor_shared::config::VaporConfigLoadResult;
use vapor_shared::constants::{self, install as names, uninstall as words};
use vapor_shared::runtime_paths;

use super::daemon_binary::behind_links;
use super::profiles::Prompter;
use super::refusal::Refusal;
use super::service::{AutoLaunchDoor, Service, installed_secret_command, set_auto_launch};
use super::trash::{self as trash_cmd, Location};

/// What a run removes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scope {
    /// Vapor, from the account that runs the command, and the app from
    /// the device.
    Install,
    /// One runtime directory that is not the default one, its sign-ins,
    /// and its jobs.
    Directory,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// The caller has the user's confirmation.
    pub yes: bool,
    pub dry_run: bool,
    pub empty_trash: bool,
    /// Ask for the administrator password in a dialog of the OS.
    pub dialog: bool,
}

/// One step, as `--json` prints it. `step` and `state` are words of
/// `constants::uninstall`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Step {
    pub step: &'static str,
    pub state: &'static str,
    pub detail: Option<String>,
}

/// Something that stays on the device.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Kept {
    pub kind: &'static str,
    pub profile_id: Option<String>,
    pub path: PathBuf,
    /// How many items a trash holds, and their size. Absent for a trash
    /// that could not be read.
    pub items: Option<usize>,
    pub size_bytes: Option<u64>,
    /// Why a trash could not be read.
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// Whether nothing of Vapor is left in the scope but what `kept`
    /// names.
    pub uninstalled: bool,
    /// Absent when the command was refused before it had one.
    pub scope: Option<Scope>,
    pub directory: PathBuf,
    /// One of the refusals of `constants::uninstall`, or `FAILED`.
    pub code: Option<&'static str>,
    pub message: Option<String>,
    pub steps: Vec<Step>,
    pub kept: Vec<Kept>,
}

impl Report {
    /// The report of a command that was refused before it had a scope.
    pub fn refused(directory: PathBuf, refusal: Refusal) -> Self {
        Self {
            uninstalled: false,
            scope: None,
            directory,
            code: Some(refusal.code),
            message: Some(refusal.message),
            steps: Vec::new(),
            kept: Vec::new(),
        }
    }

    fn state(&self, step: &str) -> Option<&'static str> {
        self.steps
            .iter()
            .find(|known| known.step == step)
            .map(|known| known.state)
    }

    fn waits(&self, step: &str) -> bool {
        self.state(step) == Some(words::STATE_NOT_RUN)
    }

    fn set(&mut self, step: &str, state: &'static str) {
        if let Some(known) = self.steps.iter_mut().find(|known| known.step == step) {
            known.state = state;
        }
    }

    fn explain(&mut self, step: &str, detail: &str) {
        if let Some(known) = self.steps.iter_mut().find(|known| known.step == step) {
            known.detail = Some(detail.to_string());
        }
    }

    /// Removes what `step` found, when it found something.
    fn run(
        &mut self,
        step: &'static str,
        removal: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), Refusal> {
        if !self.waits(step) {
            return Ok(());
        }
        removal().map_err(|reason| self.fail(step, reason))?;
        self.set(step, words::STATE_REMOVED);
        Ok(())
    }

    /// Marks `step` as failed, and says what is removed already and how
    /// a person goes on.
    fn fail(&mut self, step: &'static str, reason: String) -> Refusal {
        self.set(step, words::STATE_FAILED);
        self.explain(step, &reason);
        let of_state = |state: &str| {
            self.steps
                .iter()
                .filter(|known| known.state == state)
                .map(|known| label(known.step))
                .collect::<Vec<_>>()
        };
        let removed = of_state(words::STATE_REMOVED);
        let removed = if removed.is_empty() {
            "Nothing else was removed.".to_string()
        } else {
            format!("Removed before that: {}.", removed.join(", "))
        };
        Refusal {
            code: words::FAILED,
            message: format!(
                "could not remove {}: {reason}. {removed} Vapor is not fully removed: run `vapor \
                 uninstall` again when the cause is gone",
                label(step)
            ),
        }
    }
}

/// What a step removes, for a person.
fn label(step: &str) -> &'static str {
    match step {
        words::STEP_SERVICE => "the background jobs",
        words::STEP_APP_PROCESS => "the app that runs",
        words::STEP_LOGIN_ITEM => "the login item of the app",
        words::STEP_SIGN_INS => "the sign-ins",
        words::STEP_TRASH => "the trash",
        words::STEP_DIRECTORY => "the settings, the sync state, and the logs",
        words::STEP_PREFERENCES => "the preferences of the app",
        words::STEP_PACKAGE => "the record of the installer",
        words::STEP_LINK => "the `vapor` command",
        words::STEP_APP => "the app",
        _ => "a part of Vapor",
    }
}

/// How a person removes by hand what the helper with administrator
/// rights left.
fn by_hand(step: &str) -> String {
    match step {
        words::STEP_PACKAGE => format!("run `sudo pkgutil --forget {}`", names::MACOS_PACKAGE_ID),
        words::STEP_LINK => format!("run `sudo rm {}`", names::MACOS_COMMAND_PATH),
        _ => format!("move {} to the Trash in the Finder", names::MACOS_APP_PATH),
    }
}

fn refusal(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
    }
}

/// What the command removes, from facts alone. The whole install goes
/// only for the CLI of the installed app, run by the account itself:
/// the app, the command, the record, the preferences, and the jobs
/// follow no variable, so a test sandbox, a build in a checkout, or a
/// command under `sudo` must never reach them.
///
/// `directory` is the runtime directory, `home` what `HOME` says,
/// `account_home` the home folder of the account that runs the process,
/// `root` whether that account is `root`, `binary` this program, and
/// `installed` the CLI of the installed app, or `None` on an OS with no
/// install package.
pub fn scope_of(
    directory: &Path,
    home: Option<&Path>,
    account_home: Option<&Path>,
    root: bool,
    binary: Option<&Path>,
    installed: Option<&Path>,
) -> Result<Scope, Refusal> {
    let Some(account_home) = account_home else {
        return Err(refusal(
            words::REFUSED_NOT_THE_APP,
            "cannot tell the home folder of this account, so nothing is removed",
        ));
    };
    let is_the_default_of = |home: &Path| {
        runtime_paths::same_directory(
            directory,
            &home.join(constants::runtime::VAPOR_DIRECTORY_NAME),
        )
    };
    if !is_the_default_of(account_home) && !home.is_some_and(is_the_default_of) {
        return Ok(Scope::Directory);
    }
    let Some(installed) = installed else {
        return Err(refusal(
            words::REFUSED_UNSUPPORTED,
            "Vapor has no install package on this system yet, so there is nothing that `vapor \
             uninstall` can remove as a whole. `vapor service uninstall` removes the background \
             jobs",
        ));
    };
    // With a `HOME` of its own too (`sudo -H`, a root shell): the app
    // would go, and the jobs and the sign-ins of the person would stay
    // with nothing to remove them.
    if root {
        return Err(refusal(
            words::REFUSED_NOT_THE_APP,
            "this runs as root, and the background jobs, the sign-ins, and the settings belong to \
             your own account. Run `vapor uninstall` as yourself, without `sudo`: it asks for an \
             administrator password when it needs one",
        ));
    }
    if !home.is_some_and(|home| runtime_paths::same_directory(home, account_home)) {
        return Err(refusal(
            words::REFUSED_NOT_THE_APP,
            format!(
                "HOME is not the home folder of the account that runs this command, {}",
                account_home.display()
            ),
        ));
    }
    if !binary.is_some_and(|binary| runtime_paths::same_directory(binary, installed)) {
        return Err(refusal(
            words::REFUSED_NOT_THE_APP,
            format!(
                "this is not the `vapor` of the installed app, so it does not remove the install \
                 of this account. Run `{} uninstall`",
                names::MACOS_COMMAND_PATH
            ),
        ));
    }
    Ok(Scope::Install)
}

type OpenSecrets = dyn Fn(Option<&str>) -> Result<Box<dyn SecretStore>, SecretStoreError>;

/// Everything that a run reaches.
pub struct Target {
    pub scope: Scope,
    /// The runtime directory.
    pub directory: PathBuf,
    /// The service of the runtime directory, where the OS has one.
    pub service: Option<Service>,
    /// What the installer put on the device, for [`Scope::Install`].
    pub app: Option<Box<dyn AppInstall>>,
    /// Opens the secret store, with the secrets program that the daemon
    /// job carries.
    pub open_secrets: Box<OpenSecrets>,
    /// How long a daemon whose job is gone gets to end.
    pub daemon_wait: Duration,
}

/// How long a daemon gets to end after its job is removed. The service
/// manager ends it, so a few seconds are for its last writes.
pub const DAEMON_WAIT: Duration = Duration::from_secs(15);
const DAEMON_POLL: Duration = Duration::from_millis(100);

impl Target {
    /// The install or the runtime directory that this process is for.
    /// `open_service` runs only once the scope is known: before that,
    /// nothing says that this process may look at the service.
    pub fn of_this_process(
        open_service: impl FnOnce() -> Result<Option<Service>, String>,
    ) -> Result<Self, Refusal> {
        let directory = runtime_paths::vapor_directory();
        let scope = scope_of(
            &directory,
            runtime_paths::home_directory().as_deref(),
            vapor_platform::app_install::account_home().ok().as_deref(),
            vapor_platform::app_install::runs_as_root(),
            super::daemon_binary::cli_path().as_deref(),
            vapor_platform::app_install::installed_cli(),
        )?;
        let app = match scope {
            Scope::Install => Some(native_app().map_err(of_the_app)?),
            Scope::Directory => None,
        };
        let service = open_service().map_err(|error| {
            refusal(
                words::REFUSED_LOOK,
                format!("cannot read the background jobs: {error}. Nothing was removed"),
            )
        })?;
        Ok(Self {
            scope,
            directory,
            service,
            app,
            open_secrets: Box::new(|command_of_the_job| {
                let command = vapor_platform::CommandSecretStore::from_environment()
                    .or_else(|| vapor_platform::CommandSecretStore::named_by(command_of_the_job));
                vapor_platform::open_store_behind(
                    command,
                    vapor_platform::SecretAccess::Interactive,
                )
            }),
            daemon_wait: DAEMON_WAIT,
        })
    }

    fn trash_root(&self) -> PathBuf {
        self.directory
            .join(constants::runtime::TRASH_DIRECTORY_NAME)
    }

    fn state_directory(&self) -> PathBuf {
        self.directory
            .join(constants::runtime::STATE_DIRECTORY_NAME)
    }

    fn configuration(&self) -> PathBuf {
        self.directory
            .join(constants::runtime::CONFIGURATION_FILE_NAME)
    }

    fn lock_file(&self) -> PathBuf {
        self.directory
            .join(constants::runtime::DAEMON_LOCK_FILE_NAME)
    }
}

/// The one place in the CLI that reaches the installed app of this
/// device; `clippy.toml` keeps it so.
#[cfg(not(test))]
#[allow(clippy::disallowed_methods)]
fn native_app() -> Result<Box<dyn AppInstall>, AppInstallError> {
    Ok(Box::new(
        vapor_platform::NativeAppInstall::for_current_user()?,
    ))
}

/// A unit test never reaches the app of the person who runs it.
#[cfg(test)]
fn native_app() -> Result<Box<dyn AppInstall>, AppInstallError> {
    Err(AppInstallError::NotReached(
        "a unit test never reaches the installed app".to_string(),
    ))
}

/// The refusal for an error of the app install that comes before the
/// first change.
fn of_the_app(error: AppInstallError) -> Refusal {
    let nothing = "Nothing was removed";
    match &error {
        AppInstallError::Cancelled => {
            refusal(words::REFUSED_CANCELLED, format!("{error}. {nothing}"))
        }
        AppInstallError::Refused(_) => refusal(
            words::REFUSED_NO_RIGHTS,
            format!(
                "{error}. {nothing}. Run `vapor uninstall` in a terminal, with an account that is \
                 an administrator"
            ),
        ),
        AppInstallError::NoDialog(_) => refusal(
            words::REFUSED_NO_DIALOG,
            format!(
                "{error}. {nothing}. Run `vapor uninstall` in a terminal, which asks for the \
                 password there"
            ),
        ),
        AppInstallError::NotReached(_) => refusal(words::REFUSED_NOT_THE_APP, error.to_string()),
        AppInstallError::Unsupported(_) => refusal(words::REFUSED_UNSUPPORTED, error.to_string()),
        AppInstallError::Failed(_) => refusal(words::REFUSED_LOOK, format!("{error}. {nothing}")),
    }
}

/// Removes what `target` names, or says what it would remove. `prompter`
/// asks a person, and is `None` where nobody can answer.
pub fn run(
    target: &Target,
    options: &Options,
    prompter: Option<&mut dyn Prompter>,
    now: Instant,
) -> Report {
    let mut report = Report {
        uninstalled: false,
        scope: Some(target.scope),
        directory: target.directory.clone(),
        code: None,
        message: None,
        steps: Vec::new(),
        kept: Vec::new(),
    };
    if let Err(refusal) = remove(target, options, prompter, now, &mut report) {
        report.code = Some(refusal.code);
        report.message = Some(refusal.message);
    }
    report.uninstalled = report.code.is_none()
        && report
            .steps
            .iter()
            .all(|step| step.state != words::STATE_NOT_RUN);
    report
}

fn remove(
    target: &Target,
    options: &Options,
    prompter: Option<&mut dyn Prompter>,
    now: Instant,
    report: &mut Report,
) -> Result<(), Refusal> {
    let found = Found::look(target)?;
    report.steps = found.steps(target, options);
    report.kept = found.kept(options);
    let nothing_waits = report
        .steps
        .iter()
        .all(|step| step.state != words::STATE_NOT_RUN);
    if options.dry_run || nothing_waits {
        return Ok(());
    }

    if !options.yes {
        let Some(prompter) = prompter else {
            return Err(refusal(
                words::REFUSED_CONFIRMATION,
                "removing Vapor needs a confirmation; pass --yes to give it, or --dry-run to see \
                 what goes",
            ));
        };
        let answer = prompter.confirm(&question(&found, report, options));
        if !matches!(answer, Ok(true)) {
            return Err(refusal(words::REFUSED_CONFIRMATION, "Nothing was removed"));
        }
    }
    // The last thing before the first change: a person who closes the
    // question for the password still has the whole install.
    let rights = match target.app.as_deref() {
        Some(app) if found.app.needs_an_administrator() => Some(
            app.authorize(if options.dialog {
                AskAt::Dialog
            } else {
                AskAt::Terminal
            })
            .map_err(of_the_app)?,
        ),
        _ => None,
    };

    remove_what(&found, target, options, rights, now, report).map_err(|mut refusal| {
        if let Some(hint) = found.where_the_sign_ins_are(report) {
            refusal.message.push_str(&hint);
        }
        refusal
    })
}

/// The steps, after every question has its answer.
fn remove_what(
    found: &Found,
    target: &Target,
    options: &Options,
    rights: Option<Box<dyn AuthorizedRemoval>>,
    now: Instant,
    report: &mut Report,
) -> Result<(), Refusal> {
    let app = target.app.as_deref();
    report.run(words::STEP_SERVICE, || found.remove_jobs(target, now))?;
    // Held until the directory goes, so no daemon starts in the middle.
    let lock = take_the_lock(target).map_err(|reason| {
        let reason = if found.jobs.ours {
            format!("the jobs are gone, but {reason}")
        } else {
            reason
        };
        report.fail(words::STEP_SERVICE, reason)
    })?;
    report.run(words::STEP_APP_PROCESS, || {
        app.map_or(Ok(()), |app| app.end_app())
            .map_err(|error| error.to_string())
    })?;
    // The line that stays starts nothing, so a failure here stops no
    // other step. The text of the command then says how to remove it.
    if let Some(app) = app.filter(|_| report.waits(words::STEP_LOGIN_ITEM)) {
        match app.remove_login_item() {
            Ok(true) => report.set(words::STEP_LOGIN_ITEM, words::STATE_REMOVED),
            Ok(false) => report.set(words::STEP_LOGIN_ITEM, words::STATE_ABSENT),
            Err(error) => {
                report.set(words::STEP_LOGIN_ITEM, words::STATE_FAILED);
                report.explain(words::STEP_LOGIN_ITEM, &error.to_string());
            }
        }
    }
    report.run(words::STEP_SIGN_INS, || found.remove_sign_ins())?;

    let mut others = Vec::new();
    let removed = found.remove_trash(target, options.empty_trash, &mut others);
    // What the daemon put there until it ended counts too.
    let trash = found.look_at_the_trash(target);
    report.kept.retain(|kept| kept.kind != words::KEPT_TRASH);
    report
        .kept
        .extend(trash.kept(options.empty_trash && removed.is_ok()));
    match removed {
        Ok(()) if report.waits(words::STEP_TRASH) => {
            let state = if found.trash.items() == 0 && trash.holds_something() {
                words::STATE_KEPT
            } else {
                words::STATE_REMOVED
            };
            report.set(words::STEP_TRASH, state);
        }
        Ok(()) if trash.holds_something() && !options.empty_trash => {
            report.set(words::STEP_TRASH, words::STATE_KEPT);
        }
        Ok(()) => {}
        Err(reason) => return Err(report.fail(words::STEP_TRASH, reason)),
    }

    found.end_the_old_files(target);
    let left = found
        .remove_directory(target, lock)
        .map_err(|reason| report.fail(words::STEP_DIRECTORY, reason))?;
    report
        .kept
        .retain(|kept| ![words::KEPT_COPIES, words::KEPT_OTHER].contains(&kept.kind));
    report.kept.extend(others.into_iter().map(other));
    report.kept.extend(left.kept());
    if report.waits(words::STEP_DIRECTORY) {
        let stays = is_there(&target.directory);
        let state = if stays && found.entries.own.is_empty() {
            words::STATE_KEPT
        } else {
            words::STATE_REMOVED
        };
        report.set(words::STEP_DIRECTORY, state);
        if stays && state == words::STATE_REMOVED {
            report.explain(
                words::STEP_DIRECTORY,
                "the folder itself stays, with what is kept in it",
            );
        }
    }

    report.run(words::STEP_PREFERENCES, || {
        app.map_or(Ok(()), |app| app.remove_preferences())
            .map_err(|error| error.to_string())
    })?;
    match (app, rights) {
        (Some(app), Some(rights)) => remove_as_administrator(app, rights, report),
        _ => Ok(()),
    }
}

/// The record of the installer, the command, and the app. What is gone
/// comes from a look after it: the helper says only whether it came to
/// its end.
fn remove_as_administrator(
    app: &dyn AppInstall,
    rights: Box<dyn AuthorizedRemoval>,
    report: &mut Report,
) -> Result<(), Refusal> {
    let removed = rights.remove();
    let left = app.look();
    let mut still_there = Vec::new();
    for (step, there) in [
        (
            words::STEP_PACKAGE,
            left.as_ref().map(|look| look.package_record),
        ),
        (
            words::STEP_LINK,
            left.as_ref()
                .map(|look| look.command == CommandAt::OfTheApp),
        ),
        (words::STEP_APP, left.as_ref().map(|look| look.app)),
    ] {
        if !report.waits(step) {
            continue;
        }
        // With no look, the end of the helper is all there is.
        if there.unwrap_or(removed.is_err()) {
            report.set(step, words::STATE_FAILED);
            still_there.push(step);
        } else {
            report.set(step, words::STATE_REMOVED);
        }
    }
    if still_there.is_empty() {
        return Ok(());
    }
    let reason = match removed {
        Ok(()) => "it is still there after the removal".to_string(),
        Err(error) => error.to_string(),
    };
    for step in &still_there {
        report.explain(step, &reason);
    }
    Err(refusal(
        words::FAILED,
        format!(
            "could not remove {}: {reason}. Everything else of Vapor is removed. To remove what \
             is left by hand, {}",
            still_there
                .iter()
                .map(|step| label(step))
                .collect::<Vec<_>>()
                .join(", "),
            still_there
                .iter()
                .map(|step| by_hand(step))
                .collect::<Vec<_>>()
                .join(", then "),
        ),
    ))
}

/// The jobs of the service as one read found them.
#[derive(Debug, Default)]
struct JobsFound {
    /// A job of this install is registered.
    ours: bool,
    /// The daemon job of this install runs.
    runs: bool,
    /// The secrets program of the daemon job.
    secrets_command: Option<String>,
}

impl JobsFound {
    fn look(target: &Target) -> Result<Self, Refusal> {
        let unread = |error: vapor_platform::ServiceInstallError| {
            refusal(
                words::REFUSED_LOOK,
                format!("cannot read the background jobs: {error}. Nothing was removed"),
            )
        };
        let jobs = match target.service.as_ref().map(|service| &service.jobs) {
            Some(Ok(jobs)) => jobs,
            Some(Err(reason)) if target.scope == Scope::Install => {
                return Err(refusal(
                    words::REFUSED_LOOK,
                    format!("cannot read the background jobs: {reason}. Nothing was removed"),
                ));
            }
            // A service manager that this command does not reach holds
            // nothing that it can name. A daemon of this directory is
            // found by its lock.
            _ => return Ok(Self::default()),
        };
        let daemon = jobs.daemon.owner().map_err(unread)?;
        let supervisor = jobs.supervisor.owner().map_err(unread)?;
        if target.scope == Scope::Install
            && let Some(reason) = [&daemon, &supervisor]
                .into_iter()
                .find_map(JobOwner::refusal)
        {
            return Err(refusal(
                words::REFUSED_OTHER_INSTALL,
                format!("{reason}. Nothing was removed"),
            ));
        }
        let daemon = daemon == JobOwner::ThisInstall;
        Ok(Self {
            ours: daemon || supervisor == JobOwner::ThisInstall,
            runs: daemon && jobs.daemon.status().map_err(unread)? == ServiceStatus::Running,
            secrets_command: daemon
                .then(|| jobs.daemon.installed_environment().unwrap_or_default())
                .as_deref()
                .and_then(installed_secret_command)
                .map(str::to_string),
        })
    }
}

/// The trash of this device.
#[derive(Debug, Default)]
struct TrashFound {
    /// Each place, the folder that holds one for each profile, with the
    /// items in it and their size.
    places: BTreeMap<PathBuf, (usize, u64)>,
    /// What is out of reach now, with the reason.
    unread: Vec<Kept>,
    /// The folder in the runtime directory, when it holds a file and
    /// nothing in `unread` is in it.
    holds_a_file: Option<PathBuf>,
}

impl TrashFound {
    /// In a folder that is not `of_vapor`, only a trash with items of
    /// Vapor in it is one: a run before this one can have left it.
    fn look(
        target: &Target,
        config: &VaporConfigLoadResult,
        device_id: &str,
        of_vapor: bool,
    ) -> Self {
        let root = target.trash_root();
        let (folders, unread) =
            trash_cmd::device_folders(&config.config, &root, device_id, &target.state_directory());
        let mut unread: Vec<Kept> = unread
            .into_iter()
            .map(|place| out_of_reach(Some(place.profile_id), place.path, place.reason))
            .collect();
        let mut places: BTreeMap<PathBuf, (usize, u64)> = BTreeMap::new();
        for folder in folders {
            let place = folder.path.parent().unwrap_or(&folder.path).to_path_buf();
            let held = places.entry(place).or_default();
            held.0 += folder.count;
            held.1 += folder.size_bytes;
        }
        for (link, reason) in links_that_lead_nowhere(&root) {
            if unread.iter().all(|known| known.path != link) {
                unread.push(out_of_reach(None, link, reason));
            }
        }
        let has_a_row = unread.iter().any(|place| place.path.starts_with(&root));
        let found = Self {
            places,
            unread,
            holds_a_file: (!has_a_row && holds_a_file(&root)).then_some(root),
        };
        if of_vapor || found.items() > 0 {
            found
        } else {
            Self::default()
        }
    }

    fn items(&self) -> usize {
        self.places.values().map(|(items, _)| items).sum()
    }

    fn size_bytes(&self) -> u64 {
        self.places.values().map(|(_, bytes)| bytes).sum()
    }

    fn holds_something(&self) -> bool {
        self.items() > 0 || self.holds_a_file.is_some() || !self.unread.is_empty()
    }

    /// What stays when the rest of the trash was `emptied`, or when it
    /// was not.
    fn kept(&self, emptied: bool) -> Vec<Kept> {
        let at = |path: &Path, (items, bytes): (usize, u64)| Kept {
            kind: words::KEPT_TRASH,
            profile_id: None,
            path: path.to_path_buf(),
            items: Some(items),
            size_bytes: Some(bytes),
            reason: None,
        };
        let mut kept = Vec::new();
        if !emptied {
            kept.extend(
                self.places
                    .iter()
                    .filter(|(_, (items, _))| *items > 0)
                    .map(|(path, held)| at(path, *held)),
            );
            // Files that no list shows, the rest of a removal that
            // stopped in the middle for example.
            kept.extend(
                self.holds_a_file
                    .iter()
                    .filter(|root| self.places.get(*root).is_none_or(|(items, _)| *items == 0))
                    .map(|root| at(root, (0, 0))),
            );
        }
        kept.extend(self.unread.iter().cloned());
        kept
    }
}

/// The sign-ins of the runtime directory.
struct SignIns {
    store: Box<dyn SecretStore>,
    names: Vec<String>,
}

/// What one look found, with nothing changed.
struct Found {
    config: VaporConfigLoadResult,
    device_id: String,
    /// The synced folders, as `vapor.json` names them.
    folders: Vec<Kept>,
    jobs: JobsFound,
    /// `None` on a host with no secret store, where no sign-in can be.
    sign_ins: Option<SignIns>,
    trash: TrashFound,
    /// Vapor uses the folder. One that `VAPOR_DIR` names by mistake can
    /// have `logs` or a `state` of its own, and nothing in it goes.
    of_vapor: bool,
    entries: Entries,
    app: AppLook,
}

impl Found {
    fn look(target: &Target) -> Result<Self, Refusal> {
        let jobs = JobsFound::look(target)?;
        let app = match &target.app {
            Some(app) => app.look().map_err(of_the_app)?,
            None => AppLook::default(),
        };
        if app.runs_for_another_account {
            return Err(refusal(
                words::REFUSED_OTHER_ACCOUNT,
                "Vapor runs for another account of this device, and the app is the same for all. \
                 Log in to that account and quit Vapor there first. Nothing was removed",
            ));
        }
        if !jobs.runs && is_there(&target.lock_file()) {
            match SingletonLock::acquire(target.lock_file()) {
                Ok(lock) => drop(lock),
                Err(SingletonLockError::AlreadyRunning(_)) => {
                    return Err(refusal(
                        words::REFUSED_DAEMON,
                        format!(
                            "a daemon that no background job started runs on {}. Stop it first. \
                             Nothing was removed",
                            target.directory.display()
                        ),
                    ));
                }
                Err(error) => {
                    return Err(refusal(
                        words::REFUSED_LOOK,
                        format!(
                            "cannot tell whether a daemon is running: {error}. Nothing was removed"
                        ),
                    ));
                }
            }
        }
        let config = vapor_shared::config::load_from(&target.configuration());
        let device_id =
            vapor_shared::device_id::persisted(&target.configuration()).unwrap_or_default();
        let folders = synced_folders(&config);
        let of_vapor = target.scope == Scope::Install
            || jobs.ours
            || is_there(&target.configuration())
            || is_there(&target.lock_file());
        Ok(Self {
            sign_ins: sign_ins(target, jobs.secrets_command.as_deref())?,
            trash: TrashFound::look(target, &config, &device_id, of_vapor),
            entries: Entries::of(&target.directory, of_vapor, &folders).map_err(|error| {
                refusal(
                    words::REFUSED_LOOK,
                    format!(
                        "cannot read {}: {error}. Nothing was removed",
                        target.directory.display()
                    ),
                )
            })?,
            config,
            device_id,
            folders,
            jobs,
            of_vapor,
            app,
        })
    }

    /// The steps of the scope, each with what a run would find.
    fn steps(&self, target: &Target, options: &Options) -> Vec<Step> {
        let there = |there: bool| {
            if there {
                words::STATE_NOT_RUN
            } else {
                words::STATE_ABSENT
            }
        };
        let sign_ins = self
            .sign_ins
            .as_ref()
            .is_some_and(|found| !found.names.is_empty());
        let trash = if !self.trash.holds_something() {
            words::STATE_ABSENT
        } else if options.empty_trash
            && (self.trash.items() > 0 || self.trash.holds_a_file.is_some())
        {
            words::STATE_NOT_RUN
        } else {
            words::STATE_KEPT
        };
        let directory =
            if !is_there(&target.directory) || (!self.of_vapor && trash == words::STATE_ABSENT) {
                words::STATE_ABSENT
            } else if self.entries.own.is_empty()
                && (self.entries.kept().next().is_some() || trash == words::STATE_KEPT)
            {
                words::STATE_KEPT
            } else {
                words::STATE_NOT_RUN
            };
        let app = &self.app;
        let app_process = match app.app_process {
            AppProcess::None => words::STATE_ABSENT,
            AppProcess::Runs => words::STATE_NOT_RUN,
            AppProcess::StartedThis => words::STATE_KEPT,
        };
        let link = match app.command {
            CommandAt::Absent => words::STATE_ABSENT,
            CommandAt::OfTheApp => words::STATE_NOT_RUN,
            CommandAt::OfAnotherProgram => words::STATE_KEPT,
        };
        let steps: &[(&'static str, &'static str, Option<&str>)] = &[
            (words::STEP_SERVICE, there(self.jobs.ours), None),
            (
                words::STEP_APP_PROCESS,
                app_process,
                (app_process == words::STATE_KEPT)
                    .then_some("the app started this command, and ends itself"),
            ),
            // No look can see the item: the app says it when it removes it.
            (words::STEP_LOGIN_ITEM, there(app.app), None),
            (words::STEP_SIGN_INS, there(sign_ins), None),
            (words::STEP_TRASH, trash, None),
            (
                words::STEP_DIRECTORY,
                directory,
                self.config.unreadable.then_some(
                    "vapor.json cannot be read, so this names no synced folder and no trash \
                         on another disk",
                ),
            ),
            (words::STEP_PREFERENCES, there(app.preferences), None),
            (words::STEP_PACKAGE, there(app.package_record), None),
            (
                words::STEP_LINK,
                link,
                (link == words::STATE_KEPT).then_some("the command is of another program"),
            ),
            (words::STEP_APP, there(app.app), None),
        ];
        steps
            .iter()
            .filter(|(step, ..)| {
                target.scope == Scope::Install
                    || [
                        words::STEP_SERVICE,
                        words::STEP_SIGN_INS,
                        words::STEP_TRASH,
                        words::STEP_DIRECTORY,
                    ]
                    .contains(step)
            })
            .map(|&(step, state, detail)| Step {
                step,
                state,
                detail: detail.map(str::to_string),
            })
            .collect()
    }

    fn kept(&self, options: &Options) -> Vec<Kept> {
        let mut kept = self.folders.clone();
        kept.extend(self.trash.kept(options.empty_trash));
        kept.extend(self.entries.kept());
        kept
    }

    /// Where a run that starts after a failure finds the sign-ins, while
    /// they are there: the daemon job that named a secrets program can
    /// be gone, and nothing else names it.
    fn where_the_sign_ins_are(&self, report: &Report) -> Option<String> {
        let sign_ins = self.sign_ins.as_ref()?;
        let waits = matches!(
            report.state(words::STEP_SIGN_INS),
            Some(words::STATE_NOT_RUN | words::STATE_FAILED)
        );
        (self.jobs.secrets_command.is_some() && waits).then(|| {
            format!(
                ". The sign-ins are in {}: set {} to that program for the next run",
                sign_ins.store.describe(),
                constants::env::VAPOR_SECRETS_COMMAND
            )
        })
    }

    /// The jobs of this install, through the doors that every command
    /// uses: the key goes to `false` with them, so an app that starts
    /// after a failure further on registers none.
    fn remove_jobs(&self, target: &Target, now: Instant) -> Result<(), String> {
        let Some(service) = &target.service else {
            return Ok(());
        };
        if self.config.unreadable {
            // No key can be written into this file, and it goes with
            // the directory.
            let jobs = service.reached().map_err(|error| error.to_string())?;
            let _change = jobs.change.hold().map_err(|error| error.to_string())?;
            jobs.supervisor
                .disable_and_uninstall()
                .map_err(|error| error.to_string())?;
            return service
                .manager
                .unregister_for_auto_launch(true)
                .map(drop)
                .map_err(|error| error.to_string());
        }
        let door = match target.scope {
            Scope::Install => AutoLaunchDoor::Service,
            Scope::Directory => AutoLaunchDoor::Key,
        };
        set_auto_launch(false, door, service, &|| None, now)
            .map(drop)
            .map_err(|error| error.to_string())
    }

    fn remove_sign_ins(&self) -> Result<(), String> {
        let Some(SignIns { store, names }) = &self.sign_ins else {
            return Ok(());
        };
        for name in names {
            match store.delete(name) {
                Ok(()) | Err(SecretStoreError::NotFound(_)) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(())
    }

    fn look_at_the_trash(&self, target: &Target) -> TrashFound {
        TrashFound::look(target, &self.config, &self.device_id, self.of_vapor)
    }

    /// Removes the trash of this install when `empty` says so, and the
    /// folders of a trash that holds no file in each case. The trash
    /// that Vapor keeps in a cloud folder stays: it is in a synced
    /// folder. A link to a folder that is away stays too, because it is
    /// what says where that trash is. `others` gets each synced folder
    /// that was found in a trash.
    fn remove_trash(
        &self,
        target: &Target,
        empty: bool,
        others: &mut Vec<PathBuf>,
    ) -> Result<(), String> {
        let root = target.trash_root();
        // The daemon ran until now, so the look is a new one.
        let look = self.look_at_the_trash(target);
        let mut places: BTreeSet<PathBuf> = look.places.into_keys().collect();
        if self.of_vapor {
            places.insert(root.clone());
        }
        if empty {
            // A folder of a profile can be a link, which the removal
            // below takes as a link.
            trash_cmd::empty(
                trash_cmd::empty_places(
                    &self.config.config,
                    super::refusal::configuration_problems(&self.config).is_empty(),
                    &root,
                    &self.device_id,
                    &target.state_directory(),
                    None,
                    Some(Location::Device),
                )
                .places,
            );
        }
        for place in places {
            if !is_there(&place)
                || !links_that_lead_nowhere(&place).is_empty()
                || holds_a_synced_folder(&place, &self.folders)
                || (!(empty && self.of_vapor) && holds_a_file(&place))
            {
                continue;
            }
            let roots = marked_roots(&place);
            if !roots.is_empty() {
                others.extend(roots);
                continue;
            }
            fs_ops::remove_on_one_volume(&place).map_err(|error| cannot_remove(&place, &error))?;
            if place != root {
                // The folders of Vapor on that volume, when no other
                // install has something in them.
                for above in place.ancestors().skip(1).take(2) {
                    let _ = fs_ops::remove_empty_folder(above);
                }
            }
        }
        Ok(())
    }

    /// Ends the old files that a daemon left in the local folders when it
    /// stopped in the middle of its work: only the state that goes now names
    /// them. One that cannot end stays under its temporary name.
    fn end_the_old_files(&self, target: &Target) {
        if !self.of_vapor {
            return;
        }
        for profile in resolve_profiles(&self.config.config) {
            let _ = end_what_a_stop_left(
                &target.state_directory(),
                &profile.id,
                std::time::SystemTime::now(),
            );
        }
    }

    /// Removes what Vapor made in the runtime directory, and the
    /// directory when nothing else is in it. Returns what stays there.
    fn remove_directory(
        &self,
        target: &Target,
        lock: Option<SingletonLock>,
    ) -> Result<Entries, String> {
        let directory = &target.directory;
        let socket = runtime_paths::ipc_socket_location_of(directory);
        if socket.relocated_from.is_some() {
            let _ = std::fs::remove_file(&socket.path);
            if let Some(folder) = socket.path.parent() {
                let _ = fs_ops::remove_empty_folder(folder);
            }
        }
        if !is_there(directory) {
            return Ok(Entries::default());
        }
        let read = |folder: &Path| {
            Entries::of(folder, self.of_vapor, &self.folders)
                .map_err(|error| format!("cannot read {}: {error}", folder.display()))
        };
        let lock_file = target.lock_file();
        // They can only be read, so the walk below could not remove them.
        // One that cannot go is named by the next look, or stops the walk.
        if self.of_vapor {
            TrashCopies::in_directory(directory).remove_all();
        }
        for name in read(directory)?.own {
            let path = directory.join(name);
            if path != lock_file {
                fs_ops::remove_on_one_volume(&path)
                    .map_err(|error| cannot_remove(&path, &error))?;
            }
        }
        // Last, and free: Windows removes no file that is locked.
        drop(lock);
        if is_there(&lock_file) {
            std::fs::remove_file(&lock_file).map_err(|error| cannot_remove(&lock_file, &error))?;
        }
        let left = read(directory)?;
        if std::fs::read_dir(directory).is_ok_and(|mut e| e.next().is_some()) {
            return Ok(left);
        }
        let folder = behind_links(directory);
        fs_ops::remove_empty_folder(&folder).map_err(|error| cannot_remove(&folder, &error))?;
        if is_there(directory) {
            // The directory was a link to the folder that is gone.
            std::fs::remove_file(directory).map_err(|error| cannot_remove(directory, &error))?;
        }
        Ok(left)
    }
}

fn cannot_remove(path: &Path, error: &io::Error) -> String {
    format!("cannot remove {}: {error}", path.display())
}

fn out_of_reach(profile_id: Option<String>, path: PathBuf, reason: String) -> Kept {
    Kept {
        kind: words::KEPT_TRASH,
        profile_id,
        path,
        items: None,
        size_bytes: None,
        reason: Some(reason),
    }
}

/// The folder `place` of a trash and the folders of the profiles in it
/// that are a link to a folder that is away, each with the reason.
fn links_that_lead_nowhere(place: &Path) -> Vec<(PathBuf, String)> {
    let of_profiles = std::fs::read_dir(place).into_iter().flatten().flatten();
    std::iter::once(place.to_path_buf())
        .chain(of_profiles.map(|entry| entry.path()))
        .filter_map(|path| {
            let (_, reason) = trash_cmd::why_a_link_leads_nowhere(&path)?;
            Some((path, reason))
        })
        .collect()
}

fn other(path: PathBuf) -> Kept {
    Kept {
        kind: words::KEPT_OTHER,
        profile_id: None,
        path,
        items: None,
        size_bytes: None,
        reason: None,
    }
}

/// The folders that `vapor.json` names: each local folder, and each
/// cloud folder that is on a disk.
fn synced_folders(config: &VaporConfigLoadResult) -> Vec<Kept> {
    let profiles = resolve_profiles(&config.config);
    let folder = |kind, profile_id: String, path| Kept {
        kind,
        profile_id: Some(profile_id),
        path,
        items: None,
        size_bytes: None,
        reason: None,
    };
    let local = profiles.iter().filter_map(|profile| {
        let root = profile.scope.local_root.clone()?;
        Some(folder(words::KEPT_LOCAL_FOLDER, profile.id.clone(), root))
    });
    let cloud = cloud_folders_on_a_disk(&profiles)
        .into_iter()
        .map(|(id, root)| folder(words::KEPT_CLOUD_FOLDER, id, root));
    local.chain(cloud).collect()
}

/// The sign-ins of the runtime directory, in a store that can remove
/// them now. The store of the default directory lists the names of every
/// other directory too, each under a scope of its own, so only a plain
/// name is a sign-in of this one.
fn sign_ins(target: &Target, command_of_the_job: Option<&str>) -> Result<Option<SignIns>, Refusal> {
    let listed = (target.open_secrets)(command_of_the_job).and_then(|store| {
        let mut names = store.list()?;
        names.retain(|name| name.starts_with(constants::secrets::SIGN_IN_PREFIX));
        if !names.is_empty() {
            store.ready_for_write()?;
        }
        Ok(SignIns { store, names })
    });
    match listed {
        Ok(found) => Ok(Some(found)),
        Err(SecretStoreError::Unsupported(_)) => Ok(None),
        Err(error) => Err(refusal(
            words::REFUSED_LOOK,
            format!("cannot reach the sign-ins: {error}. Nothing was removed"),
        )),
    }
}

/// The lock of the runtime directory, once the daemon whose job is gone
/// ended. `None` with no directory.
fn take_the_lock(target: &Target) -> Result<Option<SingletonLock>, String> {
    if !target.directory.is_dir() {
        return Ok(None);
    }
    let deadline = Instant::now() + target.daemon_wait;
    loop {
        match SingletonLock::acquire(target.lock_file()) {
            Ok(lock) => return Ok(Some(lock)),
            Err(SingletonLockError::AlreadyRunning(_)) if Instant::now() < deadline => {
                std::thread::sleep(DAEMON_POLL);
            }
            Err(SingletonLockError::AlreadyRunning(_)) => {
                return Err("a daemon still runs on this runtime directory".to_string());
            }
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// The names in the runtime directory.
#[derive(Debug, Default)]
struct Entries {
    /// What Vapor made, `vapor.json` last: a run that stops before it
    /// still knows the folders and the device.
    own: Vec<std::ffi::OsString>,
    /// The paths of what it did not make, and of each synced folder that
    /// `vapor.json` does not name.
    others: Vec<PathBuf>,
    /// The folder with the copies of files of the trash, when something of a
    /// person is in it, or when a copy cannot go, with the reason.
    copies: Option<(PathBuf, Option<String>)>,
}

impl Entries {
    /// What stays.
    fn kept(&self) -> impl Iterator<Item = Kept> {
        let copies = self.copies.iter().cloned().map(|(path, reason)| Kept {
            kind: words::KEPT_COPIES,
            reason,
            ..other(path)
        });
        copies.chain(self.others.iter().cloned().map(other))
    }

    /// The entries of `directory`, with no trash folder, which is a step
    /// of its own. None of a folder that is not `of_vapor`.
    fn of(directory: &Path, of_vapor: bool, folders: &[Kept]) -> io::Result<Self> {
        let mut entries = Self::default();
        if !of_vapor {
            return Ok(entries);
        }
        let listing = match std::fs::read_dir(directory) {
            Ok(listing) => listing,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(entries),
            Err(error) => return Err(error),
        };
        for entry in listing {
            let entry = entry?;
            let name = entry.file_name();
            if name == constants::runtime::TRASH_DIRECTORY_NAME {
                continue;
            }
            if holds_a_synced_folder(&entry.path(), folders) {
                continue;
            }
            if !name.to_str().is_some_and(is_made_by_vapor) {
                entries.others.push(entry.path());
                continue;
            }
            if name == constants::runtime::TRASH_COPIES_DIRECTORY_NAME {
                let looked = TrashCopies::in_directory(directory).hold_something_of_a_person();
                if !matches!(looked, Ok(false)) {
                    let reason = looked.err().map(|error| error.to_string());
                    entries.copies = Some((entry.path(), reason));
                    continue;
                }
            }
            let roots = marked_roots(&entry.path());
            if roots.is_empty() {
                entries.own.push(name);
            } else {
                entries.others.extend(roots);
            }
        }
        entries.own.sort_by_key(|name| {
            let of_the_configuration = name
                .to_string_lossy()
                .starts_with(constants::runtime::CONFIGURATION_FILE_NAME);
            (of_the_configuration, name.clone())
        });
        entries.others.sort();
        Ok(entries)
    }
}

/// Whether Vapor makes an entry `name` in its runtime directory. A name
/// that is not here stays: it can be a file of the user.
fn is_made_by_vapor(name: &str) -> bool {
    use constants::runtime as files;
    const NAMES: [&str; 8] = [
        files::CONFIGURATION_FILE_NAME,
        files::STATE_DIRECTORY_NAME,
        files::LOGS_DIRECTORY_NAME,
        files::REPORTS_DIRECTORY_NAME,
        files::TRASH_COPIES_DIRECTORY_NAME,
        files::DAEMON_LOCK_FILE_NAME,
        constants::ipc::SOCKET_FILE_NAME,
        // The Finder makes it in a folder that a person opens.
        ".DS_Store",
    ];
    NAMES.contains(&name)
        || name
            .strip_prefix(files::CONFIGURATION_FILE_NAME)
            .is_some_and(|rest| {
                rest == ".lock" || rest.starts_with(constants::provider::TEMP_FILE_PREFIX)
            })
}

/// Whether a synced folder is `path`, or is in it.
fn holds_a_synced_folder(path: &Path, folders: &[Kept]) -> bool {
    let node = |path: &Path| {
        std::fs::metadata(path)
            .ok()
            .as_ref()
            .and_then(fs_ops::node_of_metadata)
    };
    let (real, holder) = (behind_links(path), node(path));
    folders.iter().any(|folder| {
        behind_links(&folder.path).ancestors().any(|above| {
            // The node also tells two spellings of one name apart from
            // two folders, on a volume that folds case.
            above == real || (holder.is_some() && node(above) == holder)
        })
    })
}

/// Each folder at or under `path` with the marker that Vapor writes into
/// a folder that it syncs. The marker is in the folder itself, so it also
/// tells of a synced folder that `vapor.json` does not name any more, or
/// that nothing can read from a damaged one. No link is followed: a
/// removal takes a link as a link.
fn marked_roots(path: &Path) -> Vec<PathBuf> {
    if !std::fs::symlink_metadata(path).is_ok_and(|entry| entry.is_dir()) {
        return Vec::new();
    }
    if is_there(&vapor_providers::root_marker::marker_path(path)) {
        return vec![path.to_path_buf()];
    }
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|entry| marked_roots(&entry.path()))
        .collect()
}

/// Whether there is an entry at `path`, a link that leads nowhere
/// included.
fn is_there(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Whether `folder` holds anything but folders, at any depth. What
/// cannot be read counts as a file: nobody can say that it is nothing.
fn holds_a_file(folder: &Path) -> bool {
    match std::fs::symlink_metadata(folder) {
        Err(error) => error.kind() != io::ErrorKind::NotFound,
        Ok(metadata) if !metadata.is_dir() => true,
        Ok(_) => match std::fs::read_dir(folder) {
            Err(_) => true,
            Ok(mut entries) => entries.any(|entry| {
                entry.map_or(true, |entry| {
                    entry.file_name() != ".DS_Store" && holds_a_file(&entry.path())
                })
            }),
        },
    }
}

/// The lines about what stays.
fn kept_lines(kept: &[Kept]) -> Vec<String> {
    let of_profile = |kept: &Kept| {
        kept.profile_id
            .as_ref()
            .map(|id| format!(" (profile {id})"))
            .unwrap_or_default()
    };
    kept.iter()
        .map(|kept| {
            let path = kept.path.display();
            match (kept.kind, &kept.reason) {
                (words::KEPT_LOCAL_FOLDER, _) => {
                    format!("the synced folder {path}{}", of_profile(kept))
                }
                (words::KEPT_CLOUD_FOLDER, _) => {
                    format!("the cloud folder {path}{}", of_profile(kept))
                }
                (words::KEPT_TRASH, Some(reason)) => {
                    format!(
                        "a trash that cannot be read, at {path}{}: {reason}",
                        of_profile(kept)
                    )
                }
                (words::KEPT_TRASH, None) => format!(
                    "the trash, {} item(s) ({}) in {path}",
                    vapor_shared::count_text(kept.items.unwrap_or_default() as u64),
                    vapor_shared::size_text(kept.size_bytes.unwrap_or_default())
                ),
                (words::KEPT_COPIES, Some(reason)) => {
                    format!("copies of deleted files that cannot be removed, in {path}: {reason}")
                }
                (words::KEPT_COPIES, None) => {
                    format!("what you saved in the copies of deleted files, in {path}")
                }
                _ => format!("{path}, which is not a part of Vapor"),
            }
        })
        .collect()
}

/// What goes and what stays, in lines for a person.
fn plan(report: &Report) -> Vec<String> {
    let mut lines = vec!["This goes:".to_string()];
    lines.extend(
        report
            .steps
            .iter()
            .filter(|step| step.state == words::STATE_NOT_RUN)
            .map(|step| {
                let what = label(step.step);
                let line = match step.step {
                    words::STEP_APP_PROCESS => "the Vapor app runs, and this ends it".to_string(),
                    words::STEP_DIRECTORY => format!("{what} in {}", report.directory.display()),
                    words::STEP_LINK => format!("{what}, {}", names::MACOS_COMMAND_PATH),
                    words::STEP_APP => format!("{what}, {}", names::MACOS_APP_PATH),
                    _ => what.to_string(),
                };
                match &step.detail {
                    Some(detail) => format!("  - {line} ({detail})"),
                    None => format!("  - {line}"),
                }
            }),
    );
    lines.push("This stays:".to_string());
    lines.push("  - every synced folder with its files, here and in the cloud".to_string());
    lines.extend(
        kept_lines(&report.kept)
            .into_iter()
            .map(|line| format!("  - {line}")),
    );
    lines
}

/// The question for a person, with what goes and what stays.
fn question(found: &Found, report: &Report, options: &Options) -> String {
    let mut lines = plan(report);
    if options.empty_trash && found.trash.items() > 0 {
        lines.push(format!(
            "The trash holds {} item(s) ({}). They cannot be restored after this.",
            vapor_shared::count_text(found.trash.items() as u64),
            vapor_shared::size_text(found.trash.size_bytes())
        ));
    }
    if found.app.other_accounts && found.app.app {
        lines.push(
            "The app goes for every account of this device. The settings, the sign-ins, and the \
             folders of another account stay."
                .to_string(),
        );
    }
    lines.push(match report.scope {
        Some(Scope::Install) => "Remove Vapor from this device?".to_string(),
        _ => format!("Remove Vapor from {}?", report.directory.display()),
    });
    lines.join("\n")
}

/// macOS keeps the entry of an app in its login items after the app is
/// gone, and only that app could take it away: the text of a run whose
/// app could not.
const LOGIN_ITEM_NOTE: &str = "macOS can still show Vapor in System Settings > General > Login Items & Extensions, under \
     \"Open at Login\". It starts nothing. To remove the line, select it and press the minus \
     button.";

/// The text of a run that ended well, or of a dry run.
pub fn render_text(report: &Report, options: &Options) -> String {
    let removed = report
        .steps
        .iter()
        .any(|step| step.state == words::STATE_REMOVED);
    let place = match report.scope {
        Some(Scope::Install) => "this device".to_string(),
        _ => report.directory.display().to_string(),
    };
    let mut lines = Vec::new();
    if removed {
        lines.push(format!("Vapor is removed from {place}."));
    } else if options.dry_run && !report.uninstalled {
        lines.extend(plan(report));
        lines.push("Nothing was removed: this was a dry run.".to_string());
        return lines.join("\n");
    } else {
        lines.push(format!("Nothing of Vapor is on {place}."));
    }
    lines.extend(
        kept_lines(&report.kept)
            .into_iter()
            .map(|line| format!("Kept: {line}")),
    );
    let login_item_stays = report
        .steps
        .iter()
        .any(|step| step.step == words::STEP_LOGIN_ITEM && step.state == words::STATE_FAILED);
    if login_item_stays {
        lines.push(LOGIN_ITEM_NOTE.to_string());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::super::service::Jobs;
    use super::*;
    use vapor_lifecycle::{
        DaemonLifecycleManager, JobsLock, JsonFileAutoLaunchSettingStore, OwnedInstaller,
    };
    use vapor_platform::{
        InMemoryAppInstall, InMemorySecretStore, InMemoryServiceInstaller, ServiceDescriptor,
    };

    /// The install that a job with no runtime directory serves.
    const OTHER_INSTALL: &str = "/home/ada/.vapor";
    const SIGN_IN: &str = "auth.default.gdrive.token";
    const SIGN_IN_OF_ANOTHER_DIRECTORY: &str = "dir-0123456789abcdef.auth.default.gdrive.token";

    /// A store that other handles look into, and that refuses a removal
    /// when a test says so.
    #[derive(Clone, Default)]
    struct Secrets {
        held: Arc<InMemorySecretStore>,
        refuses_removals: Arc<AtomicBool>,
        /// The secrets program of the job that the store was opened for.
        opened_for: Arc<std::sync::Mutex<Option<String>>>,
    }

    impl SecretStore for Secrets {
        fn get(&self, name: &str) -> Result<String, SecretStoreError> {
            self.held.get(name)
        }
        fn set(&self, name: &str, value: &str) -> Result<(), SecretStoreError> {
            self.held.set(name, value)
        }
        fn delete(&self, name: &str) -> Result<(), SecretStoreError> {
            if self.refuses_removals.load(Ordering::Relaxed) {
                return Err(SecretStoreError::Unavailable(
                    "the keeper gives no answer".to_string(),
                ));
            }
            self.held.delete(name)
        }
        fn list(&self) -> Result<Vec<String>, SecretStoreError> {
            self.held.list()
        }
        fn ready_for_write(&self) -> Result<(), SecretStoreError> {
            self.held.ready_for_write()
        }
        fn describe(&self) -> String {
            "external command `keeper.sh`".to_string()
        }
    }

    fn job() -> Arc<InMemoryServiceInstaller> {
        Arc::new(InMemoryServiceInstaller::new(ServiceDescriptor {
            label: "sh.arn.vapor.test".to_string(),
            executable_path: PathBuf::from("/usr/bin/false"),
            arguments: vec![],
            environment: vec![],
            stdout_path: None,
            stderr_path: None,
            keep_alive: false,
        }))
    }

    /// A device with one install, all of it in a temporary folder and in
    /// memory: one profile whose two folders hold files, a trash at each
    /// end, the two jobs, a sign-in, and the app, which runs.
    struct Device {
        temp: tempfile::TempDir,
        scope: Scope,
        app: InMemoryAppInstall,
        daemon: Arc<InMemoryServiceInstaller>,
        supervisor: Arc<InMemoryServiceInstaller>,
        secrets: Secrets,
    }

    impl Device {
        fn new(scope: Scope) -> Self {
            let device = Self {
                temp: tempfile::TempDir::new().expect("temp"),
                scope,
                app: InMemoryAppInstall::whole(),
                daemon: job(),
                supervisor: job(),
                secrets: Secrets::default(),
            };
            let directory = device.directory();
            for folder in ["logs", "state/profiles", "reports/old"] {
                std::fs::create_dir_all(directory.join(folder)).expect("folder");
            }
            for file in ["logs/vapord.log", "state/lifecycle.json", "reports/old/a"] {
                std::fs::write(directory.join(file), b"{}").expect("file");
            }
            let trash_of_the_cloud =
                vapor_providers::filesystem::cloud_trash_root(&device.cloud()).join("day/note.txt");
            for file in [
                device.local().join("plan.txt"),
                device.cloud().join("plan.txt"),
                trash_of_the_cloud,
            ] {
                std::fs::create_dir_all(file.parent().expect("a folder")).expect("folder");
                std::fs::write(file, b"the plan").expect("file");
            }
            std::fs::write(
                directory.join("vapor.json"),
                serde_json::json!({
                    "deviceId": "this-device",
                    "autoLaunch": true,
                    "profiles": [{
                        "id": "default",
                        "provider": "filesystem",
                        "localRoot": device.local(),
                        "cloudRoot": device.cloud(),
                    }],
                })
                .to_string(),
            )
            .expect("vapor.json");
            device.discard("old.txt");
            for job in [&device.daemon, &device.supervisor] {
                job.install_other_definition_for_testing(vec![(
                    constants::env::VAPOR_DIR.to_string(),
                    directory.display().to_string(),
                )]);
            }
            for name in [SIGN_IN, SIGN_IN_OF_ANOTHER_DIRECTORY] {
                device.secrets.set(name, "ya29.test").expect("sign-in");
            }
            device
        }

        fn directory(&self) -> PathBuf {
            self.temp.path().join("home/.vapor")
        }

        fn local(&self) -> PathBuf {
            self.temp.path().join("home/Documents")
        }

        fn cloud(&self) -> PathBuf {
            self.temp.path().join("disk/cloud")
        }

        /// Puts a file in the trash of this device.
        fn discard(&self, name: &str) {
            let file = self.local().join(name);
            std::fs::write(&file, b"12345").expect("seed");
            vapor_daemon::trash::LocalTrash::open(
                "default",
                self.directory().join("trash/default"),
            )
            .discard(&file, "cloud-delete", std::time::SystemTime::now(), &|| {
                true
            })
            .expect("discard");
        }

        fn target(&self) -> Target {
            let owned = |job: &Arc<InMemoryServiceInstaller>| {
                Arc::new(OwnedInstaller::new(
                    job.clone(),
                    "sh.arn.vapor.test",
                    self.directory(),
                    PathBuf::from(OTHER_INSTALL),
                    "launchctl bootout",
                ))
            };
            let daemon = owned(&self.daemon);
            let settings = JsonFileAutoLaunchSettingStore::new(self.directory().join("vapor.json"));
            let secrets = self.secrets.clone();
            Target {
                scope: self.scope,
                directory: self.directory(),
                service: Some(Service {
                    manager: DaemonLifecycleManager::new(daemon.clone(), Arc::new(settings)),
                    jobs: Ok(Jobs {
                        daemon,
                        supervisor: owned(&self.supervisor),
                        change: JobsLock::new(self.directory().join("state/service.lock")),
                    }),
                }),
                app: (self.scope == Scope::Install)
                    .then(|| Box::new(self.app.clone()) as Box<dyn AppInstall>),
                open_secrets: Box::new(move |command| {
                    *secrets.opened_for.lock().expect("lock") = command.map(str::to_string);
                    Ok(Box::new(secrets.clone()))
                }),
                daemon_wait: Duration::ZERO,
            }
        }

        fn run(&self, options: Options) -> Report {
            run(&self.target(), &options, None, Instant::now())
        }

        /// Every file and folder of the device with its content, what
        /// the stores hold, and what was asked of the jobs and the app.
        fn everything(&self) -> String {
            fn files(folder: &Path, found: &mut Vec<String>) {
                let mut entries: Vec<PathBuf> = std::fs::read_dir(folder)
                    .expect("read")
                    .map(|entry| entry.expect("entry").path())
                    .collect();
                entries.sort();
                for path in entries {
                    let content = std::fs::read(&path).unwrap_or_default();
                    found.push(format!("{} {content:?}", path.display()));
                    if path.is_dir() {
                        files(&path, found);
                    }
                }
            }
            let mut found = Vec::new();
            files(self.temp.path(), &mut found);
            format!(
                "{found:?} {:?} {:?} {:?} {:?}",
                self.secrets.held.list().expect("list"),
                self.daemon.operations(),
                self.supervisor.operations(),
                self.app.look().expect("look"),
            )
        }

        /// The synced folders have every file that they had.
        fn assert_the_folders_are_whole(&self) {
            for folder in [self.local(), self.cloud()] {
                assert_eq!(
                    std::fs::read(folder.join("plan.txt")).expect("a synced file"),
                    b"the plan"
                );
            }
            assert!(
                vapor_providers::filesystem::cloud_trash_root(&self.cloud())
                    .join("day/note.txt")
                    .is_file(),
                "the trash of the cloud folder stays"
            );
        }
    }

    const YES: Options = Options {
        yes: true,
        dry_run: false,
        empty_trash: false,
        dialog: false,
    };

    fn states(report: &Report) -> Vec<(&'static str, &'static str)> {
        report
            .steps
            .iter()
            .map(|step| (step.step, step.state))
            .collect()
    }

    struct Answer {
        yes: bool,
        asked: Vec<String>,
    }

    impl Prompter for Answer {
        fn show(&mut self, _: &str) {}
        fn ask(&mut self, _question: &str, _default: &str) -> io::Result<String> {
            unreachable!("the command asks for a yes only")
        }
        fn confirm(&mut self, question: &str) -> io::Result<bool> {
            self.asked.push(question.to_string());
            Ok(self.yes)
        }
    }

    /// Writes the marker that the first contact with a synced folder
    /// leaves in it, next to a file of the user.
    fn adopt(folder: &Path) {
        std::fs::create_dir_all(folder).expect("folder");
        std::fs::write(vapor_providers::root_marker::marker_path(folder), b"{}").expect("marker");
        std::fs::write(folder.join("plan.txt"), b"the plan").expect("file");
    }

    fn kept(report: &Report) -> Vec<(&'static str, PathBuf)> {
        report
            .kept
            .iter()
            .map(|kept| (kept.kind, kept.path.clone()))
            .collect()
    }

    /// The rule that keeps a sandbox, a build, and `sudo` away from the
    /// installed app. Facts alone decide, so no test needs a device.
    #[test]
    fn only_the_cli_of_the_installed_app_removes_the_install_of_the_account() {
        let temp = tempfile::TempDir::new().expect("temp");
        let at = |name: &str| {
            let path = temp.path().join(name);
            std::fs::create_dir_all(&path).expect("folder");
            path
        };
        let (ada, sandbox, root) = (at("ada"), at("sandbox"), at("root"));
        let (default, other) = (at("ada/.vapor"), at("work/.vapor"));
        let of_the_sandbox = at("sandbox/.vapor");
        let (installed, build) = (at("app/vapor"), at("target/vapor"));
        #[cfg(unix)]
        let link = {
            let link = temp.path().join("link");
            std::os::unix::fs::symlink(&default, &link).expect("link");
            link
        };
        #[cfg(not(unix))]
        let link = default.clone();

        let install = Ok(Scope::Install);
        let directory = Ok(Scope::Directory);
        let not_the_app = Err(words::REFUSED_NOT_THE_APP);
        for (what, directory, home, account, binary, expected) in [
            (
                "the app",
                &default,
                Some(&ada),
                Some(&ada),
                Some(&installed),
                install,
            ),
            (
                "a link to the default",
                &link,
                Some(&ada),
                Some(&ada),
                Some(&installed),
                install,
            ),
            (
                "a build",
                &default,
                Some(&ada),
                Some(&ada),
                Some(&build),
                not_the_app,
            ),
            (
                "no binary",
                &default,
                Some(&ada),
                Some(&ada),
                None,
                not_the_app,
            ),
            (
                "a sandbox home",
                &of_the_sandbox,
                Some(&sandbox),
                Some(&ada),
                Some(&installed),
                not_the_app,
            ),
            (
                "the real directory from a sandbox",
                &default,
                Some(&sandbox),
                Some(&ada),
                Some(&installed),
                not_the_app,
            ),
            (
                "sudo that keeps HOME",
                &default,
                Some(&ada),
                Some(&root),
                Some(&installed),
                not_the_app,
            ),
            (
                "root with a HOME of its own",
                &at("root/.vapor"),
                Some(&root),
                Some(&root),
                Some(&installed),
                not_the_app,
            ),
            (
                "another directory of root",
                &other,
                Some(&root),
                Some(&root),
                Some(&installed),
                directory,
            ),
            (
                "no HOME",
                &default,
                None,
                Some(&ada),
                Some(&installed),
                not_the_app,
            ),
            (
                "no account",
                &default,
                Some(&ada),
                None,
                Some(&installed),
                not_the_app,
            ),
            (
                "another directory",
                &other,
                Some(&ada),
                Some(&ada),
                Some(&installed),
                directory,
            ),
            (
                "another directory of a build",
                &other,
                Some(&sandbox),
                Some(&ada),
                Some(&build),
                directory,
            ),
            (
                "another directory, no account",
                &other,
                Some(&ada),
                None,
                Some(&installed),
                not_the_app,
            ),
        ] {
            let scope = scope_of(
                directory,
                home.map(PathBuf::as_path),
                account.map(PathBuf::as_path),
                account == Some(&root),
                binary.map(PathBuf::as_path),
                Some(&installed),
            )
            .map_err(|refusal| refusal.code);
            assert_eq!(scope, expected, "{what}");
        }
        // A system with no install package.
        let scope = |directory: &Path| {
            scope_of(
                directory,
                Some(&ada),
                Some(&ada),
                false,
                Some(&installed),
                None,
            )
            .map_err(|refusal| refusal.code)
        };
        assert_eq!(scope(&default), Err(words::REFUSED_UNSUPPORTED));
        assert_eq!(scope(&other), Ok(Scope::Directory));
    }

    #[test]
    fn the_install_goes_and_the_folders_and_the_trash_stay() {
        let device = Device::new(Scope::Install);
        let report = device.run(YES);
        assert_eq!(report.code, None, "{:?}", report.message);
        assert!(report.uninstalled);
        assert_eq!(
            states(&report),
            [
                ("service", "removed"),
                ("app-process", "removed"),
                ("login-item", "removed"),
                ("sign-ins", "removed"),
                ("trash", "kept"),
                ("directory", "removed"),
                ("preferences", "removed"),
                ("package", "removed"),
                ("link", "removed"),
                ("app", "removed"),
            ]
        );
        // The rights come before the first change, and the app goes last.
        assert_eq!(
            device.app.operations(),
            [
                "authorize",
                "end-app",
                "remove-login-item",
                "remove-preferences",
                "remove"
            ]
        );
        assert!(!device.app.has_login_item());
        for job in [&device.daemon, &device.supervisor] {
            assert_eq!(job.status().expect("status"), ServiceStatus::NotInstalled);
        }
        assert_eq!(
            device.secrets.held.list().expect("list"),
            [SIGN_IN_OF_ANOTHER_DIRECTORY]
        );
        let left: Vec<_> = std::fs::read_dir(device.directory())
            .expect("the directory holds the trash")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(left, ["trash"]);
        device.assert_the_folders_are_whole();

        let text = render_text(&report, &YES);
        assert!(
            text.starts_with("Vapor is removed from this device.\n"),
            "{text}"
        );
        assert!(
            text.contains("Kept: the trash, 1 item(s) (5 B) in "),
            "{text}"
        );
        assert!(!text.contains(LOGIN_ITEM_NOTE), "{text}");

        // Nothing is left to do, so a second run asks for nothing.
        let again = device.run(Options::default());
        assert!(again.uninstalled, "{:?}", again.message);
        assert_eq!(
            states(&again),
            [
                ("service", "absent"),
                ("app-process", "absent"),
                ("login-item", "absent"),
                ("sign-ins", "absent"),
                ("trash", "kept"),
                ("directory", "kept"),
                ("preferences", "absent"),
                ("package", "absent"),
                ("link", "absent"),
                ("app", "absent"),
            ]
        );
        assert_eq!(device.app.operations().len(), 5);
    }

    #[test]
    fn a_login_item_that_stays_stops_no_other_step() {
        let device = Device::new(Scope::Install);
        device.app.fail_login_item(true);
        let report = device.run(YES);
        assert_eq!(report.code, None, "{:?}", report.message);
        assert!(report.uninstalled);
        assert_eq!(
            report.state(words::STEP_LOGIN_ITEM),
            Some(words::STATE_FAILED)
        );
        let failed = report
            .steps
            .iter()
            .find(|step| step.step == words::STEP_LOGIN_ITEM)
            .expect("the step");
        assert!(failed.detail.is_some());
        for step in &report.steps {
            if step.step != words::STEP_LOGIN_ITEM {
                assert_ne!(step.state, words::STATE_FAILED, "{step:?}");
            }
        }
        assert_eq!(device.app.look().expect("look"), AppLook::default());
        assert!(device.secrets.held.get(SIGN_IN).is_err());
        device.assert_the_folders_are_whole();
        assert!(render_text(&report, &YES).ends_with(LOGIN_ITEM_NOTE));
    }

    #[test]
    fn the_json_of_a_report_keeps_its_shape() {
        let device = Device::new(Scope::Directory);
        let report = device.run(Options {
            dry_run: true,
            ..Options::default()
        });
        assert_eq!(
            serde_json::to_value(&report).expect("json"),
            serde_json::json!({
                "uninstalled": false,
                "scope": "directory",
                "directory": device.directory(),
                "code": null,
                "message": null,
                "steps": [
                    { "step": "service", "state": "not-run", "detail": null },
                    { "step": "sign-ins", "state": "not-run", "detail": null },
                    { "step": "trash", "state": "kept", "detail": null },
                    { "step": "directory", "state": "not-run", "detail": null },
                ],
                "kept": [
                    {
                        "kind": "local-folder",
                        "profileId": "default",
                        "path": device.local(),
                        "items": null,
                        "sizeBytes": null,
                        "reason": null,
                    },
                    {
                        "kind": "cloud-folder",
                        "profileId": "default",
                        "path": device.cloud(),
                        "items": null,
                        "sizeBytes": null,
                        "reason": null,
                    },
                    {
                        "kind": "trash",
                        "profileId": null,
                        "path": device.directory().join("trash"),
                        "items": 1,
                        "sizeBytes": 5,
                        "reason": null,
                    },
                ],
            })
        );
        let refused = Report::refused(PathBuf::from("/d"), refusal("unsupported", "no"));
        assert_eq!(
            serde_json::to_value(&refused).expect("json"),
            serde_json::json!({
                "uninstalled": false,
                "scope": null,
                "directory": "/d",
                "code": "unsupported",
                "message": "no",
                "steps": [],
                "kept": [],
            })
        );
    }

    #[test]
    fn every_refusal_leaves_everything_as_it_was() {
        type Prepare = fn(&Device);
        let cases: [(&str, Options, Prepare); 9] = [
            (words::REFUSED_CONFIRMATION, Options::default(), |_| {}),
            (words::REFUSED_CANCELLED, YES, |device| {
                device.app.fail_authorize(Some(AppInstallError::Cancelled));
            }),
            (words::REFUSED_NO_RIGHTS, YES, |device| {
                let error = AppInstallError::Refused("no rights".to_string());
                device.app.fail_authorize(Some(error));
            }),
            (words::REFUSED_NO_DIALOG, YES, |device| {
                let error = AppInstallError::NoDialog("no dialog".to_string());
                device.app.fail_authorize(Some(error));
            }),
            (words::REFUSED_OTHER_INSTALL, YES, |device| {
                device
                    .daemon
                    .install_other_definition_for_testing(Vec::new());
            }),
            (words::REFUSED_OTHER_INSTALL, YES, |device| {
                device.supervisor.lose_definition_for_testing();
            }),
            (words::REFUSED_OTHER_ACCOUNT, YES, |device| {
                device.app.set_look(AppLook {
                    runs_for_another_account: true,
                    ..device.app.look().expect("look")
                });
            }),
            (words::REFUSED_LOOK, YES, |device| {
                device.secrets.held.refuse_writes(Some("it is locked"));
            }),
            (words::REFUSED_LOOK, YES, |device| {
                // The lock is a folder, so nothing can take it.
                device.daemon.set_status_for_testing(ServiceStatus::Stopped);
                std::fs::create_dir(device.directory().join("vapord.lock")).expect("folder");
            }),
        ];
        for (code, options, prepare) in cases {
            let device = Device::new(Scope::Install);
            prepare(&device);
            let before = device.everything();
            let report = device.run(options);
            assert_eq!(report.code, Some(code), "{:?}", report.message);
            assert!(!report.uninstalled);
            assert!(report.message.is_some());
            assert_eq!(device.everything(), before, "{code}");
            device.assert_the_folders_are_whole();
        }
    }

    #[test]
    fn a_daemon_that_no_job_started_stops_the_command() {
        let device = Device::new(Scope::Directory);
        device.daemon.set_status_for_testing(ServiceStatus::Stopped);
        let by_hand = SingletonLock::acquire(device.directory().join("vapord.lock")).expect("lock");
        let before = device.everything();
        assert_eq!(device.run(YES).code, Some(words::REFUSED_DAEMON));
        assert_eq!(device.everything(), before);

        // The job ran when the command looked, and its daemon does not
        // end with the job.
        device.daemon.set_status_for_testing(ServiceStatus::Running);
        let report = device.run(YES);
        assert_eq!(report.code, Some(words::FAILED));
        assert_eq!(states(&report)[0], ("service", "failed"));
        assert!(device.secrets.held.get(SIGN_IN).is_ok());
        let message = report.message.expect("a message");
        assert!(
            message.contains("the jobs are gone, but a daemon still runs")
                && message.contains("Nothing else was removed."),
            "{message}"
        );

        drop(by_hand);
        assert!(device.run(YES).uninstalled);
        device.assert_the_folders_are_whole();
    }

    #[test]
    fn a_no_removes_nothing_and_the_question_says_what_goes_and_what_stays() {
        let device = Device::new(Scope::Install);
        device.app.set_look(AppLook {
            other_accounts: true,
            ..device.app.look().expect("look")
        });
        let before = device.everything();
        let mut person = Answer {
            yes: false,
            asked: Vec::new(),
        };
        let options = Options {
            empty_trash: true,
            ..Options::default()
        };
        let report = run(
            &device.target(),
            &options,
            Some(&mut person),
            Instant::now(),
        );
        assert_eq!(report.code, Some(words::REFUSED_CONFIRMATION));
        assert_eq!(report.message.as_deref(), Some("Nothing was removed"));
        assert_eq!(device.everything(), before);
        assert_eq!(device.app.operations(), Vec::<&str>::new());

        assert_eq!(person.asked.len(), 1);
        let question = &person.asked[0];
        for line in [
            "  - the background jobs",
            "  - the Vapor app runs, and this ends it",
            "  - the app, /Applications/Vapor.app",
            "  - the trash",
            "The trash holds 1 item(s) (5 B). They cannot be restored after this.",
            "The app goes for every account of this device.",
        ] {
            assert!(question.contains(line), "{line:?} is not in {question}");
        }
        let stays = question.split("This stays:").nth(1).expect("what stays");
        for folder in [device.local(), device.cloud()] {
            assert!(stays.contains(&folder.display().to_string()), "{question}");
        }
        assert!(
            question.ends_with("Remove Vapor from this device?"),
            "{question}"
        );

        person.yes = true;
        let report = run(
            &device.target(),
            &options,
            Some(&mut person),
            Instant::now(),
        );
        assert!(report.uninstalled, "{:?}", report.message);
        assert!(!is_there(&device.directory()));
    }

    /// One helper removes the last three parts, and each part that stays
    /// is named with the reason and with what a person does.
    #[test]
    fn the_answer_names_each_part_that_the_administrator_rights_did_not_remove() {
        let device = Device::new(Scope::Install);
        let record = AppLook {
            package_record: true,
            ..AppLook::default()
        };
        device.app.fail_removal_of(record);
        let report = device.run(YES);
        assert_eq!(device.app.look().expect("look"), record);
        assert_eq!(report.code, Some(words::FAILED));
        assert!(!report.uninstalled);
        for (step, state, detail) in [
            (
                words::STEP_PACKAGE,
                words::STATE_FAILED,
                Some("Permission denied"),
            ),
            (words::STEP_LINK, words::STATE_REMOVED, None),
            (words::STEP_APP, words::STATE_REMOVED, None),
        ] {
            let found = report
                .steps
                .iter()
                .find(|known| known.step == step)
                .expect("the step");
            assert_eq!(
                (found.state, found.detail.as_deref()),
                (state, detail),
                "{step}"
            );
        }
        let message = report.message.expect("a message");
        assert!(
            message.contains("the record of the installer: Permission denied.")
                && message.contains("sudo pkgutil --forget sh.arn.vapor.pkg")
                && !message.contains("the app"),
            "{message}"
        );

        device.app.fail_removal_of(AppLook::default());
        assert!(device.run(YES).uninstalled);
    }

    /// The command stops at the first failure, says what is gone, and
    /// the next run finishes.
    #[test]
    fn a_run_after_each_failure_finishes() {
        type Switch = fn(&Device, bool);
        // A place that holds an entry that no removal can take.
        #[cfg(unix)]
        fn freeze(folder: &Path, fails: bool) {
            use std::os::unix::fs::PermissionsExt;
            let mode = if fails { 0o500 } else { 0o700 };
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).expect("mode");
        }
        let cases = [
            #[cfg(unix)]
            (
                words::STEP_TRASH,
                (|device, fails| {
                    let folder = device.directory().join("trash/rest");
                    std::fs::create_dir_all(&folder).expect("folder");
                    std::fs::write(folder.join("file"), b"rest").ok();
                    freeze(&folder, fails);
                }) as Switch,
            ),
            #[cfg(unix)]
            (words::STEP_DIRECTORY, |device, fails| {
                let folder = device.directory().join("reports/old");
                if folder.is_dir() {
                    freeze(&folder, fails);
                }
            }),
            (
                words::STEP_APP_PROCESS,
                (|device, fails| {
                    device.app.fail_end_app(fails);
                }) as Switch,
            ),
            (words::STEP_SIGN_INS, |device, fails| {
                device
                    .secrets
                    .refuses_removals
                    .store(fails, Ordering::Relaxed);
            }),
            (words::STEP_PREFERENCES, |device, fails| {
                device.app.fail_preferences(fails);
            }),
            (words::STEP_APP, |device, fails| {
                device.app.fail_removal_of(AppLook {
                    app: fails,
                    ..AppLook::default()
                });
            }),
        ];
        for (step, fails) in cases {
            let device = Device::new(Scope::Install);
            let options = Options {
                empty_trash: step == words::STEP_TRASH,
                ..YES
            };
            fails(&device, true);
            let report = device.run(options);
            assert_eq!(report.code, Some(words::FAILED), "{step}");
            assert!(!report.uninstalled);
            let at = report
                .steps
                .iter()
                .position(|known| known.step == step)
                .expect("the step");
            assert_eq!(report.steps[at].state, words::STATE_FAILED, "{step}");
            assert!(report.steps[at].detail.is_some());
            for before in &report.steps[..at] {
                assert!(
                    [words::STATE_REMOVED, words::STATE_KEPT].contains(&before.state),
                    "{step}: {before:?}"
                );
            }
            for after in &report.steps[at + 1..] {
                assert!(
                    [words::STATE_NOT_RUN, words::STATE_KEPT].contains(&after.state),
                    "{step}: {after:?}"
                );
            }
            assert!(device.app.look().expect("look").app);

            fails(&device, false);
            let report = device.run(options);
            assert!(report.uninstalled, "{step}: {:?}", report.message);
            assert_eq!(
                device.app.look().expect("look"),
                AppLook::default(),
                "{step}"
            );
            assert!(device.secrets.held.get(SIGN_IN).is_err());
            device.assert_the_folders_are_whole();
        }
    }

    #[test]
    fn a_job_that_stays_stops_the_command_before_anything_else_goes() {
        let device = Device::new(Scope::Install);
        device.daemon.refuse_uninstall_for_testing();
        let report = device.run(YES);
        assert_eq!(states(&report)[0], ("service", "failed"));
        assert!(
            report.steps[1..]
                .iter()
                .all(|step| step.state != words::STATE_REMOVED)
        );
        assert_eq!(device.app.operations(), ["authorize", "give-back"]);
        assert!(device.secrets.held.get(SIGN_IN).is_ok());
        assert!(device.directory().join("vapor.json").is_file());
    }

    /// A build, a sandbox, or a second runtime directory next to a real
    /// install.
    #[test]
    fn one_directory_goes_and_the_jobs_of_another_install_stay() {
        let device = Device::new(Scope::Directory);
        for job in [&device.daemon, &device.supervisor] {
            job.install_other_definition_for_testing(Vec::new());
        }
        let options = Options {
            empty_trash: true,
            ..YES
        };
        let report = device.run(options);
        assert!(report.uninstalled, "{:?}", report.message);
        assert_eq!(
            states(&report),
            [
                ("service", "absent"),
                ("sign-ins", "removed"),
                ("trash", "removed"),
                ("directory", "removed"),
            ]
        );
        assert!(!is_there(&device.directory()));
        for job in [&device.daemon, &device.supervisor] {
            assert_eq!(job.status().expect("status"), ServiceStatus::Running);
        }
        assert_eq!(device.app.operations(), Vec::<&str>::new());
        device.assert_the_folders_are_whole();

        let again = device.run(options);
        assert!(again.uninstalled);
        assert!(again.steps.iter().all(|step| step.state == "absent"));
        assert!(!is_there(&device.directory()), "a look makes no directory");
        let text = render_text(&again, &options);
        assert!(text.starts_with("Nothing of Vapor is on "), "{text}");
    }

    /// The program that the job names holds the sign-ins, and after the
    /// job is gone only this text can say which one it was.
    #[test]
    fn the_sign_ins_are_in_the_store_of_the_job() {
        let device = Device::new(Scope::Directory);
        device.daemon.install_other_definition_for_testing(vec![
            (
                constants::env::VAPOR_DIR.to_string(),
                device.directory().display().to_string(),
            ),
            (
                constants::env::VAPOR_SECRETS_COMMAND.to_string(),
                "/opt/keeper.sh --vault main".to_string(),
            ),
        ]);
        device
            .secrets
            .refuses_removals
            .store(true, Ordering::Relaxed);
        let report = device.run(YES);
        assert_eq!(
            device.secrets.opened_for.lock().expect("lock").as_deref(),
            Some("/opt/keeper.sh --vault main")
        );
        assert_eq!(report.code, Some(words::FAILED));
        let message = report.message.expect("a message");
        assert!(
            message.contains("external command `keeper.sh`"),
            "{message}"
        );
        assert!(message.contains("VAPOR_SECRETS_COMMAND"), "{message}");
        assert!(!message.contains("--vault"), "{message}");

        // A step before the sign-ins fails, and the job is gone by then.
        device
            .secrets
            .refuses_removals
            .store(false, Ordering::Relaxed);
        device.daemon.install_other_definition_for_testing(vec![
            (
                constants::env::VAPOR_DIR.to_string(),
                device.directory().display().to_string(),
            ),
            (
                constants::env::VAPOR_SECRETS_COMMAND.to_string(),
                "/opt/keeper.sh".to_string(),
            ),
        ]);
        let by_hand = SingletonLock::acquire(device.directory().join("vapord.lock")).expect("lock");
        let message = device.run(YES).message.expect("a message");
        assert!(message.contains("VAPOR_SECRETS_COMMAND"), "{message}");
        drop(by_hand);
    }

    #[test]
    fn a_configuration_that_does_not_parse_stops_nothing() {
        let device = Device::new(Scope::Install);
        let file = device.directory().join("vapor.json");
        std::fs::write(&file, b"{ not json").expect("write");
        let report = device.run(YES);
        assert!(report.uninstalled, "{:?}", report.message);
        assert!(!is_there(&file));
        for job in [&device.daemon, &device.supervisor] {
            assert_eq!(job.status().expect("status"), ServiceStatus::NotInstalled);
        }
        device.assert_the_folders_are_whole();
    }

    /// A file that Vapor did not make, and a synced folder in the
    /// runtime directory, also one under a name that Vapor uses.
    #[test]
    fn what_vapor_did_not_make_stays_in_the_runtime_directory() {
        let device = Device::new(Scope::Install);
        let directory = device.directory();
        let (local, cloud) = (directory.join("files"), directory.join("reports/cloud"));
        for folder in [&local, &cloud] {
            std::fs::create_dir_all(folder).expect("folder");
            std::fs::write(folder.join("plan.txt"), b"the plan").expect("file");
        }
        std::fs::write(directory.join("vapor.json.bak"), b"{}").expect("file");
        std::fs::write(directory.join("vapor.json.vapor-tmp-17"), b"{}").expect("file");
        std::fs::write(
            directory.join("vapor.json"),
            serde_json::json!({
                "provider": "filesystem", "localRoot": local, "cloudRoot": cloud,
            })
            .to_string(),
        )
        .expect("vapor.json");
        let report = device.run(Options {
            empty_trash: true,
            ..YES
        });
        assert!(report.uninstalled, "{:?}", report.message);
        for folder in [&local, &cloud] {
            assert!(folder.join("plan.txt").is_file());
        }
        let mut left: Vec<_> = std::fs::read_dir(&directory)
            .expect("read")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["files", "reports", "vapor.json.bak"]);
        assert_eq!(
            kept(&report),
            [
                (words::KEPT_LOCAL_FOLDER, local),
                (words::KEPT_CLOUD_FOLDER, cloud),
                (words::KEPT_OTHER, directory.join("vapor.json.bak")),
            ]
        );
    }

    /// A person forced an edit into the copy of a file of the trash.
    #[cfg(unix)]
    #[test]
    fn a_copy_of_the_trash_goes_and_one_with_an_edit_stays() {
        use std::os::unix::fs::PermissionsExt;
        use vapor_daemon::trash_copies::CopyOf;
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Is {
            AsItWas,
            Edited,
            /// The person opened the folder for it.
            EditedInAnOpenFolder,
            ALink,
            Unreadable,
        }
        let all = [
            Is::AsItWas,
            Is::Edited,
            Is::EditedInAnOpenFolder,
            Is::ALink,
            Is::Unreadable,
        ];
        for case in all {
            let is_edited = matches!(case, Is::Edited | Is::EditedInAnOpenFolder);
            let stays = is_edited || case == Is::Unreadable;
            let device = Device::new(Scope::Install);
            let directory = device.directory();
            let file = directory.join("logs/plan.txt");
            std::fs::create_dir_all(directory.join("logs")).expect("folder");
            std::fs::write(&file, b"the plan").expect("file");
            let of = CopyOf {
                profile_id: "default",
                place: "device",
                id: "1-0000",
            };
            let copies = directory.join("trash-copies");
            let elsewhere = device.temp.path().join("elsewhere");
            let mode = |path: &Path, mode| {
                let rights = std::fs::Permissions::from_mode(mode);
                std::fs::set_permissions(path, rights).expect("mode");
            };
            let mut folder = None;
            if case == Is::ALink {
                std::fs::create_dir(&elsewhere).expect("folder");
                std::fs::write(elsewhere.join("mine.txt"), b"mine").expect("file");
                std::os::unix::fs::symlink(&elsewhere, &copies).expect("link");
            } else {
                let name = std::ffi::OsStr::new("plan.txt");
                let now = std::time::SystemTime::now();
                let copy = TrashCopies::in_directory(&directory)
                    .make(of, &file, name, &vapor_platform::NativeVolumeSpace, now)
                    .expect("a copy");
                std::fs::write(copies.join(".DS_Store"), b"f").expect("file");
                let of_the_copy = copy.parent().expect("its folder");
                if case == Is::EditedInAnOpenFolder {
                    mode(of_the_copy, 0o700);
                }
                if is_edited {
                    mode(&copy, 0o600);
                    std::fs::write(&copy, b"an edit").expect("write");
                }
                if case == Is::Unreadable {
                    mode(of_the_copy, 0o000);
                }
                folder = Some(of_the_copy.to_path_buf());
            }
            let says = |report: &Report| {
                let of_the_copies = report.kept.iter().filter(|kept| kept.path == copies);
                kept_lines(&of_the_copies.cloned().collect::<Vec<_>>()).concat()
            };
            let words = match case {
                Is::AsItWas | Is::ALink => "",
                Is::Edited | Is::EditedInAnOpenFolder => "what you saved",
                Is::Unreadable => "cannot be removed",
            };
            let is_said = |report: &Report| {
                let says = says(report);
                assert!(says.contains(words) && says.is_empty() == words.is_empty());
            };
            // With no trash, nothing else keeps the folder.
            let options = |dry_run| Options {
                empty_trash: true,
                dry_run,
                ..YES
            };
            is_said(&device.run(options(true)));
            // A second run has nothing left to remove.
            for _ in 0..2 {
                let report = device.run(options(false));
                assert!(report.uninstalled, "{case:?}: {:?}", report.message);
                is_said(&report);
            }
            assert_eq!(directory.exists(), stays, "{case:?}");
            assert_eq!(is_there(&copies), stays, "{case:?}");
            assert_eq!(elsewhere.join("mine.txt").exists(), case == Is::ALink);
            if let Some(folder) = folder.filter(|_| case == Is::Unreadable) {
                mode(&folder, 0o700);
            }
        }
    }

    /// `vapor.json` can be gone, damaged, or name other folders than the
    /// ones that Vapor synced. The marker in a synced folder still tells.
    #[test]
    fn a_synced_folder_that_the_configuration_does_not_name_stays() {
        for configuration in [None, Some("{ not json")] {
            let device = Device::new(Scope::Install);
            let directory = device.directory();
            let folders = [
                directory.join("reports/cloud"),
                directory.join("state/a/b"),
                directory.join("trash/files"),
            ];
            for folder in &folders {
                adopt(folder);
            }
            let file = directory.join("vapor.json");
            match configuration {
                Some(text) => std::fs::write(&file, text).expect("write"),
                None => std::fs::remove_file(&file).expect("remove"),
            }
            let options = Options {
                empty_trash: true,
                ..YES
            };
            for run in 1..=2 {
                let report = device.run(options);
                assert!(report.uninstalled, "{:?}", report.message);
                for folder in &folders {
                    assert!(folder.join("plan.txt").is_file(), "run {run}: {folder:?}");
                    assert!(
                        kept(&report).contains(&(words::KEPT_OTHER, folder.clone())),
                        "run {run}: {:?}",
                        report.kept
                    );
                }
            }
            assert!(!is_there(&directory.join("logs")));
        }
    }

    /// `VAPOR_DIR` names the folder of a project by mistake. Its folders
    /// can have the names that Vapor uses.
    #[test]
    fn a_folder_that_vapor_never_used_stays_whole() {
        let device = Device::new(Scope::Directory);
        for job in [&device.daemon, &device.supervisor] {
            job.install_other_definition_for_testing(Vec::new());
        }
        let directory = device.directory();
        std::fs::remove_dir_all(&directory).expect("remove");
        for file in ["logs/a", "state/b", "reports/c", "trash/d/e"] {
            let file = directory.join(file);
            std::fs::create_dir_all(file.parent().expect("a folder")).expect("folder");
            std::fs::write(file, b"of a project").expect("file");
        }
        std::fs::create_dir_all(directory.join("trash/empty")).expect("folder");
        for name in device.secrets.held.list().expect("list") {
            device.secrets.held.delete(&name).expect("delete");
        }
        let before = device.everything();
        let options = Options {
            empty_trash: true,
            ..YES
        };
        let report = device.run(options);
        assert!(report.uninstalled, "{:?}", report.message);
        assert!(
            report.steps.iter().all(|step| step.state == "absent"),
            "{:?}",
            report.steps
        );
        assert_eq!(device.everything(), before);
    }

    /// The trash that a first run kept is all that is left of Vapor.
    #[test]
    fn a_second_run_empties_the_trash_that_the_first_one_kept() {
        for scope in [Scope::Install, Scope::Directory] {
            let device = Device::new(scope);
            assert!(device.run(YES).uninstalled);
            let trash = device.directory().join("trash");
            assert!(holds_a_file(&trash));
            let report = device.run(Options {
                empty_trash: true,
                ..YES
            });
            assert!(report.uninstalled, "{:?}", report.message);
            assert_eq!(report.state(words::STEP_TRASH), Some(words::STATE_REMOVED));
            assert!(!is_there(&device.directory()));
        }
    }

    /// The link is all that says where the trash is while its disk is
    /// away.
    #[cfg(unix)]
    #[test]
    fn a_trash_that_is_a_link_to_a_disk_that_is_away_stays() {
        for (link, parsed) in [("trash", true), ("trash", false), ("trash/default", true)] {
            let device = Device::new(Scope::Install);
            let link = device.directory().join(link);
            std::fs::remove_dir_all(&link).expect("remove");
            std::os::unix::fs::symlink(device.temp.path().join("away"), &link).expect("link");
            if !parsed {
                std::fs::write(device.directory().join("vapor.json"), b"{ not json")
                    .expect("write");
            }
            let report = device.run(Options {
                empty_trash: true,
                ..YES
            });
            assert!(report.uninstalled, "{:?}", report.message);
            assert!(is_there(&link));
            assert_eq!(report.state(words::STEP_TRASH), Some(words::STATE_KEPT));
            let named: Vec<_> = report
                .kept
                .iter()
                .filter(|kept| kept.kind == words::KEPT_TRASH)
                .collect();
            assert!(
                named
                    .iter()
                    .any(|kept| kept.path == link && kept.reason.is_some()),
                "{named:?}"
            );
        }
    }

    #[test]
    fn the_app_that_started_the_command_and_the_command_of_another_program_stay() {
        let device = Device::new(Scope::Install);
        device.app.set_look(AppLook {
            command: CommandAt::OfAnotherProgram,
            app_process: AppProcess::StartedThis,
            ..device.app.look().expect("look")
        });
        let report = device.run(YES);
        assert!(report.uninstalled, "{:?}", report.message);
        for step in [words::STEP_APP_PROCESS, words::STEP_LINK] {
            assert_eq!(report.state(step), Some(words::STATE_KEPT));
        }
        assert_eq!(report.state(words::STEP_APP), Some(words::STATE_REMOVED));
        assert_eq!(
            device.app.operations(),
            [
                "authorize",
                "remove-login-item",
                "remove-preferences",
                "remove"
            ]
        );
    }

    #[test]
    fn a_dry_run_changes_nothing_and_says_what_would_go() {
        let device = Device::new(Scope::Install);
        let before = device.everything();
        let options = Options {
            dry_run: true,
            empty_trash: true,
            ..Options::default()
        };
        let report = device.run(options);
        assert_eq!(report.code, None);
        assert!(!report.uninstalled);
        assert!(
            report
                .steps
                .iter()
                .all(|step| step.state == words::STATE_NOT_RUN)
        );
        assert_eq!(device.everything(), before);
        assert_eq!(device.app.operations(), Vec::<&str>::new());
        let text = render_text(&report, &options);
        assert!(
            text.ends_with("Nothing was removed: this was a dry run."),
            "{text}"
        );
    }
}
