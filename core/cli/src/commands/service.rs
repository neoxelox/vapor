//! `vapor service bootstrap|install|uninstall|start|stop|restart|status|check|acknowledge`.
//!
//! `check --loop` is the supervisor: the one process that restarts a
//! daemon that exited on its own, within the crash-loop limits. Every
//! install registers it with the service manager as a second,
//! kept-alive job (`sh.arn.vapor.supervisor`), so a crashed daemon
//! comes back with or without an app. The surfaces only read what it
//! did (`status`).
//!
//! Drives `core/lifecycle::DaemonLifecycleManager` over the platform's
//! native `ServiceInstaller`. macOS today; Windows / Linux land with
//! their platform support. Together with the durable lifecycle state
//! in `core/lifecycle`, this provides the stable subprocess surface
//! the macOS Swift app consumes.
//!
//! Every subcommand renders both a human line and, with `--json`, a
//! stable machine shape (documented per-variant on
//! [`ServiceCommandOutcome`]). The Swift shim parses only the JSON
//! form; treat key names and value enums as a versioned contract.
//!
//! `install` and `uninstall` are two of the doors that set
//! `autoLaunch`; `vapor config set autoLaunch` and `vapor init` are the
//! others. Every door goes through [`set_auto_launch`], so the key and
//! the registered jobs agree. A job serves the install whose runtime
//! directory its definition names, and no command acts on the job of
//! another install ([`OwnedInstaller`]).
//!
//! The `restart` command stops the daemon and starts a new one, and the
//! daemon stays meant to run in between; a daemon that is down already
//! is started. With no
//! service definition registered, `start` and `restart` report
//! `not-installed` instead of asking the service manager to kick a job
//! it does not have; auto-launch (`vapor service install`) is what
//! registers one.

use std::error::Error;
use std::fmt::{self, Display};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use vapor_lifecycle::{
    CrashLoopStateSnapshot, DaemonHealthCheckOutcome, DaemonLifecycleActionResult,
    DaemonLifecycleError, DaemonLifecycleManager, JobOwner, JobsLock, OwnedInstaller,
};
// The JSON-file stores and the native installer only exist where a
// native service manager does.
#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
use vapor_lifecycle::{
    CrashLoopPolicy, JsonFileAutoLaunchSettingStore, JsonFileLifecycleStateStore, SystemWallClock,
};
#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
use vapor_platform::NativeServiceInstaller;
#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
use vapor_platform::ServiceDescriptor;
use vapor_platform::{
    AppMessages, NativeAppMessages, ServiceInstallError, ServiceInstaller, ServiceStatus, Topic,
};
use vapor_shared::constants;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServiceCommand {
    /// App-startup path: install + start only when autolaunch is
    /// enabled; a disabled autolaunch is a silent no-op.
    Bootstrap,
    Start,
    Stop,
    Restart,
    Status,
    /// One supervision tick: detect an unexpected daemon exit, register
    /// it with the crash-loop guard, restart when policy allows.
    Check,
    /// Clear a crash-loop pause so restarts may resume.
    Acknowledge,
}

#[derive(Debug)]
pub enum ServiceCommandError {
    /// The platform installer rejected the request (e.g. `launchctl`
    /// returned a non-zero exit code or the daemon binary was missing).
    Install(ServiceInstallError),
    /// Some other lifecycle layer (autolaunch settings or durable
    /// lifecycle state persistence) failed.
    Lifecycle(DaemonLifecycleError),
    /// We couldn't locate the bundled daemon binary that the service
    /// definition needs to point at.
    DaemonBinaryMissing(PathBuf),
    /// Nothing changed, and why: the service manager was not reached,
    /// the job is another install's, or a crash-loop pause holds the
    /// daemon.
    Refused(String),
}

impl Display for ServiceCommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Install(error) => write!(f, "service installer failed: {error}"),
            Self::Lifecycle(error) => write!(f, "lifecycle error: {error}"),
            Self::DaemonBinaryMissing(path) => {
                write!(f, "vapord binary not found (looked for {})", path.display())
            }
            Self::Refused(reason) => f.write_str(reason),
        }
    }
}

impl Error for ServiceCommandError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Install(error) => Some(error),
            Self::Lifecycle(error) => Some(error),
            Self::DaemonBinaryMissing(_) | Self::Refused(_) => None,
        }
    }
}

impl From<ServiceInstallError> for ServiceCommandError {
    fn from(error: ServiceInstallError) -> Self {
        Self::Install(error)
    }
}

impl From<DaemonLifecycleError> for ServiceCommandError {
    fn from(error: DaemonLifecycleError) -> Self {
        Self::Lifecycle(error)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceStatusReport {
    pub status: ServiceStatus,
    pub label: String,
    pub auto_launch: bool,
    pub crash_loop: CrashLoopStateSnapshot,
    /// What a supervision tick would find, read with nothing changed.
    pub health: DaemonHealthCheckOutcome,
    /// Whether the supervisor job is registered.
    pub supervisor_installed: bool,
    /// Whether the daemon answers on its socket; `None` while its job
    /// does not run. A job that runs with a daemon that gives no
    /// answer syncs nothing.
    pub answers: Option<bool>,
    /// Where the installed daemon keeps its sign-ins, by the file name
    /// of the program and never its arguments; `None` with no job.
    pub secret_store: Option<String>,
    /// Whether the service manager was reached. When it was not,
    /// `status` and `health` say so and `note` says why.
    pub reached: bool,
    /// Whether `autoLaunch` and the jobs of this install agree: the key
    /// true with both jobs registered, or false with neither. `None`
    /// when the service manager was not reached, or the key not read.
    pub auto_launch_agrees: Option<bool>,
    /// What else the user needs to know about the service: why it was
    /// not reached, why `autoLaunch` could not be read, or which install
    /// the jobs on this device serve.
    pub note: Option<String>,
    /// The messages of this install, with a daemon that runs or not, so
    /// an app hears the next one that starts. `None` on a host where
    /// none is sent.
    pub messages: Option<MessageNames>,
}

/// What an app listens to, to hear that it has to read again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MessageNames {
    pub state: String,
    pub progress: String,
}

impl MessageNames {
    /// The names that the daemon of this runtime directory sends.
    pub fn of_this_install() -> Option<Self> {
        let messages = NativeAppMessages::for_install(&vapor_shared::runtime_paths::install_tag());
        Some(Self {
            state: messages.name(Topic::State)?,
            progress: messages.name(Topic::Progress)?,
        })
    }
}

/// What a service subcommand produced. Rendered by [`render_text`] /
/// [`render_json`]; the JSON form is the contract the macOS app shim
/// parses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ServiceCommandOutcome {
    /// `bootstrap` / `start` / `stop` / `restart`, and the doors that
    /// set `autoLaunch` (`install`, `uninstall`): a lifecycle action
    /// result.
    Action(DaemonLifecycleActionResult),
    /// `check`: a supervision-tick outcome.
    Health(DaemonHealthCheckOutcome),
    /// `status`: the full report.
    Status(ServiceStatusReport),
    /// `acknowledge`: pause cleared.
    Acknowledged,
    /// `bootstrap` on an install that names no profile: nothing is
    /// registered and nothing starts until `vapor init`.
    NotSetUp,
}

/// How long `start` and `restart` wait for the daemon to answer on its
/// socket: a daemon that was just started needs a moment to open it.
pub const START_ANSWER_WAIT: Duration = Duration::from_secs(10);

/// Ends a `start` or a `restart` whose daemon gives no answer with an
/// error. A start is done when a daemon answers, not when the service
/// manager took the request: a daemon that hangs keeps its job, and a
/// start against it changes nothing. `answers_within` waits up to the
/// given time for an answer on the socket.
pub fn confirm_started(
    command: ServiceCommand,
    result: &DaemonLifecycleActionResult,
    answers_within: &dyn Fn(Duration) -> bool,
) -> Result<(), String> {
    let started = matches!(command, ServiceCommand::Start | ServiceCommand::Restart)
        && matches!(
            result,
            DaemonLifecycleActionResult::Started | DaemonLifecycleActionResult::Unchanged
        );
    if !started || answers_within(START_ANSWER_WAIT) {
        return Ok(());
    }
    Err(
        "the daemon's job runs, but the daemon gives no answer on its socket, so \
         nothing syncs. `vapor service restart` ends it and starts a new one; \
         `vapor logs` shows what it did last"
            .to_string(),
    )
}

/// What a daemon of this build says about itself in `vapor status`.
pub fn this_build() -> String {
    format!("vapord/{}", vapor_daemon::build_info::VERSION)
}

/// After an install or a bootstrap: stops a running daemon that is
/// another build than this binary and starts the installed one.
///
/// An update replaces the binaries and leaves the service definition
/// as it was, so the install changes nothing, and a start leaves a
/// running daemon alone. Without this step the old daemon would serve
/// the new CLI and app until the next login. `running_build` is what
/// the running daemon answered (`None` when it gave no answer, which a
/// daemon that was just started does).
pub fn replace_daemon_of_another_build(
    manager: &DaemonLifecycleManager,
    installer: &dyn ServiceInstaller,
    running_build: Option<&str>,
    now: Instant,
) -> Result<bool, ServiceCommandError> {
    let Some(running) = running_build else {
        return Ok(false);
    };
    if running == this_build() || installer.status()? != ServiceStatus::Running {
        return Ok(false);
    }
    manager.replace_daemon(now)?;
    Ok(true)
}

/// What the supervisor does at its start: [`replace_daemon_of_another_build`]
/// in its turn with the commands that change the jobs. It waits for one that
/// works, until `stop`. One that takes longer than `limit` hangs, and the
/// supervisor goes on. `running_build` is asked after the wait.
pub fn replace_an_older_daemon_in_turn(
    manager: &DaemonLifecycleManager,
    jobs: &Jobs,
    running_build: &dyn Fn() -> Option<String>,
    limit: Duration,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<bool, ServiceCommandError> {
    let since = Instant::now();
    let turn = loop {
        if stop.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(false);
        }
        let turn = jobs.change.try_hold();
        if turn.is_some() || since.elapsed() >= limit {
            break turn;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let build = running_build();
    let replaced = replace_daemon_of_another_build(
        manager,
        jobs.daemon.as_ref(),
        build.as_deref(),
        Instant::now(),
    );
    drop(turn);
    replaced
}

/// [`dispatch`] for a command of a person. One that can start the daemon
/// takes its turn with the commands that change the jobs: a start loads a job
/// that launchd does not have, and that can be the one of an install that
/// works at this moment.
pub fn dispatch_in_turn(
    command: ServiceCommand,
    manager: &DaemonLifecycleManager,
    jobs: &Jobs,
    now: Instant,
) -> Result<ServiceCommandOutcome, ServiceCommandError> {
    let can_start = matches!(
        command,
        ServiceCommand::Start | ServiceCommand::Restart | ServiceCommand::Check
    );
    let turn = can_start.then(|| jobs.change.hold()).transpose()?;
    let now = turn.as_ref().map_or(now, |turn| now + turn.waited());
    dispatch(command, manager, jobs.daemon.as_ref(), now)
}

/// Entry point for the binary's `clap` dispatch. The `manager`,
/// `installer`, and current-time hooks are split out so unit tests can
/// substitute fakes without touching real `launchctl`.
pub fn dispatch(
    command: ServiceCommand,
    manager: &DaemonLifecycleManager,
    installer: &dyn ServiceInstaller,
    now: Instant,
) -> Result<ServiceCommandOutcome, ServiceCommandError> {
    match command {
        ServiceCommand::Bootstrap => Ok(ServiceCommandOutcome::Action(
            manager.bootstrap_if_needed(now)?,
        )),
        ServiceCommand::Start => Ok(ServiceCommandOutcome::Action(
            manager.start_daemon_if_allowed(now)?,
        )),
        ServiceCommand::Stop => {
            // Probe before the (best-effort, always-attempted) stop so we
            // report `Stopped` only when something was actually running;
            // `vapor service stop` on a machine that never installed the
            // service must not claim it stopped one.
            let was_running = installer.status()? == ServiceStatus::Running;
            manager.stop_daemon_for_termination(now)?;
            let result = if was_running {
                DaemonLifecycleActionResult::Stopped
            } else {
                DaemonLifecycleActionResult::Unchanged
            };
            Ok(ServiceCommandOutcome::Action(result))
        }
        ServiceCommand::Restart => {
            if installer.status()? == ServiceStatus::NotInstalled {
                return Ok(ServiceCommandOutcome::Action(
                    DaemonLifecycleActionResult::NotInstalled,
                ));
            }
            Ok(ServiceCommandOutcome::Action(manager.replace_daemon(now)?))
        }
        ServiceCommand::Status => {
            let probed = installer.status()?;
            // The installer can only see the OS service manager; the
            // crash-loop pause lives in the durable lifecycle state.
            // Overlay it so `CrashLoopPaused` is a real, reportable
            // state, unless the daemon is observably running.
            let status = if manager.is_in_crash_loop_pause() && probed != ServiceStatus::Running {
                ServiceStatus::CrashLoopPaused
            } else {
                probed
            };
            // A definition that cannot be read (rewritten as a binary
            // plist, say) names no store, and the status stays readable.
            let installed = installer.installed_environment().ok();
            let (auto_launch, unreadable) = reported_auto_launch(manager);
            Ok(ServiceCommandOutcome::Status(ServiceStatusReport {
                status,
                label: constants::service::DAEMON_LABEL.to_string(),
                auto_launch,
                crash_loop: manager.crash_loop_state(now),
                health: manager.observe_daemon_health_for(probed, now)?,
                supervisor_installed: false,
                answers: None,
                secret_store: installed
                    .filter(|_| probed != ServiceStatus::NotInstalled)
                    .map(|environment| secret_store_of_the_job(&environment)),
                reached: true,
                auto_launch_agrees: None,
                note: unreadable,
                messages: MessageNames::of_this_install(),
            }))
        }
        ServiceCommand::Check => Ok(ServiceCommandOutcome::Health(
            manager.check_daemon_health(now)?,
        )),
        ServiceCommand::Acknowledge => {
            manager.acknowledge_crash_loop_pause(now)?;
            Ok(ServiceCommandOutcome::Acknowledged)
        }
    }
}

/// What a command that leaves the start to the supervisor adds when
/// the supervisor does not do it, because auto-launch is off.
pub fn start_that_does_not_follow(
    outcome: &ServiceCommandOutcome,
    manager: &DaemonLifecycleManager,
    now: Instant,
) -> Option<&'static str> {
    let left_to_the_supervisor = matches!(
        outcome,
        ServiceCommandOutcome::Acknowledged
            | ServiceCommandOutcome::Action(DaemonLifecycleActionResult::RelaunchDeferred(_))
    );
    let stays_down = left_to_the_supervisor
        && manager.auto_launch_is_off()
        && matches!(manager.start_held_by_auto_launch(now), Ok(true));
    stays_down.then_some(
        "autoLaunch is false, so the supervisor does not start the daemon; \
         `vapor config set autoLaunch true` does",
    )
}

fn seconds(duration: Duration) -> f64 {
    (duration.as_secs_f64() * 10.0).round() / 10.0
}

fn status_wire_name(status: ServiceStatus) -> &'static str {
    use constants::service as names;
    match status {
        ServiceStatus::NotInstalled => names::STATUS_NOT_INSTALLED,
        ServiceStatus::Stopped => names::STATUS_STOPPED,
        ServiceStatus::Running => names::STATUS_RUNNING,
        ServiceStatus::CrashLoopPaused => names::STATUS_CRASH_LOOP_PAUSED,
    }
}

/// Stable machine-readable rendering (`--json`). The Swift app shim
/// parses this; key names and value enums are a versioned contract:
/// change them only with a coordinated Swift-side update.
pub fn render_json(outcome: &ServiceCommandOutcome) -> serde_json::Value {
    use constants::service as names;
    match outcome {
        ServiceCommandOutcome::Action(action) => match action {
            DaemonLifecycleActionResult::Unchanged => {
                serde_json::json!({"result": names::RESULT_UNCHANGED})
            }
            DaemonLifecycleActionResult::Started => {
                serde_json::json!({"result": names::RESULT_STARTED})
            }
            DaemonLifecycleActionResult::Stopped => {
                serde_json::json!({"result": names::RESULT_STOPPED})
            }
            DaemonLifecycleActionResult::RelaunchDeferred(remaining) => {
                if *remaining == Duration::MAX {
                    serde_json::json!({"result": names::RESULT_CRASH_LOOP_PAUSED})
                } else {
                    serde_json::json!({
                        "result": names::RESULT_RELAUNCH_DEFERRED,
                        "remainingSeconds": seconds(*remaining),
                    })
                }
            }
            DaemonLifecycleActionResult::NotInstalled => {
                serde_json::json!({"result": names::RESULT_NOT_INSTALLED})
            }
        },
        ServiceCommandOutcome::Health(health) => health_json(health),
        ServiceCommandOutcome::Status(report) => {
            let mut status = serde_json::json!({
                "status": if report.reached {
                    status_wire_name(report.status)
                } else {
                    names::STATUS_NOT_REACHED
                },
                "label": report.label,
                "autoLaunch": report.auto_launch,
                "autoLaunchAgrees": report.auto_launch_agrees,
                "note": report.note,
                "crashLoop": {
                    "paused": report.crash_loop.paused,
                    "consecutiveCrashes": report.crash_loop.consecutive_crashes,
                    "lastCrashAtMs": report.crash_loop.last_crash_at_ms,
                    "awaitingRestart": report.crash_loop.awaiting_restart,
                },
                "supervisorInstalled": report.supervisor_installed,
                "answers": report.answers,
                "secretStore": report.secret_store,
                "messages": report.messages.as_ref().map(|names| serde_json::json!({
                    "state": names.state,
                    "progress": names.progress,
                })),
            });
            // `health` and, for a deferred restart, `remainingSeconds`:
            // the keys of a `check` answer, so a surface reads both the
            // same way.
            let health = if report.reached {
                health_json(&report.health)
            } else {
                serde_json::json!({"health": names::HEALTH_NOT_REACHED})
            };
            if let (Some(status), serde_json::Value::Object(health)) =
                (status.as_object_mut(), health)
            {
                status.extend(health);
            }
            status
        }
        ServiceCommandOutcome::Acknowledged => {
            serde_json::json!({"result": names::RESULT_ACKNOWLEDGED})
        }
        ServiceCommandOutcome::NotSetUp => {
            serde_json::json!({"result": names::RESULT_NOT_SET_UP})
        }
    }
}

fn health_json(health: &DaemonHealthCheckOutcome) -> serde_json::Value {
    use constants::service as names;
    match health {
        DaemonHealthCheckOutcome::Running => {
            serde_json::json!({"health": names::HEALTH_RUNNING})
        }
        DaemonHealthCheckOutcome::NotInstalled => {
            serde_json::json!({"health": names::HEALTH_NOT_INSTALLED})
        }
        DaemonHealthCheckOutcome::StoppedExpected => {
            serde_json::json!({"health": names::HEALTH_STOPPED_EXPECTED})
        }
        DaemonHealthCheckOutcome::RestartedAfterCrash => {
            serde_json::json!({"health": names::HEALTH_RESTARTED_AFTER_CRASH})
        }
        DaemonHealthCheckOutcome::RestartDeferred(remaining) => serde_json::json!({
            "health": names::HEALTH_RESTART_DEFERRED,
            "remainingSeconds": seconds(*remaining),
        }),
        DaemonHealthCheckOutcome::CrashLoopPaused => {
            serde_json::json!({"health": names::HEALTH_CRASH_LOOP_PAUSED})
        }
    }
}

/// Human rendering (default, no `--json`).
pub fn render_text(outcome: &ServiceCommandOutcome) -> String {
    match outcome {
        ServiceCommandOutcome::Action(action) => match action {
            DaemonLifecycleActionResult::Unchanged => "service: no change".to_string(),
            DaemonLifecycleActionResult::Started => "service: daemon started".to_string(),
            DaemonLifecycleActionResult::Stopped => "service: daemon stopped".to_string(),
            DaemonLifecycleActionResult::RelaunchDeferred(remaining) => {
                if *remaining == Duration::MAX {
                    "service: crash-loop pause active; run `vapor service acknowledge` \
                     to allow restarts"
                        .to_string()
                } else {
                    format!(
                        "service: start deferred {:.1}s by crash-loop backoff",
                        remaining.as_secs_f64()
                    )
                }
            }
            DaemonLifecycleActionResult::NotInstalled => {
                "service: not installed; nothing to start; `vapor service install` \
                 (or Start Vapor at login in the app) registers the background service"
                    .to_string()
            }
        },
        ServiceCommandOutcome::Health(health) => match health {
            DaemonHealthCheckOutcome::Running => "service check: daemon running".to_string(),
            DaemonHealthCheckOutcome::NotInstalled => {
                "service check: service not installed".to_string()
            }
            DaemonHealthCheckOutcome::StoppedExpected => {
                "service check: daemon stopped (expected)".to_string()
            }
            DaemonHealthCheckOutcome::RestartedAfterCrash => {
                "service check: the daemon was down; restarted it".to_string()
            }
            DaemonHealthCheckOutcome::RestartDeferred(remaining) => format!(
                "service check: the daemon is down; restart deferred {:.1}s",
                remaining.as_secs_f64()
            ),
            DaemonHealthCheckOutcome::CrashLoopPaused => {
                "service check: crash-loop pause active; run `vapor service acknowledge`"
                    .to_string()
            }
        },
        ServiceCommandOutcome::Status(report) => {
            let status = if report.reached {
                format!("{:?}", report.status)
            } else {
                "not reached".to_string()
            };
            let mut line = format!(
                "service status: {status} (label: {}, autolaunch: {})",
                report.label,
                if report.auto_launch { "on" } else { "off" }
            );
            if let Some(note) = &report.note {
                line.push_str(&format!("\n{note}"));
            }
            if report.auto_launch_agrees == Some(false) {
                line.push_str(&format!("\n{}", disagreement(report.auto_launch)));
            }
            if report.crash_loop.paused {
                line.push_str(
                    "\ncrash-loop: paused; run `vapor service acknowledge` to allow restarts",
                );
            } else if report.crash_loop.consecutive_crashes > 0 {
                line.push_str(&format!(
                    "\ncrash-loop: {} recent crash(es) in window",
                    report.crash_loop.consecutive_crashes
                ));
            }
            if report.answers == Some(false) {
                line.push_str(
                    "\ndaemon: its job runs, but it gives no answer on its socket, so nothing syncs; \
                     `vapor service restart` ends it and starts a new one",
                );
            }
            // Out of reach, the note says why, and nothing was asked
            // about the supervisor.
            if report.reached {
                line.push_str(match (report.supervisor_installed, report.auto_launch) {
                    (true, true) => {
                        "\nsupervisor: installed (it restarts a daemon that exited on its own)"
                    }
                    (true, false) => {
                        "\nsupervisor: installed (while autoLaunch is false it restarts no daemon that exited on its own)"
                    }
                    (false, _) => {
                        "\nsupervisor: not installed (`vapor service install` registers it)"
                    }
                });
            }
            if let Some(store) = &report.secret_store {
                line.push_str(&format!("\nsecret store: {store}"));
            }
            line
        }
        ServiceCommandOutcome::Acknowledged => "service: crash-loop pause acknowledged".to_string(),
        ServiceCommandOutcome::NotSetUp => {
            "service: no sync profile yet, so nothing was registered; `vapor init` sets Vapor \
             up and starts the service"
                .to_string()
        }
    }
}

/// The service of this install: the lifecycle manager over the daemon
/// job, and the two jobs, or why the service manager was not reached.
pub struct Service {
    pub manager: DaemonLifecycleManager,
    pub jobs: Result<Jobs, String>,
}

/// The daemon job and the supervisor job of this install. Each one acts
/// only for the install that it serves.
pub struct Jobs {
    pub daemon: Arc<OwnedInstaller>,
    pub supervisor: Arc<OwnedInstaller>,
    /// Held by each command that registers or removes a job.
    pub change: JobsLock,
}

impl Service {
    /// The jobs, or a refusal that says why the service manager was not
    /// reached.
    pub fn reached(&self) -> Result<&Jobs, ServiceCommandError> {
        self.jobs
            .as_ref()
            .map_err(|reason| ServiceCommandError::Refused(reason.clone()))
    }
}

/// The installer behind the manager when the service manager was not
/// reached: every call says why.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
struct Unreached(String);

#[cfg(any(target_os = "macos", target_os = "linux", test))]
impl Unreached {
    fn error(&self) -> ServiceInstallError {
        ServiceInstallError::NotReached(self.0.clone())
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
impl ServiceInstaller for Unreached {
    fn install_and_enable(&self) -> Result<(), ServiceInstallError> {
        Err(self.error())
    }
    fn disable_and_uninstall(&self) -> Result<(), ServiceInstallError> {
        Err(self.error())
    }
    fn start_daemon(&self) -> Result<(), ServiceInstallError> {
        Err(self.error())
    }
    fn stop_daemon(&self) -> Result<(), ServiceInstallError> {
        Err(self.error())
    }
    fn kill_daemon(&self) -> Result<(), ServiceInstallError> {
        Err(self.error())
    }
    fn status(&self) -> Result<ServiceStatus, ServiceInstallError> {
        Err(self.error())
    }
    fn installed_environment(&self) -> Result<Vec<(String, String)>, ServiceInstallError> {
        Err(self.error())
    }
    fn held_without_definition(&self) -> Result<bool, ServiceInstallError> {
        Err(self.error())
    }
}

/// The service of this install on this device, over the native service
/// manager: a LaunchAgent on macOS, a systemd user unit on Linux. The
/// one place in the CLI that reaches the service manager; `clippy.toml`
/// keeps it so.
///
/// The service manager is reached only from the home folder of the
/// account. A command with another `HOME` (a test sandbox) gets a
/// [`Service`] whose jobs say why, and its manager reads and writes the
/// lifecycle state and the key of its own runtime directory only.
///
/// The daemon definition follows
/// `docs/operations/macos/launchagent-policy.md`: stdout and stderr go
/// under `<vapor_dir>/logs/`, and the environment carries `VAPOR_DIR`
/// (plus `VAPOR_ENV` and `VAPOR_THROTTLE_INPUTS` when the invoking
/// environment sets them); every other setting reaches the daemon
/// through `vapor.json`. The manager is built over the durable
/// lifecycle state at `<vapor_dir>/state/lifecycle.json`, so crash-loop
/// backoff and pause survive across invocations and surfaces.
#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
// The one call site of `for_current_user` in the CLI.
#[allow(clippy::disallowed_methods)]
pub fn native_service(daemon_binary: PathBuf) -> Result<Service, ServiceCommandError> {
    let vapor_directory = vapor_shared::runtime_paths::vapor_directory();
    let logs_directory = vapor_shared::runtime_paths::logs_directory();
    let supervisor = supervisor_descriptor(&vapor_directory, &logs_directory)?;
    let jobs = (|| -> Result<Jobs, ServiceInstallError> {
        let mut daemon = daemon_descriptor(daemon_binary, &logs_directory);
        let current = NativeServiceInstaller::for_current_user(daemon.clone())?;
        // `for_current_user` holds only where HOME is the home of the
        // account, so the default directory is the one under it.
        let default_directory = vapor_shared::runtime_paths::default_vapor_directory()
            .ok_or_else(|| ServiceInstallError::NotReached("HOME is not set".to_string()))?;
        let owned = |installer: NativeServiceInstaller| {
            let label = installer.descriptor().label.clone();
            let removal = installer.manual_removal();
            Arc::new(OwnedInstaller::new(
                Arc::new(installer),
                label,
                vapor_directory.clone(),
                default_directory.clone(),
                removal,
            ))
        };
        // The job that is installed now says which secret command it
        // carries, so an install that has none keeps it.
        let current = owned(current);
        daemon.environment = daemon_environment(
            &vapor_directory,
            std::env::var(constants::env::VAPOR_SECRETS_COMMAND)
                .ok()
                .as_deref(),
            current.as_ref(),
        );
        Ok(Jobs {
            daemon: owned(NativeServiceInstaller::for_current_user(daemon)?),
            supervisor: owned(NativeServiceInstaller::for_current_user(supervisor)?),
            change: JobsLock::new(vapor_shared::runtime_paths::jobs_lock_path()),
        })
    })()
    .map_err(|error| error.to_string());
    let installer: Arc<dyn ServiceInstaller> = match &jobs {
        Ok(jobs) => jobs.daemon.clone(),
        Err(reason) => Arc::new(Unreached(reason.clone())),
    };
    let manager = DaemonLifecycleManager::with_durable_state(
        installer,
        Arc::new(JsonFileAutoLaunchSettingStore::new(
            crate::resolve_configuration_path(),
        )),
        CrashLoopPolicy::default(),
        Arc::new(JsonFileLifecycleStateStore::new(
            vapor_shared::runtime_paths::lifecycle_state_path(),
        )),
        Arc::new(SystemWallClock),
    )?;
    Ok(Service { manager, jobs })
}

/// A unit test never reaches the service manager: it runs with the
/// `HOME` of the person who runs it, and a job that it registered or
/// removed would be the real one.
#[cfg(test)]
pub fn native_service(_daemon_binary: PathBuf) -> Result<Service, ServiceCommandError> {
    Err(ServiceCommandError::Install(
        ServiceInstallError::NotReached(
            "a unit test never reaches the service manager".to_string(),
        ),
    ))
}

/// The definition of the daemon job, with no environment yet.
#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
fn daemon_descriptor(
    daemon_binary: PathBuf,
    logs_directory: &std::path::Path,
) -> ServiceDescriptor {
    ServiceDescriptor {
        label: constants::service::DAEMON_LABEL.to_string(),
        executable_path: daemon_binary,
        arguments: vec![],
        environment: Vec::new(),
        stdout_path: Some(logs_directory.join(constants::runtime::DAEMON_STDOUT_LOG_FILE_NAME)),
        stderr_path: Some(logs_directory.join(constants::runtime::DAEMON_STDERR_LOG_FILE_NAME)),
        keep_alive: false,
    }
}

/// The supervisor's service definition: this very `vapor` binary
/// running `service check --loop`, kept alive by the service manager,
/// with the same runtime directory as the daemon.
#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
fn supervisor_descriptor(
    vapor_directory: &std::path::Path,
    logs_directory: &std::path::Path,
) -> Result<ServiceDescriptor, ServiceCommandError> {
    let executable = super::daemon_binary::cli_path().ok_or_else(|| {
        ServiceCommandError::Install(ServiceInstallError::Backend(Box::new(
            std::io::Error::other("cannot tell where the running vapor binary is"),
        )))
    })?;
    Ok(ServiceDescriptor {
        label: constants::service::SUPERVISOR_LABEL.to_string(),
        executable_path: executable,
        arguments: vec![
            "service".to_string(),
            "check".to_string(),
            "--loop".to_string(),
        ],
        environment: service_environment(vapor_directory),
        stdout_path: Some(logs_directory.join(constants::runtime::SUPERVISOR_LOG_FILE_NAME)),
        stderr_path: Some(logs_directory.join(constants::runtime::SUPERVISOR_LOG_FILE_NAME)),
        keep_alive: true,
    })
}

/// Which door sets `autoLaunch`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutoLaunchDoor {
    /// `vapor config set autoLaunch` and `vapor init`: a change of the
    /// key. Turning it off writes the key even where the jobs on this
    /// device are not this install's to remove, and says so.
    Key,
    /// `vapor service install` and `uninstall`: a change of the
    /// service. Jobs that are not this install's refuse it whole.
    Service,
}

/// What a door that sets `autoLaunch` did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AutoLaunchOutcome {
    /// What became of the daemon.
    pub action: DaemonLifecycleActionResult,
    /// Lines for the user: what stayed as it was, and why.
    pub notes: Vec<String>,
}

/// Sets `autoLaunch`, and registers or removes the login job and the
/// supervisor job to match, so the key and the service agree. The key
/// is written last, once the service is as it says. A refusal changes
/// neither, and a failure before the key is written keeps it.
///
/// `true` registers the daemon job, starts the daemon, registers the
/// supervisor job, and replaces a daemon of another build. A
/// registration starts the daemon (`RunAtLoad`), so while the
/// crash-loop guard holds a start it registers nothing, and writes the
/// key only when the jobs are registered already. What follows the key
/// (a start that the guard holds, the replacement) can fail with the key
/// written: the jobs are in place then.
///
/// `false` removes the supervisor job and then the daemon job of this
/// install, and stops the daemon of that job. With no job of this
/// install it reaches no service manager at all: a daemon started by
/// hand keeps running.
///
/// One such command runs at a time. `running_build` is asked after the
/// wait for another one, which can have started the daemon of this build.
pub fn set_auto_launch(
    wanted: bool,
    door: AutoLaunchDoor,
    service: &Service,
    running_build: &dyn Fn() -> Option<String>,
    now: Instant,
) -> Result<AutoLaunchOutcome, ServiceCommandError> {
    let manager = &service.manager;
    let refused = |reason: String| match door {
        AutoLaunchDoor::Key => {
            ServiceCommandError::Refused(format!("autoLaunch keeps its value: {reason}"))
        }
        AutoLaunchDoor::Service => ServiceCommandError::Refused(reason),
    };
    let jobs = match &service.jobs {
        Ok(jobs) => jobs,
        Err(reason) if !wanted && door == AutoLaunchDoor::Key => {
            manager.record_auto_launch(false)?;
            return Ok(AutoLaunchOutcome {
                action: DaemonLifecycleActionResult::Unchanged,
                notes: vec![format!("{reason}, so a service that it holds stays")],
            });
        }
        Err(reason) => return Err(refused(reason.clone())),
    };
    let change = jobs.change.hold()?;
    let now = now + change.waited();
    let daemon = jobs.daemon.owner()?;
    let supervisor = jobs.supervisor.owner()?;
    let others: Vec<String> = [&supervisor, &daemon]
        .into_iter()
        .filter_map(JobOwner::refusal)
        .fold(Vec::new(), |mut reasons, reason| {
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
            reasons
        });
    if (wanted || door == AutoLaunchDoor::Service)
        && let Some(reason) = others.first()
    {
        return Err(refused(reason.clone()));
    }

    if !wanted {
        // A key that cannot be written is found here, with nothing
        // removed yet.
        let key = manager.auto_launch_enabled().unwrap_or(true);
        manager
            .record_auto_launch(key)
            .map_err(|error| refused(error.to_string()))?;
        let of_this_install = daemon == JobOwner::ThisInstall;
        // Read before the job that says it is gone.
        let secret_store_note = jobs
            .daemon
            .installed_environment()
            .ok()
            .and_then(|job| uninstalled_secret_command_note(&job));
        let removed = (|| -> Result<DaemonLifecycleActionResult, ServiceCommandError> {
            if supervisor == JobOwner::ThisInstall {
                jobs.supervisor.disable_and_uninstall()?;
            }
            let action = if of_this_install || daemon == JobOwner::Nobody {
                manager.unregister_for_auto_launch(of_this_install)?
            } else {
                DaemonLifecycleActionResult::Unchanged
            };
            manager.record_auto_launch(false)?;
            Ok(action)
        })();
        let action = match removed {
            Ok(action) => action,
            Err(error) => {
                let gone = |job: &OwnedInstaller| job.owner().is_ok_and(|o| o == JobOwner::Nobody);
                // A daemon job that is still registered gets its
                // supervisor back. One that is gone stays gone: a
                // registration starts the daemon (`RunAtLoad`), also one
                // that the user stopped or that the guard holds.
                if supervisor == JobOwner::ThisInstall
                    && gone(&jobs.supervisor)
                    && let Err(left) =
                        ensure_supervisor(jobs.daemon.as_ref(), jobs.supervisor.as_ref())
                {
                    return Err(ServiceCommandError::Refused(format!(
                        "{error}; and registering the supervisor job again failed: {left}"
                    )));
                }
                let removed = [(&daemon, &jobs.daemon), (&supervisor, &jobs.supervisor)]
                    .into_iter()
                    .any(|(before, job)| *before == JobOwner::ThisInstall && gone(job));
                return Err(if removed {
                    let note = secret_store_note
                        .filter(|_| gone(&jobs.daemon))
                        .map(|note| format!("; {note}"))
                        .unwrap_or_default();
                    ServiceCommandError::Refused(format!(
                        "{error}. The jobs of this install are removed, and autoLaunch is still \
                         {key}: run this command again{note}"
                    ))
                } else {
                    error
                });
            }
        };
        if of_this_install || daemon == JobOwner::Nobody {
            manager.forget_unregistered_daemon(now).map_err(|error| {
                let note = secret_store_note
                    .as_ref()
                    .map(|note| format!("; {note}"))
                    .unwrap_or_default();
                ServiceCommandError::Refused(format!(
                    "{error}. autoLaunch is false and the jobs of this install are removed, but \
                     the crash history of the daemon stays: run this command again{note}"
                ))
            })?;
        }
        let mut notes: Vec<String> = [&supervisor, &daemon]
            .into_iter()
            .filter_map(JobOwner::left_in_place)
            .fold(Vec::new(), |mut notes, note| {
                if !notes.contains(&note) {
                    notes.push(note);
                }
                notes
            });
        if daemon == JobOwner::Nobody && supervisor == JobOwner::Nobody {
            notes.push("no service of this install was registered".to_string());
        }
        notes.extend(secret_store_note);
        return Ok(AutoLaunchOutcome { action, notes });
    }

    let daemon_before = daemon == JobOwner::ThisInstall;
    let supervisor_before = supervisor == JobOwner::ThisInstall;
    // Remove what this call registered, so the key, which stays, agrees
    // with the service.
    let undo = |error: ServiceCommandError| {
        let mut removal: Result<(), String> = Ok(());
        if !supervisor_before {
            removal = removal.and(
                jobs.supervisor
                    .disable_and_uninstall()
                    .map_err(|error| error.to_string()),
            );
        }
        if !daemon_before {
            removal = removal.and(
                manager
                    .unregister_for_auto_launch(false)
                    .and_then(|_| manager.forget_unregistered_daemon(now))
                    .map_err(|error| error.to_string()),
            );
        }
        match removal {
            Ok(()) => error,
            Err(left) => ServiceCommandError::Refused(format!(
                "{error}; and removing what this command registered failed: {left}"
            )),
        }
    };
    let delay = manager.relaunch_delay(now);
    if delay > Duration::ZERO {
        let held = if delay == Duration::MAX {
            "a crash-loop pause holds the daemon; `vapor service acknowledge` lets it start"
                .to_string()
        } else {
            format!(
                "the daemon crashed moments ago, and the crash-loop guard holds its start for \
                 {:.0} s more",
                delay.as_secs_f64().ceil()
            )
        };
        if !daemon_before {
            // A registration would start the daemon at once.
            return Err(refused(format!("{held}; run this command again then")));
        }
        ensure_supervisor(jobs.daemon.as_ref(), jobs.supervisor.as_ref())
            .and_then(|_| Ok(manager.record_auto_launch(true)?))
            .map_err(undo)?;
        // The guard holds this start, and the supervisor starts the
        // daemon when the guard lets it. It comes after the key: nothing
        // is meant to run while the key is off.
        let action = manager.start_daemon_if_allowed(now)?;
        return Ok(AutoLaunchOutcome {
            action,
            notes: vec![format!("the login job is registered already; {held}")],
        });
    }

    let action = manager
        .register_for_auto_launch(now)
        .map_err(ServiceCommandError::from)
        .and_then(|action| {
            ensure_supervisor(jobs.daemon.as_ref(), jobs.supervisor.as_ref())?;
            manager.record_auto_launch(true)?;
            Ok(action)
        })
        .map_err(undo)?;
    // The jobs are in place: a replacement that reports an error (a
    // daemon slow to exit) is the supervisor's to finish.
    replace_daemon_of_another_build(
        manager,
        jobs.daemon.as_ref(),
        running_build().as_deref(),
        now,
    )?;
    Ok(AutoLaunchOutcome {
        action,
        notes: Vec::new(),
    })
}

/// The line for a key that does not agree with the jobs of this
/// install.
pub fn disagreement(auto_launch: bool) -> &'static str {
    if auto_launch {
        "autoLaunch is true, and the jobs of this install are not both registered: \
         `vapor service install` registers them"
    } else {
        "autoLaunch is false, and a job of this install is registered: \
         `vapor config set autoLaunch false` removes it"
    }
}

/// Whether `autoLaunch` and the jobs agree: the key true with both jobs
/// of this install registered, or false with neither.
pub fn auto_launch_agrees(auto_launch: bool, daemon: &JobOwner, supervisor: &JobOwner) -> bool {
    let registered = [daemon, supervisor].map(|owner| *owner == JobOwner::ThisInstall);
    if auto_launch {
        registered.iter().all(|&job| job)
    } else {
        !registered.iter().any(|&job| job)
    }
}

/// `autoLaunch` for a report, and why it could not be read. A report
/// changes nothing, so it answers also with a broken `vapor.json`: a key
/// that cannot be read is not off, as for the supervisor. `bootstrap`
/// follows the key, so it refuses one that it cannot read.
fn reported_auto_launch(manager: &DaemonLifecycleManager) -> (bool, Option<String>) {
    match manager.auto_launch_enabled() {
        Ok(auto_launch) => (auto_launch, None),
        Err(error) => (
            true,
            Some(format!(
                "vapor.json cannot be read, so autoLaunch counts as true: {error}"
            )),
        ),
    }
}

/// Fills what a status report knows from the two jobs: the supervisor,
/// whether the key agrees with the jobs, and which install the jobs on
/// this device serve when it is not this one. A key that could not be
/// read agrees with nothing, and the reason stays in the note.
pub fn complete_status(
    report: &mut ServiceStatusReport,
    jobs: &Jobs,
) -> Result<(), ServiceCommandError> {
    let daemon = jobs.daemon.owner()?;
    let supervisor = jobs.supervisor.owner()?;
    report.supervisor_installed = supervisor == JobOwner::ThisInstall;
    let unreadable = report.note.take();
    report.auto_launch_agrees = unreadable
        .is_none()
        .then(|| auto_launch_agrees(report.auto_launch, &daemon, &supervisor));
    let refusal = [&daemon, &supervisor]
        .into_iter()
        .find_map(JobOwner::refusal);
    report.note = joined_notes([unreadable, refusal]);
    Ok(())
}

fn joined_notes(notes: [Option<String>; 2]) -> Option<String> {
    let notes: Vec<String> = notes.into_iter().flatten().collect();
    (!notes.is_empty()).then(|| notes.join("; "))
}

/// The status report of a service manager that was not reached: the key
/// and the lifecycle state of this runtime directory, and why.
pub fn not_reached_status(
    manager: &DaemonLifecycleManager,
    reason: &str,
    now: Instant,
) -> ServiceStatusReport {
    let (auto_launch, unreadable) = reported_auto_launch(manager);
    ServiceStatusReport {
        status: ServiceStatus::NotInstalled,
        label: constants::service::DAEMON_LABEL.to_string(),
        auto_launch,
        crash_loop: manager.crash_loop_state(now),
        health: DaemonHealthCheckOutcome::NotInstalled,
        supervisor_installed: false,
        answers: None,
        secret_store: None,
        reached: false,
        auto_launch_agrees: None,
        note: joined_notes([Some(reason.to_string()), unreadable]),
        messages: MessageNames::of_this_install(),
    }
}

/// The environment a service definition carries: the runtime directory
/// always, and `VAPOR_ENV` and `VAPOR_THROTTLE_INPUTS` when the
/// invoking environment sets them. Everything else the daemon reads
/// from `vapor.json`. The throttle variable is what a test harness
/// pins to keep a daemon on neutral inputs; a service installed from
/// an ordinary shell never has it, so a real install samples the host.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn service_environment(vapor_directory: &std::path::Path) -> Vec<(String, String)> {
    let mut environment = vec![(
        vapor_shared::constants::env::VAPOR_DIR.to_string(),
        vapor_directory.display().to_string(),
    )];
    for key in [
        vapor_shared::constants::env::VAPOR_ENV,
        vapor_shared::constants::env::VAPOR_THROTTLE_INPUTS,
    ] {
        if let Ok(value) = std::env::var(key)
            && !value.trim().is_empty()
        {
            environment.push((key.to_string(), value));
        }
    }
    environment
}

/// The environment of the daemon job: [`service_environment`], and
/// `VAPOR_SECRETS_COMMAND` as [`secret_command_of_the_job`] decides from
/// `this_command` (the variable of the command that installs) and the
/// job that `installed` holds now. A command of this shell gets its
/// program by its full path ([`with_the_program_found`]).
///
/// A definition that cannot be read (a plist that `defaults` rewrote as
/// binary) has no command to keep. An install then writes a new one,
/// as it did before the definition was read back, and no other service
/// command fails over it.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn daemon_environment(
    vapor_directory: &std::path::Path,
    this_command: Option<&str>,
    installed: &dyn ServiceInstaller,
) -> Vec<(String, String)> {
    let mut environment = service_environment(vapor_directory);
    let this_command = this_command.map(|command| {
        with_the_program_found(
            command,
            std::env::var_os("PATH").as_deref(),
            &std::env::current_dir().unwrap_or_default(),
        )
    });
    if let Some(command) = secret_command_of_the_job(
        this_command.as_deref(),
        &installed.installed_environment().unwrap_or_default(),
    ) {
        environment.push((constants::env::VAPOR_SECRETS_COMMAND.to_string(), command));
    }
    environment
}

/// `command` with its program as a full path. The service manager
/// starts the daemon with a short PATH of its own (`/usr/bin:/bin` on
/// macOS), where a program that this shell finds by its name (in
/// `/opt/homebrew/bin`, in `~/.local/bin`) is not. A name is looked
/// up on `path`, a relative path joins `directory`, and a program that
/// is not found stays as it was. The arguments stay as they are.
pub fn with_the_program_found(
    command: &str,
    path: Option<&std::ffi::OsStr>,
    directory: &std::path::Path,
) -> String {
    let command = command.trim_start();
    let (program, rest) = match command.find(char::is_whitespace) {
        Some(end) => command.split_at(end),
        None => (command, ""),
    };
    let as_written = std::path::Path::new(program);
    // A path from the root stays as written: `is_absolute` would also
    // want a drive on Windows.
    let found = if program.is_empty() || as_written.has_root() {
        None
    } else if program.contains('/') {
        Some(directory.join(as_written))
    } else {
        path.into_iter()
            .flat_map(std::env::split_paths)
            .map(|folder| folder.join(program))
            .find(|candidate| candidate.is_file())
    };
    match found {
        Some(found) => format!("{}{rest}", found.display()),
        None => command.to_string(),
    }
}

/// The `VAPOR_SECRETS_COMMAND` that the daemon job carries after an
/// install. The one of the command that installs, when it sets one; none
/// when it sets an empty one, which takes the command out of the job;
/// and when it sets none, the one that the installed job carries, so an
/// install with no variable (the app at its start) never moves the
/// daemon of a job that exists to another store. After an uninstall
/// there is no job to keep it from, and the uninstall says so.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn secret_command_of_the_job(
    this_command: Option<&str>,
    installed: &[(String, String)],
) -> Option<String> {
    match this_command {
        Some(command) if !command.trim().is_empty() => Some(command.to_string()),
        Some(_) => None,
        None => installed_secret_command(installed).map(str::to_string),
    }
}

/// The secret command that a job with `environment` carries, if any.
pub fn installed_secret_command(environment: &[(String, String)]) -> Option<&str> {
    environment
        .iter()
        .find(|(name, _)| name == constants::env::VAPOR_SECRETS_COMMAND)
        .map(|(_, command)| command.as_str())
        .filter(|command| !command.trim().is_empty())
}

/// Where a daemon with `environment` keeps its sign-ins: the program,
/// by its file name and never its arguments (one can name a secret
/// file), or the store of the OS.
pub fn secret_store_of_the_job(environment: &[(String, String)]) -> String {
    match installed_secret_command(environment) {
        Some(command) => vapor_platform::SecretStore::describe(
            &vapor_platform::CommandSecretStore::with_command(command),
        ),
        None => "the store of the OS".to_string(),
    }
}

/// The line that an install prints when it keeps the secret command of
/// the job because the command that installs sets none.
pub fn kept_secret_command_note(
    this_command: Option<&str>,
    job: &[(String, String)],
) -> Option<String> {
    if this_command.is_some() {
        return None;
    }
    installed_secret_command(job).map(|_| {
        format!(
            "the service keeps its secret store, {}; to give it the store of the OS, run `{}= \
             vapor service install`",
            secret_store_of_the_job(job),
            constants::env::VAPOR_SECRETS_COMMAND
        )
    })
}

/// The line that an uninstall prints when the job carried a secret
/// command: a later install with no variable has none to keep.
fn uninstalled_secret_command_note(job: &[(String, String)]) -> Option<String> {
    installed_secret_command(job).map(|_| {
        format!(
            "the service kept its sign-ins in {}; an install with no {} gives the daemon the \
             store of the OS",
            secret_store_of_the_job(job),
            constants::env::VAPOR_SECRETS_COMMAND
        )
    })
}

/// Registers and starts the supervisor job next to a daemon job that is
/// registered, and reports whether it did. With no daemon job there is
/// nothing to supervise, and a supervisor would only start and exit.
pub fn ensure_supervisor(
    daemon: &dyn ServiceInstaller,
    supervisor: &dyn ServiceInstaller,
) -> Result<bool, ServiceCommandError> {
    if daemon.status()? == ServiceStatus::NotInstalled {
        return Ok(false);
    }
    supervisor.install_and_enable()?;
    // An install promises no start. A supervisor that runs keeps its
    // process.
    supervisor.start_daemon()?;
    Ok(true)
}

/// `bootstrap`, whole: the daemon job when auto-launch is on, a daemon
/// of this build, and the supervisor job next to a registered daemon
/// job, so no install is left without the one process that restarts a
/// crashed daemon. It removes nothing: a key set to false by hand
/// leaves the jobs, and `service status` reports that they disagree.
///
/// An install whose `vapor.json` names no profile and has no problem is
/// not set up: the bootstrap registers nothing, because the first job
/// comes with the first profile (`vapor init`). An empty file is not
/// that: the daemon starts, syncs nothing, and says what is wrong with
/// it. A file that does not parse, or an `autoLaunch` of the wrong type,
/// ends the bootstrap with the reason.
///
/// It takes its turn with [`set_auto_launch`].
pub fn bootstrap_with_supervisor(
    manager: &DaemonLifecycleManager,
    jobs: &Jobs,
    configuration: &vapor_shared::config::VaporConfigLoadResult,
    running_build: &dyn Fn() -> Option<String>,
    now: Instant,
) -> Result<ServiceCommandOutcome, ServiceCommandError> {
    if super::refusal::configuration_problems(configuration).is_empty()
        && vapor_daemon::profiles::resolve_profile_set(configuration).is_unconfigured()
    {
        return Ok(ServiceCommandOutcome::NotSetUp);
    }
    let installer = jobs.daemon.as_ref();
    let change = jobs.change.hold()?;
    let now = now + change.waited();
    let outcome = dispatch(ServiceCommand::Bootstrap, manager, installer, now)?;
    // The supervisor first: if the replacement below reports an error
    // (a daemon slow to exit), the supervisor is there to finish it.
    ensure_supervisor(installer, jobs.supervisor.as_ref())?;
    replace_daemon_of_another_build(manager, installer, running_build().as_deref(), now)?;
    Ok(outcome)
}

/// Whether an install turns lingering on. Left to itself Vapor does it
/// where no desktop session keeps the user's services up, so the
/// daemon would stop at the last logout; `choice` is the user's own
/// answer. A display that an SSH session forwards (`ssh -X`) is no
/// desktop session: it ends with the connection.
#[cfg(any(target_os = "linux", test))]
pub fn linger_wanted(choice: Option<bool>, display: bool, over_ssh: bool) -> bool {
    choice.unwrap_or(!display || over_ssh)
}

/// [`linger_wanted`] for the session of this process: its display and
/// its SSH connection. `vapor doctor` asks with no choice, so it names
/// lingering on the hosts where an install turns it on.
#[cfg(target_os = "linux")]
pub fn linger_wanted_here(choice: Option<bool>) -> bool {
    let display = vapor_platform::NativeIdleNotifier::for_current_host().has_gui_session();
    let over_ssh = std::env::var_os("SSH_CONNECTION").is_some();
    linger_wanted(choice, display, over_ssh)
}

/// What became of lingering during an install.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LingerOutcome {
    On,
    /// Not wanted here; the setting stays as it was.
    Off,
    /// The system refused. Holds what it said.
    Refused(String),
}

/// Turns lingering on when [`linger_wanted`] says so. A refusal is an
/// outcome, not an error: the service is installed and runs, and the
/// caller tells the user what is left to do.
#[cfg(target_os = "linux")]
pub fn apply_linger(choice: Option<bool>) -> LingerOutcome {
    if !linger_wanted_here(choice) {
        return LingerOutcome::Off;
    }
    if vapor_platform::linger_enabled() == Some(true) {
        return LingerOutcome::On;
    }
    match vapor_platform::enable_linger() {
        Ok(()) => LingerOutcome::On,
        Err(error) => LingerOutcome::Refused(error.to_string()),
    }
}

/// What tells one build of a file from the next: an update replaces
/// the binary, and its size or its modification time changes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BinaryStamp(Option<(u64, std::time::SystemTime)>);

impl BinaryStamp {
    pub fn of(path: &std::path::Path) -> Self {
        Self(
            std::fs::metadata(path)
                .ok()
                .and_then(|meta| Some((meta.len(), meta.modified().ok()?))),
        )
    }

    /// Whether the file is now another one. A file that cannot be read
    /// at either moment says nothing, and counts as the same.
    pub fn replaced_by(&self, now: &Self) -> bool {
        matches!((&self.0, &now.0), (Some(before), Some(after)) if before != after)
    }

    /// Whether the file is there now and was not before.
    pub fn came_with(&self, now: &Self) -> bool {
        self.0.is_none() && now.0.is_some()
    }
}

/// The clock of the supervisor loop.
#[derive(Clone, Copy, Debug)]
pub struct SupervisorWatch {
    /// The time between two supervision ticks.
    pub interval: Duration,
    /// How often the loop asks, between two ticks, whether the daemon
    /// still answers.
    pub look: Duration,
    /// How long a daemon that answered before may give no answer
    /// before it is ended: it hangs.
    pub silence_limit: Duration,
    /// How long a daemon that has not answered yet may take. A start
    /// can be slow (a large state database to check, a volume that
    /// wakes up), and a slow start is not a hang.
    pub start_limit: Duration,
    /// How long the loop leaves the daemon to a command that changes the jobs.
    /// One that takes longer hangs, and the daemon needs its supervisor.
    pub change_limit: Duration,
}

impl SupervisorWatch {
    /// The clock of an install, with `interval` between two ticks.
    pub fn every(interval: Duration) -> Self {
        Self {
            interval,
            look: Duration::from_millis(constants::service::SUPERVISOR_WATCH_MILLIS),
            silence_limit: Duration::from_secs(constants::service::UNRESPONSIVE_KILL_SECONDS),
            start_limit: Duration::from_secs(constants::service::UNRESPONSIVE_START_SECONDS),
            change_limit: Duration::from_secs(constants::service::JOBS_CHANGE_HANGS_SECONDS),
        }
    }
}

/// What the supervisor loop looks at, next to the job of the daemon.
pub struct SupervisorLooks<'a> {
    /// Whether an update replaced a program of the supervisor.
    pub updated: &'a dyn Fn() -> bool,
    /// Whether the daemon answers on its socket.
    pub answers: &'a dyn Fn() -> bool,
    /// Held by a command that changes the jobs.
    pub change: &'a JobsLock,
}

/// Runs supervision ticks every `interval` until a shutdown signal
/// arrives, printing an outcome only when it differs from the previous
/// tick so the log stays quiet while the daemon is healthy. Returns
/// the last outcome.
///
/// `updated` says whether an update replaced this binary. The loop
/// then ends: the service manager keeps the job alive, so it starts
/// the new binary, and that one replaces a daemon of the old build.
///
/// `answers` says whether the daemon answers on its socket. Between
/// two ticks the loop asks it twice a second, and an answer that stops
/// runs the next tick at once: the socket closes the moment the daemon
/// exits, so a crash is seen within a second and not at the next tick.
/// A daemon whose job runs and which gives no answer for
/// `UNRESPONSIVE_KILL_SECONDS` is ended; the tick after that counts
/// the exit and starts a new one under the crash-loop guard. While
/// auto-launch is off no new one follows, so the silence is not timed.
///
/// While a command holds `change`, no tick runs: that command ends the daemon
/// and starts it, and a start in between would load the job that it replaces.
pub fn check_loop(
    manager: &DaemonLifecycleManager,
    installer: &dyn ServiceInstaller,
    watch: SupervisorWatch,
    json: bool,
    stop: &std::sync::atomic::AtomicBool,
    looks: &SupervisorLooks<'_>,
) -> Result<Option<DaemonHealthCheckOutcome>, ServiceCommandError> {
    use std::sync::atomic::Ordering;
    let SupervisorLooks {
        updated,
        answers,
        change,
    } = looks;
    let SupervisorWatch {
        interval,
        look: watch,
        silence_limit,
        start_limit,
        change_limit,
    } = watch;
    let mut last: Option<DaemonHealthCheckOutcome> = None;
    let mut silent_since: Option<Instant> = None;
    let mut changing_since: Option<Instant> = None;
    // Whether the daemon that runs now has answered, and how many
    // daemons in a row were ended before they ever did.
    let mut answered = false;
    let mut ended_before_an_answer = 0u32;
    while !stop.load(Ordering::SeqCst) {
        if updated() {
            break;
        }
        let turn = change.try_hold();
        if turn.is_some() {
            changing_since = None;
        } else if changing_since.get_or_insert_with(Instant::now).elapsed() < change_limit {
            // The daemon after the change is another one, with its own time to
            // start.
            silent_since = None;
            answered = false;
            ended_before_an_answer = 0;
            std::thread::sleep(Duration::from_millis(250).min(watch));
            continue;
        }
        let outcome = manager.check_daemon_health_unless_served(Instant::now(), answers)?;
        drop(turn);
        if last.as_ref() != Some(&outcome) {
            let rendered = ServiceCommandOutcome::Health(outcome.clone());
            if json {
                println!("{}", render_json(&rendered));
            } else {
                println!("{}", render_text(&rendered));
            }
            last = Some(outcome.clone());
        }
        if outcome == DaemonHealthCheckOutcome::NotInstalled {
            // Nothing to supervise; looping would only log the same
            // line forever.
            break;
        }
        let answering = outcome == DaemonHealthCheckOutcome::Running && answers();
        if outcome != DaemonHealthCheckOutcome::Running {
            silent_since = None;
            answered = false;
        } else if answering {
            silent_since = None;
            answered = true;
            ended_before_an_answer = 0;
        } else if manager.auto_launch_is_off() {
            // No new daemon would follow an end, so the silence is not
            // timed. With the key on again it is timed from then.
            silent_since = None;
        } else {
            // The job runs and nobody answers. A daemon that answered
            // before hangs, or it stops. One that has not answered yet
            // may still start, so it gets the longer limit; and when
            // the daemon started in its place does not answer either,
            // it is left alone: a daemon whose socket cannot open still
            // syncs, and ending it again and again would stop that too.
            let since = *silent_since.get_or_insert_with(Instant::now);
            let limit = if answered { silence_limit } else { start_limit };
            if since.elapsed() >= limit && (answered || ended_before_an_answer == 0) {
                eprintln!(
                    "vapor: the daemon gave no answer for {} s; ending its process",
                    limit.as_secs()
                );
                if let Err(error) = installer.kill_daemon() {
                    eprintln!("vapor: warning: could not end the daemon: {error}");
                }
                if !answered {
                    ended_before_an_answer += 1;
                }
                silent_since = None;
                answered = false;
                last = None;
                continue;
            }
        }
        let wait = next_wait(&outcome, silent_since.is_some(), interval, watch);
        let deadline = Instant::now() + wait;
        let mut next_look = Instant::now() + watch;
        while Instant::now() < deadline && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(
                Duration::from_millis(250)
                    .min(watch)
                    .min(deadline.saturating_duration_since(Instant::now())),
            );
            if answering && Instant::now() >= next_look {
                next_look = Instant::now() + watch;
                if !answers() {
                    // The daemon went away: look now.
                    break;
                }
            }
        }
    }
    Ok(last)
}

/// The time to the next supervision tick: the interval, the end of a
/// restart backoff when that is sooner, and soon after a restart or
/// while a daemon that should answer does not. A daemon that crashes
/// again moments after its restart is counted then, not one interval
/// later: it stays down for less time, and the crash-loop guard sees
/// every crash all the same.
fn next_wait(
    outcome: &DaemonHealthCheckOutcome,
    silent: bool,
    interval: Duration,
    watch: Duration,
) -> Duration {
    match outcome {
        DaemonHealthCheckOutcome::RestartDeferred(remaining) => interval.min(*remaining + watch),
        DaemonHealthCheckOutcome::RestartedAfterCrash => interval.min(watch * 4),
        _ if silent => interval.min(watch * 4),
        _ => interval,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;
    use vapor_lifecycle::{
        AutoLaunchSettingStore, CrashLoopPolicy, FixedWallClock, InMemoryAutoLaunchSettingStore,
        InMemoryLifecycleStateStore, JsonFileAutoLaunchSettingStore, JsonFileError,
        LifecycleStateStore, PersistedLifecycleState,
    };
    use vapor_platform::{InMemoryServiceInstaller, ServiceDescriptor};

    fn fake_installer() -> Arc<InMemoryServiceInstaller> {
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

    fn durable_manager(
        installer: Arc<InMemoryServiceInstaller>,
        store: Arc<dyn LifecycleStateStore>,
    ) -> DaemonLifecycleManager {
        DaemonLifecycleManager::with_durable_state(
            installer,
            Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true))),
            CrashLoopPolicy::new(
                Duration::from_secs(600),
                Duration::from_secs(2),
                Duration::from_secs(120),
                1,
                3,
            ),
            store,
            Arc::new(FixedWallClock::at(1_000)),
        )
        .expect("durable manager")
    }

    /// The runtime directory of the install that the fake jobs serve:
    /// their definitions name none, so they serve the default one.
    const INSTALL: &str = "/home/ada/.vapor";

    /// Two fake jobs and the service of the install at `directory` over
    /// them, with `autoLaunch` at `key`.
    struct Doors {
        daemon: Arc<InMemoryServiceInstaller>,
        supervisor: Arc<InMemoryServiceInstaller>,
        settings: Arc<dyn AutoLaunchSettingStore>,
        service: Service,
        _runtime: tempfile::TempDir,
    }

    fn owned(job: Arc<dyn ServiceInstaller>, directory: &str) -> Arc<OwnedInstaller> {
        Arc::new(OwnedInstaller::new(
            job,
            "sh.arn.vapor.test",
            PathBuf::from(directory),
            PathBuf::from(INSTALL),
            "launchctl bootout gui/501/sh.arn.vapor.test",
        ))
    }

    fn doors_with(
        key: Option<bool>,
        directory: &str,
        supervisor_job: Option<Arc<dyn ServiceInstaller>>,
    ) -> Doors {
        doors_over(
            Arc::new(InMemoryAutoLaunchSettingStore::seeded(key)),
            directory,
            supervisor_job,
        )
    }

    fn doors_over(
        settings: Arc<dyn AutoLaunchSettingStore>,
        directory: &str,
        supervisor_job: Option<Arc<dyn ServiceInstaller>>,
    ) -> Doors {
        let daemon = fake_installer();
        let supervisor = fake_installer();
        let (runtime, change) = own_lock();
        let jobs = Jobs {
            daemon: owned(daemon.clone(), directory),
            supervisor: owned(
                supervisor_job.unwrap_or_else(|| supervisor.clone()),
                directory,
            ),
            change,
        };
        let manager = DaemonLifecycleManager::with_crash_loop_policy(
            jobs.daemon.clone(),
            settings.clone(),
            CrashLoopPolicy::new(
                Duration::from_secs(600),
                Duration::from_secs(2),
                Duration::from_secs(120),
                1,
                3,
            ),
        );
        Doors {
            daemon,
            supervisor,
            settings,
            service: Service {
                manager,
                jobs: Ok(jobs),
            },
            _runtime: runtime,
        }
    }

    /// The lock of an install that nothing else has. It gives up at once,
    /// so a test never waits.
    fn own_lock() -> (tempfile::TempDir, JobsLock) {
        let runtime = tempfile::TempDir::new().expect("temp");
        let lock = JobsLock::new(runtime.path().join("service.lock")).with_limit(Duration::ZERO);
        (runtime, lock)
    }

    fn doors(key: Option<bool>) -> Doors {
        doors_with(key, INSTALL, None)
    }

    /// A service manager that a command with another `HOME` does not
    /// reach.
    fn unreached(key: Option<bool>) -> (Arc<InMemoryAutoLaunchSettingStore>, Service) {
        let reason = "the service manager was not reached: HOME is /tmp/sandbox, and launchd \
                      reads login jobs only under /home/ada";
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(key));
        let manager =
            DaemonLifecycleManager::new(Arc::new(Unreached(reason.to_string())), settings.clone());
        (
            settings,
            Service {
                manager,
                jobs: Err(reason.to_string()),
            },
        )
    }

    fn refusal(result: Result<AutoLaunchOutcome, ServiceCommandError>) -> String {
        match result {
            Err(ServiceCommandError::Refused(reason)) => reason,
            other => panic!("not refused: {other:?}"),
        }
    }

    #[test]
    fn true_registers_both_jobs_and_then_writes_the_key() {
        let doors = doors(Some(false));
        let outcome = set_auto_launch(
            true,
            AutoLaunchDoor::Key,
            &doors.service,
            &|| None,
            Instant::now(),
        )
        .expect("true");
        assert_eq!(outcome.action, DaemonLifecycleActionResult::Started);
        assert!(outcome.notes.is_empty(), "{:?}", outcome.notes);
        assert_eq!(doors.daemon.operations(), vec!["install", "start"]);
        assert_eq!(doors.supervisor.operations(), vec!["install", "start"]);
        assert_eq!(doors.settings.read().expect("read"), Some(true));
    }

    #[test]
    fn false_removes_the_supervisor_then_the_daemon_job_and_then_writes_the_key() {
        // The removal ends the process of the job (launchd boots it out,
        // systemd stops the unit), so the stop that follows finds no job
        // and reaches no service manager.
        let doors = doors(Some(true));
        let now = Instant::now();
        set_auto_launch(true, AutoLaunchDoor::Service, &doors.service, &|| None, now)
            .expect("true");
        let outcome = set_auto_launch(
            false,
            AutoLaunchDoor::Service,
            &doors.service,
            &|| None,
            now,
        )
        .expect("false");
        assert_eq!(outcome.action, DaemonLifecycleActionResult::Stopped);
        assert_eq!(
            doors.daemon.operations(),
            vec!["install", "start", "uninstall"]
        );
        assert_eq!(
            doors.supervisor.operations(),
            vec!["install", "start", "uninstall"]
        );
        assert_eq!(doors.settings.read().expect("read"), Some(false));
    }

    /// No job of this install, and a daemon that a person started by
    /// hand: `false` reaches no service manager, and the daemon runs on.
    #[test]
    fn false_with_no_job_writes_the_key_and_reaches_no_service_manager() {
        let doors = doors(Some(true));
        let outcome = set_auto_launch(
            false,
            AutoLaunchDoor::Key,
            &doors.service,
            &|| None,
            Instant::now(),
        )
        .expect("false");
        assert_eq!(outcome.action, DaemonLifecycleActionResult::Unchanged);
        assert_eq!(
            outcome.notes,
            vec!["no service of this install was registered".to_string()]
        );
        assert!(doors.daemon.operations().is_empty());
        assert!(doors.supervisor.operations().is_empty());
        assert_eq!(doors.settings.read().expect("read"), Some(false));
    }

    /// A sandbox (another runtime directory, the same account) never
    /// changes the jobs of the real install.
    #[test]
    fn the_jobs_of_another_install_stay_whatever_the_door() {
        let real = doors(Some(true));
        let now = Instant::now();
        set_auto_launch(true, AutoLaunchDoor::Service, &real.service, &|| None, now)
            .expect("the real install");
        let operations = (real.daemon.operations(), real.supervisor.operations());

        // The sandbox runs over the same two jobs.
        let sandbox = |key| {
            let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(key));
            let jobs = Jobs {
                daemon: owned(real.daemon.clone(), "/tmp/sandbox/.vapor"),
                supervisor: owned(real.supervisor.clone(), "/tmp/sandbox/.vapor"),
                change: real.service.jobs.as_ref().expect("jobs").change.clone(),
            };
            let manager = DaemonLifecycleManager::new(jobs.daemon.clone(), settings.clone());
            (
                settings,
                Service {
                    manager,
                    jobs: Ok(jobs),
                },
            )
        };

        // `config set autoLaunch false`: the key of the sandbox, and a
        // line that names the install the jobs serve.
        let (settings, service) = sandbox(Some(true));
        let outcome =
            set_auto_launch(false, AutoLaunchDoor::Key, &service, &|| None, now).expect("false");
        assert_eq!(
            outcome.notes,
            vec![
                "the service on this device belongs to the install at /home/ada/.vapor; it stays"
                    .to_string()
            ]
        );
        assert_eq!(settings.read().expect("read"), Some(false));

        // `service uninstall`, and `true` at every door: refused whole.
        for (wanted, door) in [
            (false, AutoLaunchDoor::Service),
            (true, AutoLaunchDoor::Service),
            (true, AutoLaunchDoor::Key),
        ] {
            let (settings, service) = sandbox(Some(false));
            let reason = refusal(set_auto_launch(wanted, door, &service, &|| None, now));
            assert!(
                reason.contains("belongs to the install at /home/ada/.vapor"),
                "{reason}"
            );
            assert_eq!(settings.read().expect("read"), Some(false));
        }

        assert_eq!(
            (real.daemon.operations(), real.supervisor.operations()),
            operations
        );
        assert_eq!(
            real.daemon.status().expect("status"),
            ServiceStatus::Running
        );
    }

    #[test]
    fn a_service_manager_that_is_not_reached_takes_only_a_false_key() {
        let now = Instant::now();
        let (settings, service) = unreached(Some(true));
        let outcome =
            set_auto_launch(false, AutoLaunchDoor::Key, &service, &|| None, now).expect("false");
        assert_eq!(outcome.action, DaemonLifecycleActionResult::Unchanged);
        assert!(
            outcome.notes[0].contains("was not reached")
                && outcome.notes[0].ends_with("a service that it holds stays"),
            "{:?}",
            outcome.notes
        );
        assert_eq!(settings.read().expect("read"), Some(false));

        for (wanted, door) in [
            (false, AutoLaunchDoor::Service),
            (true, AutoLaunchDoor::Service),
            (true, AutoLaunchDoor::Key),
        ] {
            let (settings, service) = unreached(Some(false));
            let reason = refusal(set_auto_launch(wanted, door, &service, &|| None, now));
            assert!(reason.contains("was not reached"), "{reason}");
            assert_eq!(settings.read().expect("read"), Some(false));
        }
    }

    /// A registration starts the daemon, so while the crash-loop guard
    /// holds a start, `true` registers nothing. Jobs that are registered
    /// already are what the key then says.
    #[test]
    fn true_under_a_crash_loop_delay_registers_nothing() {
        let t0 = Instant::now();
        let doors = doors(Some(false));
        for _ in 0..2 {
            doors
                .service
                .manager
                .register_unexpected_daemon_exit(t0)
                .expect("crash");
        }
        let reason = refusal(set_auto_launch(
            true,
            AutoLaunchDoor::Key,
            &doors.service,
            &|| None,
            t0,
        ));
        assert!(
            reason.starts_with("autoLaunch keeps its value: the daemon crashed moments ago")
                && reason.contains("2 s more"),
            "{reason}"
        );
        assert!(doors.daemon.operations().is_empty());
        assert!(doors.supervisor.operations().is_empty());
        assert_eq!(doors.settings.read().expect("read"), Some(false));

        // The jobs are registered (the key was set to false by hand),
        // and a pause holds the daemon: the key follows the jobs.
        doors.daemon.install_and_enable().expect("install");
        for _ in 0..2 {
            doors
                .service
                .manager
                .register_unexpected_daemon_exit(t0)
                .expect("crash");
        }
        let outcome = set_auto_launch(true, AutoLaunchDoor::Key, &doors.service, &|| None, t0)
            .expect("registered already");
        assert_eq!(
            outcome.action,
            DaemonLifecycleActionResult::RelaunchDeferred(Duration::MAX)
        );
        assert!(
            outcome.notes[0].contains("`vapor service acknowledge`"),
            "{:?}",
            outcome.notes
        );
        assert_eq!(doors.daemon.operations(), vec!["install"]);
        assert_eq!(doors.supervisor.operations(), vec!["install", "start"]);
        assert_eq!(doors.settings.read().expect("read"), Some(true));

        // The supervisor does the start that the pause holds.
        let manager = &doors.service.manager;
        manager.acknowledge_crash_loop_pause(t0).expect("ack");
        assert_eq!(
            manager.check_daemon_health(t0).expect("check"),
            DaemonHealthCheckOutcome::RestartedAfterCrash
        );
    }

    /// A supervisor job that the service manager refuses.
    struct RefusesInstall;

    impl ServiceInstaller for RefusesInstall {
        fn install_and_enable(&self) -> Result<(), ServiceInstallError> {
            Err(ServiceInstallError::Backend(Box::new(
                std::io::Error::other("launchctl bootstrap failed"),
            )))
        }
        fn disable_and_uninstall(&self) -> Result<(), ServiceInstallError> {
            Ok(())
        }
        fn start_daemon(&self) -> Result<(), ServiceInstallError> {
            Ok(())
        }
        fn stop_daemon(&self) -> Result<(), ServiceInstallError> {
            Ok(())
        }
        fn kill_daemon(&self) -> Result<(), ServiceInstallError> {
            Ok(())
        }
        fn status(&self) -> Result<ServiceStatus, ServiceInstallError> {
            Ok(ServiceStatus::NotInstalled)
        }
        fn installed_environment(&self) -> Result<Vec<(String, String)>, ServiceInstallError> {
            Ok(Vec::new())
        }
        fn held_without_definition(&self) -> Result<bool, ServiceInstallError> {
            Ok(false)
        }
    }

    #[test]
    fn a_failed_true_removes_what_it_registered_and_keeps_the_key() {
        let doors = doors_with(Some(false), INSTALL, Some(Arc::new(RefusesInstall)));
        let error = set_auto_launch(
            true,
            AutoLaunchDoor::Key,
            &doors.service,
            &|| None,
            Instant::now(),
        )
        .expect_err("the supervisor job is refused");
        assert!(
            error.to_string().contains("launchctl bootstrap failed"),
            "{error}"
        );
        assert_eq!(
            doors.daemon.operations(),
            vec!["install", "start", "uninstall"]
        );
        assert_eq!(
            doors.daemon.status().expect("status"),
            ServiceStatus::NotInstalled
        );
        assert_eq!(doors.settings.read().expect("read"), Some(false));
    }

    /// A `vapor.json` that takes `permits` writes more, and then cannot
    /// be written: the key keeps `value`.
    struct RefusesWrites {
        value: Option<bool>,
        permits: AtomicUsize,
    }

    impl RefusesWrites {
        fn after(permits: usize, value: Option<bool>) -> Arc<Self> {
            Arc::new(Self {
                value,
                permits: AtomicUsize::new(permits),
            })
        }
    }

    impl AutoLaunchSettingStore for RefusesWrites {
        fn read(&self) -> Result<Option<bool>, vapor_lifecycle::JsonFileError> {
            Ok(self.value)
        }
        fn write(&self, value: bool) -> Result<(), vapor_lifecycle::JsonFileError> {
            let permitted = self
                .permits
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                .is_ok();
            if permitted {
                assert_eq!(Some(value), self.value, "the write changes no key");
                return Ok(());
            }
            Err(vapor_lifecycle::JsonFileError::Parse(
                "expected value at line 1 column 2".to_string(),
            ))
        }
    }

    #[test]
    fn a_true_whose_key_cannot_be_written_removes_what_it_registered() {
        let doors = doors_over(RefusesWrites::after(0, Some(false)), INSTALL, None);
        let error = set_auto_launch(
            true,
            AutoLaunchDoor::Key,
            &doors.service,
            &|| None,
            Instant::now(),
        )
        .expect_err("the key is not written");
        assert!(error.to_string().contains("line 1 column 2"), "{error}");
        for job in [&doors.daemon, &doors.supervisor] {
            assert_eq!(job.status().expect("status"), ServiceStatus::NotInstalled);
        }
        assert_eq!(doors.settings.read().expect("read"), Some(false));
    }

    /// Under a crash-loop delay `true` registers only the supervisor
    /// next to a registered daemon job, and removes it again when the
    /// key cannot follow.
    #[test]
    fn a_true_under_a_crash_loop_delay_whose_key_cannot_be_written_removes_the_supervisor() {
        let t0 = Instant::now();
        let doors = doors_over(RefusesWrites::after(0, Some(false)), INSTALL, None);
        doors.daemon.install_and_enable().expect("install");
        for _ in 0..2 {
            doors
                .service
                .manager
                .register_unexpected_daemon_exit(t0)
                .expect("crash");
        }
        set_auto_launch(true, AutoLaunchDoor::Key, &doors.service, &|| None, t0)
            .expect_err("the key is not written");
        assert_eq!(
            doors.supervisor.operations(),
            vec!["install", "start", "uninstall"]
        );
        assert_eq!(
            doors.supervisor.status().expect("status"),
            ServiceStatus::NotInstalled
        );
        assert_ne!(
            doors.daemon.status().expect("status"),
            ServiceStatus::NotInstalled
        );
    }

    /// What keeps a registered daemon down.
    #[derive(Clone, Copy, Debug)]
    enum Down {
        Stopped,
        Paused,
    }

    /// Both jobs registered, the key on in `settings`, and the daemon
    /// kept down.
    fn a_daemon_kept_down(
        down: Down,
        settings: Arc<dyn AutoLaunchSettingStore>,
        now: Instant,
    ) -> Doors {
        let doors = doors_over(settings, INSTALL, None);
        for job in [&doors.daemon, &doors.supervisor] {
            job.install_and_enable().expect("install");
            job.start_daemon().expect("start");
        }
        let manager = &doors.service.manager;
        manager.check_daemon_health(now).expect("the daemon runs");
        match down {
            Down::Stopped => manager.stop_daemon_for_termination(now).expect("stop"),
            Down::Paused => {
                doors.daemon.end_process_for_testing();
                for _ in 0..3 {
                    manager.register_unexpected_daemon_exit(now).expect("crash");
                }
                assert!(manager.is_in_crash_loop_pause());
            }
        }
        doors
    }

    fn set_false(doors: &Doors, now: Instant) -> Result<AutoLaunchOutcome, ServiceCommandError> {
        set_auto_launch(false, AutoLaunchDoor::Key, &doors.service, &|| None, now)
    }

    #[test]
    fn a_false_whose_key_cannot_be_written_changes_nothing() {
        for down in [Down::Stopped, Down::Paused] {
            let now = Instant::now();
            let doors = a_daemon_kept_down(down, RefusesWrites::after(0, Some(true)), now);
            let before = (
                doors.daemon.operations(),
                doors.supervisor.operations(),
                doors.service.manager.crash_loop_state(now),
            );
            let reason = refusal(set_false(&doors, now));
            assert!(
                reason.contains("autoLaunch keeps its value") && reason.contains("line 1 column 2"),
                "{down:?}: {reason}"
            );
            assert_eq!(
                (
                    doors.daemon.operations(),
                    doors.supervisor.operations(),
                    doors.service.manager.crash_loop_state(now),
                ),
                before,
                "{down:?}"
            );
            assert_eq!(
                doors.daemon.status().expect("status"),
                ServiceStatus::Stopped,
                "{down:?}"
            );
        }
    }

    #[test]
    fn a_false_whose_last_write_fails_leaves_the_jobs_removed_and_the_daemon_down() {
        for down in [Down::Stopped, Down::Paused] {
            let now = Instant::now();
            let doors = a_daemon_kept_down(down, RefusesWrites::after(1, Some(true)), now);
            let before = doors.service.manager.crash_loop_state(now);
            assert_eq!(
                refusal(set_false(&doors, now)),
                "lifecycle error: auto-launch settings failed: auto-launch store parse \
                 error: expected value at line 1 column 2. The jobs of this install are removed, \
                 and autoLaunch is still true: run this command again",
                "{down:?}"
            );
            for job in [&doors.daemon, &doors.supervisor] {
                assert_eq!(
                    job.status().expect("status"),
                    ServiceStatus::NotInstalled,
                    "{down:?}"
                );
            }
            // The next start of the app registers the job again while
            // the key is on, and the guard still has its say then.
            assert_eq!(
                doors.service.manager.crash_loop_state(now),
                before,
                "{down:?}"
            );
        }
    }

    /// With no job there is nothing to hold down: the daemon of a later
    /// `true` starts.
    #[test]
    fn a_false_ends_a_crash_loop_pause() {
        let now = Instant::now();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let doors = a_daemon_kept_down(Down::Paused, settings, now);
        set_false(&doors, now).expect("false");
        let state = doors.service.manager.crash_loop_state(now);
        assert!(!state.paused, "{state:?}");
        assert_eq!(state.consecutive_crashes, 0);
    }

    #[test]
    fn a_false_that_cannot_clear_the_crash_history_says_what_is_done() {
        struct RefusesSaves;
        impl LifecycleStateStore for RefusesSaves {
            fn load(&self) -> Result<Option<PersistedLifecycleState>, JsonFileError> {
                Ok(None)
            }
            fn save(&self, _: &PersistedLifecycleState) -> Result<(), JsonFileError> {
                Err(JsonFileError::Parse("no room".to_string()))
            }
        }
        let mut doors = doors(Some(true));
        doors.daemon.install_other_definition_for_testing(vec![
            ("VAPOR_DIR".to_string(), INSTALL.to_string()),
            (
                "VAPOR_SECRETS_COMMAND".to_string(),
                "/opt/tools/pass-vapor".to_string(),
            ),
        ]);
        doors.service.manager = durable_manager(doors.daemon.clone(), Arc::new(RefusesSaves));
        let reason = refusal(set_false(&doors, Instant::now()));
        // The next run finds no job, so this error is the one place for
        // the note about the sign-ins.
        assert!(
            reason.contains("no room")
                && reason.contains("autoLaunch is false and the jobs of this install are removed")
                && reason.contains("external command `pass-vapor`"),
            "{reason}"
        );
        assert!(!doors.service.manager.auto_launch_enabled().expect("key"));
    }

    /// The next registration has no job to take the secret command
    /// from, so a removal says where the sign-ins were, also when the
    /// command fails after it.
    #[test]
    fn a_false_says_where_the_removed_job_kept_its_sign_ins() {
        let now = Instant::now();
        for (settings, done) in [
            (
                Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)))
                    as Arc<dyn AutoLaunchSettingStore>,
                true,
            ),
            (RefusesWrites::after(1, Some(true)), false),
        ] {
            let doors = doors_over(settings, INSTALL, None);
            doors.daemon.install_other_definition_for_testing(vec![
                ("VAPOR_DIR".to_string(), INSTALL.to_string()),
                (
                    "VAPOR_SECRETS_COMMAND".to_string(),
                    "/opt/tools/pass-vapor".to_string(),
                ),
            ]);
            let outcome = set_false(&doors, now);
            let words = match outcome {
                Ok(outcome) if done => outcome.notes.join("; "),
                outcome => refusal(outcome),
            };
            assert!(
                words.contains("kept its sign-ins in external command `pass-vapor`"),
                "{words}"
            );
        }
    }

    #[test]
    fn a_false_that_cannot_remove_the_daemon_job_puts_its_supervisor_back() {
        let now = Instant::now();
        let doors = doors(Some(true));
        for job in [&doors.daemon, &doors.supervisor] {
            job.install_and_enable().expect("install");
            job.start_daemon().expect("start");
        }
        doors.daemon.refuse_uninstall_for_testing();
        let process = doors.daemon.process_for_testing();
        let error = set_false(&doors, now).expect_err("the job stays");
        assert!(
            error.to_string().contains("refused the uninstall")
                && !error.to_string().contains("are removed"),
            "{error}"
        );
        assert_eq!(doors.daemon.process_for_testing(), process);
        assert_eq!(
            doors.supervisor.status().expect("status"),
            ServiceStatus::Running
        );
        assert_eq!(doors.settings.read().expect("read"), Some(true));
    }

    #[test]
    fn the_key_agrees_with_both_jobs_or_with_neither() {
        let (this, nobody) = (JobOwner::ThisInstall, JobOwner::Nobody);
        let other = JobOwner::OtherInstall(PathBuf::from(INSTALL));
        assert!(auto_launch_agrees(true, &this, &this));
        assert!(!auto_launch_agrees(true, &this, &nobody));
        assert!(!auto_launch_agrees(true, &other, &other));
        assert!(auto_launch_agrees(false, &nobody, &nobody));
        assert!(auto_launch_agrees(false, &other, &other));
        assert!(!auto_launch_agrees(false, &nobody, &this));

        // A status of a sandbox over the jobs of the real install.
        let doors = doors_with(Some(true), "/tmp/sandbox/.vapor", None);
        doors.daemon.install_and_enable().expect("install");
        let Ok(jobs) = &doors.service.jobs else {
            unreachable!()
        };
        let ServiceCommandOutcome::Status(mut report) = dispatch(
            ServiceCommand::Status,
            &doors.service.manager,
            jobs.daemon.as_ref(),
            Instant::now(),
        )
        .expect("status") else {
            panic!("a status");
        };
        complete_status(&mut report, jobs).expect("complete");
        assert_eq!(report.status, ServiceStatus::NotInstalled);
        assert_eq!(report.auto_launch_agrees, Some(false));
        assert!(
            report
                .note
                .as_deref()
                .is_some_and(|note| note.contains("the install at /home/ada/.vapor")),
            "{:?}",
            report.note
        );
    }

    #[test]
    fn bootstrap_respects_disabled_auto_launch() {
        let installer = fake_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(false)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);

        let outcome = dispatch(
            ServiceCommand::Bootstrap,
            &manager,
            installer.as_ref(),
            Instant::now(),
        )
        .expect("bootstrap");

        assert_eq!(
            outcome,
            ServiceCommandOutcome::Action(DaemonLifecycleActionResult::Unchanged)
        );
        assert!(installer.operations().is_empty());
    }

    #[test]
    fn bootstrap_installs_and_starts_when_auto_launch_enabled() {
        let installer = fake_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);

        let outcome = dispatch(
            ServiceCommand::Bootstrap,
            &manager,
            installer.as_ref(),
            Instant::now(),
        )
        .expect("bootstrap");

        assert_eq!(
            outcome,
            ServiceCommandOutcome::Action(DaemonLifecycleActionResult::Started)
        );
        assert_eq!(installer.operations(), vec!["install", "start"]);
    }

    #[test]
    fn a_running_daemon_of_another_build_is_replaced_and_the_same_build_is_left_alone() {
        let installer = fake_installer();
        installer.set_status_for_testing(ServiceStatus::Running);
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        let now = Instant::now();

        // The same build, and a daemon that gave no answer: nothing.
        assert!(
            !replace_daemon_of_another_build(
                &manager,
                installer.as_ref(),
                Some(&this_build()),
                now
            )
            .expect("same build")
        );
        assert!(
            !replace_daemon_of_another_build(&manager, installer.as_ref(), None, now)
                .expect("no answer")
        );
        assert!(installer.operations().is_empty());

        // The build of before an update: stop, then start.
        assert!(
            replace_daemon_of_another_build(
                &manager,
                installer.as_ref(),
                Some("vapord/0.0.1-older"),
                now
            )
            .expect("another build")
        );
        assert_eq!(installer.operations(), vec!["stop", "start"]);
    }

    /// The daemon of the job answers while its process is there.
    fn job_runs(installer: &InMemoryServiceInstaller) -> bool {
        matches!(installer.status(), Ok(ServiceStatus::Running))
    }

    #[test]
    fn the_check_loop_restarts_a_crashed_daemon_and_stops_on_signal() {
        let installer = fake_installer();
        installer.set_status_for_testing(ServiceStatus::Running);
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        // One healthy tick establishes "should be running"; then the
        // daemon dies between ticks and the loop brings it back.
        dispatch(
            ServiceCommand::Check,
            &manager,
            installer.as_ref(),
            Instant::now(),
        )
        .expect("first check");
        installer.set_status_for_testing(ServiceStatus::Stopped);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let watched = installer.clone();
        // Stops the loop when it has restarted the daemon. The deadline
        // only ends a run in which the restart never comes.
        let stopper = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(10);
            while !watched.operations().contains(&"start") && Instant::now() < until {
                std::thread::yield_now();
            }
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let last = check_loop(
            &manager,
            installer.as_ref(),
            SupervisorWatch::every(Duration::from_millis(20)),
            false,
            &stop,
            &SupervisorLooks {
                updated: &|| false,
                answers: &|| job_runs(&installer),
                change: &own_lock().1,
            },
        )
        .expect("loop");
        stopper.join().expect("stopper");
        assert!(
            installer.operations().contains(&"start"),
            "the loop must restart the crashed daemon: {:?}",
            installer.operations()
        );
        assert!(
            matches!(
                last,
                Some(DaemonHealthCheckOutcome::RestartedAfterCrash)
                    | Some(DaemonHealthCheckOutcome::Running)
            ),
            "{last:?}"
        );
    }

    /// A daemon that a person started in a terminal has the lock of the
    /// runtime directory. The job would end at once, again and again.
    #[test]
    fn the_check_loop_starts_the_job_only_when_a_daemon_by_hand_is_gone() {
        let installer = fake_installer();
        installer.set_status_for_testing(ServiceStatus::Running);
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        let now = Instant::now();
        dispatch(ServiceCommand::Check, &manager, installer.as_ref(), now).expect("it ran");
        installer.set_status_for_testing(ServiceStatus::Stopped);

        let started = || installer.operations().contains(&"start");
        let ticks = std::cell::Cell::new(0);
        let by_hand = std::cell::Cell::new(true);
        let until = Instant::now() + Duration::from_secs(10);
        check_loop(
            &manager,
            installer.as_ref(),
            SupervisorWatch {
                look: Duration::from_millis(1),
                ..SupervisorWatch::every(Duration::from_millis(1))
            },
            false,
            &std::sync::atomic::AtomicBool::new(false),
            &SupervisorLooks {
                updated: &|| {
                    ticks.set(ticks.get() + 1);
                    if ticks.get() == 10 {
                        assert!(!started(), "the job had no chance");
                        assert_eq!(manager.crash_loop_state(now).consecutive_crashes, 0);
                        by_hand.set(false);
                    }
                    started() || Instant::now() >= until
                },
                answers: &|| by_hand.get(),
                change: &own_lock().1,
            },
        )
        .expect("loop");
        assert!(ticks.get() > 10 && started(), "after {} ticks", ticks.get());
    }

    /// Runs the loop on its own thread until `done` says so (or ten
    /// seconds pass, which only ends a run that never gets there).
    fn run_loop_until(
        installer: &Arc<InMemoryServiceInstaller>,
        settings: Arc<InMemoryAutoLaunchSettingStore>,
        watch: SupervisorWatch,
        answers: impl Fn() -> bool + Sync,
        done: impl Fn(&InMemoryServiceInstaller) -> bool + Send + 'static,
    ) {
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        manager
            .start_daemon_if_allowed(Instant::now())
            .expect("the daemon is meant to run");
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (flag, watched) = (stop.clone(), installer.clone());
        let stopper = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(10);
            while !done(&watched) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(2));
            }
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        check_loop(
            &manager,
            installer.as_ref(),
            watch,
            false,
            &stop,
            &SupervisorLooks {
                updated: &|| false,
                answers: &answers,
                change: &own_lock().1,
            },
        )
        .expect("loop");
        stopper.join().expect("stopper");
    }

    #[test]
    fn the_check_loop_sees_an_exit_between_two_ticks_and_starts_the_daemon_again() {
        let installer = fake_installer();
        installer.install_and_enable().expect("install");
        // A minute between two ticks: only the watch of the socket can
        // see the exit in the time this test runs.
        let watch = SupervisorWatch {
            interval: Duration::from_secs(60),
            look: Duration::from_millis(5),
            silence_limit: Duration::from_secs(60),
            start_limit: Duration::from_secs(60),
            change_limit: Duration::from_secs(60),
        };
        let crashed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (crash, daemon) = (crashed.clone(), installer.clone());
        let crasher = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            daemon.set_status_for_testing(ServiceStatus::Stopped);
            crash.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let started = |installer: &InMemoryServiceInstaller| {
            installer
                .operations()
                .iter()
                .filter(|op| **op == "start")
                .count()
                >= 2
        };
        run_loop_until(
            &installer,
            Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true))),
            watch,
            || !crashed.load(std::sync::atomic::Ordering::SeqCst),
            started,
        );
        crasher.join().expect("crasher");
        assert!(
            started(&installer),
            "the daemon is started again within the tick it crashed in: {:?}",
            installer.operations()
        );
    }

    #[test]
    fn the_check_loop_ends_a_daemon_that_answered_and_then_stops_answering() {
        let installer = fake_installer();
        installer.install_and_enable().expect("install");
        // A long limit for a start: only the limit for a daemon that
        // answered before can end this one in the time of the test.
        let watch = SupervisorWatch {
            interval: Duration::from_millis(20),
            look: Duration::from_millis(5),
            silence_limit: Duration::from_millis(60),
            start_limit: Duration::from_secs(600),
            change_limit: Duration::from_secs(60),
        };
        let replaced = |installer: &InMemoryServiceInstaller| {
            let operations = installer.operations();
            let killed = operations.iter().position(|op| *op == "kill");
            killed.is_some_and(|at| operations[at..].contains(&"start"))
        };
        let looks = std::sync::atomic::AtomicUsize::new(0);
        let answers_at_first = move || looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 3;
        run_loop_until(
            &installer,
            Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true))),
            watch,
            answers_at_first,
            replaced,
        );
        assert!(
            replaced(&installer),
            "a daemon that hangs is ended and a new one started: {:?}",
            installer.operations()
        );
    }

    /// The first start after an update can carry a large state database over,
    /// and the daemon answers on its socket after that. The process runs the
    /// whole time, so nothing ends it and nothing counts a crash.
    #[test]
    fn the_check_loop_leaves_a_daemon_alone_that_is_long_in_its_start() {
        let installer = fake_installer();
        installer.install_and_enable().expect("install");
        let watch = SupervisorWatch {
            interval: Duration::from_millis(5),
            look: Duration::from_millis(1),
            silence_limit: Duration::from_millis(1),
            start_limit: Duration::from_secs(600),
            change_limit: Duration::from_secs(60),
        };
        let looks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (asked, seen) = (looks.clone(), looks.clone());
        run_loop_until(
            &installer,
            Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true))),
            watch,
            move || asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 20,
            move |_| seen.load(std::sync::atomic::Ordering::SeqCst) >= 25,
        );
        assert!(looks.load(std::sync::atomic::Ordering::SeqCst) >= 25);
        let operations = installer.operations();
        assert!(!operations.contains(&"kill"), "{operations:?}");
        let starts = operations.iter().filter(|op| **op == "start").count();
        assert_eq!(starts, 1, "{operations:?}");
    }

    #[test]
    fn a_start_whose_daemon_gives_no_answer_ends_with_an_error() {
        use DaemonLifecycleActionResult::{Started, Stopped, Unchanged};
        let silent = |wait: Duration| {
            assert_eq!(wait, START_ANSWER_WAIT);
            false
        };
        for command in [ServiceCommand::Start, ServiceCommand::Restart] {
            // `Unchanged`: the job ran already, and a daemon that hangs
            // keeps it.
            for result in [Started, Unchanged] {
                let error = confirm_started(command, &result, &silent)
                    .expect_err("a daemon that gives no answer did not start");
                assert!(error.contains("gives no answer"), "{error}");
                assert!(error.contains("vapor service restart"), "{error}");
                assert_eq!(confirm_started(command, &result, &|_| true), Ok(()));
            }
        }
        // Nothing was started: nobody is asked, and nothing is wrong.
        let never_asked = |_: Duration| -> bool { panic!("no daemon to wait for") };
        assert_eq!(
            confirm_started(ServiceCommand::Stop, &Stopped, &never_asked),
            Ok(())
        );
        assert_eq!(
            confirm_started(
                ServiceCommand::Start,
                &DaemonLifecycleActionResult::RelaunchDeferred(Duration::from_secs(2)),
                &never_asked
            ),
            Ok(())
        );
    }

    #[test]
    fn a_daemon_that_never_answers_is_ended_one_time_and_then_left_alone() {
        let installer = fake_installer();
        installer.install_and_enable().expect("install");
        let watch = SupervisorWatch {
            interval: Duration::from_millis(10),
            look: Duration::from_millis(2),
            silence_limit: Duration::from_millis(20),
            start_limit: Duration::from_millis(40),
            change_limit: Duration::from_secs(60),
        };
        // The loop runs for many start limits after the first kill:
        // long enough to end the second daemon too, if it did that.
        let looks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = looks.clone();
        let never = move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            false
        };
        let (seen, at_the_kill) = (
            looks.clone(),
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        );
        let long_after_the_kill = move |installer: &InMemoryServiceInstaller| {
            if !installer.operations().contains(&"kill") {
                return false;
            }
            let now = seen.load(std::sync::atomic::Ordering::SeqCst);
            let _ = at_the_kill.compare_exchange(
                0,
                now.max(1),
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            );
            now >= at_the_kill.load(std::sync::atomic::Ordering::SeqCst) + 60
        };
        run_loop_until(
            &installer,
            Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true))),
            watch,
            never,
            long_after_the_kill,
        );
        let kills = installer
            .operations()
            .iter()
            .filter(|operation| **operation == "kill")
            .count();
        assert_eq!(
            kills,
            1,
            "a slow start gets one new try, not a kill at every limit: {:?}",
            installer.operations()
        );
    }

    /// The end of a silent daemon is there for the new one that follows,
    /// and a daemon whose socket cannot open still syncs. The silence
    /// is timed from when the key is on again, not from before.
    #[test]
    fn a_daemon_that_never_answers_is_left_alone_while_auto_launch_is_off() {
        let installer = fake_installer();
        installer.install_and_enable().expect("install");
        let limit = Duration::from_millis(200);
        let watch = SupervisorWatch {
            interval: Duration::from_millis(5),
            look: Duration::from_millis(1),
            silence_limit: limit,
            start_limit: limit,
            change_limit: Duration::from_secs(60),
        };
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(false)));
        let looks = Arc::new(AtomicUsize::new(0));
        let counted = looks.clone();
        let never = move || {
            counted.fetch_add(1, Ordering::SeqCst);
            false
        };
        // When the key came on, whether a kill came before it, and when
        // the kill was seen.
        let marks = Arc::new(std::sync::Mutex::new((None, false, None)));
        let (key, seen, noted, started) = (
            settings.clone(),
            looks.clone(),
            marks.clone(),
            Instant::now(),
        );
        let ended_after_the_key_came_on = move |installer: &InMemoryServiceInstaller| {
            let killed = installer.operations().contains(&"kill");
            let mut marks = noted.lock().expect("marks");
            match marks.0 {
                None if seen.load(Ordering::SeqCst) >= 60 && started.elapsed() > limit * 2 => {
                    // The time is taken first: the loop can time the
                    // silence only after the write.
                    marks.0 = Some(Instant::now());
                    marks.1 = killed;
                    key.write(true).expect("key");
                    false
                }
                Some(_) if killed => {
                    marks.2.get_or_insert_with(Instant::now);
                    true
                }
                _ => false,
            }
        };
        run_loop_until(
            &installer,
            settings,
            watch,
            never,
            ended_after_the_key_came_on,
        );
        let (on, killed_while_off, killed) = *marks.lock().expect("marks");
        let (on, killed) = (
            on.expect("the key came on"),
            killed.expect("a kill with the key on"),
        );
        assert!(!killed_while_off, "{:?}", installer.operations());
        assert!(
            killed - on >= limit,
            "ended {:?} after the key came on",
            killed - on
        );
    }

    /// A command that changes the jobs ends the daemon and starts it. A start
    /// of the supervisor in between loads the job that the command replaces.
    #[test]
    fn the_check_loop_starts_nothing_while_a_command_changes_the_jobs() {
        for (change_limit, starts) in [(Duration::from_secs(60), false), (Duration::ZERO, true)] {
            let installer = fake_installer();
            installer.set_status_for_testing(ServiceStatus::Running);
            let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
            let manager = DaemonLifecycleManager::new(installer.clone(), settings);
            let now = Instant::now();
            dispatch(ServiceCommand::Check, &manager, installer.as_ref(), now).expect("it ran");
            installer.set_status_for_testing(ServiceStatus::Stopped);

            let (_runtime, change) = own_lock();
            let _command = change.hold().expect("a command changes the jobs");
            let looks = std::sync::atomic::AtomicUsize::new(0);
            check_loop(
                &manager,
                installer.as_ref(),
                SupervisorWatch {
                    look: Duration::from_millis(1),
                    change_limit,
                    ..SupervisorWatch::every(Duration::from_millis(1))
                },
                false,
                &std::sync::atomic::AtomicBool::new(false),
                &SupervisorLooks {
                    updated: &|| looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 5,
                    answers: &|| job_runs(&installer),
                    change: &change,
                },
            )
            .expect("loop");
            assert_eq!(
                installer.operations().contains(&"start"),
                starts,
                "a command that takes longer than {change_limit:?} hangs"
            );
        }
    }

    /// A daemon job that is started only by who has the turn.
    struct StartsInTurn {
        inner: Arc<InMemoryServiceInstaller>,
        change: JobsLock,
    }

    impl ServiceInstaller for StartsInTurn {
        fn install_and_enable(&self) -> Result<(), ServiceInstallError> {
            self.inner.install_and_enable()
        }
        fn disable_and_uninstall(&self) -> Result<(), ServiceInstallError> {
            self.inner.disable_and_uninstall()
        }
        fn start_daemon(&self) -> Result<(), ServiceInstallError> {
            assert!(self.change.try_hold().is_none(), "a start with no turn");
            self.inner.start_daemon()
        }
        fn stop_daemon(&self) -> Result<(), ServiceInstallError> {
            self.inner.stop_daemon()
        }
        fn kill_daemon(&self) -> Result<(), ServiceInstallError> {
            self.inner.kill_daemon()
        }
        fn status(&self) -> Result<ServiceStatus, ServiceInstallError> {
            self.inner.status()
        }
        fn installed_environment(&self) -> Result<Vec<(String, String)>, ServiceInstallError> {
            self.inner.installed_environment()
        }
        fn held_without_definition(&self) -> Result<bool, ServiceInstallError> {
            self.inner.held_without_definition()
        }
    }

    /// The tick of the supervisor, its start, and the commands of a person.
    /// An install that works at that moment would take the job that they load
    /// for the one that it replaces.
    #[test]
    fn each_start_of_the_daemon_has_its_turn() {
        let daemon = fake_installer();
        daemon.set_status_for_testing(ServiceStatus::Running);
        let (_runtime, change) = own_lock();
        let in_turn = Arc::new(StartsInTurn {
            inner: daemon.clone(),
            change: change.clone(),
        });
        let jobs = Jobs {
            daemon: owned(in_turn, INSTALL),
            supervisor: owned(fake_installer(), INSTALL),
            change: change.clone(),
        };
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(jobs.daemon.clone(), settings);
        let go_on = std::sync::atomic::AtomicBool::new(false);
        let starts = || {
            daemon
                .operations()
                .iter()
                .filter(|op| **op == "start")
                .count()
        };
        let now = Instant::now();

        let older = || {
            assert!(change.try_hold().is_none(), "asked with no turn");
            Some("vapord/0.0.0-older".to_string())
        };
        let replace =
            |limit| replace_an_older_daemon_in_turn(&manager, &jobs, &older, limit, &go_on);
        assert!(replace(Duration::from_secs(60)).expect("replace"));
        assert_eq!(starts(), 1);
        for (command, status, at) in [
            (ServiceCommand::Start, ServiceStatus::Stopped, 2),
            (ServiceCommand::Restart, ServiceStatus::Running, 3),
        ] {
            daemon.set_status_for_testing(status);
            dispatch_in_turn(command, &manager, &jobs, now).expect("a start");
            assert_eq!(starts(), at, "{command:?}");
        }
        // The crash-loop guard can hold the start for a moment. The deadline
        // only ends a run in which it never comes.
        daemon.set_status_for_testing(ServiceStatus::Stopped);
        let until = Instant::now() + Duration::from_secs(10);
        check_loop(
            &manager,
            jobs.daemon.as_ref(),
            SupervisorWatch::every(Duration::from_millis(1)),
            false,
            &go_on,
            &SupervisorLooks {
                updated: &|| starts() == 4 || Instant::now() >= until,
                answers: &|| job_runs(&daemon),
                change: &change,
            },
        )
        .expect("loop");
        assert_eq!(starts(), 4, "the tick");

        // A command that works: the ones of a person say so, and a stop needs
        // no turn. The supervisor goes on when that command hangs.
        let _works = change.hold().expect("a command works");
        for command in [
            ServiceCommand::Start,
            ServiceCommand::Restart,
            ServiceCommand::Check,
        ] {
            let refused = dispatch_in_turn(command, &manager, &jobs, now).expect_err("busy");
            assert!(refused.to_string().contains("another command"), "{refused}");
        }
        dispatch_in_turn(ServiceCommand::Status, &manager, &jobs, now).expect("status");
        dispatch_in_turn(ServiceCommand::Stop, &manager, &jobs, now).expect("stop");
        assert_eq!(starts(), 4);
        daemon.set_status_for_testing(ServiceStatus::Running);
        assert!(replace(Duration::ZERO).expect("it goes on"));
        assert_eq!(starts(), 5);
    }

    /// The daemon answered, and a command replaced it. The next one is slow to
    /// start, as with a large state database, and has the time of a start.
    #[test]
    fn the_check_loop_gives_the_daemon_after_a_change_the_time_of_a_start() {
        let installer = fake_installer();
        installer.set_status_for_testing(ServiceStatus::Running);
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        let (_runtime, change) = own_lock();
        let command = std::cell::RefCell::new(None);
        let looks = std::cell::Cell::new(0);
        check_loop(
            &manager,
            installer.as_ref(),
            SupervisorWatch {
                look: Duration::from_millis(1),
                silence_limit: Duration::from_millis(1),
                ..SupervisorWatch::every(Duration::from_millis(1))
            },
            false,
            &std::sync::atomic::AtomicBool::new(false),
            &SupervisorLooks {
                updated: &|| {
                    looks.set(looks.get() + 1);
                    match looks.get() {
                        3 => *command.borrow_mut() = Some(change.hold().expect("a command")),
                        6 => drop(command.borrow_mut().take()),
                        _ => {}
                    }
                    looks.get() > 40
                },
                answers: &|| looks.get() < 3,
                change: &change,
            },
        )
        .expect("loop");
        assert!(
            !installer.operations().contains(&"kill"),
            "it had no time to start"
        );
    }

    #[test]
    fn the_check_loop_ends_when_nothing_is_installed() {
        let installer = fake_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        let stop = std::sync::atomic::AtomicBool::new(false);
        let last = check_loop(
            &manager,
            installer.as_ref(),
            SupervisorWatch::every(Duration::from_secs(60)),
            false,
            &stop,
            &SupervisorLooks {
                updated: &|| false,
                answers: &|| true,
                change: &own_lock().1,
            },
        )
        .expect("loop");
        assert_eq!(last, Some(DaemonHealthCheckOutcome::NotInstalled));
    }

    #[test]
    fn the_check_loop_ends_when_an_update_replaced_the_binary() {
        let installer = fake_installer();
        installer.set_status_for_testing(ServiceStatus::Running);
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        let stop = std::sync::atomic::AtomicBool::new(false);
        // The first tick runs, the second look finds another binary.
        let looks = std::sync::atomic::AtomicUsize::new(0);
        let last = check_loop(
            &manager,
            installer.as_ref(),
            SupervisorWatch::every(Duration::from_millis(1)),
            false,
            &stop,
            &SupervisorLooks {
                updated: &|| looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 1,
                answers: &|| true,
                change: &own_lock().1,
            },
        )
        .expect("loop");
        assert_eq!(last, Some(DaemonHealthCheckOutcome::Running));
        assert_eq!(looks.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn a_binary_stamp_changes_when_the_file_is_replaced_and_not_when_it_is_gone() {
        let temp = tempfile::TempDir::new().expect("temp");
        let binary = temp.path().join("vapor");
        std::fs::write(&binary, b"one").expect("write");
        let before = BinaryStamp::of(&binary);
        assert!(!before.replaced_by(&BinaryStamp::of(&binary)));

        std::fs::write(&binary, b"another build").expect("write");
        assert!(before.replaced_by(&BinaryStamp::of(&binary)));

        std::fs::remove_file(&binary).expect("remove");
        assert!(
            !before.replaced_by(&BinaryStamp::of(&binary)),
            "a file that is gone is not a new build to hand over to"
        );
    }

    #[test]
    fn lingering_is_the_default_only_where_no_desktop_keeps_a_session() {
        assert!(linger_wanted(None, false, true), "a server: on by default");
        assert!(
            linger_wanted(None, false, false),
            "a console with no display"
        );
        assert!(!linger_wanted(None, true, false), "a desktop: not needed");
        assert!(
            linger_wanted(None, true, true),
            "a display forwarded over SSH ends with the connection"
        );
        assert!(
            !linger_wanted(Some(false), false, true),
            "the user said off"
        );
        assert!(linger_wanted(Some(true), true, false), "the user said on");
    }

    #[test]
    fn an_install_registers_the_supervisor_and_replaces_a_daemon_of_another_build() {
        let doors = doors(None);
        set_auto_launch(
            true,
            AutoLaunchDoor::Service,
            &doors.service,
            &|| Some("vapord/0.0.0-older".to_string()),
            Instant::now(),
        )
        .expect("install");
        assert_eq!(
            doors.daemon.operations(),
            vec!["install", "start", "stop", "start"]
        );
        assert_eq!(doors.supervisor.operations(), vec!["install", "start"]);
    }

    /// An app that starts and a command in a terminal can register the same
    /// jobs at one moment. The second one takes its turn, and has nothing
    /// left to do: it asks which build runs only then.
    #[test]
    fn two_installs_at_one_time_take_turns_and_the_second_finds_the_work_done() {
        let doors = doors(None);
        let jobs = doors.service.jobs.as_ref().expect("jobs");
        let first = jobs.change.hold().expect("the first");
        let load = configuration(r#"{"localRoot":"/tmp/a","cloudRoot":"/tmp/b"}"#).1;
        let install = |running: Option<&'static str>| {
            let running = || {
                // Asked before the turn of this command, the answer could be
                // the daemon that the other one replaces.
                assert!(jobs.change.hold().is_err(), "asked with no lock");
                running.map(str::to_string)
            };
            let door = AutoLaunchDoor::Service;
            set_auto_launch(true, door, &doors.service, &running, Instant::now()).map(drop)
        };
        let uninstall = || {
            let door = AutoLaunchDoor::Service;
            set_auto_launch(false, door, &doors.service, &|| None, Instant::now()).map(drop)
        };
        let bootstrap = || {
            let manager = &doors.service.manager;
            bootstrap_with_supervisor(manager, jobs, &load, &|| None, Instant::now()).map(drop)
        };
        for refused in [install(None), uninstall(), bootstrap()] {
            let error = refused.expect_err("two at one time");
            assert!(error.to_string().contains("another command"), "{error}");
        }
        assert!(doors.daemon.operations().is_empty());
        assert!(doors.supervisor.operations().is_empty());
        drop(first);

        install(None).expect("the first");
        let done = (doors.daemon.operations(), doors.supervisor.operations());
        let this_build: &'static str = this_build().leak();
        install(Some(this_build)).expect("the second");
        let after = (doors.daemon.operations(), doors.supervisor.operations());
        assert!(
            !after.0[done.0.len()..].contains(&"stop")
                && !after.1[done.1.len()..].contains(&"stop"),
            "the second one stopped what the first one started: {after:?}"
        );
    }

    /// Auto-launch off with the daemon job still registered: the user
    /// set `autoLaunch` to false by hand, so the job stayed. A
    /// bootstrap installs and starts no daemon, and the job keeps its
    /// supervisor, which restarts it once the key is on again.
    #[test]
    fn with_auto_launch_off_a_bootstrap_starts_no_daemon_and_supervises_a_registered_job() {
        let installer = fake_installer();
        installer.set_status_for_testing(ServiceStatus::Stopped);
        let supervisor = fake_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(false)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        let (_runtime, change) = own_lock();
        let jobs = Jobs {
            daemon: owned(installer.clone(), INSTALL),
            supervisor: owned(supervisor.clone(), INSTALL),
            change,
        };
        let outcome = bootstrap_with_supervisor(
            &manager,
            &jobs,
            &configuration(r#"{"localRoot":"/tmp/a","cloudRoot":"/tmp/b"}"#).1,
            &|| None,
            Instant::now(),
        )
        .expect("bootstrap");
        assert_eq!(
            outcome,
            ServiceCommandOutcome::Action(DaemonLifecycleActionResult::Unchanged)
        );
        assert!(
            installer.operations().is_empty(),
            "{:?}",
            installer.operations()
        );
        assert_eq!(installer.status().expect("status"), ServiceStatus::Stopped);
        assert_eq!(supervisor.operations(), vec!["install", "start"]);
        assert_eq!(supervisor.status().expect("status"), ServiceStatus::Running);
    }

    /// `vapor.json` with `text` in it (none for `None`), as a load reads
    /// it. The directory holds the file for as long as the caller keeps it.
    fn configuration(
        text: impl Into<Option<&'static str>>,
    ) -> (
        tempfile::TempDir,
        vapor_shared::config::VaporConfigLoadResult,
    ) {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        if let Some(text) = text.into() {
            std::fs::write(&path, text).expect("write");
        }
        let load = vapor_shared::config::load_from(&path);
        (temp, load)
    }

    /// The first job comes with the first profile. A bootstrap on an
    /// install that names none registers nothing and says so; a file
    /// that cannot be read (an empty one too), or one whose every
    /// profile is off, is not such an install.
    #[test]
    fn a_bootstrap_registers_nothing_on_an_install_with_no_profile() {
        let bootstrap = |text: Option<&'static str>| {
            let installer = fake_installer();
            let supervisor = fake_installer();
            let manager = DaemonLifecycleManager::new(
                installer.clone(),
                Arc::new(InMemoryAutoLaunchSettingStore::new()),
            );
            let (_runtime, change) = own_lock();
            let jobs = Jobs {
                daemon: owned(installer.clone(), INSTALL),
                supervisor: owned(supervisor.clone(), INSTALL),
                change,
            };
            let outcome = bootstrap_with_supervisor(
                &manager,
                &jobs,
                &configuration(text).1,
                &|| None,
                Instant::now(),
            )
            .expect("bootstrap");
            (outcome, installer.operations(), supervisor.operations())
        };
        for text in [None, Some("{}"), Some(r#"{"profiles":[]}"#)] {
            assert_eq!(
                bootstrap(text),
                (ServiceCommandOutcome::NotSetUp, vec![], vec![]),
                "{text:?}"
            );
        }
        for text in [
            r#"{"localRoot":"/tmp/a","cloudRoot":"/tmp/b"}"#,
            r#"{"profiles":[{"id":"work","localRoot":"/tmp/a","cloudRoot":"/tmp/b","enabled":false}]}"#,
            "{ not json",
            "",
        ] {
            let (outcome, daemon, supervisor) = bootstrap(Some(text));
            assert_eq!(
                outcome,
                ServiceCommandOutcome::Action(DaemonLifecycleActionResult::Started),
                "{text}"
            );
            assert_eq!(daemon, vec!["install", "start"], "{text}");
            assert_eq!(supervisor, vec!["install", "start"], "{text}");
        }
    }

    #[test]
    fn the_supervisor_runs_only_next_to_a_registered_daemon() {
        let daemon = fake_installer();
        let supervisor = fake_installer();
        assert!(!ensure_supervisor(daemon.as_ref(), supervisor.as_ref()).expect("ensure"));
        assert!(supervisor.operations().is_empty());

        // The fake, like the trait, starts nothing at an install.
        daemon.install_and_enable().expect("install");
        assert!(ensure_supervisor(daemon.as_ref(), supervisor.as_ref()).expect("ensure"));
        assert_eq!(
            supervisor.status().expect("status"),
            ServiceStatus::Running,
            "the supervisor must run after the install: {:?}",
            supervisor.operations()
        );
    }

    #[test]
    fn status_carries_the_health_a_check_would_find_and_changes_nothing() {
        let installer = fake_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        manager
            .register_for_auto_launch(Instant::now())
            .expect("install");
        // The daemon exits on its own. A status read reports the exit
        // and leaves the restart to the supervisor.
        installer.set_status_for_testing(ServiceStatus::Stopped);
        let before = installer.operations();
        let outcome = dispatch(
            ServiceCommand::Status,
            &manager,
            installer.as_ref(),
            Instant::now(),
        )
        .expect("status");
        let ServiceCommandOutcome::Status(report) = &outcome else {
            panic!("status yields a report: {outcome:?}");
        };
        assert_eq!(
            report.health,
            DaemonHealthCheckOutcome::RestartDeferred(Duration::ZERO)
        );
        assert_eq!(report.crash_loop.consecutive_crashes, 0);
        assert_eq!(installer.operations(), before);
        let json = render_json(&outcome);
        assert_eq!(json["health"], "restart-deferred");
        assert_eq!(json["remainingSeconds"], 0.0);
    }

    #[test]
    fn start_invokes_installer_start_when_no_crash_loop_pending() {
        let installer = fake_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        installer.set_status_for_testing(ServiceStatus::Stopped);

        dispatch(
            ServiceCommand::Start,
            &manager,
            installer.as_ref(),
            Instant::now(),
        )
        .expect("start");
        assert_eq!(installer.operations(), vec!["start"]);
    }

    #[test]
    fn start_and_restart_report_not_installed_on_a_bare_host() {
        let installer = fake_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(false)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);

        for command in [ServiceCommand::Start, ServiceCommand::Restart] {
            let outcome =
                dispatch(command, &manager, installer.as_ref(), Instant::now()).expect("dispatch");
            assert_eq!(
                outcome,
                ServiceCommandOutcome::Action(DaemonLifecycleActionResult::NotInstalled)
            );
        }
        // Neither half of a restart may touch a service manager that
        // has no job to act on.
        assert!(installer.operations().is_empty());
        assert_eq!(
            render_json(&ServiceCommandOutcome::Action(
                DaemonLifecycleActionResult::NotInstalled
            ))
            .to_string(),
            r#"{"result":"not-installed"}"#
        );
        assert!(
            render_text(&ServiceCommandOutcome::Action(
                DaemonLifecycleActionResult::NotInstalled
            ))
            .contains("vapor service install")
        );
    }

    #[test]
    fn stop_reports_stopped_only_when_the_service_was_running() {
        let installer = fake_installer();
        installer.set_status_for_testing(ServiceStatus::Running);
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);

        let outcome = dispatch(
            ServiceCommand::Stop,
            &manager,
            installer.as_ref(),
            Instant::now(),
        )
        .expect("stop");
        assert_eq!(
            outcome,
            ServiceCommandOutcome::Action(DaemonLifecycleActionResult::Stopped)
        );
        assert_eq!(installer.operations(), vec!["stop"]);
    }

    #[test]
    fn stop_reports_unchanged_when_nothing_was_installed_or_running() {
        // Default fake status is NotInstalled: `vapor service stop` must not
        // claim it stopped a daemon that was never there.
        let installer = fake_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);

        let outcome = dispatch(
            ServiceCommand::Stop,
            &manager,
            installer.as_ref(),
            Instant::now(),
        )
        .expect("stop");
        assert_eq!(
            outcome,
            ServiceCommandOutcome::Action(DaemonLifecycleActionResult::Unchanged)
        );
    }

    #[test]
    fn restart_stops_then_starts() {
        let installer = fake_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        installer.set_status_for_testing(ServiceStatus::Running);

        dispatch(
            ServiceCommand::Restart,
            &manager,
            installer.as_ref(),
            Instant::now(),
        )
        .expect("restart");
        assert_eq!(installer.operations(), vec!["stop", "start"]);
    }

    /// A daemon that crashed `crashes` times, and that something else
    /// than Vapor started again before the crash-loop guard allows it.
    fn daemon_held_by_the_guard(
        crashes: u32,
        now: Instant,
    ) -> (
        Arc<InMemoryServiceInstaller>,
        Arc<InMemoryLifecycleStateStore>,
        DaemonLifecycleManager,
    ) {
        let installer = fake_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let manager = durable_manager(installer.clone(), store.clone());
        installer.install_and_enable().expect("install");
        dispatch(ServiceCommand::Start, &manager, installer.as_ref(), now).expect("start");
        for _ in 0..crashes {
            installer.set_status_for_testing(ServiceStatus::Running);
            manager.check_daemon_health(now).expect("running");
            installer.set_status_for_testing(ServiceStatus::Stopped);
            manager.check_daemon_health(now).expect("crash");
        }
        installer.set_status_for_testing(ServiceStatus::Running);
        manager.check_daemon_health(now).expect("running");
        let state = store.current().expect("state");
        assert_eq!(state.consecutive_crashes, crashes);
        assert!(!state.awaiting_restart);
        (installer, store, manager)
    }

    #[test]
    fn the_next_check_ends_a_restart_that_a_backoff_holds() {
        let t0 = Instant::now();
        let (installer, store, manager) = daemon_held_by_the_guard(2, t0);

        let outcome =
            dispatch(ServiceCommand::Restart, &manager, installer.as_ref(), t0).expect("restart");
        assert_eq!(
            render_json(&outcome).to_string(),
            r#"{"remainingSeconds":2.0,"result":"relaunch-deferred"}"#
        );
        assert!(store.current().expect("state").daemon_should_be_running);

        let check = |seconds: u64| {
            manager
                .check_daemon_health(t0 + Duration::from_secs(seconds))
                .expect("check")
        };
        assert_eq!(
            check(1),
            DaemonHealthCheckOutcome::RestartDeferred(Duration::from_secs(1))
        );
        assert_eq!(check(3), DaemonHealthCheckOutcome::RestartedAfterCrash);
        assert_eq!(installer.status().expect("status"), ServiceStatus::Running);
        assert_eq!(
            store.current().expect("state").consecutive_crashes,
            2,
            "the exit that the restart asked for is no crash"
        );
    }

    /// The state on disk, with each value that "is the daemon meant to
    /// run" had.
    #[derive(Default)]
    struct RecordsTheIntent {
        inner: InMemoryLifecycleStateStore,
        meant_to_run: std::sync::Mutex<Vec<bool>>,
    }

    impl LifecycleStateStore for RecordsTheIntent {
        fn load(&self) -> Result<Option<PersistedLifecycleState>, JsonFileError> {
            self.inner.load()
        }
        fn save(&self, state: &PersistedLifecycleState) -> Result<(), JsonFileError> {
            let mut meant_to_run = self.meant_to_run.lock().expect("lock");
            meant_to_run.push(state.daemon_should_be_running);
            self.inner.save(state)
        }
    }

    /// A restart that dies between its stop and its start must leave a
    /// daemon that the supervisor starts.
    #[test]
    fn a_restart_says_at_no_moment_that_the_daemon_is_meant_to_be_stopped() {
        let t0 = Instant::now();
        let installer = fake_installer();
        let store = Arc::new(RecordsTheIntent::default());
        let manager = durable_manager(installer.clone(), store.clone());
        installer.install_and_enable().expect("install");
        for command in [ServiceCommand::Start, ServiceCommand::Restart] {
            dispatch(command, &manager, installer.as_ref(), t0).expect("command");
        }
        assert_eq!(
            installer.operations(),
            vec!["install", "start", "stop", "start"]
        );
        let meant_to_run = store.meant_to_run.lock().expect("lock");
        assert!(meant_to_run.iter().all(|&value| value), "{meant_to_run:?}");
    }

    #[test]
    fn a_restart_in_the_crash_loop_pause_starts_after_the_acknowledgement() {
        let t0 = Instant::now();
        let (installer, store, manager) = daemon_held_by_the_guard(3, t0);

        let outcome =
            dispatch(ServiceCommand::Restart, &manager, installer.as_ref(), t0).expect("restart");
        assert_eq!(
            render_json(&outcome).to_string(),
            r#"{"result":"crash-loop-paused"}"#
        );
        let later = t0 + Duration::from_secs(300);
        assert_eq!(
            manager.check_daemon_health(later).expect("check"),
            DaemonHealthCheckOutcome::CrashLoopPaused
        );
        assert_eq!(store.current().expect("state").consecutive_crashes, 3);

        dispatch(
            ServiceCommand::Acknowledge,
            &manager,
            installer.as_ref(),
            later,
        )
        .expect("acknowledge");
        assert_eq!(
            manager.check_daemon_health(later).expect("check"),
            DaemonHealthCheckOutcome::RestartedAfterCrash
        );
        assert_eq!(installer.status().expect("status"), ServiceStatus::Running);
    }

    /// The two starts that follow a stop: `vapor service start`, and the
    /// one of the app when it opens after a Quit.
    const STARTS: [ServiceCommand; 2] = [ServiceCommand::Start, ServiceCommand::Bootstrap];

    #[test]
    fn the_next_check_does_a_start_that_a_backoff_holds_after_a_stop() {
        for start in STARTS {
            let t0 = Instant::now();
            let (installer, store, manager) = daemon_held_by_the_guard(2, t0);
            let run = |command| dispatch(command, &manager, installer.as_ref(), t0);
            run(ServiceCommand::Stop).expect("stop");
            assert_eq!(
                render_json(&run(start).expect("start")).to_string(),
                r#"{"remainingSeconds":2.0,"result":"relaunch-deferred"}"#,
                "{start:?}"
            );

            let check = |seconds: u64| {
                manager
                    .check_daemon_health(t0 + Duration::from_secs(seconds))
                    .expect("check")
            };
            assert_eq!(
                check(1),
                DaemonHealthCheckOutcome::RestartDeferred(Duration::from_secs(1)),
                "{start:?}"
            );
            assert_eq!(
                check(3),
                DaemonHealthCheckOutcome::RestartedAfterCrash,
                "{start:?}"
            );
            assert_eq!(store.current().expect("state").consecutive_crashes, 2);
        }
    }

    #[test]
    fn a_start_in_the_pause_after_a_stop_waits_for_the_acknowledgement() {
        for start in STARTS {
            let t0 = Instant::now();
            let (installer, _store, manager) = daemon_held_by_the_guard(3, t0);
            let later = t0 + Duration::from_secs(300);
            let run = |command, now| dispatch(command, &manager, installer.as_ref(), now);
            run(ServiceCommand::Stop, t0).expect("stop");
            assert_eq!(
                render_json(&run(start, t0).expect("start")).to_string(),
                r#"{"result":"crash-loop-paused"}"#,
                "{start:?}"
            );
            assert_eq!(
                manager.check_daemon_health(later).expect("check"),
                DaemonHealthCheckOutcome::CrashLoopPaused,
                "{start:?}"
            );
            assert_eq!(installer.status().expect("status"), ServiceStatus::Stopped);

            run(ServiceCommand::Acknowledge, later).expect("acknowledge");
            assert_eq!(
                manager.check_daemon_health(later).expect("check"),
                DaemonHealthCheckOutcome::RestartedAfterCrash,
                "{start:?}"
            );
        }
    }

    #[test]
    fn a_stop_after_a_start_that_the_guard_holds_keeps_the_daemon_stopped() {
        for start in STARTS {
            let t0 = Instant::now();
            let (installer, _store, manager) = daemon_held_by_the_guard(2, t0);
            for command in [ServiceCommand::Stop, start, ServiceCommand::Stop] {
                dispatch(command, &manager, installer.as_ref(), t0).expect("command");
            }
            assert_eq!(
                manager
                    .check_daemon_health(t0 + Duration::from_secs(60))
                    .expect("check"),
                DaemonHealthCheckOutcome::StoppedExpected,
                "{start:?}"
            );
        }
    }

    #[test]
    fn the_start_of_the_app_leaves_a_stopped_daemon_stopped_while_the_key_is_off() {
        let t0 = Instant::now();
        let (installer, _store, manager) = daemon_held_by_the_guard(2, t0);
        let run = |command| dispatch(command, &manager, installer.as_ref(), t0);
        run(ServiceCommand::Stop).expect("stop");
        // The key went to false by hand, so the job is still there.
        manager.record_auto_launch(false).expect("key");

        assert_eq!(
            run(ServiceCommand::Bootstrap).expect("bootstrap"),
            ServiceCommandOutcome::Action(DaemonLifecycleActionResult::Unchanged)
        );
        assert_eq!(
            manager
                .check_daemon_health(t0 + Duration::from_secs(60))
                .expect("check"),
            DaemonHealthCheckOutcome::StoppedExpected
        );
        assert_eq!(installer.status().expect("status"), ServiceStatus::Stopped);
    }

    #[test]
    fn status_reports_current_installer_state() {
        let installer = fake_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        installer.set_status_for_testing(ServiceStatus::Running);

        let outcome = dispatch(
            ServiceCommand::Status,
            &manager,
            installer.as_ref(),
            Instant::now(),
        )
        .expect("status");
        let ServiceCommandOutcome::Status(report) = outcome else {
            panic!("expected status outcome");
        };
        assert_eq!(report.status, ServiceStatus::Running);
        assert!(report.auto_launch);
    }

    #[test]
    fn status_report_carries_the_service_label_not_the_log_file_name() {
        // The label field holds the reverse-DNS service identifier,
        // never the log file name that sits next to it in the constants.
        let installer = fake_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);

        let outcome = dispatch(
            ServiceCommand::Status,
            &manager,
            installer.as_ref(),
            Instant::now(),
        )
        .expect("status");
        let ServiceCommandOutcome::Status(report) = outcome else {
            panic!("expected status outcome");
        };

        assert_eq!(report.label, constants::service::DAEMON_LABEL);
        assert_ne!(report.label, constants::runtime::DAEMON_LOG_FILE_NAME);
    }

    #[test]
    fn status_overlays_crash_loop_pause_over_a_stopped_service() {
        let installer = fake_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let manager = durable_manager(installer.clone(), store);

        let t0 = Instant::now();
        // Three crashes with the test policy → paused.
        let _ = manager.register_unexpected_daemon_exit(t0).expect("crash");
        let _ = manager
            .register_unexpected_daemon_exit(t0 + Duration::from_millis(10))
            .expect("crash");
        let _ = manager
            .register_unexpected_daemon_exit(t0 + Duration::from_millis(20))
            .expect("crash");
        installer.set_status_for_testing(ServiceStatus::Stopped);

        let outcome = dispatch(
            ServiceCommand::Status,
            &manager,
            installer.as_ref(),
            t0 + Duration::from_secs(1),
        )
        .expect("status");
        let ServiceCommandOutcome::Status(report) = outcome else {
            panic!("expected status outcome");
        };
        assert_eq!(report.status, ServiceStatus::CrashLoopPaused);
        assert!(report.crash_loop.paused);
        assert_eq!(report.crash_loop.consecutive_crashes, 3);
    }

    #[test]
    fn check_and_acknowledge_round_trip_through_dispatch() {
        let installer = fake_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let manager = durable_manager(installer.clone(), store);

        let t0 = Instant::now();
        installer.set_status_for_testing(ServiceStatus::Stopped);
        dispatch(ServiceCommand::Start, &manager, installer.as_ref(), t0).expect("start");

        // Healthy tick.
        assert_eq!(
            dispatch(
                ServiceCommand::Check,
                &manager,
                installer.as_ref(),
                t0 + Duration::from_secs(1)
            )
            .expect("check"),
            ServiceCommandOutcome::Health(DaemonHealthCheckOutcome::Running)
        );

        // Daemon dies → first tick restarts it immediately.
        installer.set_status_for_testing(ServiceStatus::Stopped);
        assert_eq!(
            dispatch(
                ServiceCommand::Check,
                &manager,
                installer.as_ref(),
                t0 + Duration::from_secs(2)
            )
            .expect("check"),
            ServiceCommandOutcome::Health(DaemonHealthCheckOutcome::RestartedAfterCrash)
        );

        // Acknowledge clears any pause state through dispatch too.
        assert_eq!(
            dispatch(
                ServiceCommand::Acknowledge,
                &manager,
                installer.as_ref(),
                t0 + Duration::from_secs(3)
            )
            .expect("acknowledge"),
            ServiceCommandOutcome::Acknowledged
        );
    }

    #[test]
    fn a_start_left_to_the_supervisor_says_that_it_does_not_follow_while_the_key_is_off() {
        let now = Instant::now();
        let notes = |key, status, stopped_by_hand| {
            let doors = doors(Some(key));
            doors.daemon.install_and_enable().expect("install");
            let manager = &doors.service.manager;
            manager.start_daemon_if_allowed(now).expect("start");
            doors.daemon.set_status_for_testing(status);
            if stopped_by_hand {
                manager.stop_daemon_for_termination(now).expect("stop");
                // The supervisor sees the daemon down at its next check.
                manager.check_daemon_health(now).expect("check");
            }
            [
                ServiceCommandOutcome::Acknowledged,
                ServiceCommandOutcome::Action(DaemonLifecycleActionResult::RelaunchDeferred(
                    Duration::from_secs(2),
                )),
                ServiceCommandOutcome::Action(DaemonLifecycleActionResult::Stopped),
            ]
            .map(|outcome| start_that_does_not_follow(&outcome, manager, now))
        };
        assert_eq!(notes(true, ServiceStatus::Stopped, false), [None; 3]);
        // The login job started the daemon during the pause.
        assert_eq!(notes(false, ServiceStatus::Running, false), [None; 3]);
        // A person stopped it: with the key on, no start follows either.
        assert_eq!(notes(false, ServiceStatus::Stopped, true), [None; 3]);
        let [acknowledged, held, stopped] = notes(false, ServiceStatus::Stopped, false);
        assert_eq!((acknowledged, stopped), (held, None));
        let words = acknowledged.expect("a note");
        assert!(
            words.contains("autoLaunch is false")
                && words.contains("`vapor config set autoLaunch true`"),
            "{words}"
        );
    }

    /// The key edited by hand, with both jobs registered.
    #[test]
    fn the_status_names_a_key_that_is_off_over_registered_jobs() {
        let doors = doors(Some(false));
        for job in [&doors.daemon, &doors.supervisor] {
            job.install_and_enable().expect("install");
        }
        let Ok(jobs) = &doors.service.jobs else {
            unreachable!()
        };
        let mut outcome = dispatch(
            ServiceCommand::Status,
            &doors.service.manager,
            jobs.daemon.as_ref(),
            Instant::now(),
        )
        .expect("status");
        let ServiceCommandOutcome::Status(report) = &mut outcome else {
            panic!("a status");
        };
        complete_status(report, jobs).expect("complete");
        assert_eq!(render_json(&outcome)["autoLaunchAgrees"], false);
        let text = render_text(&outcome);
        assert!(text.contains(disagreement(false)), "{text}");
        assert!(
            text.contains("while autoLaunch is false it restarts no daemon that exited on its own"),
            "{text}"
        );
    }

    /// The Mac app follows the daemon by this answer, so a `vapor.json`
    /// that breaks must not end it. The jobs say nothing about a key that
    /// nobody can read.
    #[test]
    fn a_status_answers_when_the_key_cannot_be_read_and_says_so() {
        let temp = TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        for text in ["{ \"autoLaunch\": fal", "{ \"autoLaunch\": \"no\" }"] {
            std::fs::write(&path, text).expect("write");
            let doors = doors_over(
                Arc::new(JsonFileAutoLaunchSettingStore::new(path.clone())),
                INSTALL,
                None,
            );
            doors.daemon.set_status_for_testing(ServiceStatus::Running);
            let Ok(jobs) = &doors.service.jobs else {
                unreachable!()
            };
            let now = Instant::now();
            let manager = &doors.service.manager;
            let mut outcome = dispatch(ServiceCommand::Status, manager, jobs.daemon.as_ref(), now)
                .expect("a status");
            let ServiceCommandOutcome::Status(report) = &mut outcome else {
                panic!("a status");
            };
            complete_status(report, jobs).expect("complete");
            let json = render_json(&outcome);
            assert_eq!(json["status"], "running", "{json}");
            assert_eq!(json["autoLaunch"], true, "a key nobody can read is not off");
            assert_eq!(json["autoLaunchAgrees"], serde_json::Value::Null);
            let note = json["note"].as_str().expect("a note");
            assert!(note.starts_with("vapor.json cannot be read"), "{note}");
            assert!(render_text(&outcome).contains(note));

            // The same with no service manager, whose reason comes first.
            let report = not_reached_status(manager, "HOME is not set", now);
            assert_eq!(report.auto_launch_agrees, None);
            let note = report.note.expect("a note");
            assert!(note.starts_with("HOME is not set; vapor.json"), "{note}");

            // A command that registers a job guesses nothing.
            manager
                .bootstrap_if_needed(now)
                .expect_err("the file is the user's to fix");
            assert_eq!(std::fs::read_to_string(&path).expect("read"), text);
        }
    }

    // --- JSON contract (the macOS app shim parses these shapes) ---

    fn json_string(outcome: &ServiceCommandOutcome) -> String {
        serde_json::to_string(&render_json(outcome)).expect("serialize")
    }

    #[test]
    fn json_contract_for_action_results_is_stable() {
        assert_eq!(
            json_string(&ServiceCommandOutcome::Action(
                DaemonLifecycleActionResult::Unchanged
            )),
            r#"{"result":"unchanged"}"#
        );
        assert_eq!(
            json_string(&ServiceCommandOutcome::Action(
                DaemonLifecycleActionResult::Started
            )),
            r#"{"result":"started"}"#
        );
        assert_eq!(
            json_string(&ServiceCommandOutcome::Action(
                DaemonLifecycleActionResult::Stopped
            )),
            r#"{"result":"stopped"}"#
        );
        assert_eq!(
            json_string(&ServiceCommandOutcome::Action(
                DaemonLifecycleActionResult::RelaunchDeferred(Duration::from_millis(1_500))
            )),
            r#"{"remainingSeconds":1.5,"result":"relaunch-deferred"}"#
        );
        assert_eq!(
            json_string(&ServiceCommandOutcome::Action(
                DaemonLifecycleActionResult::RelaunchDeferred(Duration::MAX)
            )),
            r#"{"result":"crash-loop-paused"}"#
        );
        assert_eq!(
            json_string(&ServiceCommandOutcome::Acknowledged),
            r#"{"result":"acknowledged"}"#
        );
        assert_eq!(
            json_string(&ServiceCommandOutcome::NotSetUp),
            r#"{"result":"not-set-up"}"#
        );
    }

    #[test]
    fn json_contract_for_health_outcomes_is_stable() {
        assert_eq!(
            json_string(&ServiceCommandOutcome::Health(
                DaemonHealthCheckOutcome::Running
            )),
            r#"{"health":"running"}"#
        );
        assert_eq!(
            json_string(&ServiceCommandOutcome::Health(
                DaemonHealthCheckOutcome::NotInstalled
            )),
            r#"{"health":"not-installed"}"#
        );
        assert_eq!(
            json_string(&ServiceCommandOutcome::Health(
                DaemonHealthCheckOutcome::StoppedExpected
            )),
            r#"{"health":"stopped-expected"}"#
        );
        assert_eq!(
            json_string(&ServiceCommandOutcome::Health(
                DaemonHealthCheckOutcome::RestartedAfterCrash
            )),
            r#"{"health":"restarted-after-crash"}"#
        );
        assert_eq!(
            json_string(&ServiceCommandOutcome::Health(
                DaemonHealthCheckOutcome::RestartDeferred(Duration::from_secs(2))
            )),
            r#"{"health":"restart-deferred","remainingSeconds":2.0}"#
        );
        assert_eq!(
            json_string(&ServiceCommandOutcome::Health(
                DaemonHealthCheckOutcome::CrashLoopPaused
            )),
            r#"{"health":"crash-loop-paused"}"#
        );
    }

    #[test]
    fn json_contract_for_status_report_is_stable() {
        let report = ServiceStatusReport {
            status: ServiceStatus::CrashLoopPaused,
            label: constants::service::DAEMON_LABEL.to_string(),
            auto_launch: true,
            crash_loop: CrashLoopStateSnapshot {
                paused: true,
                consecutive_crashes: 5,
                last_crash_at_ms: Some(1_750_000_000_000),
                awaiting_restart: true,
            },
            health: DaemonHealthCheckOutcome::CrashLoopPaused,
            supervisor_installed: true,
            // The job does not run: there is no daemon to ask.
            answers: None,
            secret_store: None,
            reached: true,
            auto_launch_agrees: Some(true),
            note: None,
            messages: Some(MessageNames {
                state: "a.state".to_string(),
                progress: "a.progress".to_string(),
            }),
        };
        assert_eq!(
            json_string(&ServiceCommandOutcome::Status(report.clone())),
            concat!(
                r#"{"answers":null,"autoLaunch":true,"autoLaunchAgrees":true,"#,
                r#""crashLoop":{"awaitingRestart":true,"#,
                r#""consecutiveCrashes":5,"lastCrashAtMs":1750000000000,"paused":true},"#,
                r#""health":"crash-loop-paused","label":"sh.arn.vapor.daemon","#,
                r#""messages":{"progress":"a.progress","state":"a.state"},"note":null,"#,
                r#""secretStore":null,"status":"crash-loop-paused","supervisorInstalled":true}"#
            )
        );
        // A service manager that was not reached: no agreement to tell,
        // and the note says why.
        let not_reached = ServiceStatusReport {
            reached: false,
            auto_launch_agrees: None,
            note: Some("the service manager was not reached: HOME is not set".to_string()),
            supervisor_installed: false,
            messages: None,
            ..report
        };
        // The text has no supervisor line: nothing asked about it.
        let text = render_text(&ServiceCommandOutcome::Status(not_reached.clone()));
        assert!(text.starts_with("service status: not reached"), "{text}");
        assert!(!text.contains("supervisor:"), "{text}");
        let json: serde_json::Value =
            serde_json::from_str(&json_string(&ServiceCommandOutcome::Status(not_reached)))
                .expect("json");
        assert_eq!(json["status"], "not-reached");
        assert_eq!(json["health"], "not-reached");
        assert_eq!(json["autoLaunchAgrees"], serde_json::Value::Null);
        assert_eq!(
            json["note"],
            "the service manager was not reached: HOME is not set"
        );
    }

    /// `secretStore` names the program of the installed job by its file
    /// name, and never its arguments: the Mac app reads this answer.
    #[test]
    fn the_status_names_the_secret_store_of_the_job_by_its_program() {
        let installer = Arc::new(InMemoryServiceInstaller::new(ServiceDescriptor {
            environment: vec![
                ("VAPOR_DIR".to_string(), "/Users/sam/.vapor".to_string()),
                (
                    "VAPOR_SECRETS_COMMAND".to_string(),
                    "/opt/tools/pass-vapor --token-file /Users/sam/secret.txt".to_string(),
                ),
            ],
            ..fake_installer().descriptor().clone()
        }));
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::new(installer.clone(), settings);
        let status = |installer: &InMemoryServiceInstaller| {
            let ServiceCommandOutcome::Status(report) =
                dispatch(ServiceCommand::Status, &manager, installer, Instant::now())
                    .expect("status")
            else {
                panic!("expected status outcome");
            };
            report
        };
        // No job: no store to name.
        assert_eq!(status(&installer).secret_store, None);

        installer.install_and_enable().expect("install");
        let report = status(&installer);
        assert_eq!(
            report.secret_store.as_deref(),
            Some("external command `pass-vapor` (VAPOR_SECRETS_COMMAND)")
        );
        let outcome = ServiceCommandOutcome::Status(report);
        let json: serde_json::Value = serde_json::from_str(&json_string(&outcome)).expect("json");
        assert_eq!(
            json["secretStore"],
            "external command `pass-vapor` (VAPOR_SECRETS_COMMAND)"
        );
        assert!(!json.to_string().contains("secret.txt"));
        assert!(
            render_text(&outcome)
                .contains("secret store: external command `pass-vapor` (VAPOR_SECRETS_COMMAND)")
        );
    }

    /// An install or a bootstrap that sets no secret command keeps the
    /// one of the job: the app at its start never moves the daemon to
    /// another store. An empty value takes it out; another replaces it.
    #[test]
    fn an_install_with_no_secret_command_keeps_the_one_of_the_job() {
        let command = "/opt/tools/pass-vapor --store team";
        let directory = std::path::Path::new("/Users/sam/.vapor");
        let job = InMemoryServiceInstaller::new(ServiceDescriptor {
            environment: vec![
                ("VAPOR_DIR".to_string(), directory.display().to_string()),
                ("VAPOR_SECRETS_COMMAND".to_string(), command.to_string()),
            ],
            ..fake_installer().descriptor().clone()
        });
        job.install_and_enable().expect("install");
        let carried = |this_command: Option<&str>, installed: &InMemoryServiceInstaller| {
            daemon_environment(directory, this_command, installed)
                .into_iter()
                .find(|(name, _)| name == "VAPOR_SECRETS_COMMAND")
                .map(|(_, value)| value)
        };
        assert_eq!(carried(None, &job).as_deref(), Some(command));
        assert_eq!(carried(Some(""), &job), None);
        assert_eq!(carried(Some("  "), &job), None);
        assert_eq!(
            carried(Some("/opt/tools/other"), &job).as_deref(),
            Some("/opt/tools/other")
        );
        // With no job, nothing is kept.
        assert_eq!(carried(None, &fake_installer()), None);
    }

    /// A program that this shell finds by its name goes into the job by
    /// its full path: the service manager starts the daemon with a
    /// PATH of its own.
    #[cfg(unix)]
    #[test]
    fn the_job_gets_the_program_of_the_secret_command_by_its_full_path() {
        let temp = tempfile::TempDir::new().expect("temp");
        let bin = temp.path().join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        std::fs::write(bin.join("pass-vapor"), "#!/bin/sh\n").expect("program");
        let path =
            std::env::join_paths([std::path::Path::new("/nonexistent"), &bin]).expect("a PATH");
        let found = |command: &str| with_the_program_found(command, Some(&path), temp.path());
        assert_eq!(
            found("pass-vapor --store team"),
            format!("{} --store team", bin.join("pass-vapor").display())
        );
        assert_eq!(found("/opt/tools/keeper --x"), "/opt/tools/keeper --x");
        assert_eq!(
            found("bin/pass-vapor"),
            temp.path().join("bin/pass-vapor").display().to_string()
        );
        // Not on the PATH: it stays as it was.
        assert_eq!(found("no-such-keeper --x"), "no-such-keeper --x");
    }

    #[test]
    fn an_uninstall_says_when_the_job_carried_a_secret_command() {
        let job = vec![(
            "VAPOR_SECRETS_COMMAND".to_string(),
            "/opt/tools/pass-vapor --token-file /Users/sam/secret.txt".to_string(),
        )];
        let note = uninstalled_secret_command_note(&job).expect("a note");
        assert!(note.contains("external command `pass-vapor`"), "{note}");
        assert!(!note.contains("/Users/sam"), "{note}");
        assert_eq!(uninstalled_secret_command_note(&[]), None);
    }

    #[test]
    fn an_install_that_keeps_the_secret_command_says_so_by_the_program_name() {
        let job = vec![(
            "VAPOR_SECRETS_COMMAND".to_string(),
            "/opt/tools/pass-vapor --token-file /Users/sam/secret.txt".to_string(),
        )];
        let note = kept_secret_command_note(None, &job).expect("a note");
        assert!(note.contains("external command `pass-vapor`"), "{note}");
        assert!(
            note.contains("VAPOR_SECRETS_COMMAND= vapor service install"),
            "{note}"
        );
        assert!(
            !note.contains("--token-file") && !note.contains("/Users/sam"),
            "{note}"
        );
        // The command that installs set one, or the job has none.
        assert_eq!(
            kept_secret_command_note(Some("/opt/tools/other"), &job),
            None
        );
        assert_eq!(kept_secret_command_note(None, &[]), None);
    }

    #[test]
    fn status_says_when_the_job_runs_and_the_daemon_gives_no_answer() {
        let report = ServiceStatusReport {
            status: ServiceStatus::Running,
            label: constants::service::DAEMON_LABEL.to_string(),
            auto_launch: true,
            crash_loop: CrashLoopStateSnapshot {
                paused: false,
                consecutive_crashes: 0,
                last_crash_at_ms: None,
                awaiting_restart: false,
            },
            health: DaemonHealthCheckOutcome::Running,
            supervisor_installed: true,
            answers: Some(false),
            secret_store: None,
            reached: true,
            auto_launch_agrees: Some(true),
            note: None,
            messages: None,
        };
        let outcome = ServiceCommandOutcome::Status(report);
        let json: serde_json::Value = serde_json::from_str(&json_string(&outcome)).expect("json");
        assert_eq!(json["answers"], serde_json::json!(false));
        assert_eq!(json["status"], "running");
        let text = render_text(&outcome);
        assert!(
            text.contains("gives no answer on its socket")
                && text.contains("vapor service restart"),
            "{text}"
        );
    }

    #[test]
    fn the_next_tick_comes_soon_after_a_restart() {
        let interval = Duration::from_secs(30);
        let watch = Duration::from_millis(500);
        let next = |outcome, silent| next_wait(&outcome, silent, interval, watch);
        assert_eq!(
            next(DaemonHealthCheckOutcome::RestartedAfterCrash, false),
            Duration::from_secs(2)
        );
        assert_eq!(
            next(
                DaemonHealthCheckOutcome::RestartDeferred(Duration::from_secs(4)),
                false
            ),
            Duration::from_millis(4_500)
        );
        assert_eq!(
            next(DaemonHealthCheckOutcome::Running, true),
            Duration::from_secs(2)
        );
        assert_eq!(next(DaemonHealthCheckOutcome::Running, false), interval);
        // A short interval is never stretched.
        assert_eq!(
            next_wait(
                &DaemonHealthCheckOutcome::RestartedAfterCrash,
                false,
                Duration::from_secs(1),
                watch
            ),
            Duration::from_secs(1)
        );
    }
}
