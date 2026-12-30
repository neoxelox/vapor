//! `DaemonLifecycleManager`: orchestrates install / enable / start /
//! stop and crash-loop bookkeeping over the platform's
//! [`vapor_platform::ServiceInstaller`].
//!
//! The public surface is `bootstrap_if_needed`,
//! `register_for_auto_launch` and `unregister_for_auto_launch` (the
//! service steps, before the caller writes the key with
//! `record_auto_launch`), `forget_unregistered_daemon` (the last step of
//! a removal, after the key), `register_unexpected_daemon_exit`,
//! `start_daemon_if_allowed`, `stop_daemon_for_termination`,
//! `replace_daemon`, and `acknowledge_crash_loop_pause`, over a
//! durable-state and health-check layer:
//!
//! - With a [`LifecycleStateStore`] attached, crash-loop bookkeeping is
//!   hydrated from and persisted to `<vapor_dir>/state/lifecycle.json`,
//!   so backoff and pause survive process restarts and are shared by
//!   every surface.
//! - [`check_daemon_health`](DaemonLifecycleManager::check_daemon_health)
//!   is the supervision tick behind `vapor service check`: it detects an
//!   unexpected daemon exit, routes it through the crash-loop guard, and
//!   restarts when policy allows.

use std::error::Error;
use std::fmt::{self, Display};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vapor_platform::{ServiceInstallError, ServiceInstaller, ServiceStatus};
use vapor_shared::constants::service;

use crate::auto_launch::{AutoLaunchSettingStore, JsonFileError};
use crate::crash_loop::{CrashLoopDecision, CrashLoopGuard, CrashLoopPolicy};
use crate::durable::{
    LIFECYCLE_STATE_SCHEMA_VERSION, LifecycleStateStore, PersistedLifecycleState, SystemWallClock,
    WallClock,
};

#[derive(Debug)]
pub enum DaemonLifecycleError {
    /// The platform service installer rejected an operation.
    ServiceInstall(ServiceInstallError),
    /// The auto-launch setting store rejected a read or write.
    Settings(JsonFileError),
    /// The durable lifecycle state store rejected a read or write.
    LifecycleState(JsonFileError),
}

impl Display for DaemonLifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServiceInstall(error) => write!(f, "service installer failed: {error}"),
            Self::Settings(error) => write!(f, "auto-launch settings failed: {error}"),
            Self::LifecycleState(error) => write!(f, "lifecycle state store failed: {error}"),
        }
    }
}

impl Error for DaemonLifecycleError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::ServiceInstall(error) => Some(error),
            Self::Settings(error) => Some(error),
            Self::LifecycleState(error) => Some(error),
        }
    }
}

impl From<ServiceInstallError> for DaemonLifecycleError {
    fn from(error: ServiceInstallError) -> Self {
        Self::ServiceInstall(error)
    }
}

impl From<JsonFileError> for DaemonLifecycleError {
    fn from(error: JsonFileError) -> Self {
        Self::Settings(error)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DaemonLifecycleActionResult {
    /// The action was a no-op given current state (e.g. autolaunch
    /// already in the requested state).
    Unchanged,
    /// The daemon transitioned from stopped to running.
    Started,
    /// The daemon transitioned from running to stopped.
    Stopped,
    /// Crash-loop guard wants the next start delayed by this much
    /// (`Duration::MAX` means paused indefinitely awaiting user
    /// acknowledgement).
    RelaunchDeferred(Duration),
    /// No service definition is registered with the OS, so there is
    /// nothing to start or restart. Auto-launch is what installs one;
    /// an explicit start against a bare host reports this instead of
    /// failing inside the service manager.
    NotInstalled,
}

/// Outcome of one supervision tick ([`DaemonLifecycleManager::check_daemon_health`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DaemonHealthCheckOutcome {
    /// Service reports running: nothing to do.
    Running,
    /// No service definition is installed; nothing to supervise.
    NotInstalled,
    /// Not running, and the last lifecycle action expected it stopped.
    StoppedExpected,
    /// An unexpected exit was detected (or a pending backoff elapsed)
    /// and the daemon was restarted.
    RestartedAfterCrash,
    /// The daemon is down and meant to run. Its start waits for the end
    /// of a backoff, or for the restart that stopped it.
    RestartDeferred(Duration),
    /// Crash-loop pause engaged; awaiting user acknowledgement.
    CrashLoopPaused,
}

/// Read-only view of the crash-loop bookkeeping for status surfaces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CrashLoopStateSnapshot {
    pub paused: bool,
    pub consecutive_crashes: u32,
    pub last_crash_at_ms: Option<u64>,
    pub awaiting_restart: bool,
}

/// Lifecycle orchestrator. Owns the service installer + autolaunch
/// store + crash-loop guard (+ optional durable state). Every surface
/// (the macOS app via the `vapor` CLI subprocess; the CLI itself;
/// the Windows / Linux apps eventually) sees identical behavior.
pub struct DaemonLifecycleManager {
    installer: Arc<dyn ServiceInstaller>,
    settings: Arc<dyn AutoLaunchSettingStore>,
    state_store: Option<Arc<dyn LifecycleStateStore>>,
    wall_clock: Arc<dyn WallClock>,
    crash_loop_policy: CrashLoopPolicy,
    inner: Mutex<Inner>,
}

struct Inner {
    crash_loop_guard: CrashLoopGuard,
    /// Wall-clock mirror of the guard's most recent crash, kept for
    /// persistence (the guard itself is `Instant`-based).
    last_crash_at_ms: Option<u64>,
    /// True after a start, also one that the guard holds; false after
    /// an expected stop / uninstall. `check_daemon_health` only treats an
    /// absent daemon as a crash while this is set.
    daemon_should_be_running: bool,
    /// A start is due and has not happened yet: after a registered
    /// crash, in a restart, or for a start that the guard holds. An exit
    /// seen while this is set is not counted.
    awaiting_restart: bool,
    /// When a stop was last asked for (wall clock, milliseconds).
    stop_requested_at_ms: Option<u64>,
    /// The durable document as this manager last read or wrote it. A
    /// store that holds something else was written by another process.
    synced: Option<PersistedLifecycleState>,
}

impl Inner {
    /// The in-memory state that a persisted document describes.
    fn from_persisted(
        policy: CrashLoopPolicy,
        persisted: &PersistedLifecycleState,
        wall_clock: &dyn WallClock,
        now: Instant,
    ) -> Self {
        let last_crash_elapsed = persisted
            .last_crash_at_ms
            .map(|at_ms| Duration::from_millis(wall_clock.now_ms().saturating_sub(at_ms)))
            .unwrap_or(Duration::ZERO);
        Self {
            crash_loop_guard: CrashLoopGuard::restore(
                policy,
                persisted.consecutive_crashes,
                last_crash_elapsed,
                persisted.paused_indefinitely,
                now,
            ),
            last_crash_at_ms: persisted.last_crash_at_ms,
            daemon_should_be_running: persisted.daemon_should_be_running,
            awaiting_restart: persisted.awaiting_restart,
            stop_requested_at_ms: persisted.stop_requested_at_ms,
            synced: Some(persisted.clone()),
        }
    }
}

impl DaemonLifecycleManager {
    pub fn new(
        installer: Arc<dyn ServiceInstaller>,
        settings: Arc<dyn AutoLaunchSettingStore>,
    ) -> Self {
        Self::with_crash_loop_policy(installer, settings, CrashLoopPolicy::default())
    }

    pub fn with_crash_loop_policy(
        installer: Arc<dyn ServiceInstaller>,
        settings: Arc<dyn AutoLaunchSettingStore>,
        crash_loop_policy: CrashLoopPolicy,
    ) -> Self {
        Self {
            installer,
            settings,
            state_store: None,
            wall_clock: Arc::new(SystemWallClock),
            crash_loop_policy,
            inner: Mutex::new(Inner {
                crash_loop_guard: CrashLoopGuard::new(crash_loop_policy),
                last_crash_at_ms: None,
                daemon_should_be_running: false,
                awaiting_restart: false,
                stop_requested_at_ms: None,
                synced: None,
            }),
        }
    }

    /// Production constructor: hydrates crash-loop bookkeeping from the
    /// durable store and persists every subsequent transition back to
    /// it, so lifecycle state survives process restarts and is shared
    /// across surfaces.
    pub fn with_durable_state(
        installer: Arc<dyn ServiceInstaller>,
        settings: Arc<dyn AutoLaunchSettingStore>,
        crash_loop_policy: CrashLoopPolicy,
        state_store: Arc<dyn LifecycleStateStore>,
        wall_clock: Arc<dyn WallClock>,
    ) -> Result<Self, DaemonLifecycleError> {
        let persisted = state_store
            .load()
            .map_err(DaemonLifecycleError::LifecycleState)?
            .unwrap_or_default();
        let inner = Inner::from_persisted(
            crash_loop_policy,
            &persisted,
            wall_clock.as_ref(),
            Instant::now(),
        );
        Ok(Self {
            installer,
            settings,
            state_store: Some(state_store),
            wall_clock,
            crash_loop_policy,
            inner: Mutex::new(inner),
        })
    }

    /// Takes the state that the durable store holds when another
    /// process wrote it. A process that keeps one manager for a long
    /// time (the headless supervisor loop) is not the only writer: each
    /// `vapor service` command is another process that writes the same
    /// file. Without this the loop would act on what it read at its
    /// start: it would start a daemon that the user stopped, and write
    /// its old state over the file. A document that is still the one
    /// this manager wrote changes nothing: its own state is the same,
    /// with the exact times.
    fn reload_locked(&self, inner: &mut Inner, now: Instant) -> Result<(), DaemonLifecycleError> {
        let Some(store) = &self.state_store else {
            return Ok(());
        };
        let persisted = store
            .load()
            .map_err(DaemonLifecycleError::LifecycleState)?
            .unwrap_or_default();
        if inner.synced.as_ref() != Some(&persisted) {
            *inner = Inner::from_persisted(
                self.crash_loop_policy,
                &persisted,
                self.wall_clock.as_ref(),
                now,
            );
        }
        Ok(())
    }

    /// Reads the autolaunch preference. A missing key is on, and the
    /// read writes nothing: only an answer of the user writes the key,
    /// so a default that a later build changes reaches every install
    /// where nobody chose.
    pub fn auto_launch_enabled(&self) -> Result<bool, DaemonLifecycleError> {
        Ok(self.settings.read()?.unwrap_or(true))
    }

    /// Whether the settings say that auto-launch is off. A key that is
    /// missing or cannot be read is not off, and nothing is written.
    pub fn auto_launch_is_off(&self) -> bool {
        matches!(self.settings.read(), Ok(Some(false)))
    }

    /// What an app surface runs at its start: installs and starts the
    /// service when auto-launch is on.
    pub fn bootstrap_if_needed(
        &self,
        now: Instant,
    ) -> Result<DaemonLifecycleActionResult, DaemonLifecycleError> {
        if !self.auto_launch_enabled()? {
            return Ok(DaemonLifecycleActionResult::Unchanged);
        }
        // Consult the crash-loop guard BEFORE install_and_enable: on macOS
        // install writes a RunAtLoad=true LaunchAgent and launchd starts
        // the daemon immediately, which would bypass a durable crash-loop
        // pause/backoff on every app launch (the UI shows "paused" while
        // the daemon is actually relaunched).
        let relaunch_delay = self.relaunch_delay(now);
        if relaunch_delay > Duration::ZERO {
            // With no job there is nothing that a check could start.
            if self.installer.status()? != ServiceStatus::NotInstalled {
                self.with_inner(|inner| self.hold_start_locked(inner, now))?;
            }
            return Ok(DaemonLifecycleActionResult::RelaunchDeferred(
                relaunch_delay,
            ));
        }
        self.installer.install_and_enable()?;
        self.start_daemon_if_allowed_inner(now)
    }

    /// The relaunch delay the crash-loop guard imposes now:
    /// `Duration::MAX` while paused, zero when a start may go ahead.
    /// Consulted before any install, because an install starts the
    /// daemon.
    pub fn relaunch_delay(&self, now: Instant) -> Duration {
        self.with_inner(|inner| {
            if inner.crash_loop_guard.is_paused_indefinitely() {
                Duration::MAX
            } else {
                inner.crash_loop_guard.remaining_delay(now)
            }
        })
    }

    /// Registers the daemon job and starts the daemon: the service half
    /// of turning auto-launch on. The key is the caller's to write once
    /// every step went through.
    pub fn register_for_auto_launch(
        &self,
        now: Instant,
    ) -> Result<DaemonLifecycleActionResult, DaemonLifecycleError> {
        // Same guard-before-install ordering as bootstrap_if_needed: an
        // install on macOS starts the daemon (`RunAtLoad`), which would
        // relaunch a crash-loop-paused daemon.
        let relaunch_delay = self.relaunch_delay(now);
        if relaunch_delay > Duration::ZERO {
            return Ok(DaemonLifecycleActionResult::RelaunchDeferred(
                relaunch_delay,
            ));
        }
        self.installer.install_and_enable()?;
        self.start_daemon_if_allowed_inner(now)
    }

    /// Removes the daemon job: the service half of turning auto-launch
    /// off. The key is the caller's to write after it, and then
    /// [`Self::forget_unregistered_daemon`].
    pub fn unregister_for_auto_launch(
        &self,
        stop_daemon_now: bool,
    ) -> Result<DaemonLifecycleActionResult, DaemonLifecycleError> {
        self.installer.disable_and_uninstall()?;
        if stop_daemon_now {
            self.installer.stop_daemon()?;
            return Ok(DaemonLifecycleActionResult::Stopped);
        }
        Ok(DaemonLifecycleActionResult::Unchanged)
    }

    /// Clears the crash history and the marks of a daemon whose job is
    /// removed: nothing supervises it, whether or not it keeps running.
    /// It comes after the key. While the key is still on, the next start
    /// of the app registers the job again, and a crash-loop pause must
    /// hold the daemon then.
    pub fn forget_unregistered_daemon(&self, now: Instant) -> Result<(), DaemonLifecycleError> {
        self.with_inner(|inner| {
            inner.crash_loop_guard.reset();
            inner.last_crash_at_ms = None;
            inner.daemon_should_be_running = false;
            inner.awaiting_restart = false;
            inner.stop_requested_at_ms = None;
            self.persist_locked(inner, now)
        })
    }

    /// Writes the `autoLaunch` key.
    pub fn record_auto_launch(&self, enabled: bool) -> Result<(), DaemonLifecycleError> {
        self.settings.write(enabled)?;
        Ok(())
    }

    /// Records the crash
    /// durably (when a state store is attached) so backoff survives
    /// restarts.
    pub fn register_unexpected_daemon_exit(
        &self,
        now: Instant,
    ) -> Result<CrashLoopDecision, DaemonLifecycleError> {
        self.with_inner(|inner| {
            let decision = inner.crash_loop_guard.register_crash(now);
            inner.last_crash_at_ms = Some(self.wall_clock.now_ms());
            self.persist_locked(inner, now)?;
            Ok(decision)
        })
    }

    pub fn is_in_crash_loop_pause(&self) -> bool {
        self.with_inner(|inner| inner.crash_loop_guard.is_paused_indefinitely())
    }

    /// Read-only crash-loop bookkeeping for `vapor service status`.
    pub fn crash_loop_state(&self, now: Instant) -> CrashLoopStateSnapshot {
        self.with_inner(|inner| CrashLoopStateSnapshot {
            paused: inner.crash_loop_guard.is_paused_indefinitely(),
            consecutive_crashes: inner.crash_loop_guard.consecutive_crashes(now),
            last_crash_at_ms: inner.last_crash_at_ms,
            awaiting_restart: inner.awaiting_restart,
        })
    }

    /// Clears the pause and the
    /// crash history; the next `check` / `start` may launch the daemon
    /// again. A check does not while auto-launch is off.
    pub fn acknowledge_crash_loop_pause(&self, now: Instant) -> Result<(), DaemonLifecycleError> {
        self.with_inner(|inner| {
            inner.crash_loop_guard.acknowledge_and_resume();
            inner.last_crash_at_ms = None;
            self.persist_locked(inner, now)
        })
    }

    /// An explicit start needs a
    /// registered service definition; without one the answer is
    /// [`DaemonLifecycleActionResult::NotInstalled`], and the guard's
    /// bookkeeping stays untouched. A start that the guard holds is done
    /// by a later check.
    pub fn start_daemon_if_allowed(
        &self,
        now: Instant,
    ) -> Result<DaemonLifecycleActionResult, DaemonLifecycleError> {
        if self.installer.status()? == ServiceStatus::NotInstalled {
            return Ok(DaemonLifecycleActionResult::NotInstalled);
        }
        self.start_daemon_if_allowed_inner(now)
    }

    /// Stops the daemon because the user asked: the stop is expected,
    /// so the next health check counts no crash.
    pub fn stop_daemon_for_termination(&self, now: Instant) -> Result<(), DaemonLifecycleError> {
        // The intent is written before the signal. A daemon that is slow
        // to exit (a worker inside a network call) makes the wait in
        // `stop_daemon` give up; the exit that follows must still read
        // as expected, and a health check that lands in between must
        // not read the daemon as started by someone else.
        self.with_inner(|inner| {
            inner.daemon_should_be_running = false;
            inner.awaiting_restart = false;
            inner.stop_requested_at_ms = Some(self.wall_clock.now_ms());
            self.persist_locked(inner, now)
        })?;
        self.installer.stop_daemon()?;
        Ok(())
    }

    /// Stops the daemon so that a new one takes its place: what a
    /// restart and an update need. Unlike a stop the user asked for, the
    /// daemon is still meant to run, and that is written before the
    /// signal. So whatever the stop and the start then do (a daemon
    /// slow to exit, a crash-loop backoff that holds the start), a later
    /// check brings the daemon up, and the exit is not counted as a
    /// crash. The time of the stop is written too, and it is cleared
    /// once the old daemon is gone: in between, a check leaves these
    /// marks alone and starts nothing. A daemon that the supervisor
    /// started there would be taken for the old one, and ended.
    pub fn replace_daemon(
        &self,
        now: Instant,
    ) -> Result<DaemonLifecycleActionResult, DaemonLifecycleError> {
        self.with_inner(|inner| {
            inner.daemon_should_be_running = true;
            inner.awaiting_restart = true;
            inner.stop_requested_at_ms = Some(self.wall_clock.now_ms());
            self.persist_locked(inner, now)
        })?;
        self.installer.stop_daemon()?;
        let still_wanted = self.with_inner(|inner| {
            // A stop takes seconds, and a stop that the user asked for
            // from another process meanwhile is the last word.
            self.reload_locked(inner, now)?;
            if inner.daemon_should_be_running {
                inner.stop_requested_at_ms = None;
                self.persist_locked(inner, now)?;
            }
            Ok::<_, DaemonLifecycleError>(inner.daemon_should_be_running)
        })?;
        if !still_wanted {
            return Ok(DaemonLifecycleActionResult::Stopped);
        }
        self.start_daemon_if_allowed_inner(now)
    }

    /// One supervision tick (the engine behind `vapor service check`).
    ///
    /// Probes the platform service manager and reconciles observed
    /// reality with expectations:
    ///
    /// - running → healthy (clears any pending-restart bookkeeping);
    /// - not installed → nothing to supervise;
    /// - stopped while expected stopped → fine;
    /// - stopped while auto-launch is off → stays stopped. Only an edit of
    ///   the file leaves the jobs with the key off. Nothing is counted or
    ///   written, so the first check with the key on again goes on here.
    ///   A pause and a restart that is not finished come first;
    /// - stopped by a restart that has not started the new one yet → left
    ///   to that restart for `RESTART_LIMIT_SECONDS`;
    /// - stopped while expected running → an unexpected exit. The first
    ///   observation registers the crash with the guard; subsequent
    ///   observations of the same exit re-check the backoff instead of
    ///   double-counting. The daemon restarts as soon as policy allows;
    ///   `CrashLoopPaused` restarts only after user acknowledgement.
    pub fn check_daemon_health(
        &self,
        now: Instant,
    ) -> Result<DaemonHealthCheckOutcome, DaemonLifecycleError> {
        self.check_daemon_health_unless_served(now, &|| false)
    }

    /// The same for a caller that can ask whether a daemon answers for this
    /// runtime directory. When the job has no process and one answers, a
    /// person runs it by hand. It holds the lock, so a daemon of the job would
    /// end at once, and each end would count as a crash until the pause. So
    /// nothing is started, counted, or written while it answers. One that has
    /// the lock and does not answer is not seen.
    pub fn check_daemon_health_unless_served(
        &self,
        now: Instant,
        is_served: &dyn Fn() -> bool,
    ) -> Result<DaemonHealthCheckOutcome, DaemonLifecycleError> {
        let status = self.installer.status()?;
        if status == ServiceStatus::Stopped && is_served() {
            return Ok(DaemonHealthCheckOutcome::Running);
        }
        self.with_inner(|inner| {
            self.reload_locked(inner, now)?;
            self.check_locked(inner, status, now)
        })
    }

    /// What a supervision tick would find, with nothing changed: no
    /// crash is counted and no daemon is started. A surface that only
    /// shows the state reads this. Only the supervisor job and `vapor
    /// service check` count an exit, so it is counted once however many
    /// surfaces look at it.
    pub fn observe_daemon_health(
        &self,
        now: Instant,
    ) -> Result<DaemonHealthCheckOutcome, DaemonLifecycleError> {
        let status = self.installer.status()?;
        self.observe_daemon_health_for(status, now)
    }

    /// Whether the daemon is down while it is meant to run, and only
    /// auto-launch being off keeps the supervisor from starting it. Like
    /// [`observe_daemon_health`](Self::observe_daemon_health), it changes
    /// nothing.
    pub fn start_held_by_auto_launch(&self, now: Instant) -> Result<bool, DaemonLifecycleError> {
        let status = self.installer.status()?;
        self.with_inner(|inner| {
            self.reload_locked(inner, now)?;
            Ok(matches!(
                status,
                ServiceStatus::Stopped | ServiceStatus::CrashLoopPaused
            ) && inner.daemon_should_be_running
                && self.stays_down(inner))
        })
    }

    /// [`observe_daemon_health`](Self::observe_daemon_health) for a
    /// service status the caller probed already.
    pub fn observe_daemon_health_for(
        &self,
        status: ServiceStatus,
        now: Instant,
    ) -> Result<DaemonHealthCheckOutcome, DaemonLifecycleError> {
        self.with_inner(|inner| {
            self.reload_locked(inner, now)?;
            Ok(match status {
                ServiceStatus::Running => DaemonHealthCheckOutcome::Running,
                ServiceStatus::NotInstalled => DaemonHealthCheckOutcome::NotInstalled,
                ServiceStatus::Stopped | ServiceStatus::CrashLoopPaused => {
                    if !inner.daemon_should_be_running {
                        DaemonHealthCheckOutcome::StoppedExpected
                    } else if inner.crash_loop_guard.is_paused_indefinitely() {
                        DaemonHealthCheckOutcome::CrashLoopPaused
                    } else if self.stays_down(inner) {
                        DaemonHealthCheckOutcome::StoppedExpected
                    } else {
                        // An exit the supervisor has not seen yet, or one
                        // whose backoff runs. The restart is its to do.
                        DaemonHealthCheckOutcome::RestartDeferred(
                            inner.crash_loop_guard.remaining_delay(now),
                        )
                    }
                }
            })
        })
    }

    fn check_locked(
        &self,
        inner: &mut Inner,
        status: ServiceStatus,
        now: Instant,
    ) -> Result<DaemonHealthCheckOutcome, DaemonLifecycleError> {
        match status {
            ServiceStatus::Running => {
                if self.stop_asked_within(inner, service::STOP_GRACE_SECONDS) {
                    // A stop was asked for moments ago and the daemon
                    // has not exited yet. It is on its way out.
                    return Ok(DaemonHealthCheckOutcome::Running);
                }
                if inner.awaiting_restart
                    || !inner.daemon_should_be_running
                    || inner.stop_requested_at_ms.is_some()
                {
                    // Observed reality wins: someone (launchd RunAtLoad,
                    // a manual `vapor service start`) brought it up.
                    inner.awaiting_restart = false;
                    inner.daemon_should_be_running = true;
                    inner.stop_requested_at_ms = None;
                    self.persist_locked(inner, now)?;
                }
                Ok(DaemonHealthCheckOutcome::Running)
            }
            ServiceStatus::NotInstalled => Ok(DaemonHealthCheckOutcome::NotInstalled),
            ServiceStatus::Stopped | ServiceStatus::CrashLoopPaused => {
                if !inner.daemon_should_be_running {
                    if inner.stop_requested_at_ms.take().is_some() {
                        self.persist_locked(inner, now)?;
                    }
                    return Ok(DaemonHealthCheckOutcome::StoppedExpected);
                }

                if self.stays_down(inner) {
                    return Ok(DaemonHealthCheckOutcome::StoppedExpected);
                }

                if !inner.awaiting_restart {
                    // First observation of this exit: count it.
                    let decision = inner.crash_loop_guard.register_crash(now);
                    inner.last_crash_at_ms = Some(self.wall_clock.now_ms());
                    inner.awaiting_restart = true;
                    // The crash is counted before anything else can
                    // fail. A start that fails in a one-shot process
                    // would otherwise lose the count: each later check
                    // would see a "first" crash, and backoff and pause
                    // would never begin.
                    self.persist_locked(inner, now)?;
                    return match decision {
                        CrashLoopDecision::NoDelay => {
                            self.installer.start_daemon()?;
                            inner.awaiting_restart = false;
                            self.persist_locked(inner, now)?;
                            Ok(DaemonHealthCheckOutcome::RestartedAfterCrash)
                        }
                        CrashLoopDecision::Backoff(delay) => {
                            Ok(DaemonHealthCheckOutcome::RestartDeferred(delay))
                        }
                        CrashLoopDecision::Paused => Ok(DaemonHealthCheckOutcome::CrashLoopPaused),
                    };
                }

                // Same exit as a prior tick: restart once the backoff
                // has elapsed.
                if inner.crash_loop_guard.is_paused_indefinitely() {
                    return Ok(DaemonHealthCheckOutcome::CrashLoopPaused);
                }
                let remaining = inner.crash_loop_guard.remaining_delay(now);
                if remaining > Duration::ZERO {
                    return Ok(DaemonHealthCheckOutcome::RestartDeferred(remaining));
                }
                if self.stop_asked_within(inner, service::RESTART_LIMIT_SECONDS) {
                    return Ok(DaemonHealthCheckOutcome::RestartDeferred(Duration::ZERO));
                }
                self.installer.start_daemon()?;
                inner.awaiting_restart = false;
                inner.stop_requested_at_ms = None;
                self.persist_locked(inner, now)?;
                Ok(DaemonHealthCheckOutcome::RestartedAfterCrash)
            }
        }
    }

    /// Whether a daemon that is down stays down because auto-launch is
    /// off. A pause stays until it is acknowledged. A restart or a start
    /// that waits for the old daemon to exit was asked for, so it is
    /// finished.
    fn stays_down(&self, inner: &Inner) -> bool {
        !inner.crash_loop_guard.is_paused_indefinitely()
            && inner.stop_requested_at_ms.is_none()
            && self.auto_launch_is_off()
    }

    /// Whether a stop that nothing ended yet was asked for within the
    /// last `seconds`. A clock that was set back does not make the stop
    /// recent for longer.
    fn stop_asked_within(&self, inner: &Inner, seconds: u64) -> bool {
        inner
            .stop_requested_at_ms
            .is_some_and(|at_ms| self.wall_clock.now_ms().abs_diff(at_ms) <= seconds * 1_000)
    }

    fn start_daemon_if_allowed_inner(
        &self,
        now: Instant,
    ) -> Result<DaemonLifecycleActionResult, DaemonLifecycleError> {
        self.with_inner(|inner| {
            let remaining = if inner.crash_loop_guard.is_paused_indefinitely() {
                Duration::MAX
            } else {
                inner.crash_loop_guard.remaining_delay(now)
            };

            if remaining > Duration::ZERO {
                self.hold_start_locked(inner, now)?;
                return Ok(DaemonLifecycleActionResult::RelaunchDeferred(remaining));
            }

            self.installer.start_daemon()?;
            inner.daemon_should_be_running = true;
            inner.awaiting_restart = false;
            inner.stop_requested_at_ms = None;
            self.persist_locked(inner, now)?;
            Ok(DaemonLifecycleActionResult::Started)
        })
    }

    /// Records a start that the crash-loop guard holds. A daemon that
    /// the user stopped is meant to run from here on, so the check after
    /// the delay, or after the acknowledgement of a pause, starts it. The
    /// time of the stop stays only while the old daemon is on its way
    /// out. With a daemon that is meant to run already nothing changes,
    /// so an exit that no check saw yet still counts as a crash.
    fn hold_start_locked(
        &self,
        inner: &mut Inner,
        now: Instant,
    ) -> Result<(), DaemonLifecycleError> {
        if inner.daemon_should_be_running {
            return Ok(());
        }
        inner.daemon_should_be_running = true;
        inner.awaiting_restart = true;
        if self.installer.status()? != ServiceStatus::Running {
            inner.stop_requested_at_ms = None;
        }
        self.persist_locked(inner, now)
    }

    /// Writes the current bookkeeping to the durable store, when one is
    /// attached. Called with the `inner` lock held.
    fn persist_locked(&self, inner: &mut Inner, now: Instant) -> Result<(), DaemonLifecycleError> {
        let Some(store) = &self.state_store else {
            return Ok(());
        };
        let consecutive_crashes = inner.crash_loop_guard.consecutive_crashes(now);
        let document = PersistedLifecycleState {
            schema_version: LIFECYCLE_STATE_SCHEMA_VERSION,
            daemon_should_be_running: inner.daemon_should_be_running,
            consecutive_crashes,
            last_crash_at_ms: if consecutive_crashes == 0 {
                None
            } else {
                inner.last_crash_at_ms
            },
            paused_indefinitely: inner.crash_loop_guard.is_paused_indefinitely(),
            awaiting_restart: inner.awaiting_restart,
            stop_requested_at_ms: inner.stop_requested_at_ms,
        };
        store
            .save(&document)
            .map_err(DaemonLifecycleError::LifecycleState)?;
        inner.synced = Some(document);
        Ok(())
    }

    fn with_inner<R>(&self, body: impl FnOnce(&mut Inner) -> R) -> R {
        let mut guard = self
            .inner
            .lock()
            .expect("DaemonLifecycleManager mutex poisoned");
        body(&mut guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auto_launch::InMemoryAutoLaunchSettingStore;
    use crate::durable::{FixedWallClock, InMemoryLifecycleStateStore};
    use std::path::PathBuf;
    use vapor_platform::{InMemoryServiceInstaller, ServiceDescriptor, ServiceStatus};

    fn descriptor() -> ServiceDescriptor {
        ServiceDescriptor {
            label: "sh.arn.vapor.test".to_string(),
            executable_path: PathBuf::from("/usr/bin/false"),
            arguments: vec![],
            environment: vec![],
            stdout_path: None,
            stderr_path: None,
            keep_alive: false,
        }
    }

    /// A fake whose service definition is already registered, for the
    /// tests that model a supervised daemon rather than a bare host.
    fn installed_installer() -> Arc<InMemoryServiceInstaller> {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        installer.set_status_for_testing(ServiceStatus::Stopped);
        installer
    }

    fn fixed_policy() -> CrashLoopPolicy {
        // Two free crashes, then 2s-base backoff capped at 32s.
        CrashLoopPolicy::new(
            Duration::from_secs(60),
            Duration::from_secs(2),
            Duration::from_secs(32),
            2,
            10,
        )
    }

    fn manager_with(
        installer: Arc<InMemoryServiceInstaller>,
        settings: Arc<InMemoryAutoLaunchSettingStore>,
    ) -> DaemonLifecycleManager {
        DaemonLifecycleManager::with_crash_loop_policy(installer, settings, fixed_policy())
    }

    fn durable_manager_with(
        installer: Arc<InMemoryServiceInstaller>,
        store: Arc<InMemoryLifecycleStateStore>,
        clock: Arc<FixedWallClock>,
        policy: CrashLoopPolicy,
    ) -> DaemonLifecycleManager {
        DaemonLifecycleManager::with_durable_state(
            installer,
            Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true))),
            policy,
            store,
            clock,
        )
        .expect("durable manager")
    }

    #[test]
    fn bootstrap_defaults_to_auto_launch_enabled_and_starts_daemon() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::new());
        let manager = manager_with(installer.clone(), settings.clone());

        assert!(manager.auto_launch_enabled().expect("auto launch read"));

        let result = manager
            .bootstrap_if_needed(Instant::now())
            .expect("bootstrap");
        assert_eq!(result, DaemonLifecycleActionResult::Started);
        assert_eq!(settings.read().expect("read"), None);
        assert_eq!(installer.operations(), vec!["install", "start"]);
    }

    #[test]
    fn bootstrap_defers_without_installing_while_a_crash_loop_backoff_is_pending() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = manager_with(installer.clone(), settings);
        let t0 = Instant::now();

        // Two free crashes, then one more → a backoff is pending.
        manager.register_unexpected_daemon_exit(t0).expect("c1");
        manager.register_unexpected_daemon_exit(t0).expect("c2");
        manager.register_unexpected_daemon_exit(t0).expect("c3");

        let result = manager.bootstrap_if_needed(t0).expect("bootstrap");
        assert!(matches!(
            result,
            DaemonLifecycleActionResult::RelaunchDeferred(_)
        ));
        // Crucially, no install/start ran: a RunAtLoad install would have
        // relaunched the crash-looping daemon behind the deferral.
        assert!(
            installer.operations().is_empty(),
            "ops should be empty, got {:?}",
            installer.operations()
        );
    }

    #[test]
    fn unregistering_without_stop_skips_the_explicit_stop_signal() {
        // "Without stop" means no explicit stop is sent through the
        // installer. Whether the daemon survives is up to the platform
        // service manager: launchd tears the job down on bootout.
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = manager_with(installer.clone(), settings.clone());

        let result = manager
            .unregister_for_auto_launch(false)
            .expect("unregister");

        assert_eq!(result, DaemonLifecycleActionResult::Unchanged);
        assert_eq!(installer.operations(), vec!["uninstall"]);
        // The key is the caller's, after every step.
        assert_eq!(settings.read().expect("read"), Some(true));
    }

    #[test]
    fn unregistering_with_stop_also_stops_daemon() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = manager_with(installer.clone(), settings);

        let result = manager
            .unregister_for_auto_launch(true)
            .expect("unregister");

        assert_eq!(result, DaemonLifecycleActionResult::Stopped);
        assert_eq!(installer.operations(), vec!["uninstall", "stop"]);
    }

    #[test]
    fn crash_loop_defers_relaunch_with_exponential_backoff() {
        let installer = installed_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = manager_with(installer.clone(), settings);

        let t0 = Instant::now();
        // First two crashes are within `delay_starts_after_failures = 2`
        // so they are NoDelay; the third crash triggers backoff.
        assert_eq!(
            manager
                .register_unexpected_daemon_exit(t0)
                .expect("register"),
            CrashLoopDecision::NoDelay
        );
        assert_eq!(
            manager
                .register_unexpected_daemon_exit(t0 + Duration::from_secs(1))
                .expect("register"),
            CrashLoopDecision::NoDelay
        );
        assert_eq!(
            manager
                .register_unexpected_daemon_exit(t0 + Duration::from_secs(2))
                .expect("register"),
            CrashLoopDecision::Backoff(Duration::from_secs(2))
        );

        // Try to start while still inside the backoff window: must
        // defer.
        let deferred = manager
            .start_daemon_if_allowed(t0 + Duration::from_secs(3))
            .expect("start");
        assert!(matches!(
            deferred,
            DaemonLifecycleActionResult::RelaunchDeferred(remaining)
                if remaining <= Duration::from_secs(2)
        ));
        assert!(installer.operations().is_empty());

        // After the window elapses, the start succeeds.
        let started = manager
            .start_daemon_if_allowed(t0 + Duration::from_secs(10))
            .expect("start");
        assert_eq!(started, DaemonLifecycleActionResult::Started);
        assert_eq!(installer.operations(), vec!["start"]);
    }

    #[test]
    fn crash_loop_pauses_after_max_consecutive_failures_and_refuses_auto_restart() {
        let policy = CrashLoopPolicy::new(
            Duration::from_secs(600),
            Duration::from_secs(2),
            Duration::from_secs(120),
            1,
            3,
        );
        let installer = installed_installer();
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager =
            DaemonLifecycleManager::with_crash_loop_policy(installer.clone(), settings, policy);

        let t0 = Instant::now();
        let _ = manager
            .register_unexpected_daemon_exit(t0)
            .expect("register");
        let _ = manager
            .register_unexpected_daemon_exit(t0 + Duration::from_secs(1))
            .expect("register");
        let decision = manager
            .register_unexpected_daemon_exit(t0 + Duration::from_secs(2))
            .expect("register");
        assert_eq!(decision, CrashLoopDecision::Paused);
        assert!(manager.is_in_crash_loop_pause());

        let result = manager
            .start_daemon_if_allowed(t0 + Duration::from_secs(3_600))
            .expect("start");
        assert!(matches!(
            result,
            DaemonLifecycleActionResult::RelaunchDeferred(remaining)
                if remaining == Duration::MAX
        ));
        assert!(installer.operations().is_empty());

        manager
            .acknowledge_crash_loop_pause(t0 + Duration::from_secs(3_650))
            .expect("acknowledge");
        assert!(!manager.is_in_crash_loop_pause());

        let resumed = manager
            .start_daemon_if_allowed(t0 + Duration::from_secs(3_700))
            .expect("start");
        assert_eq!(resumed, DaemonLifecycleActionResult::Started);
        assert_eq!(installer.operations(), vec!["start"]);
    }

    #[test]
    fn stop_daemon_for_termination_calls_installer_stop() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = manager_with(installer.clone(), settings);

        manager
            .stop_daemon_for_termination(Instant::now())
            .expect("stop");
        assert_eq!(installer.operations(), vec!["stop"]);
    }

    #[test]
    fn a_missing_auto_launch_key_reads_as_on_and_stays_missing() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::new());
        let manager = manager_with(installer, settings.clone());

        assert!(manager.auto_launch_enabled().expect("read"));
        assert_eq!(settings.read().expect("read"), None);
    }

    #[test]
    fn registering_installs_and_starts_and_leaves_the_key_alone() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(false)));
        let manager = manager_with(installer.clone(), settings.clone());

        let result = manager
            .register_for_auto_launch(Instant::now())
            .expect("register");
        assert_eq!(result, DaemonLifecycleActionResult::Started);
        assert_eq!(installer.operations(), vec!["install", "start"]);
        assert_eq!(installer.status().expect("status"), ServiceStatus::Running);
        assert_eq!(settings.read().expect("read"), Some(false));

        manager.record_auto_launch(true).expect("record");
        assert_eq!(settings.read().expect("read"), Some(true));
    }

    // --- durable state ---

    #[test]
    fn successful_start_persists_supervision_expectation() {
        let installer = installed_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(1_000_000));
        let manager = durable_manager_with(installer, store.clone(), clock, fixed_policy());

        manager
            .start_daemon_if_allowed(Instant::now())
            .expect("start");

        let state = store.current().expect("persisted state");
        assert!(state.daemon_should_be_running);
        assert!(!state.awaiting_restart);
        assert_eq!(state.consecutive_crashes, 0);
    }

    #[test]
    fn registered_crash_is_persisted_with_wall_clock_timestamp() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(1_750_000_000_000));
        let manager = durable_manager_with(installer, store.clone(), clock, fixed_policy());

        manager
            .register_unexpected_daemon_exit(Instant::now())
            .expect("register");

        let state = store.current().expect("persisted state");
        assert_eq!(state.consecutive_crashes, 1);
        assert_eq!(state.last_crash_at_ms, Some(1_750_000_000_000));
        assert!(!state.paused_indefinitely);
    }

    #[test]
    fn crash_loop_pause_survives_a_process_restart() {
        // Headline scenario: a manager pauses, the process
        // dies, and a brand-new manager over the same store still
        // refuses to start the daemon.
        let policy = CrashLoopPolicy::new(
            Duration::from_secs(600),
            Duration::from_secs(2),
            Duration::from_secs(120),
            1,
            3,
        );
        let installer = installed_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(1_000_000));

        let first = durable_manager_with(installer.clone(), store.clone(), clock.clone(), policy);
        let t0 = Instant::now();
        let _ = first.register_unexpected_daemon_exit(t0).expect("register");
        let _ = first
            .register_unexpected_daemon_exit(t0 + Duration::from_millis(10))
            .expect("register");
        let decision = first
            .register_unexpected_daemon_exit(t0 + Duration::from_millis(20))
            .expect("register");
        assert_eq!(decision, CrashLoopDecision::Paused);
        drop(first);

        let second = durable_manager_with(installer.clone(), store.clone(), clock, policy);
        assert!(second.is_in_crash_loop_pause());
        let result = second
            .start_daemon_if_allowed(Instant::now())
            .expect("start");
        assert!(matches!(
            result,
            DaemonLifecycleActionResult::RelaunchDeferred(remaining)
                if remaining == Duration::MAX
        ));
        assert!(installer.operations().is_empty());

        // Acknowledgement clears the pause durably too.
        second
            .acknowledge_crash_loop_pause(Instant::now())
            .expect("acknowledge");
        let state = store.current().expect("persisted state");
        assert!(!state.paused_indefinitely);
        assert_eq!(state.consecutive_crashes, 0);

        let third = durable_manager_with(
            installer,
            store,
            Arc::new(FixedWallClock::at(1_000_000)),
            policy,
        );
        assert!(!third.is_in_crash_loop_pause());
    }

    #[test]
    fn backoff_window_survives_a_process_restart() {
        let installer = installed_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(1_000_000));

        let first = durable_manager_with(
            installer.clone(),
            store.clone(),
            clock.clone(),
            fixed_policy(),
        );
        let t0 = Instant::now();
        let _ = first.register_unexpected_daemon_exit(t0).expect("register");
        let _ = first
            .register_unexpected_daemon_exit(t0 + Duration::from_millis(10))
            .expect("register");
        // Third crash → Backoff(2 s) with the fixed policy.
        let decision = first
            .register_unexpected_daemon_exit(t0 + Duration::from_millis(20))
            .expect("register");
        assert_eq!(decision, CrashLoopDecision::Backoff(Duration::from_secs(2)));
        drop(first);

        // "Restart" 500 ms later (wall clock advanced): ~1.5 s of the
        // backoff window must still be in force.
        clock.set(1_000_500);
        let second = durable_manager_with(installer.clone(), store, clock, fixed_policy());
        let result = second
            .start_daemon_if_allowed(Instant::now())
            .expect("start");
        match result {
            DaemonLifecycleActionResult::RelaunchDeferred(remaining) => {
                assert!(
                    remaining > Duration::from_millis(1_300)
                        && remaining <= Duration::from_millis(1_500),
                    "expected ~1.5 s remaining, got {remaining:?}"
                );
            }
            other => panic!("expected RelaunchDeferred, got {other:?}"),
        }
        assert!(installer.operations().is_empty());
    }

    // --- check_daemon_health ---

    /// The fake installer with a start that can be made to fail.
    struct FailingStart {
        inner: Arc<InMemoryServiceInstaller>,
        fail: std::sync::atomic::AtomicBool,
    }

    impl vapor_platform::ServiceInstaller for FailingStart {
        fn install_and_enable(&self) -> Result<(), vapor_platform::ServiceInstallError> {
            self.inner.install_and_enable()
        }
        fn disable_and_uninstall(&self) -> Result<(), vapor_platform::ServiceInstallError> {
            self.inner.disable_and_uninstall()
        }
        fn start_daemon(&self) -> Result<(), vapor_platform::ServiceInstallError> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(vapor_platform::ServiceInstallError::Backend(Box::new(
                    std::io::Error::other("launchctl refused"),
                )));
            }
            self.inner.start_daemon()
        }
        fn stop_daemon(&self) -> Result<(), vapor_platform::ServiceInstallError> {
            self.inner.stop_daemon()
        }
        fn kill_daemon(&self) -> Result<(), vapor_platform::ServiceInstallError> {
            self.inner.stop_daemon()
        }
        fn status(&self) -> Result<ServiceStatus, vapor_platform::ServiceInstallError> {
            self.inner.status()
        }
        fn installed_environment(
            &self,
        ) -> Result<Vec<(String, String)>, vapor_platform::ServiceInstallError> {
            self.inner.installed_environment()
        }
        fn held_without_definition(&self) -> Result<bool, vapor_platform::ServiceInstallError> {
            self.inner.held_without_definition()
        }
    }

    #[test]
    fn a_manager_that_lives_long_sees_what_another_process_wrote() {
        let installer = installed_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(1_000_000));
        let t0 = Instant::now();
        // The headless supervisor: one manager, kept for the life of
        // its loop.
        let supervisor = durable_manager_with(
            installer.clone(),
            store.clone(),
            clock.clone(),
            check_policy(),
        );
        supervisor.start_daemon_if_allowed(t0).expect("start");
        assert_eq!(
            supervisor.check_daemon_health(t0).expect("check"),
            DaemonHealthCheckOutcome::Running
        );

        // `vapor service stop`: another process, another manager, the
        // same state file.
        durable_manager_with(
            installer.clone(),
            store.clone(),
            clock.clone(),
            check_policy(),
        )
        .stop_daemon_for_termination(t0)
        .expect("stop");
        let operations = installer.operations().len();

        // The supervisor's next tick: the user stopped the daemon, so
        // nothing crashed and nothing is started.
        assert_eq!(
            supervisor
                .check_daemon_health(t0 + Duration::from_secs(30))
                .expect("check"),
            DaemonHealthCheckOutcome::StoppedExpected
        );
        assert_eq!(installer.operations().len(), operations, "no start");
        let persisted = store.load().expect("load").expect("state");
        assert!(!persisted.daemon_should_be_running, "{persisted:?}");
        assert_eq!(persisted.consecutive_crashes, 0, "{persisted:?}");
    }

    #[test]
    fn a_crash_stays_counted_when_the_restart_fails() {
        let fake = installed_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(1_000_000));
        let manager = |fail: bool| {
            DaemonLifecycleManager::with_durable_state(
                Arc::new(FailingStart {
                    inner: fake.clone(),
                    fail: std::sync::atomic::AtomicBool::new(fail),
                }),
                Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true))),
                check_policy(),
                store.clone(),
                clock.clone(),
            )
            .expect("manager")
        };
        let t0 = Instant::now();
        manager(false).start_daemon_if_allowed(t0).expect("start");
        // The daemon dies.
        fake.set_status_for_testing(ServiceStatus::Stopped);

        // One `vapor service check` process: it counts the crash, and
        // its restart fails.
        manager(true)
            .check_daemon_health(t0)
            .expect_err("the start failed");
        let persisted = store.load().expect("load").expect("state");
        assert_eq!(persisted.consecutive_crashes, 1, "{persisted:?}");
        assert!(persisted.awaiting_restart, "{persisted:?}");

        // The next process tries the same restart again. It does not
        // count the same exit as a new, first crash.
        manager(true)
            .check_daemon_health(t0 + Duration::from_secs(30))
            .expect_err("the start failed again");
        assert_eq!(
            store
                .load()
                .expect("load")
                .expect("state")
                .consecutive_crashes,
            1
        );
        assert_eq!(
            manager(false)
                .check_daemon_health(t0 + Duration::from_secs(60))
                .expect("check"),
            DaemonHealthCheckOutcome::RestartedAfterCrash
        );
    }

    fn check_policy() -> CrashLoopPolicy {
        CrashLoopPolicy::new(
            Duration::from_secs(600),
            Duration::from_secs(2),
            Duration::from_secs(120),
            1,
            3,
        )
    }

    #[test]
    fn check_reports_running_daemon_as_healthy() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(0));
        let manager = durable_manager_with(installer.clone(), store, clock, check_policy());

        installer.set_status_for_testing(ServiceStatus::Running);
        let outcome = manager.check_daemon_health(Instant::now()).expect("check");
        assert_eq!(outcome, DaemonHealthCheckOutcome::Running);
    }

    #[test]
    fn check_reports_not_installed_service() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(0));
        let manager = durable_manager_with(installer.clone(), store, clock, check_policy());

        installer.set_status_for_testing(ServiceStatus::NotInstalled);
        let outcome = manager.check_daemon_health(Instant::now()).expect("check");
        assert_eq!(outcome, DaemonHealthCheckOutcome::NotInstalled);
    }

    /// Start at login turned off in `vapor.json` by hand leaves both
    /// jobs, so the supervisor goes on with its checks.
    #[test]
    fn an_acknowledged_pause_starts_nothing_while_start_at_login_is_off() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let manager = DaemonLifecycleManager::with_crash_loop_policy(
            installer.clone(),
            settings.clone(),
            check_policy(),
        );
        let t0 = Instant::now();
        let at = |seconds| t0 + Duration::from_secs(seconds);
        manager.bootstrap_if_needed(t0).expect("bootstrap");
        for second in 1..=60 {
            installer.set_status_for_testing(ServiceStatus::Stopped);
            manager.check_daemon_health(at(second)).expect("check");
        }
        assert!(manager.is_in_crash_loop_pause());
        let starts = || {
            let operations = installer.operations();
            operations.iter().filter(|name| **name == "start").count()
        };
        let before = starts();

        // The pause stays the state until it is acknowledged.
        settings.write(false).expect("key");
        for outcome in [
            manager.check_daemon_health(at(61)),
            manager.observe_daemon_health(at(61)),
        ] {
            assert_eq!(
                outcome.expect("outcome"),
                DaemonHealthCheckOutcome::CrashLoopPaused
            );
        }
        assert!(!manager.start_held_by_auto_launch(at(61)).expect("held"));
        manager
            .acknowledge_crash_loop_pause(at(61))
            .expect("acknowledge");
        assert!(!manager.is_in_crash_loop_pause());
        assert_eq!(
            manager.check_daemon_health(at(62)).expect("check"),
            DaemonHealthCheckOutcome::StoppedExpected
        );
        assert_eq!(
            manager.observe_daemon_health(at(62)).expect("observe"),
            DaemonHealthCheckOutcome::StoppedExpected
        );
        assert!(manager.start_held_by_auto_launch(at(62)).expect("held"));
        assert_eq!(starts(), before);

        // The setting is on again, and the next check does the start.
        settings.write(true).expect("key");
        assert_eq!(
            manager.check_daemon_health(at(63)).expect("check"),
            DaemonHealthCheckOutcome::RestartedAfterCrash
        );
        assert_eq!(starts(), before + 1);
    }

    #[test]
    fn a_crash_while_start_at_login_is_off_starts_nothing_and_is_not_lost() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let settings = Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true)));
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let manager = DaemonLifecycleManager::with_durable_state(
            installer.clone(),
            settings.clone(),
            check_policy(),
            store.clone(),
            Arc::new(FixedWallClock::at(0)),
        )
        .expect("durable manager");
        let t0 = Instant::now();
        manager.bootstrap_if_needed(t0).expect("bootstrap");
        settings.write(false).expect("key");
        assert_eq!(
            manager.check_daemon_health(t0).expect("check"),
            DaemonHealthCheckOutcome::Running
        );

        installer.set_status_for_testing(ServiceStatus::Stopped);
        for second in 1..=3 {
            let now = t0 + Duration::from_secs(second);
            for outcome in [
                manager.check_daemon_health(now),
                manager.observe_daemon_health(now),
            ] {
                assert_eq!(
                    outcome.expect("outcome"),
                    DaemonHealthCheckOutcome::StoppedExpected
                );
            }
        }
        assert_eq!(installer.status().expect("status"), ServiceStatus::Stopped);
        assert_eq!(store.current().expect("state").consecutive_crashes, 0);

        settings.write(true).expect("key");
        assert_eq!(
            manager
                .check_daemon_health(t0 + Duration::from_secs(4))
                .expect("check"),
            DaemonHealthCheckOutcome::RestartedAfterCrash
        );
        assert_eq!(store.current().expect("state").consecutive_crashes, 1);
    }

    /// A `vapor.json` that is damaged while the daemon is down must not
    /// keep it down.
    #[test]
    fn a_key_that_says_nothing_lets_the_check_restart_and_is_not_written() {
        struct Unreadable;
        impl AutoLaunchSettingStore for Unreadable {
            fn read(&self) -> Result<Option<bool>, JsonFileError> {
                Err(JsonFileError::Io(std::io::Error::other("damaged")))
            }
            fn write(&self, _: bool) -> Result<(), JsonFileError> {
                panic!("a check writes no setting");
            }
        }
        let missing = Arc::new(InMemoryAutoLaunchSettingStore::seeded(None));
        let settings: [Arc<dyn AutoLaunchSettingStore>; 2] =
            [missing.clone(), Arc::new(Unreadable)];
        for settings in settings {
            let installer = installed_installer();
            let manager = DaemonLifecycleManager::with_crash_loop_policy(
                installer.clone(),
                settings,
                check_policy(),
            );
            let t0 = Instant::now();
            manager.start_daemon_if_allowed(t0).expect("start");
            installer.set_status_for_testing(ServiceStatus::Stopped);
            assert_eq!(
                manager
                    .check_daemon_health(t0 + Duration::from_secs(1))
                    .expect("check"),
                DaemonHealthCheckOutcome::RestartedAfterCrash
            );
        }
        assert_eq!(missing.read().expect("key"), None);
    }

    #[test]
    fn observing_an_exit_counts_no_crash_and_starts_nothing() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(0));
        let manager = durable_manager_with(installer.clone(), store.clone(), clock, check_policy());

        let t0 = Instant::now();
        manager.bootstrap_if_needed(t0).expect("bootstrap");
        assert_eq!(
            manager.observe_daemon_health(t0).expect("observe"),
            DaemonHealthCheckOutcome::Running
        );

        // The daemon exits on its own. However often a surface looks,
        // the exit is the supervisor's to count and to answer.
        installer.set_status_for_testing(ServiceStatus::Stopped);
        for second in 1..=3 {
            let outcome = manager
                .observe_daemon_health(t0 + Duration::from_secs(second))
                .expect("observe");
            assert_eq!(
                outcome,
                DaemonHealthCheckOutcome::RestartDeferred(Duration::ZERO)
            );
        }
        assert_eq!(store.current().expect("state").consecutive_crashes, 0);
        assert_eq!(installer.status().expect("status"), ServiceStatus::Stopped);

        // The supervisor's check then counts it one time and restarts.
        let outcome = manager
            .check_daemon_health(t0 + Duration::from_secs(4))
            .expect("check");
        assert_eq!(outcome, DaemonHealthCheckOutcome::RestartedAfterCrash);
        assert_eq!(store.current().expect("state").consecutive_crashes, 1);

        // A stop on purpose reads as expected.
        manager
            .stop_daemon_for_termination(t0 + Duration::from_secs(5))
            .expect("stop");
        installer.set_status_for_testing(ServiceStatus::Stopped);
        assert_eq!(
            manager
                .observe_daemon_health(t0 + Duration::from_secs(6))
                .expect("observe"),
            DaemonHealthCheckOutcome::StoppedExpected
        );
    }

    #[test]
    fn replacing_a_daemon_leaves_it_meant_to_run_even_when_a_backoff_holds_the_start() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(0));
        let manager = durable_manager_with(installer.clone(), store.clone(), clock, check_policy());

        let t0 = Instant::now();
        manager.bootstrap_if_needed(t0).expect("bootstrap");
        // Two crashes: the second one puts a backoff on the next start.
        for second in [1, 2] {
            installer.set_status_for_testing(ServiceStatus::Stopped);
            manager
                .check_daemon_health(t0 + Duration::from_secs(second))
                .expect("check");
        }
        let crashes = store.current().expect("state").consecutive_crashes;
        assert!(
            manager
                .crash_loop_state(t0 + Duration::from_secs(2))
                .awaiting_restart,
            "the second crash waits for its backoff"
        );

        // An update replaces the daemon while that backoff runs. The
        // start is held, and the daemon stays meant to run.
        let result = manager
            .replace_daemon(t0 + Duration::from_secs(2))
            .expect("replace");
        assert!(
            matches!(result, DaemonLifecycleActionResult::RelaunchDeferred(_)),
            "{result:?}"
        );
        installer.set_status_for_testing(ServiceStatus::Stopped);
        let state = store.current().expect("state");
        assert!(state.daemon_should_be_running);
        assert!(matches!(
            manager
                .observe_daemon_health(t0 + Duration::from_secs(3))
                .expect("observe"),
            DaemonHealthCheckOutcome::RestartDeferred(_)
        ));

        // The check after the backoff starts it, and the stop of the
        // replacement was no crash.
        let outcome = manager
            .check_daemon_health(t0 + Duration::from_secs(60))
            .expect("check");
        assert_eq!(outcome, DaemonHealthCheckOutcome::RestartedAfterCrash);
        assert_eq!(store.current().expect("state").consecutive_crashes, crashes);
    }

    type Stop = Box<dyn Fn() -> Result<(), ServiceInstallError> + Send + Sync>;

    /// The fake installer with a stop of the test's own: what another
    /// process does while the stop runs, and how the stop ends.
    struct StopsAs {
        inner: Arc<InMemoryServiceInstaller>,
        stop: Stop,
    }

    impl ServiceInstaller for StopsAs {
        fn install_and_enable(&self) -> Result<(), ServiceInstallError> {
            self.inner.install_and_enable()
        }
        fn disable_and_uninstall(&self) -> Result<(), ServiceInstallError> {
            self.inner.disable_and_uninstall()
        }
        fn start_daemon(&self) -> Result<(), ServiceInstallError> {
            self.inner.start_daemon()
        }
        fn stop_daemon(&self) -> Result<(), ServiceInstallError> {
            (self.stop)()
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

    fn manager_that_stops(
        daemon: &Arc<InMemoryServiceInstaller>,
        store: &Arc<InMemoryLifecycleStateStore>,
        clock: &Arc<FixedWallClock>,
        stop: impl Fn() -> Result<(), ServiceInstallError> + Send + Sync + 'static,
    ) -> DaemonLifecycleManager {
        DaemonLifecycleManager::with_durable_state(
            Arc::new(StopsAs {
                inner: daemon.clone(),
                stop: Box::new(stop),
            }),
            Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(true))),
            check_policy(),
            store.clone(),
            clock.clone(),
        )
        .expect("manager")
    }

    #[test]
    fn a_start_that_the_guard_holds_hides_no_crash_from_the_next_check() {
        let installer = installed_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(0));
        let manager = durable_manager_with(installer.clone(), store.clone(), clock, check_policy());
        let t0 = Instant::now();
        manager.start_daemon_if_allowed(t0).expect("start");
        for _ in 0..2 {
            installer.set_status_for_testing(ServiceStatus::Running);
            manager.check_daemon_health(t0).expect("running");
            installer.set_status_for_testing(ServiceStatus::Stopped);
            manager.check_daemon_health(t0).expect("crash");
        }
        // The daemon runs again before the backoff ends, and it exits
        // once more. The start comes before the check that sees it.
        installer.set_status_for_testing(ServiceStatus::Running);
        manager.check_daemon_health(t0).expect("running");
        installer.set_status_for_testing(ServiceStatus::Stopped);
        let crashes = store.current().expect("state").consecutive_crashes;
        assert!(matches!(
            manager.start_daemon_if_allowed(t0).expect("start"),
            DaemonLifecycleActionResult::RelaunchDeferred(_)
        ));

        manager.check_daemon_health(t0).expect("check");
        assert_eq!(
            store.current().expect("state").consecutive_crashes,
            crashes + 1
        );
    }

    #[test]
    fn a_check_while_the_replaced_daemon_exits_makes_no_crash_of_the_exit() {
        let daemon = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(0));
        let supervisor =
            || durable_manager_with(daemon.clone(), store.clone(), clock.clone(), check_policy());
        let t0 = Instant::now();
        supervisor().bootstrap_if_needed(t0).expect("bootstrap");
        // Two crashes put a backoff on the next start, and the daemon
        // runs again before its end: something else started it.
        for second in [1, 2] {
            daemon.set_status_for_testing(ServiceStatus::Stopped);
            supervisor()
                .check_daemon_health(t0 + Duration::from_secs(second))
                .expect("check");
        }
        daemon.set_status_for_testing(ServiceStatus::Running);
        let replaced_at = t0 + Duration::from_secs(2);
        supervisor()
            .check_daemon_health(replaced_at)
            .expect("check");
        let crashes = store.current().expect("state").consecutive_crashes;

        let (daemon_job, other) = (daemon.clone(), supervisor());
        let manager = manager_that_stops(&daemon, &store, &clock, move || {
            assert_eq!(
                other.check_daemon_health(replaced_at).expect("check"),
                DaemonHealthCheckOutcome::Running
            );
            daemon_job.stop_daemon()
        });
        assert!(matches!(
            manager.replace_daemon(replaced_at).expect("replace"),
            DaemonLifecycleActionResult::RelaunchDeferred(_)
        ));

        let after = t0 + Duration::from_secs(60);
        assert_eq!(
            supervisor().check_daemon_health(after).expect("check"),
            DaemonHealthCheckOutcome::RestartedAfterCrash
        );
        let state = store.current().expect("state");
        assert_eq!(state.consecutive_crashes, crashes);
        assert_eq!(state.stop_requested_at_ms, None);
    }

    /// A daemon that runs, the state on disk, and its clock.
    fn running_daemon(
        now: Instant,
    ) -> (
        Arc<InMemoryServiceInstaller>,
        Arc<InMemoryLifecycleStateStore>,
        Arc<FixedWallClock>,
    ) {
        let daemon = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(0));
        durable_manager_with(daemon.clone(), store.clone(), clock.clone(), check_policy())
            .bootstrap_if_needed(now)
            .expect("bootstrap");
        (daemon, store, clock)
    }

    #[test]
    fn the_supervisor_leaves_the_start_of_a_restart_to_the_restart() {
        let t0 = Instant::now();
        let (daemon, store, clock) = running_daemon(t0);
        let other =
            durable_manager_with(daemon.clone(), store.clone(), clock.clone(), check_policy());
        let daemon_job = daemon.clone();
        let manager = manager_that_stops(&daemon, &store, &clock, move || {
            // The old daemon is gone, and the stop has not seen it yet.
            daemon_job.stop_daemon()?;
            assert_eq!(
                other.check_daemon_health(t0).expect("check"),
                DaemonHealthCheckOutcome::RestartDeferred(Duration::ZERO)
            );
            assert_eq!(daemon_job.status()?, ServiceStatus::Stopped);
            Ok(())
        });

        assert_eq!(
            manager.replace_daemon(t0).expect("replace"),
            DaemonLifecycleActionResult::Started
        );
        assert_eq!(daemon.operations(), ["install", "start", "stop", "start"]);
    }

    #[test]
    fn the_supervisor_ends_a_restart_whose_stop_failed() {
        // With auto-launch off too: somebody asked for this restart.
        for auto_launch in [true, false] {
            let t0 = Instant::now();
            let (daemon, store, clock) = running_daemon(t0);
            let manager = manager_that_stops(&daemon, &store, &clock, || {
                Err(ServiceInstallError::NotReached("no answer".to_string()))
            });
            manager.replace_daemon(t0).expect_err("the stop failed");
            assert_eq!(daemon.operations(), ["install", "start"]);

            // The old daemon exits late.
            daemon.set_status_for_testing(ServiceStatus::Stopped);
            let supervisor = DaemonLifecycleManager::with_durable_state(
                daemon,
                Arc::new(InMemoryAutoLaunchSettingStore::seeded(Some(auto_launch))),
                check_policy(),
                store.clone(),
                clock.clone(),
            )
            .expect("durable manager");
            let limit = service::RESTART_LIMIT_SECONDS;
            for (second, outcome) in [
                (
                    limit,
                    DaemonHealthCheckOutcome::RestartDeferred(Duration::ZERO),
                ),
                (limit + 1, DaemonHealthCheckOutcome::RestartedAfterCrash),
            ] {
                clock.set(second * 1_000);
                let now = t0 + Duration::from_secs(second);
                assert_eq!(
                    supervisor.observe_daemon_health(now).expect("observe"),
                    DaemonHealthCheckOutcome::RestartDeferred(Duration::ZERO)
                );
                assert_eq!(supervisor.check_daemon_health(now).expect("check"), outcome);
            }
            assert_eq!(store.current().expect("state").consecutive_crashes, 0);
        }
    }

    #[test]
    fn a_stop_that_the_user_asks_for_during_a_restart_wins() {
        let t0 = Instant::now();
        let (daemon, store, clock) = running_daemon(t0);
        let other =
            durable_manager_with(daemon.clone(), store.clone(), clock.clone(), check_policy());
        let manager = manager_that_stops(&daemon, &store, &clock, move || {
            other.stop_daemon_for_termination(t0).expect("stop");
            Ok(())
        });

        assert_eq!(
            manager.replace_daemon(t0).expect("replace"),
            DaemonLifecycleActionResult::Stopped
        );
        assert_eq!(daemon.status().expect("status"), ServiceStatus::Stopped);
        assert_eq!(
            manager
                .check_daemon_health(t0 + Duration::from_secs(60))
                .expect("check"),
            DaemonHealthCheckOutcome::StoppedExpected
        );
    }

    #[test]
    fn replacing_a_healthy_daemon_stops_and_starts_it() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(0));
        let manager = durable_manager_with(installer.clone(), store.clone(), clock, check_policy());
        let t0 = Instant::now();
        manager.bootstrap_if_needed(t0).expect("bootstrap");

        let result = manager
            .replace_daemon(t0 + Duration::from_secs(1))
            .expect("replace");
        assert_eq!(result, DaemonLifecycleActionResult::Started);
        assert_eq!(
            installer.operations(),
            ["install", "start", "stop", "start"]
        );
        let state = store.current().expect("state");
        assert!(state.daemon_should_be_running);
        assert_eq!(state.consecutive_crashes, 0);
        assert_eq!(
            manager
                .check_daemon_health(t0 + Duration::from_secs(2))
                .expect("check"),
            DaemonHealthCheckOutcome::Running
        );
    }

    #[test]
    fn check_does_not_count_an_expected_stop_as_a_crash() {
        let installer = installed_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(0));
        let manager = durable_manager_with(installer.clone(), store.clone(), clock, check_policy());

        let t0 = Instant::now();
        assert_eq!(
            manager.start_daemon_if_allowed(t0).expect("start"),
            DaemonLifecycleActionResult::Started
        );
        assert!(store.current().expect("state").daemon_should_be_running);
        manager
            .stop_daemon_for_termination(t0 + Duration::from_secs(1))
            .expect("stop");
        installer.set_status_for_testing(ServiceStatus::Stopped);

        let outcome = manager
            .check_daemon_health(t0 + Duration::from_secs(2))
            .expect("check");
        assert_eq!(outcome, DaemonHealthCheckOutcome::StoppedExpected);
        assert_eq!(store.current().expect("state").consecutive_crashes, 0);
        assert_eq!(
            installer.operations(),
            ["start", "stop"],
            "a stop the user asked for is not answered with a restart"
        );
    }

    #[test]
    fn a_daemon_that_is_slow_to_exit_after_a_stop_is_not_counted_as_a_crash() {
        let installer = installed_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(1_000_000));
        let manager = durable_manager_with(
            installer.clone(),
            store.clone(),
            clock.clone(),
            check_policy(),
        );

        let t0 = Instant::now();
        assert_eq!(
            manager.start_daemon_if_allowed(t0).expect("start"),
            DaemonLifecycleActionResult::Started
        );
        manager
            .stop_daemon_for_termination(t0 + Duration::from_secs(1))
            .expect("stop");
        // The daemon has not exited yet when another surface checks.
        installer.set_status_for_testing(ServiceStatus::Running);
        clock.set(1_005_000);
        let outcome = manager
            .check_daemon_health(t0 + Duration::from_secs(5))
            .expect("check");
        assert_eq!(outcome, DaemonHealthCheckOutcome::Running);
        assert!(
            !store.current().expect("state").daemon_should_be_running,
            "a daemon on its way out is not read as started by someone else"
        );

        // It exits: an expected stop, with no crash and no restart.
        installer.set_status_for_testing(ServiceStatus::Stopped);
        clock.set(1_020_000);
        let outcome = manager
            .check_daemon_health(t0 + Duration::from_secs(20))
            .expect("check");
        assert_eq!(outcome, DaemonHealthCheckOutcome::StoppedExpected);
        let state = store.current().expect("state");
        assert_eq!(state.consecutive_crashes, 0);
        assert_eq!(state.stop_requested_at_ms, None);
        assert_eq!(installer.operations(), ["start", "stop"], "no restart");

        // Long after a stop request, a daemon that runs was started by
        // someone, and is supervised again.
        assert_eq!(
            manager
                .start_daemon_if_allowed(t0 + Duration::from_secs(30))
                .expect("start"),
            DaemonLifecycleActionResult::Started
        );
        manager
            .stop_daemon_for_termination(t0 + Duration::from_secs(31))
            .expect("stop");
        installer.set_status_for_testing(ServiceStatus::Running);
        clock.set(1_020_000 + 600_000);
        manager
            .check_daemon_health(t0 + Duration::from_secs(700))
            .expect("check");
        assert!(store.current().expect("state").daemon_should_be_running);
    }

    #[test]
    fn check_restarts_immediately_on_first_unexpected_exit() {
        let installer = installed_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(10_000));
        let manager = durable_manager_with(installer.clone(), store.clone(), clock, check_policy());

        let t0 = Instant::now();
        manager.start_daemon_if_allowed(t0).expect("start");
        // Simulate the daemon dying.
        installer.set_status_for_testing(ServiceStatus::Stopped);

        let outcome = manager
            .check_daemon_health(t0 + Duration::from_secs(5))
            .expect("check");
        assert_eq!(outcome, DaemonHealthCheckOutcome::RestartedAfterCrash);
        assert_eq!(installer.operations(), vec!["start", "start"]);

        let state = store.current().expect("state");
        assert_eq!(state.consecutive_crashes, 1);
        assert!(!state.awaiting_restart);
        assert!(state.daemon_should_be_running);
    }

    #[test]
    fn check_defers_restart_during_backoff_and_restarts_after_it_elapses() {
        let installer = installed_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(10_000));
        let manager = durable_manager_with(installer.clone(), store.clone(), clock, check_policy());

        let t0 = Instant::now();
        manager.start_daemon_if_allowed(t0).expect("start");

        // Crash 1 → immediate restart.
        installer.set_status_for_testing(ServiceStatus::Stopped);
        assert_eq!(
            manager
                .check_daemon_health(t0 + Duration::from_secs(1))
                .expect("check"),
            DaemonHealthCheckOutcome::RestartedAfterCrash
        );

        // Crash 2 → Backoff(2 s): deferred, and NOT double-counted on a
        // second observation of the same exit.
        installer.set_status_for_testing(ServiceStatus::Stopped);
        let outcome = manager
            .check_daemon_health(t0 + Duration::from_secs(2))
            .expect("check");
        assert_eq!(
            outcome,
            DaemonHealthCheckOutcome::RestartDeferred(Duration::from_secs(2))
        );
        let observed_again = manager
            .check_daemon_health(t0 + Duration::from_secs(3))
            .expect("check");
        assert!(matches!(
            observed_again,
            DaemonHealthCheckOutcome::RestartDeferred(remaining)
                if remaining <= Duration::from_secs(1)
        ));
        assert_eq!(store.current().expect("state").consecutive_crashes, 2);

        // Backoff elapsed → the pending restart happens.
        let restarted = manager
            .check_daemon_health(t0 + Duration::from_secs(10))
            .expect("check");
        assert_eq!(restarted, DaemonHealthCheckOutcome::RestartedAfterCrash);
        assert_eq!(
            installer.operations(),
            vec!["start", "start", "start"],
            "initial start + crash-1 restart + post-backoff restart"
        );
    }

    #[test]
    fn check_pauses_after_repeated_crashes_and_restarts_only_after_acknowledge() {
        let installer = installed_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(10_000));
        let manager = durable_manager_with(installer.clone(), store.clone(), clock, check_policy());

        let t0 = Instant::now();
        manager.start_daemon_if_allowed(t0).expect("start");

        // Crash 1: restart. Crash 2: backoff, then restart. Crash 3:
        // paused (policy pauses on the 3rd crash in the window).
        installer.set_status_for_testing(ServiceStatus::Stopped);
        let _ = manager
            .check_daemon_health(t0 + Duration::from_secs(1))
            .expect("check");
        installer.set_status_for_testing(ServiceStatus::Stopped);
        let _ = manager
            .check_daemon_health(t0 + Duration::from_secs(2))
            .expect("check");
        let _ = manager
            .check_daemon_health(t0 + Duration::from_secs(10))
            .expect("check");
        installer.set_status_for_testing(ServiceStatus::Stopped);
        let outcome = manager
            .check_daemon_health(t0 + Duration::from_secs(11))
            .expect("check");
        assert_eq!(outcome, DaemonHealthCheckOutcome::CrashLoopPaused);
        assert!(manager.is_in_crash_loop_pause());

        // Still paused on later ticks; no restart attempts.
        let still_paused = manager
            .check_daemon_health(t0 + Duration::from_secs(500))
            .expect("check");
        assert_eq!(still_paused, DaemonHealthCheckOutcome::CrashLoopPaused);

        // Acknowledge → the next tick restarts.
        manager
            .acknowledge_crash_loop_pause(t0 + Duration::from_secs(600))
            .expect("acknowledge");
        let restarted = manager
            .check_daemon_health(t0 + Duration::from_secs(601))
            .expect("check");
        assert_eq!(restarted, DaemonHealthCheckOutcome::RestartedAfterCrash);
    }

    #[test]
    fn check_clears_pending_restart_bookkeeping_when_daemon_reappears() {
        let installer = installed_installer();
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(10_000));
        let manager = durable_manager_with(installer.clone(), store.clone(), clock, check_policy());

        let t0 = Instant::now();
        assert_eq!(
            manager.start_daemon_if_allowed(t0).expect("start"),
            DaemonLifecycleActionResult::Started
        );
        installer.set_status_for_testing(ServiceStatus::Stopped);
        assert_eq!(
            manager
                .check_daemon_health(t0 + Duration::from_secs(1))
                .expect("check"),
            DaemonHealthCheckOutcome::RestartedAfterCrash
        );
        installer.set_status_for_testing(ServiceStatus::Stopped);
        assert!(matches!(
            manager
                .check_daemon_health(t0 + Duration::from_secs(2))
                .expect("check"),
            DaemonHealthCheckOutcome::RestartDeferred(_)
        ));
        assert!(
            store.current().expect("state").awaiting_restart,
            "the second crash waits for its backoff"
        );

        // Someone starts it by hand while the backoff runs.
        installer.set_status_for_testing(ServiceStatus::Running);
        let outcome = manager
            .check_daemon_health(t0 + Duration::from_secs(3))
            .expect("check");
        assert_eq!(outcome, DaemonHealthCheckOutcome::Running);
        let state = store.current().expect("state");
        assert!(!state.awaiting_restart);
        assert!(state.daemon_should_be_running);

        // The wait is gone: the next exit is a crash of its own, counted
        // as one, and not the end of the backoff of the one before.
        installer.set_status_for_testing(ServiceStatus::Stopped);
        assert_eq!(
            manager
                .check_daemon_health(t0 + Duration::from_secs(60))
                .expect("check"),
            DaemonHealthCheckOutcome::CrashLoopPaused
        );
        assert_eq!(store.current().expect("state").consecutive_crashes, 3);
    }

    #[test]
    fn crash_loop_state_snapshot_reflects_bookkeeping() {
        let installer = Arc::new(InMemoryServiceInstaller::new(descriptor()));
        let store = Arc::new(InMemoryLifecycleStateStore::new());
        let clock = Arc::new(FixedWallClock::at(42_000));
        let manager = durable_manager_with(installer, store, clock, fixed_policy());

        let t0 = Instant::now();
        let snapshot = manager.crash_loop_state(t0);
        assert_eq!(snapshot.consecutive_crashes, 0);
        assert_eq!(snapshot.last_crash_at_ms, None);
        assert!(!snapshot.paused);

        manager
            .register_unexpected_daemon_exit(t0)
            .expect("register");
        let snapshot = manager.crash_loop_state(t0 + Duration::from_secs(1));
        assert_eq!(snapshot.consecutive_crashes, 1);
        assert_eq!(snapshot.last_crash_at_ms, Some(42_000));
    }
}
