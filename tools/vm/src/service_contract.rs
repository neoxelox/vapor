//! The program that runs the contract of `ServiceInstaller` against the
//! native installer and the real service manager: `vapor-service-contract`.
//!
//! It registers jobs with launchd, which no test may do on a
//! contributor's Mac, so it refuses to run on a machine that is not a
//! virtual machine, before it touches the service manager at all. The
//! harness stages it into a fresh guest, where scenario V28 runs it.
//!
//! The program is also the job that it registers. Run as
//! `vapor-service-contract job <directory> <end|hold> [arguments...]`,
//! it writes what it got (its id, arguments, and variables) into the
//! directory, holds a lock on that file while it lives, and waits to be
//! ended. A lock that nobody holds is a process that is gone.

use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use vapor_platform::service::contract::{Job, JobProcess, LABEL_PREFIX, ServiceHost, Verdict};
use vapor_platform::{NativeServiceInstaller, ServiceDescriptor, ServiceInstaller, ServiceStatus};

/// The name of the program, as the harness stages it.
pub const PROGRAM: &str = "vapor-service-contract";

/// The scenario that runs the program, for the refusal to name.
pub const SCENARIO: &str = "V28";

/// How long the service manager of a guest gets to do what it was
/// asked. launchd starts a job that is kept alive again at most every
/// 10 seconds, and a guest is slow for minutes after a resume.
const PATIENCE: Duration = Duration::from_secs(90);

/// How long a point watches for something that must not happen: more
/// than the 10 seconds after which launchd starts a job again.
const QUIET: Duration = Duration::from_secs(15);

// -- The guard --------------------------------------------------------

/// Why a machine may not run the contract, or `None` for a virtual Mac.
/// `hypervisor` is `kern.hv_vmm_present`, which the kernel sets to 1
/// when it runs under a hypervisor, and `model` is `hw.model`, which
/// Apple's virtualization framework gives as `VirtualMac<n>,<m>`. A Mac
/// that a person works on reads 0 and a model such as `Mac14,9`.
pub fn refusal(os: &str, hypervisor: Option<&str>, model: Option<&str>) -> Option<String> {
    if os != "macos" {
        return Some(format!(
            "it runs only in a macOS guest for now, and this machine runs {os}"
        ));
    }
    if hypervisor.map(str::trim) != Some("1") {
        return Some(format!(
            "this Mac is not a virtual machine (kern.hv_vmm_present is {})",
            hypervisor.map_or("unreadable", str::trim)
        ));
    }
    let model = model.map(str::trim).unwrap_or_default();
    if !model.starts_with("VirtualMac") {
        return Some(format!(
            "this Mac is not a virtual Mac (hw.model is `{model}`)"
        ));
    }
    None
}

/// Fails unless this machine is a virtual Mac. Reads two values of the
/// kernel and nothing of the service manager.
pub fn check_machine() -> Result<(), String> {
    let os = std::env::consts::OS;
    let (hypervisor, model) = if os == "macos" {
        (sysctl("kern.hv_vmm_present"), sysctl("hw.model"))
    } else {
        (None, None)
    };
    match refusal(os, hypervisor.as_deref(), model.as_deref()) {
        None => Ok(()),
        Some(reason) => Err(format!(
            "{PROGRAM} registers jobs with the service manager of the machine it runs on, \
             so it runs only inside a guest of Tier VM, and {reason}. \
             Run it with `./scripts/vm.sh --only {SCENARIO}`."
        )),
    }
}

fn sysctl(name: &str) -> Option<String> {
    let output = Command::new("/usr/sbin/sysctl")
        .args(["-n", name])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

// -- The report -------------------------------------------------------

/// What the program writes for the scenario: one line for each point.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Report {
    pub points: Vec<PointResult>,
    /// Jobs or processes of the contract that were still there after
    /// the last point, and that the program removed.
    pub leftovers: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PointResult {
    pub point: String,
    pub promise: String,
    pub passed: bool,
    pub failure: Option<String>,
    pub seconds: f64,
}

impl From<&Verdict> for PointResult {
    fn from(verdict: &Verdict) -> Self {
        Self {
            point: verdict.point.to_string(),
            promise: verdict.promise.to_string(),
            passed: verdict.passed(),
            failure: verdict.failure.clone(),
            seconds: verdict.elapsed.as_secs_f64(),
        }
    }
}

impl PointResult {
    /// The line that the program prints and the scenario notes.
    pub fn line(&self) -> String {
        match &self.failure {
            None => format!(
                "pass {} ({:.1} s): {}",
                self.point, self.seconds, self.promise
            ),
            Some(failure) => format!(
                "FAIL {} ({:.1} s): {}: {failure}",
                self.point, self.seconds, self.promise
            ),
        }
    }
}

// -- The native host --------------------------------------------------

/// What a job wrote about itself.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct JobReport {
    pid: u32,
    arguments: Vec<String>,
    environment: BTreeMap<String, String>,
}

/// The real service manager of this machine, with jobs that run a copy
/// of this program each.
pub struct NativeHost {
    /// One directory for each job, with its executable and its reports.
    work: PathBuf,
    /// This program, which each job runs a copy of.
    program: PathBuf,
    jobs: Mutex<Vec<Job>>,
}

impl NativeHost {
    pub fn new(work: PathBuf, program: PathBuf) -> Self {
        Self {
            work,
            program,
            jobs: Mutex::new(Vec::new()),
        }
    }

    fn directory(&self, job: &Job) -> PathBuf {
        self.work.join(&job.label)
    }

    /// Removes every job and process of the contract that is still
    /// there, and names each one.
    pub fn leftovers(&self) -> Vec<String> {
        let jobs = self
            .jobs
            .lock()
            .map(|jobs| jobs.clone())
            .unwrap_or_default();
        let mut found = Vec::new();
        for job in jobs {
            if let Ok(installer) = self.installer(&job)
                && installer
                    .status()
                    .is_ok_and(|status| status != ServiceStatus::NotInstalled)
            {
                let _ = installer.disable_and_uninstall();
                found.push(format!("the job {} was still installed", job.label));
            }
            for report in live_reports(&self.directory(&job)) {
                kill(report.pid);
                found.push(format!(
                    "the job {} still had the process {}",
                    job.label, report.pid
                ));
            }
        }
        found
    }
}

impl ServiceHost for NativeHost {
    type Installer = NativeServiceInstaller;

    fn installer(&self, job: &Job) -> Result<Self::Installer, String> {
        if !job.label.starts_with(LABEL_PREFIX) {
            return Err(format!("{} is not a label of the contract", job.label));
        }
        let directory = self.directory(job);
        fs::create_dir_all(&directory)
            .map_err(|error| format!("cannot make {}: {error}", directory.display()))?;
        // A copy for each job: the status of the macOS installer finds
        // the process of a job by the path of its executable.
        let executable = directory.join(PROGRAM);
        if !executable.exists() {
            fs::copy(&self.program, &executable)
                .map_err(|error| format!("cannot copy {PROGRAM}: {error}"))?;
        }
        let mut arguments = vec![
            "job".to_string(),
            directory.display().to_string(),
            if job.ignores_stop { "hold" } else { "end" }.to_string(),
        ];
        arguments.extend(job.arguments.iter().cloned());
        if let Ok(mut jobs) = self.jobs.lock()
            && !jobs.contains(job)
        {
            jobs.push(job.clone());
        }
        NativeServiceInstaller::for_current_user(ServiceDescriptor {
            label: job.label.clone(),
            executable_path: executable,
            arguments,
            environment: job.environment.clone(),
            stdout_path: Some(directory.join("stdout.log")),
            stderr_path: Some(directory.join("stderr.log")),
            keep_alive: job.keep_alive,
        })
        .map_err(|error| error.to_string())
    }

    fn process(&self, job: &Job, _installer: &Self::Installer) -> Option<JobProcess> {
        live_reports(&self.directory(job))
            .into_iter()
            .max_by_key(|report| report.pid)
            .map(|report| JobProcess {
                id: u64::from(report.pid),
                arguments: report.arguments,
                environment: report.environment.into_iter().collect(),
            })
    }

    fn end_process(&self, job: &Job, _installer: &Self::Installer) -> Result<(), String> {
        for report in live_reports(&self.directory(job)) {
            kill(report.pid);
        }
        Ok(())
    }

    fn patience(&self) -> Duration {
        PATIENCE
    }

    fn quiet(&self) -> Duration {
        QUIET
    }
}

/// Ends a process at once, from outside the service manager.
fn kill(pid: u32) {
    let _ = Command::new("/bin/kill")
        .args(["-KILL", &pid.to_string()])
        .output();
}

/// The reports of the processes of a job that still live: their lock
/// is held.
fn live_reports(directory: &Path) -> Vec<JobReport> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .filter_map(|path| {
            let file = File::open(&path).ok()?;
            match file.try_lock() {
                // Nobody holds it: the process is gone.
                Ok(()) => None,
                Err(TryLockError::WouldBlock) => {
                    serde_json::from_reader::<_, JobReport>(&file).ok()
                }
                Err(TryLockError::Error(_)) => None,
            }
        })
        .collect()
}

// -- The job ----------------------------------------------------------

/// What a job does: says what it got, holds its lock, and waits to be
/// ended. With `hold` it ignores the request to stop (SIGTERM), so only
/// a kill ends it. Returns only on a failure.
pub fn run_job(directory: &Path, behaviour: &str) -> String {
    if behaviour == "hold"
        && let Err(error) = ignore_stop()
    {
        return format!("cannot ignore SIGTERM: {error}");
    }
    let pid = std::process::id();
    let lossy = |text: std::ffi::OsString| text.to_string_lossy().into_owned();
    let report = JobReport {
        pid,
        arguments: std::env::args_os().skip(1).map(lossy).collect(),
        environment: std::env::vars_os()
            .map(|(key, value)| (lossy(key), lossy(value)))
            .collect(),
    };
    // The report gets its name only once it is written and locked, so a
    // reader never takes a report that is being written for a process
    // that is gone.
    let writing = directory.join(format!("{pid}.writing"));
    let file = match File::create(&writing) {
        Ok(file) => file,
        Err(error) => return format!("cannot write {}: {error}", writing.display()),
    };
    if let Err(error) = file.lock() {
        return format!("cannot lock {}: {error}", writing.display());
    }
    if let Err(error) = serde_json::to_writer(&file, &report) {
        return format!("cannot write {}: {error}", writing.display());
    }
    if let Err(error) = fs::rename(&writing, directory.join(format!("{pid}.json"))) {
        return format!("cannot name the report of {pid}: {error}");
    }
    // The lock lives as long as the file stays open.
    let _lock = file;
    loop {
        std::thread::park();
    }
}

#[cfg(unix)]
fn ignore_stop() -> std::io::Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    // A handler of our own replaces the default action of SIGTERM,
    // which ends the process.
    signal_hook::flag::register(
        signal_hook::consts::SIGTERM,
        Arc::new(AtomicBool::new(false)),
    )
    .map(drop)
}

#[cfg(not(unix))]
fn ignore_stop() -> std::io::Result<()> {
    Err(std::io::Error::other("no SIGTERM on this system"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_virtual_mac_may_run_the_contract() {
        assert_eq!(refusal("macos", Some("1\n"), Some("VirtualMac2,1\n")), None);
        // A Mac that a person works on.
        let host = refusal("macos", Some("0\n"), Some("Mac14,9\n")).expect("refused");
        assert!(host.contains("not a virtual machine"), "{host}");
        // A value that cannot be read refuses too.
        assert!(refusal("macos", None, Some("VirtualMac2,1")).is_some());
        assert!(refusal("macos", Some("1"), None).is_some());
        // A hypervisor flag on hardware that is not a virtual Mac.
        assert!(refusal("macos", Some("1"), Some("Mac14,9")).is_some());
        assert!(refusal("linux", Some("1"), Some("VirtualMac2,1")).is_some());
    }

    #[test]
    fn a_report_whose_lock_is_free_is_a_process_that_is_gone() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let report = JobReport {
            pid: 42,
            arguments: vec!["job".to_string()],
            environment: BTreeMap::from([("CONTRACT_PLAIN".to_string(), "plain".to_string())]),
        };
        let path = directory.path().join("42.json");
        let held = File::create(&path).expect("the report is made");
        held.lock().expect("the report is locked");
        serde_json::to_writer(&held, &report).expect("the report is written");

        let live = live_reports(directory.path());
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].pid, 42);
        assert_eq!(live[0].environment["CONTRACT_PLAIN"], "plain");

        drop(held);
        assert!(live_reports(directory.path()).is_empty());
    }
}
