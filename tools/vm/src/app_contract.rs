//! The device behind the contract of `AppInstall` in a guest: the real
//! app, its installer, and the package database. `vapor-service-contract
//! app` runs the contract on it, in scenario V97.
//!
//! The contract installs and removes the app of the machine that it runs
//! on, so it passes the same guard as the contract of the service.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use vapor_e2e::wait::wait_until;
use vapor_platform::NativeAppInstall;
use vapor_platform::app_install::contract::AppInstallHost;
use vapor_platform::app_install::{AppInstall, AppProcess};
use vapor_shared::constants::install as names;

use crate::scenario::{CLOUD_ROOT, LOCAL_ROOT};
use crate::service_contract::check_machine;

/// How long the app of a guest gets to start.
const PATIENCE: Duration = Duration::from_secs(90);

/// Where the app goes when a link takes its place.
const APART: &str = "/Users/Shared/vapor-vm-apart";

/// The executables that make an app whole.
const EXECUTABLES: [&str; 4] = [
    "Contents/MacOS/Vapor",
    "Contents/MacOS/vapord",
    "Contents/Helpers/vapor",
    "Contents/Helpers/vapors",
];

/// The install of a guest. It exists only where [`check_machine`]
/// passes.
pub struct NativeAppHost {
    app: NativeAppInstall,
    installer: PathBuf,
    /// Why an install failed. Each point installs, so the ones after it
    /// would wait for the same thing again.
    failed: RefCell<Option<String>>,
}

impl NativeAppHost {
    /// Fails unless this machine is a virtual Mac, so no caller removes
    /// the app of a contributor's Mac.
    pub fn new(installer: PathBuf) -> Result<Self, String> {
        check_machine()?;
        // A guest only: the line above refuses any other machine.
        #[allow(clippy::disallowed_methods)]
        let app = NativeAppInstall::for_current_user().map_err(|error| error.to_string())?;
        Ok(Self {
            app,
            installer,
            failed: RefCell::default(),
        })
    }

    fn install_and_start(&self) -> Result<(), String> {
        self.app.end_app().map_err(|error| error.to_string())?;
        // What an earlier point put at the places of the install.
        root(&[
            "/bin/rm",
            "-rf",
            names::MACOS_COMMAND_PATH,
            names::MACOS_APP_PATH,
            APART,
        ])?;
        let installer = self.installer.display().to_string();
        root(&["/usr/sbin/installer", "-pkg", &installer, "-target", "/"])?;
        run(&[
            "/usr/bin/defaults",
            "write",
            names::MACOS_BUNDLE_ID,
            "contract",
            "-bool",
            "true",
        ])?;
        // An app with no profile opens its setup, and registers nothing
        // before Start.
        run(&[
            "/bin/sh",
            "-c",
            &format!(
                "/bin/mkdir -p \"$HOME/{LOCAL_ROOT}\" \"$HOME/{CLOUD_ROOT}\" \
                 && {command} config set localRoot \"$HOME/{LOCAL_ROOT}\" \
                 && {command} config set cloudRoot \"$HOME/{CLOUD_ROOT}\"",
                command = names::MACOS_COMMAND_PATH
            ),
        ])?;
        wait_until(PATIENCE, "the app to run", || {
            let runs = || {
                self.app
                    .look()
                    .is_ok_and(|look| look.app_process == AppProcess::Runs)
            };
            runs() || (run(&["/usr/bin/open", names::MACOS_APP_PATH]).is_ok() && runs())
        })
        .map_err(|failure| failure.to_string())?;
        wait_until(PATIENCE, "the app to register its login item", || {
            self.login_item_registered()
        })
        .map_err(|failure| failure.to_string())
    }
}

impl AppInstallHost for NativeAppHost {
    type Install = NativeAppInstall;

    fn app_install(&self) -> &Self::Install {
        &self.app
    }

    fn install(&self) -> Result<(), String> {
        if let Some(why) = &*self.failed.borrow() {
            return Err(format!("not tried again after: {why}"));
        }
        self.install_and_start()
            .inspect_err(|why| *self.failed.borrow_mut() = Some(why.clone()))
    }

    /// `sfltool` prints the records of the background task manager of
    /// macOS; the record of an app ends with its bundle identifier, a few
    /// lines after its disposition.
    fn login_item_registered(&self) -> bool {
        run(&[
            "/bin/sh",
            "-c",
            &format!(
                "/usr/bin/sudo -n /usr/bin/sfltool dumpbtm 2>/dev/null \
                 | grep -B6 'Bundle Identifier: {}$' | grep -q 'Disposition: \\[enabled'",
                names::MACOS_BUNDLE_ID
            ),
        ])
        .is_ok()
    }

    fn put_another_command(&self) -> Result<(), String> {
        root(&["/bin/rm", "-f", names::MACOS_COMMAND_PATH])?;
        root(&["/bin/cp", "/usr/bin/true", names::MACOS_COMMAND_PATH])
    }

    fn put_the_app_behind_a_link(&self) -> Result<(), String> {
        root(&["/bin/mkdir", "-p", APART])?;
        root(&["/bin/mv", names::MACOS_APP_PATH, APART])?;
        let apart = format!("{APART}/Vapor.app");
        root(&["/bin/ln", "-s", &apart, names::MACOS_APP_PATH])
    }

    fn the_app_behind_the_link_is_whole(&self) -> bool {
        let app = Path::new(APART).join("Vapor.app");
        EXECUTABLES
            .iter()
            .all(|executable| app.join(executable).is_file())
    }
}

/// Runs a command as root. The account of a guest gets the rights with
/// no password.
fn root(command: &[&str]) -> Result<(), String> {
    run(&[&["/usr/bin/sudo", "-n"], command].concat())
}

fn run(command: &[&str]) -> Result<(), String> {
    let output = Command::new(command[0])
        .args(&command[1..])
        .output()
        .map_err(|error| format!("cannot run {}: {error}", command[0]))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "`{}` ended with {}: {}",
        command.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}
