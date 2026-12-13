//! What the install package of Vapor puts on a device outside the
//! runtime directory, and how `vapor uninstall` removes it.
//!
//! See `docs/architecture/platform-abstractions.md` §`AppInstall`. On
//! macOS that is the app in `/Applications`, the command that links to
//! the CLI inside it, the record of the package, and the preferences of
//! the app (`macos.rs`). Linux and Windows ship no package yet, so their
//! `NativeAppInstall` refuses with [`AppInstallError::Unsupported`].

use std::error::Error;
use std::fmt::{self, Display};
use std::path::{Path, PathBuf};

pub mod contract;
mod fake;
pub use fake::InMemoryAppInstall;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_dialog;
#[cfg(target_os = "macos")]
pub use macos::NativeAppInstall;

#[cfg(not(target_os = "macos"))]
mod unsupported;
#[cfg(not(target_os = "macos"))]
pub use unsupported::NativeAppInstall;

/// The CLI inside the app that the package installs, or `None` where
/// Vapor has no package.
pub fn installed_cli() -> Option<&'static Path> {
    cfg!(target_os = "macos")
        .then(|| Path::new(vapor_shared::constants::install::MACOS_INSTALLED_CLI_PATH))
}

/// The home folder of the account that runs this process, whatever
/// `HOME` says.
pub fn account_home() -> Result<PathBuf, String> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        crate::service::account_home::account_home()
    }
    #[cfg(target_os = "windows")]
    {
        vapor_shared::runtime_paths::home_directory()
            .ok_or_else(|| "this account has no home folder".to_string())
    }
}

/// Whether the account that runs this process is `root`.
pub fn runs_as_root() -> bool {
    #[cfg(unix)]
    {
        current_uid() == 0
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: `getuid` never fails and takes no argument.
    #[allow(unsafe_code)]
    unsafe {
        libc::getuid()
    }
}

/// What is at the place of the `vapor` command on the `PATH`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Command {
    #[default]
    Absent,
    /// The link to the CLI inside an app of Vapor.
    OfTheApp,
    /// Something else, which Vapor did not put there.
    OfAnotherProgram,
}

/// Whether the app of this account runs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AppProcess {
    #[default]
    None,
    Runs,
    /// The app runs, and it started this process.
    StartedThis,
}

/// What one look found.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Look {
    pub app: bool,
    pub command: Command,
    pub package_record: bool,
    pub preferences: bool,
    pub app_process: AppProcess,
    /// Vapor runs from the installed app for another account.
    pub runs_for_another_account: bool,
    /// Another person has an account on this device.
    pub other_accounts: bool,
}

impl Look {
    /// Whether anything is there that takes administrator rights to
    /// remove.
    pub fn needs_an_administrator(&self) -> bool {
        self.app || self.command == Command::OfTheApp || self.package_record
    }
}

/// Where the password of an administrator is asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AskAt {
    /// The terminal of this process. An account that gets the rights
    /// with no password needs no terminal.
    Terminal,
    /// A dialog of the OS.
    Dialog,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AppInstallError {
    /// The person closed the question for the password.
    Cancelled,
    /// The terminal question gave no administrator rights, and why.
    Refused(String),
    /// The dialog did not work, and why. A terminal still does.
    NoDialog(String),
    /// A step failed, and why. What is left shows in the next look.
    Failed(String),
    /// `HOME` is not the home of the account, so the preferences and
    /// the app of another account than the one that runs this process
    /// would be meant.
    NotReached(String),
    /// Vapor has no package on this OS yet.
    Unsupported(&'static str),
}

impl Display for AppInstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => {
                f.write_str("the question for the administrator password was closed")
            }
            Self::Refused(reason)
            | Self::NoDialog(reason)
            | Self::Failed(reason)
            | Self::NotReached(reason) => f.write_str(reason),
            Self::Unsupported(reason) => f.write_str(reason),
        }
    }
}

impl Error for AppInstallError {}

pub trait AppInstall: Send + Sync {
    /// What is on the device now. Reads only.
    fn look(&self) -> Result<Look, AppInstallError>;
    /// Ends the app of this account, and returns when its process is
    /// gone. Never the app that started this process. Succeeds when no
    /// app runs.
    fn end_app(&self) -> Result<(), AppInstallError>;
    /// Removes the login item of the app of this account, and says
    /// whether there was one. Only the app itself can remove it, so the
    /// app does it, with no window. Changes nothing else.
    fn remove_login_item(&self) -> Result<bool, AppInstallError>;
    /// Removes the preferences of the app of this account. Succeeds
    /// when there are none.
    fn remove_preferences(&self) -> Result<(), AppInstallError>;
    /// Asks for administrator rights, and returns when it has them. It
    /// changes nothing on the device: the caller asks first, so that a
    /// person who closes the question still has the whole install.
    fn authorize(&self, ask: AskAt) -> Result<Box<dyn AuthorizedRemoval>, AppInstallError>;
}

/// Administrator rights for one removal, and for nothing else. A value
/// that is dropped gives the rights back and removes nothing, and so
/// does a process that ends while it holds one.
pub trait AuthorizedRemoval {
    /// Removes the record of the package, then the command when it
    /// leads into an app of Vapor, then the app. Succeeds with any of
    /// them absent. An app that is a link is removed as a link.
    fn remove(self: Box<Self>) -> Result<(), AppInstallError>;
}
