//! The program that runs the contract of `ServiceInstaller` against the
//! native installer and the real service manager: `vapor-service-contract`.
//!
//! It registers jobs with launchd, which no test may do on a
//! contributor's Mac, so it refuses to run on a machine that is not a
//! virtual machine, before it touches the service manager at all. The
//! harness stages it into a fresh guest, where scenario V28 runs it.
//! Scenario V97 runs the contract of `AppInstall` with it, which needs
//! the same guard ([`crate::app_contract`]).
//!
//! The program is also the job that it registers. Run as
//! `vapor-service-contract job <directory> <end|hold> [arguments...]`,
//! it writes what it got (its id, arguments, and variables) into the
//! directory, holds a lock on a file next to that report while it
//! lives, and waits to be ended. A lock that nobody holds is a process
//! that is gone. The job mode passes the same guard: only launchd in a
//! guest starts it.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use vapor_platform::service::contract::{
    Job, JobProcess, LABEL_PREFIX, STDERR_LINE, STDOUT_LINE, ServiceHost, Verdict,
};
use vapor_platform::{NativeServiceInstaller, ServiceDescriptor, ServiceInstaller, ServiceStatus};

/// The name of the program, as the harness stages it.
pub const PROGRAM: &str = "vapor-service-contract";

/// The scenarios that run the program, for the refusal to name.
pub const SCENARIOS: &str = "V28,V97";

/// How long the service manager of a guest gets to do what it was
/// asked. launchd starts a job that is kept alive again at most every
/// 10 seconds, and a guest is slow for minutes after a resume.
const PATIENCE: Duration = Duration::from_secs(90);

/// How long a point watches for something that must not happen: more
/// than the 10 seconds after which launchd starts a job again.
const QUIET: Duration = Duration::from_secs(15);

/// The files of a job's standard output and standard error, in its
/// directory.
const STDOUT_FILE: &str = "stdout.log";
const STDERR_FILE: &str = "stderr.log";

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
            "{PROGRAM} changes the jobs and the app of the machine that it runs on, \
             so it runs only inside a guest of Tier VM, and {reason}. \
             Run it with `./scripts/vm.sh --only {SCENARIOS}`."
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
/// of this program each. It exists only where [`check_machine`] passes.
pub struct NativeHost {
    /// One directory for each job, with its executable and its reports.
    work: PathBuf,
    /// This program, which each job runs a copy of.
    program: PathBuf,
    jobs: Mutex<Vec<Job>>,
}

impl NativeHost {
    /// Fails unless this machine is a virtual Mac, so no caller gets an
    /// installer of real jobs on a contributor's Mac.
    pub fn new(work: PathBuf, program: PathBuf) -> Result<Self, String> {
        check_machine()?;
        Ok(Self {
            work,
            program,
            jobs: Mutex::new(Vec::new()),
        })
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
        if !is_contract_label(&job.label) {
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
        // A guest only: `main` refuses to run on a machine that is not a
        // virtual machine, before any job is made.
        #[allow(clippy::disallowed_methods)]
        NativeServiceInstaller::for_current_user(ServiceDescriptor {
            label: job.label.clone(),
            executable_path: executable,
            arguments,
            environment: job.environment.clone(),
            stdout_path: Some(directory.join(STDOUT_FILE)),
            stderr_path: Some(directory.join(STDERR_FILE)),
            keep_alive: job.keep_alive,
        })
        .map_err(|error| error.to_string())
    }

    fn process(&self, job: &Job, _installer: &Self::Installer) -> Option<JobProcess> {
        let directory = self.directory(job);
        let output = |name: &str| fs::read_to_string(directory.join(name)).unwrap_or_default();
        live_reports(&directory)
            .into_iter()
            .max_by_key(|report| report.pid)
            .map(|report| JobProcess {
                id: u64::from(report.pid),
                arguments: report.arguments,
                environment: report.environment.into_iter().collect(),
                stdout: output(STDOUT_FILE),
                stderr: output(STDERR_FILE),
            })
    }

    fn end_process(&self, job: &Job, _installer: &Self::Installer) -> Result<(), String> {
        for report in live_reports(&self.directory(job)) {
            kill(report.pid);
        }
        Ok(())
    }

    fn remove_definition(&self, _job: &Job, installer: &Self::Installer) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        let definition = installer.plist_path();
        #[cfg(target_os = "linux")]
        let definition = installer.unit_path();
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            fs::remove_file(definition)
                .map_err(|error| format!("cannot remove {}: {error}", definition.display()))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = installer;
            Err("this system has no service manager for the contract".to_string())
        }
    }

    fn patience(&self) -> Duration {
        PATIENCE
    }

    fn quiet(&self) -> Duration {
        QUIET
    }
}

/// Whether `label` names a job of the contract: the prefix and a name
/// of lowercase letters, digits, and hyphens. The label is also a file
/// name under `~/Library/LaunchAgents`, so a slash or `..` would reach
/// another job's definition.
fn is_contract_label(label: &str) -> bool {
    label.strip_prefix(LABEL_PREFIX).is_some_and(|name| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    })
}

/// Ends a process at once, from outside the service manager.
fn kill(pid: u32) {
    let _ = Command::new("/bin/kill")
        .args(["-KILL", &pid.to_string()])
        .output();
}

/// The reports of the processes of a job that still live: the lock
/// next to each one is held.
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
            let lock = File::open(path.with_extension("lock")).ok()?;
            match lock.try_lock() {
                // Nobody holds it: the process is gone.
                Ok(()) => None,
                Err(TryLockError::WouldBlock) => {
                    serde_json::from_slice::<JobReport>(&fs::read(&path).ok()?).ok()
                }
                Err(TryLockError::Error(_)) => None,
            }
        })
        .collect()
}

// -- The job ----------------------------------------------------------

/// What a job does: says what it got, holds its lock, and waits to be
/// ended. With `hold` it ignores the request to stop (SIGTERM), so only
/// a kill ends it; with `end` that request ends it. Returns only on a
/// failure.
pub fn run_job(directory: &Path, behaviour: &str) -> String {
    let ignores_stop = match behaviour {
        "hold" => true,
        "end" => false,
        other => return format!("the behaviour `{other}` is neither `end` nor `hold`"),
    };
    if ignores_stop && let Err(error) = ignore_stop() {
        return format!("cannot ignore SIGTERM: {error}");
    }
    // Written before the report, so a process that a point sees has
    // written them.
    println!("{STDOUT_LINE}");
    eprintln!("{STDERR_LINE}");
    if let Err(error) = std::io::Write::flush(&mut std::io::stdout()) {
        return format!("cannot write the standard output: {error}");
    }
    let lossy = |text: std::ffi::OsString| text.to_string_lossy().into_owned();
    let report = JobReport {
        pid: std::process::id(),
        arguments: std::env::args_os().skip(1).map(lossy).collect(),
        environment: std::env::vars_os()
            .map(|(key, value)| (lossy(key), lossy(value)))
            .collect(),
    };
    let lock = match write_report(directory, &report) {
        Ok(lock) => lock,
        Err(failure) => return failure,
    };
    // The lock lives as long as its file stays open.
    let _lock = lock;
    loop {
        std::thread::park();
    }
}

/// Takes the lock that says that this process lives, writes the report
/// next to it, and returns the lock. The lock is a file of its own: on
/// Windows a lock also stops a read of the file that it is on. The
/// report gets its name only once it is written, and only after the
/// lock is held, so a reader never takes a report of a process that is
/// gone or one that is half written.
fn write_report(directory: &Path, report: &JobReport) -> Result<File, String> {
    let lock_path = directory.join(format!("{}.lock", report.pid));
    let lock = private_file(&lock_path)?;
    lock.lock()
        .map_err(|error| format!("cannot lock {}: {error}", lock_path.display()))?;
    let writing = directory.join(format!("{}.writing", report.pid));
    let file = private_file(&writing)?;
    serde_json::to_writer(&file, report)
        .map_err(|error| format!("cannot write {}: {error}", writing.display()))?;
    fs::rename(&writing, directory.join(format!("{}.json", report.pid)))
        .map_err(|error| format!("cannot name the report of {}: {error}", report.pid))?;
    Ok(lock)
}

/// A new file that only its owner can read: a report holds every
/// variable of the process.
fn private_file(path: &Path) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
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
        let held = write_report(directory.path(), &report).expect("the report is written");

        let live = live_reports(directory.path());
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].pid, 42);
        assert_eq!(live[0].environment["CONTRACT_PLAIN"], "plain");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(directory.path().join("42.json"))
                .expect("the report is there")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "only the owner reads a report");
        }

        drop(held);
        assert!(live_reports(directory.path()).is_empty());
    }

    #[test]
    fn a_label_of_the_contract_names_no_other_file() {
        assert!(is_contract_label("sh.arn.vapor.contract.stop-holds-on"));
        assert!(!is_contract_label("sh.arn.vapor.daemon"));
        assert!(!is_contract_label("sh.arn.vapor.contract."));
        assert!(!is_contract_label(
            "sh.arn.vapor.contract./../sh.arn.vapor.daemon"
        ));
        assert!(!is_contract_label("sh.arn.vapor.contract.a/b"));
        assert!(!is_contract_label("sh.arn.vapor.contract.Stop"));
    }
}
