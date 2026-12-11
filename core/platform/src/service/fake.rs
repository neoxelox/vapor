//! In-memory `ServiceInstaller` for tests.

use std::sync::Mutex;

use super::{ServiceDescriptor, ServiceInstallError, ServiceInstaller, ServiceStatus};

/// `ServiceInstaller` that records every operation in memory. Tests can
/// inspect the recorded sequence to assert lifecycle behavior without
/// touching the real launchctl / systemctl / schtasks command surface.
#[derive(Debug)]
pub struct InMemoryServiceInstaller {
    descriptor: ServiceDescriptor,
    inner: Mutex<InnerState>,
}

#[derive(Debug)]
struct InnerState {
    operations: Vec<&'static str>,
    status: ServiceStatus,
    /// The process of the job that runs now, by a number that each
    /// start of a process makes new.
    process: Option<u64>,
    processes_started: u64,
    /// The environment of the definition that is installed, when it is
    /// not the one of the descriptor: a job that another install wrote.
    other_definition: Option<Vec<(String, String)>>,
    /// The service manager holds the job, and its definition is gone.
    definition_lost: bool,
    uninstall_refused: bool,
}

impl InnerState {
    fn start_process(&mut self) {
        self.processes_started += 1;
        self.process = Some(self.processes_started);
        self.status = ServiceStatus::Running;
    }

    /// The process is gone. A job that is not installed stays so.
    fn end_process(&mut self) {
        self.process = None;
        if self.status != ServiceStatus::NotInstalled {
            self.status = ServiceStatus::Stopped;
        }
    }
}

impl InMemoryServiceInstaller {
    pub fn new(descriptor: ServiceDescriptor) -> Self {
        Self {
            descriptor,
            inner: Mutex::new(InnerState {
                operations: Vec::new(),
                status: ServiceStatus::NotInstalled,
                process: None,
                processes_started: 0,
                other_definition: None,
                definition_lost: false,
                uninstall_refused: false,
            }),
        }
    }

    pub fn descriptor(&self) -> &ServiceDescriptor {
        &self.descriptor
    }

    pub fn operations(&self) -> Vec<&'static str> {
        self.inner
            .lock()
            .expect("InMemoryServiceInstaller mutex poisoned")
            .operations
            .clone()
    }

    pub fn set_status_for_testing(&self, status: ServiceStatus) {
        let mut inner = self.lock();
        if status == ServiceStatus::Running {
            if inner.process.is_none() {
                inner.start_process();
            }
        } else {
            inner.process = None;
        }
        inner.status = status;
    }

    /// The job is installed from a definition with `environment`, as
    /// another install writes it, and its process runs.
    pub fn install_other_definition_for_testing(&self, environment: Vec<(String, String)>) {
        let mut inner = self.lock();
        inner.other_definition = Some(environment);
        inner.definition_lost = false;
        if inner.process.is_none() {
            inner.start_process();
        }
    }

    /// The definition of the installed job leaves the disk, and the
    /// service manager keeps the job.
    pub fn lose_definition_for_testing(&self) {
        let mut inner = self.lock();
        if inner.status != ServiceStatus::NotInstalled {
            inner.definition_lost = true;
        }
    }

    /// The service manager refuses every uninstall from now on, and the
    /// job stays.
    pub fn refuse_uninstall_for_testing(&self) {
        self.lock().uninstall_refused = true;
    }

    /// The process of the job that runs now: a number that is new for
    /// each process the job had.
    pub fn process_for_testing(&self) -> Option<u64> {
        self.lock().process
    }

    /// The process of the job ends outside the service manager, as a
    /// crash does. A job that is kept alive gets a new one.
    pub fn end_process_for_testing(&self) {
        let mut inner = self.lock();
        if self.descriptor.keep_alive && inner.process.is_some() {
            inner.start_process();
        } else {
            inner.end_process();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, InnerState> {
        self.inner
            .lock()
            .expect("InMemoryServiceInstaller mutex poisoned")
    }

    fn record(&self, op: &'static str) {
        self.lock().operations.push(op);
    }
}

impl ServiceInstaller for InMemoryServiceInstaller {
    fn install_and_enable(&self) -> Result<(), ServiceInstallError> {
        self.record("install");
        let mut inner = self.lock();
        inner.other_definition = None;
        inner.definition_lost = false;
        // The same definition again keeps a job that runs.
        if inner.status != ServiceStatus::Running {
            inner.status = ServiceStatus::Stopped;
        }
        Ok(())
    }

    fn disable_and_uninstall(&self) -> Result<(), ServiceInstallError> {
        self.record("uninstall");
        let mut inner = self.lock();
        if inner.uninstall_refused {
            return Err(ServiceInstallError::Backend(Box::new(
                std::io::Error::other("the service manager refused the uninstall"),
            )));
        }
        // An uninstall finds the job by its definition.
        if inner.definition_lost {
            return Ok(());
        }
        inner.other_definition = None;
        inner.status = ServiceStatus::NotInstalled;
        inner.process = None;
        Ok(())
    }

    fn start_daemon(&self) -> Result<(), ServiceInstallError> {
        self.record("start");
        let mut inner = self.lock();
        if inner.process.is_none() {
            inner.start_process();
        }
        inner.status = ServiceStatus::Running;
        Ok(())
    }

    fn stop_daemon(&self) -> Result<(), ServiceInstallError> {
        self.record("stop");
        self.lock().end_process();
        Ok(())
    }

    fn kill_daemon(&self) -> Result<(), ServiceInstallError> {
        self.record("kill");
        self.end_process_for_testing();
        Ok(())
    }

    fn status(&self) -> Result<ServiceStatus, ServiceInstallError> {
        let inner = self.lock();
        // The native installers read the definition first.
        Ok(if inner.definition_lost {
            ServiceStatus::NotInstalled
        } else {
            inner.status
        })
    }

    fn installed_environment(&self) -> Result<Vec<(String, String)>, ServiceInstallError> {
        let inner = self.lock();
        Ok(
            if inner.status == ServiceStatus::NotInstalled || inner.definition_lost {
                Vec::new()
            } else {
                inner
                    .other_definition
                    .clone()
                    .unwrap_or_else(|| self.descriptor.environment.clone())
            },
        )
    }

    fn held_without_definition(&self) -> Result<bool, ServiceInstallError> {
        Ok(self.lock().definition_lost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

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

    #[test]
    fn install_then_start_then_stop_records_full_lifecycle_sequence() {
        let installer = InMemoryServiceInstaller::new(descriptor());
        installer.install_and_enable().expect("install");
        installer.start_daemon().expect("start");
        installer.stop_daemon().expect("stop");
        installer.disable_and_uninstall().expect("uninstall");
        assert_eq!(
            installer.operations(),
            vec!["install", "start", "stop", "uninstall"]
        );
        assert_eq!(
            installer.status().expect("status"),
            ServiceStatus::NotInstalled
        );
    }

    #[test]
    fn fake_status_can_be_overridden_for_simulating_crash_loop_pause() {
        let installer = InMemoryServiceInstaller::new(descriptor());
        installer.install_and_enable().expect("install");
        installer.set_status_for_testing(ServiceStatus::CrashLoopPaused);
        assert_eq!(
            installer.status().expect("status"),
            ServiceStatus::CrashLoopPaused
        );
    }
}
