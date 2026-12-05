//! Which install a registered job serves.
//!
//! The labels of the jobs are the same for every install of one
//! account: a dev checkout, a test sandbox, and the real install all
//! name `sh.arn.vapor.daemon`. A command of one install must never
//! stop, replace, or remove the job of another. [`OwnedInstaller`] reads
//! the runtime directory that the definition of the job names, and lets
//! a command act on the job only when that directory is its own.

use std::path::PathBuf;
use std::sync::Arc;

use vapor_platform::{ServiceInstallError, ServiceInstaller, ServiceStatus};
use vapor_shared::constants;
use vapor_shared::runtime_paths::same_directory;

/// The install that a job serves, as this install sees it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum JobOwner {
    /// No definition, and the service manager does not hold the label.
    Nobody,
    /// The definition names the runtime directory of this install.
    ThisInstall,
    /// The definition names this other runtime directory.
    OtherInstall(PathBuf),
    /// Nothing proves which install the job serves. Holds why, and how
    /// a person removes the job.
    Unproven(String),
}

impl JobOwner {
    /// The line for a command that leaves the job in place because it
    /// is not this install's: `None` when it is, or when there is none.
    pub fn left_in_place(&self) -> Option<String> {
        match self {
            Self::Nobody | Self::ThisInstall => None,
            Self::OtherInstall(directory) => Some(format!(
                "the service on this device belongs to the install at {}; it stays",
                directory.display()
            )),
            Self::Unproven(reason) => Some(reason.clone()),
        }
    }

    /// Why this install may not act on the job: `None` when it may.
    pub fn refusal(&self) -> Option<String> {
        match self {
            Self::Nobody | Self::ThisInstall => None,
            Self::OtherInstall(directory) => Some(format!(
                "the service on this device belongs to the install at {}; remove it there \
                 first with `{}={} vapor service uninstall`",
                directory.display(),
                constants::env::VAPOR_DIR,
                directory.display()
            )),
            Self::Unproven(reason) => Some(reason.clone()),
        }
    }
}

/// A [`ServiceInstaller`] that acts on the job only for the install
/// that the job serves.
///
/// - An install goes ahead when the job is this install's or there is
///   none.
/// - An uninstall, a stop, and a kill go ahead on a job of this
///   install, and do nothing when there is no job.
/// - On a job of another install, or one whose install is not proven,
///   every change is refused with [`ServiceInstallError::NotThisInstall`],
///   and no command reaches the service manager. The status reads as
///   not installed, for this install.
pub struct OwnedInstaller {
    inner: Arc<dyn ServiceInstaller>,
    label: String,
    directory: PathBuf,
    default_directory: PathBuf,
    manual_removal: String,
}

impl OwnedInstaller {
    /// `directory` is the runtime directory of this install. A
    /// definition with no `VAPOR_DIR` serves `default_directory`: the
    /// daemon of such a job uses the default. `manual_removal` is the
    /// command that removes the job by hand, for a job that the service
    /// manager holds with no definition.
    pub fn new(
        inner: Arc<dyn ServiceInstaller>,
        label: impl Into<String>,
        directory: PathBuf,
        default_directory: PathBuf,
        manual_removal: impl Into<String>,
    ) -> Self {
        Self {
            inner,
            label: label.into(),
            directory,
            default_directory,
            manual_removal: manual_removal.into(),
        }
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    /// The installer that this one guards.
    pub fn inner(&self) -> &dyn ServiceInstaller {
        self.inner.as_ref()
    }

    /// The install that the job serves.
    pub fn owner(&self) -> Result<JobOwner, ServiceInstallError> {
        self.assess().map(|(owner, _)| owner)
    }

    /// The owner, and the status of the job as the service manager
    /// reports it.
    fn assess(&self) -> Result<(JobOwner, ServiceStatus), ServiceInstallError> {
        if self.inner.held_without_definition()? {
            let owner = JobOwner::Unproven(format!(
                "the service manager holds {} with no definition on disk, so Vapor cannot tell \
                 which install it serves; remove it by hand with `{}`",
                self.label, self.manual_removal
            ));
            return Ok((owner, ServiceStatus::NotInstalled));
        }
        let status = self.inner.status()?;
        if status == ServiceStatus::NotInstalled {
            return Ok((JobOwner::Nobody, status));
        }
        let environment = match self.inner.installed_environment() {
            Ok(environment) => environment,
            Err(error) => {
                let owner = JobOwner::Unproven(format!(
                    "the definition of {} cannot be read ({error}), so Vapor cannot tell which \
                     install it serves",
                    self.label
                ));
                return Ok((owner, status));
            }
        };
        let served = environment
            .iter()
            .find(|(name, _)| name == constants::env::VAPOR_DIR)
            .map(|(_, value)| PathBuf::from(value))
            .unwrap_or_else(|| self.default_directory.clone());
        let owner = if same_directory(&served, &self.directory) {
            JobOwner::ThisInstall
        } else {
            JobOwner::OtherInstall(served)
        };
        Ok((owner, status))
    }

    /// The owner, when this install may act on the job.
    fn permitted(&self) -> Result<JobOwner, ServiceInstallError> {
        let owner = self.owner()?;
        match owner.refusal() {
            Some(reason) => Err(ServiceInstallError::NotThisInstall(reason)),
            None => Ok(owner),
        }
    }

    /// Runs `change` on a job of this install. With no job there is
    /// nothing to change.
    fn on_this_install(
        &self,
        change: impl FnOnce(&dyn ServiceInstaller) -> Result<(), ServiceInstallError>,
    ) -> Result<(), ServiceInstallError> {
        match self.permitted()? {
            JobOwner::ThisInstall => change(self.inner.as_ref()),
            _ => Ok(()),
        }
    }
}

impl ServiceInstaller for OwnedInstaller {
    fn install_and_enable(&self) -> Result<(), ServiceInstallError> {
        self.permitted()?;
        self.inner.install_and_enable()
    }

    fn disable_and_uninstall(&self) -> Result<(), ServiceInstallError> {
        self.on_this_install(|inner| inner.disable_and_uninstall())
    }

    fn start_daemon(&self) -> Result<(), ServiceInstallError> {
        self.permitted()?;
        self.inner.start_daemon()
    }

    fn stop_daemon(&self) -> Result<(), ServiceInstallError> {
        self.on_this_install(|inner| inner.stop_daemon())
    }

    fn kill_daemon(&self) -> Result<(), ServiceInstallError> {
        self.on_this_install(|inner| inner.kill_daemon())
    }

    fn status(&self) -> Result<ServiceStatus, ServiceInstallError> {
        Ok(match self.assess()? {
            (JobOwner::ThisInstall, status) => status,
            _ => ServiceStatus::NotInstalled,
        })
    }

    fn installed_environment(&self) -> Result<Vec<(String, String)>, ServiceInstallError> {
        match self.owner()? {
            JobOwner::ThisInstall => self.inner.installed_environment(),
            _ => Ok(Vec::new()),
        }
    }

    fn held_without_definition(&self) -> Result<bool, ServiceInstallError> {
        self.inner.held_without_definition()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_platform::{InMemoryServiceInstaller, ServiceDescriptor};

    const REMOVAL: &str = "launchctl bootout gui/501/sh.arn.vapor.test";

    fn fake(directory: &str) -> Arc<InMemoryServiceInstaller> {
        Arc::new(InMemoryServiceInstaller::new(ServiceDescriptor {
            label: "sh.arn.vapor.test".to_string(),
            executable_path: PathBuf::from("/usr/bin/false"),
            arguments: vec![],
            environment: vec![(constants::env::VAPOR_DIR.to_string(), directory.to_string())],
            stdout_path: None,
            stderr_path: None,
            keep_alive: false,
        }))
    }

    fn owned(inner: &Arc<InMemoryServiceInstaller>, directory: &str) -> OwnedInstaller {
        OwnedInstaller::new(
            inner.clone(),
            "sh.arn.vapor.test",
            PathBuf::from(directory),
            PathBuf::from("/home/ada/.vapor"),
            REMOVAL,
        )
    }

    fn refused(result: Result<(), ServiceInstallError>) -> String {
        match result {
            Err(ServiceInstallError::NotThisInstall(reason)) => reason,
            other => panic!("not refused: {other:?}"),
        }
    }

    #[test]
    fn a_job_of_this_install_takes_every_change() {
        let inner = fake("/home/ada/.vapor");
        let installer = owned(&inner, "/home/ada/.vapor");
        installer.install_and_enable().expect("install");
        assert_eq!(installer.owner().expect("owner"), JobOwner::ThisInstall);
        installer.start_daemon().expect("start");
        assert_eq!(installer.status().expect("status"), ServiceStatus::Running);
        installer.stop_daemon().expect("stop");
        installer.disable_and_uninstall().expect("uninstall");
        assert_eq!(
            inner.operations(),
            vec!["install", "start", "stop", "uninstall"]
        );
        assert_eq!(installer.owner().expect("owner"), JobOwner::Nobody);
    }

    #[test]
    fn with_no_job_a_removal_reaches_no_service_manager() {
        let inner = fake("/home/ada/.vapor");
        let installer = owned(&inner, "/home/ada/.vapor");
        installer.disable_and_uninstall().expect("uninstall");
        installer.stop_daemon().expect("stop");
        installer.kill_daemon().expect("kill");
        assert!(inner.operations().is_empty(), "{:?}", inner.operations());
        assert_eq!(
            installer.status().expect("status"),
            ServiceStatus::NotInstalled
        );
    }

    #[test]
    fn a_job_of_another_install_is_never_changed() {
        let inner = fake("/home/ada/.vapor");
        inner.install_other_definition_for_testing(vec![(
            constants::env::VAPOR_DIR.to_string(),
            "/home/ada/.vapor".to_string(),
        )]);
        // A sandbox: another runtime directory, the same account.
        let sandbox = owned(&inner, "/home/ada/src/vapor/.vapor");
        assert_eq!(
            sandbox.owner().expect("owner"),
            JobOwner::OtherInstall(PathBuf::from("/home/ada/.vapor"))
        );
        let reason = refused(sandbox.disable_and_uninstall());
        assert!(
            reason.contains("the install at /home/ada/.vapor"),
            "{reason}"
        );
        refused(sandbox.install_and_enable());
        refused(sandbox.start_daemon());
        refused(sandbox.stop_daemon());
        refused(sandbox.kill_daemon());
        assert!(inner.operations().is_empty(), "{:?}", inner.operations());
        // For the sandbox there is no service, and no definition to read.
        assert_eq!(
            sandbox.status().expect("status"),
            ServiceStatus::NotInstalled
        );
        assert!(sandbox.installed_environment().expect("env").is_empty());
        // The job runs on.
        assert_eq!(inner.status().expect("status"), ServiceStatus::Running);
    }

    #[test]
    fn a_definition_with_no_runtime_directory_serves_the_default_one() {
        let inner = fake("/home/ada/.vapor");
        inner.install_other_definition_for_testing(vec![]);
        assert_eq!(
            owned(&inner, "/home/ada/.vapor").owner().expect("owner"),
            JobOwner::ThisInstall
        );
        assert_eq!(
            owned(&inner, "/tmp/sandbox/.vapor").owner().expect("owner"),
            JobOwner::OtherInstall(PathBuf::from("/home/ada/.vapor"))
        );
    }

    #[test]
    fn another_spelling_of_this_directory_is_this_install() {
        let inner = fake("/home/ada/.vapor/");
        inner.install_and_enable().expect("install");
        assert_eq!(
            owned(&inner, "/home/ada/./.vapor").owner().expect("owner"),
            JobOwner::ThisInstall
        );
    }

    #[test]
    fn a_job_held_with_no_definition_is_left_to_a_person() {
        let inner = fake("/home/ada/.vapor");
        inner.install_and_enable().expect("install");
        inner.lose_definition_for_testing();
        let installer = owned(&inner, "/home/ada/.vapor");
        let reason = refused(installer.disable_and_uninstall());
        assert!(reason.contains("with no definition on disk"), "{reason}");
        assert!(reason.contains(REMOVAL), "{reason}");
        refused(installer.install_and_enable());
        assert_eq!(
            installer.status().expect("status"),
            ServiceStatus::NotInstalled
        );
        assert_eq!(inner.operations(), vec!["install"]);
    }
}
