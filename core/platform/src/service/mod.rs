//! Per-OS service installer trait and the native impls: a LaunchAgent
//! on macOS, a systemd user unit on Linux.
//!
//! See `docs/architecture/platform-abstractions.md` §`ServiceInstaller`.

use std::error::Error;
use std::fmt::{self, Display};
use std::path::PathBuf;

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod account_home;
pub mod contract;
mod fake;
pub use fake::InMemoryServiceInstaller;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::NativeServiceInstaller;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{NativeServiceInstaller, enable_linger, linger_enabled};

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::NativeServiceInstaller;

/// Per-OS daemon descriptor. Captures the bits every installer needs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceDescriptor {
    /// Reverse-DNS service identifier, e.g. `sh.arn.vapor.daemon`.
    pub label: String,
    /// Absolute path to the daemon binary. Per AGENTS.md §7.2 this is
    /// always the bundled sibling `Contents/MacOS/vapord` on macOS.
    pub executable_path: PathBuf,
    /// Arguments passed to the daemon at start.
    pub arguments: Vec<String>,
    /// Environment variables to forward to the daemon process.
    pub environment: Vec<(String, String)>,
    /// Where the daemon's stdout should land (per the launchagent policy).
    pub stdout_path: Option<PathBuf>,
    /// Where the daemon's stderr should land.
    pub stderr_path: Option<PathBuf>,
    /// Whether the service manager restarts the process itself when it
    /// exits. False for the daemon (restart decisions belong to the
    /// crash-loop guard); true for the supervisor, which is what
    /// applies that guard.
    pub keep_alive: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServiceStatus {
    /// Service definition is not registered with the OS.
    NotInstalled,
    /// Service is registered but not currently running.
    Stopped,
    /// Service is registered and running.
    Running,
    /// Service is registered, stopped, and `core/lifecycle::CrashLoopGuard`
    /// has paused auto-restart pending user acknowledgement.
    CrashLoopPaused,
}

#[derive(Debug)]
pub enum ServiceInstallError {
    /// The daemon binary referenced by [`ServiceDescriptor::executable_path`]
    /// is missing or not executable.
    InvalidExecutable { path: PathBuf, reason: String },
    /// The OS-native installer call returned a non-zero exit code or
    /// otherwise failed.
    Backend(Box<dyn Error + Send + Sync>),
    /// Operation is not supported on the current OS yet (the native
    /// implementation has not landed).
    Unsupported(&'static str),
    /// The service manager of this account is out of reach from this
    /// process, and why: `HOME` is not the home of the account, so a
    /// definition would land where the service manager never reads it.
    NotReached(String),
    /// The job belongs to another install, or to none that can be
    /// proven, and why. Nothing was asked of the service manager.
    NotThisInstall(String),
}

impl Display for ServiceInstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidExecutable { path, reason } => {
                write!(f, "invalid daemon executable {}: {reason}", path.display())
            }
            Self::Backend(error) => write!(f, "service installer backend failed: {error}"),
            Self::Unsupported(reason) => write!(f, "service installer not supported: {reason}"),
            Self::NotReached(reason) => {
                write!(f, "the service manager was not reached: {reason}")
            }
            Self::NotThisInstall(reason) => f.write_str(reason),
        }
    }
}

impl Error for ServiceInstallError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Backend(error) => Some(&**error),
            _ => None,
        }
    }
}

pub trait ServiceInstaller: Send + Sync {
    /// Registers the job with the service manager. After an install
    /// the job is registered and may or may not run: a caller that
    /// needs it to run starts it. An install of the definition that is
    /// already registered keeps the job and the process of a job that
    /// runs.
    fn install_and_enable(&self) -> Result<(), ServiceInstallError>;
    /// Removes the job from the service manager, which starts it no
    /// more. An uninstall of a job that is not installed succeeds.
    fn disable_and_uninstall(&self) -> Result<(), ServiceInstallError>;
    /// Starts the process of an installed job. A start of a job that
    /// runs keeps its process.
    fn start_daemon(&self) -> Result<(), ServiceInstallError>;
    /// Asks the daemon to stop and waits for its process to go. A
    /// daemon that does not go within the wait is killed, so a stop
    /// never leaves a process behind that holds the job and syncs
    /// nothing. A stop of a job that is not installed succeeds.
    fn stop_daemon(&self) -> Result<(), ServiceInstallError>;
    /// Ends the daemon's process at once, with no request to stop: for
    /// a daemon that holds its job and no longer answers.
    fn kill_daemon(&self) -> Result<(), ServiceInstallError>;
    fn status(&self) -> Result<ServiceStatus, ServiceInstallError>;
    /// The environment that the installed definition of the job holds,
    /// read back from the service manager's file. Empty when no job is
    /// installed. A later install reads it so that it does not drop
    /// what an earlier install put there.
    fn installed_environment(&self) -> Result<Vec<(String, String)>, ServiceInstallError>;
    /// Whether the service manager holds the job while its definition
    /// is not on disk. Such a job can belong to any install, so no
    /// install may act on it.
    fn held_without_definition(&self) -> Result<bool, ServiceInstallError>;
}
