//! `vapor run [--foreground]`: start the daemon.
//!
//! The daemon is the `vapord` next to this CLI (its sibling in a build
//! directory, `Contents/MacOS/vapord` in the app). `vapor run` becomes
//! that program, so every daemon of an install is one binary. On macOS
//! that is what lets it read the sign-in: a keychain item names the
//! one binary that made it, and `vapord` makes it.
//!
//! A CLI with no `vapord` next to it (a build of the CLI alone) runs
//! the daemon in its own process through
//! `vapor_daemon::bootstrap::run_daemon`, the same composition
//! `vapord` uses (singleton lock → configuration → durable state DB →
//! runtime → IPC → tick loop). Either way it exits non-zero when
//! another daemon, or a `vapor` command for a moment, holds the lock of
//! this `VAPOR_DIR`.
//!

use std::error::Error;
use std::fmt::{self, Display};

use vapor_daemon::bootstrap::{self, BootstrapError};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RunOptions {
    /// The `--foreground` flag is currently a no-op marker: the daemon
    /// always runs in-process here. Reserved for the day we add a true
    /// `--background` mode that double-forks.
    pub foreground: bool,
}

#[derive(Debug)]
pub enum RunError {
    Bootstrap(BootstrapError),
    /// The `vapord` next to this CLI could not be started.
    DaemonBinary(std::path::PathBuf, std::io::Error),
}

impl Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bootstrap(error) => write!(f, "{error}"),
            Self::DaemonBinary(path, error) => {
                write!(f, "cannot start {}: {error}", path.display())
            }
        }
    }
}

impl Error for RunError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Bootstrap(error) => Some(error),
            Self::DaemonBinary(_, error) => Some(error),
        }
    }
}

pub fn run(_options: RunOptions) -> Result<(), RunError> {
    if let Some(daemon) = daemon_next_to_this_cli() {
        // Returns only when `vapord` could not be started.
        let error = vapor_platform::process::become_program(&daemon, &[]);
        return Err(RunError::DaemonBinary(daemon, error));
    }
    bootstrap::run_daemon().map_err(RunError::Bootstrap)
}

/// The `vapord` of this build or of this app. A `vapord` on the `PATH`
/// is another install, and is never started in place of this one.
fn daemon_next_to_this_cli() -> Option<std::path::PathBuf> {
    use super::daemon_binary::{DaemonBinarySource, cli_path, locate_from};
    locate_from(cli_path().as_deref(), None)
        .filter(|daemon| {
            matches!(
                daemon.source,
                DaemonBinarySource::Sibling | DaemonBinarySource::Bundled
            )
        })
        .map(|daemon| daemon.path)
}
