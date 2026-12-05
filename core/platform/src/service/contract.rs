//! The contract of [`ServiceInstaller`], run by the tests of this crate
//! against the fake and by a Tier VM program against the native
//! installer. No shipping code calls it.
//!
//! A native installer registers real jobs with the service manager of
//! the machine, which no test may do on a contributor's device. So the
//! body is public, and the program runs it inside a virtual machine
//! (`docs/development/vm-verification.md`).
//!
//! Each point installs a job of its own, under [`LABEL_PREFIX`], and
//! removes it at its end. A point says what the trait promises to the
//! engine, not what one service manager happens to do.

use std::thread;
use std::time::{Duration, Instant};

use super::{ServiceInstallError, ServiceInstaller, ServiceStatus};

/// The labels of the contract's jobs start with this. No job of the
/// product has one of them.
pub const LABEL_PREFIX: &str = "sh.arn.vapor.contract.";

/// The points of the contract, in the order of a run: the name that a
/// verdict carries, and the promise of the trait that it checks.
pub const POINTS: [(&str, &str); 12] = [
    ("install", "an install registers the job"),
    (
        "start",
        "a start runs a job that is stopped, and a second start keeps its process",
    ),
    ("stop", "a stop returns when the process of the job is gone"),
    (
        "stop-holds-on",
        "a stop also ends a process that ignores the request to stop",
    ),
    (
        "kill",
        "a kill ends the process of the job, also one that ignores the request to stop",
    ),
    (
        "status",
        "the status follows the process: a job whose process ends outside the service manager reads Stopped, and a job that is not kept alive is not started again",
    ),
    (
        "supervisor",
        "a job that is kept alive gets a new process when its process ends, and none after an uninstall",
    ),
    (
        "install-twice",
        "a second install of the same definition keeps the job and its process",
    ),
    (
        "environment",
        "the process of a job gets the arguments, the variables, and the output files of its definition, exactly",
    ),
    (
        "uninstall",
        "an uninstall removes the job, and the job can be installed again",
    ),
    (
        "not-installed",
        "an uninstall and a stop of a job that is not installed succeed and leave it not installed, and a stop after an uninstall ends the process",
    ),
    (
        "held-without-definition",
        "a job that the service manager holds after its definition left the disk reads as held with no definition, and a job with its definition, or with none at all, does not",
    ),
];

/// The lines that the job of the contract writes to its standard
/// output and its standard error when it starts, so a point finds them
/// in the files that the definition names.
pub const STDOUT_LINE: &str = "contract: standard output";
pub const STDERR_LINE: &str = "contract: standard error";

/// A job that a point installs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Job {
    pub label: String,
    pub arguments: Vec<String>,
    pub environment: Vec<(String, String)>,
    pub keep_alive: bool,
    /// The process of the job ignores the request to stop, as a daemon
    /// does whose worker sits in a call that does not return.
    pub ignores_stop: bool,
}

impl Job {
    fn for_point(point: &str) -> Self {
        Self {
            label: format!("{LABEL_PREFIX}{point}"),
            arguments: Vec::new(),
            environment: Vec::new(),
            keep_alive: false,
            ignores_stop: false,
        }
    }
}

/// A process of a job, as the job reported it about itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JobProcess {
    /// Different for each process that the job had.
    pub id: u64,
    /// The arguments that the process got, without its own path.
    pub arguments: Vec<String>,
    pub environment: Vec<(String, String)>,
    /// What the processes of the job wrote to the files of its standard
    /// output and its standard error so far.
    pub stdout: String,
    pub stderr: String,
}

/// What the contract needs from a service manager besides the trait.
pub trait ServiceHost {
    type Installer: ServiceInstaller;

    /// An installer for `job`. The host gives the job its executable.
    fn installer(&self, job: &Job) -> Result<Self::Installer, String>;

    /// The process of the job that runs now, if one does.
    fn process(&self, job: &Job, installer: &Self::Installer) -> Option<JobProcess>;

    /// Ends the process of the job from outside the service manager, as
    /// a crash does. Does nothing when no process runs.
    fn end_process(&self, job: &Job, installer: &Self::Installer) -> Result<(), String>;

    /// Removes the definition of the installed job from the disk, behind
    /// the back of the installer and of the service manager.
    fn remove_definition(&self, job: &Job, installer: &Self::Installer) -> Result<(), String>;

    /// How long the service manager may take to do what it was asked.
    fn patience(&self) -> Duration;

    /// How long a point watches for something that must not happen.
    fn quiet(&self) -> Duration;
}

/// The result of one point.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Verdict {
    pub point: &'static str,
    pub promise: &'static str,
    /// Why the point failed, or `None` when it passed. A point that
    /// failed because a wait ran out says so.
    pub failure: Option<String>,
    /// How long the point took, its waits included.
    pub elapsed: Duration,
}

impl Verdict {
    pub fn passed(&self) -> bool {
        self.failure.is_none()
    }
}

type Check<H> = fn(&H, &str) -> Result<(), String>;

/// Runs every point against `host`, in the order of [`POINTS`].
pub fn run<H: ServiceHost>(host: &H) -> Vec<Verdict> {
    let checks: [Check<H>; POINTS.len()] = [
        install,
        start,
        stop,
        stop_holds_on,
        kill,
        status,
        supervisor,
        install_twice,
        environment,
        uninstall,
        not_installed,
        held_without_definition,
    ];
    POINTS
        .iter()
        .zip(checks)
        .map(|((point, promise), check)| {
            let started = Instant::now();
            let failure = check(host, point).err();
            Verdict {
                point,
                promise,
                failure,
                elapsed: started.elapsed(),
            }
        })
        .collect()
}

// -- The points -------------------------------------------------------

fn install<H: ServiceHost>(host: &H, point: &str) -> Result<(), String> {
    let job = Job::for_point(point);
    let installer = fresh(host, &job)?;
    let outcome = (|| {
        call("the install", installer.install_and_enable())?;
        // An install promises no start: the caller starts the job.
        let status = status_of(&installer)?;
        expect(status != ServiceStatus::NotInstalled, || {
            "after the install the status is NotInstalled".to_string()
        })
    })();
    finish(&installer, outcome)
}

fn start<H: ServiceHost>(host: &H, point: &str) -> Result<(), String> {
    let job = Job::for_point(point);
    let installer = fresh(host, &job)?;
    let outcome = (|| {
        // A native installer starts the job at the install already, so
        // only a start of a job that is stopped shows that a start runs
        // it.
        let first = install_and_run(host, &job, &installer)?;
        call("the stop", installer.stop_daemon())?;
        goes(host, &job, &installer, "after the stop")?;
        call("the start of the stopped job", installer.start_daemon())?;
        let second = new_process(host, &job, &installer, &first, "the start")?;
        call("the second start", installer.start_daemon())?;
        keeps_running(host, &job, &installer, &second, "after the second start")
    })();
    finish(&installer, outcome)
}

fn stop<H: ServiceHost>(host: &H, point: &str) -> Result<(), String> {
    let job = Job::for_point(point);
    let installer = fresh(host, &job)?;
    let outcome = (|| {
        install_and_run(host, &job, &installer)?;
        call("the stop", installer.stop_daemon())?;
        gone_now(host, &job, &installer, "when the stop returned")
    })();
    finish(&installer, outcome)
}

fn stop_holds_on<H: ServiceHost>(host: &H, point: &str) -> Result<(), String> {
    let job = Job {
        ignores_stop: true,
        ..Job::for_point(point)
    };
    let installer = fresh(host, &job)?;
    let outcome = (|| {
        install_and_run(host, &job, &installer)?;
        call("the stop", installer.stop_daemon())?;
        gone_now(host, &job, &installer, "when the stop returned")
    })();
    finish(&installer, outcome)
}

fn kill<H: ServiceHost>(host: &H, point: &str) -> Result<(), String> {
    // A kill is for a daemon that no longer answers: a request to stop
    // must not be enough.
    let job = Job {
        ignores_stop: true,
        ..Job::for_point(point)
    };
    let installer = fresh(host, &job)?;
    let outcome = (|| {
        install_and_run(host, &job, &installer)?;
        call("the kill", installer.kill_daemon())?;
        goes(host, &job, &installer, "after the kill")
    })();
    finish(&installer, outcome)
}

fn status<H: ServiceHost>(host: &H, point: &str) -> Result<(), String> {
    let job = Job::for_point(point);
    let installer = fresh(host, &job)?;
    let outcome = (|| {
        install_and_run(host, &job, &installer)?;
        host.end_process(&job, &installer)?;
        goes(host, &job, &installer, "after its process ended")?;
        stays_down(host, &job, &installer, "after its process ended")
    })();
    finish(&installer, outcome)
}

fn supervisor<H: ServiceHost>(host: &H, point: &str) -> Result<(), String> {
    let job = Job {
        keep_alive: true,
        ..Job::for_point(point)
    };
    let installer = fresh(host, &job)?;
    let outcome = (|| {
        let first = install_and_run(host, &job, &installer)?;
        host.end_process(&job, &installer)?;
        new_process(host, &job, &installer, &first, "the end of its process")?;
        call("the uninstall", installer.disable_and_uninstall())?;
        let status = status_of(&installer)?;
        expect(status == ServiceStatus::NotInstalled, || {
            format!("after the uninstall the status is {status:?}, not NotInstalled")
        })?;
        // The trait does not say whether an uninstall ends the
        // process; it says nothing starts the job again.
        host.end_process(&job, &installer)?;
        let gone = within(host.patience(), || host.process(&job, &installer).is_none());
        expect(gone, || {
            format!(
                "timed out: after the uninstall the process of the job did not end within {}",
                seconds(host.patience())
            )
        })?;
        throughout(host.quiet(), || host.process(&job, &installer).is_none()).map_err(|at| {
            format!(
                "after the uninstall, at {} of a watch of {}, the job had a process again",
                seconds(at),
                seconds(host.quiet())
            )
        })
    })();
    finish(&installer, outcome)
}

fn install_twice<H: ServiceHost>(host: &H, point: &str) -> Result<(), String> {
    let job = Job::for_point(point);
    let installer = fresh(host, &job)?;
    let outcome = (|| {
        let first = install_and_run(host, &job, &installer)?;
        call("the second install", installer.install_and_enable())?;
        keeps_running(host, &job, &installer, &first, "after the second install")
    })();
    finish(&installer, outcome)
}

fn environment<H: ServiceHost>(host: &H, point: &str) -> Result<(), String> {
    // Text that a definition file has to escape or quote: spaces,
    // markup, both quotes, a percent sign, a dollar sign, a backslash,
    // and a letter that is not ASCII.
    let tricky = "two words & <b> \"double\" 'single' 100% $HOME \\n é";
    let job = Job {
        arguments: vec![
            "--flag".to_string(),
            "two words".to_string(),
            tricky.to_string(),
        ],
        environment: vec![
            ("CONTRACT_PLAIN".to_string(), "plain".to_string()),
            ("CONTRACT_TEXT".to_string(), tricky.to_string()),
            ("CONTRACT_EMPTY".to_string(), String::new()),
        ],
        ..Job::for_point(point)
    };
    let installer = fresh(host, &job)?;
    let outcome = (|| {
        let process = install_and_run(host, &job, &installer)?;
        expect(process.arguments.ends_with(&job.arguments), || {
            format!(
                "the process got the arguments {:?}, which do not end with {:?}",
                process.arguments, job.arguments
            )
        })?;
        for (key, value) in &job.environment {
            let got = process
                .environment
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value);
            expect(got == Some(value), || {
                format!("the process got {key}={got:?}, expected {value:?}")
            })?;
        }
        // The definition gives back what it holds, as written.
        let installed = installed_environment(&installer)?;
        for (key, value) in &job.environment {
            let got = installed
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value);
            expect(got == Some(value), || {
                format!("the installed definition holds {key}={got:?}, expected {value:?}")
            })?;
        }
        expect(process.stdout.contains(STDOUT_LINE), || {
            format!(
                "the file of the standard output holds {:?}, not the line {STDOUT_LINE:?}",
                process.stdout
            )
        })?;
        expect(process.stderr.contains(STDERR_LINE), || {
            format!(
                "the file of the standard error holds {:?}, not the line {STDERR_LINE:?}",
                process.stderr
            )
        })
    })();
    finish(&installer, outcome)
}

fn uninstall<H: ServiceHost>(host: &H, point: &str) -> Result<(), String> {
    let job = Job::for_point(point);
    let installer = fresh(host, &job)?;
    let outcome = (|| {
        install_and_run(host, &job, &installer)?;
        call("the uninstall", installer.disable_and_uninstall())?;
        let status = status_of(&installer)?;
        expect(status == ServiceStatus::NotInstalled, || {
            format!("after the uninstall the status is {status:?}, not NotInstalled")
        })?;
        let left = installed_environment(&installer)?;
        expect(left.is_empty(), || {
            format!("after the uninstall the definition still holds {left:?}")
        })?;
        call(
            "the install after the uninstall",
            installer.install_and_enable(),
        )?;
        let status = status_of(&installer)?;
        expect(status != ServiceStatus::NotInstalled, || {
            "after the install that followed the uninstall the status is NotInstalled".to_string()
        })
    })();
    finish(&installer, outcome)
}

fn not_installed<H: ServiceHost>(host: &H, point: &str) -> Result<(), String> {
    let job = Job::for_point(point);
    let installer = fresh(host, &job)?;
    let outcome = (|| {
        let still_not_installed = |after: &str| -> Result<(), String> {
            let status = status_of(&installer)?;
            expect(status == ServiceStatus::NotInstalled, || {
                format!("{after} the status is {status:?}, not NotInstalled")
            })
        };
        call(
            "the uninstall of a job that was never installed",
            installer.disable_and_uninstall(),
        )?;
        still_not_installed("after the uninstall of a job that was never installed")?;
        call(
            "the stop of a job that was never installed",
            installer.stop_daemon(),
        )?;
        still_not_installed("after the stop of a job that was never installed")?;
        // The engine turns auto-launch off with an uninstall, and stops
        // the daemon after it.
        install_and_run(host, &job, &installer)?;
        call("the uninstall", installer.disable_and_uninstall())?;
        call("the stop after the uninstall", installer.stop_daemon())?;
        expect(host.process(&job, &installer).is_none(), || {
            "when the stop that followed the uninstall returned, the process of the job still ran"
                .to_string()
        })?;
        still_not_installed("after the stop that followed the uninstall")
    })();
    finish(&installer, outcome)
}

fn held_without_definition<H: ServiceHost>(host: &H, point: &str) -> Result<(), String> {
    let job = Job::for_point(point);
    let installer = fresh(host, &job)?;
    let outcome = (|| {
        let held = |when: &str, expected: bool| -> Result<(), String> {
            let held = installer
                .held_without_definition()
                .map_err(|error| format!("the read {when} failed: {error}"))?;
            expect(held == expected, || {
                format!("{when} the job reads as held with no definition: {held}")
            })
        };
        held("before the install", false)?;
        call("the install", installer.install_and_enable())?;
        held("after the install", false)?;
        host.remove_definition(&job, &installer)?;
        held("after its definition left the disk", true)?;
        expect(installed_environment(&installer)?.is_empty(), || {
            "with no definition on disk the installed environment is not empty".to_string()
        })?;
        let status = status_of(&installer)?;
        expect(status == ServiceStatus::NotInstalled, || {
            format!("with no definition on disk the status is {status:?}, not NotInstalled")
        })?;
        // The definition back, so the end of the point finds the job.
        call(
            "the install that writes it back",
            installer.install_and_enable(),
        )?;
        held("after the install that wrote it back", false)
    })();
    finish(&installer, outcome)
}

// -- Steps that the points share --------------------------------------

/// An installer for a job that must not be installed yet: a job that
/// an earlier run left would make the point prove nothing.
fn fresh<H: ServiceHost>(host: &H, job: &Job) -> Result<H::Installer, String> {
    let installer = host.installer(job)?;
    let status = status_of(&installer)?;
    expect(status == ServiceStatus::NotInstalled, || {
        format!(
            "the job {} was {status:?} before the point installed it",
            job.label
        )
    })?;
    Ok(installer)
}

/// Removes the job of a point the way the engine ends a daemon: an
/// uninstall, then a stop, after which no process of the job is left. A
/// point that passed and leaves its job behind fails.
fn finish(installer: &impl ServiceInstaller, outcome: Result<(), String>) -> Result<(), String> {
    let removed = call(
        "the uninstall at the end of the point",
        installer.disable_and_uninstall(),
    )
    .and(call(
        "the stop at the end of the point",
        installer.stop_daemon(),
    ));
    outcome?;
    removed
}

/// Installs and starts the job and waits until it runs.
fn install_and_run<H: ServiceHost>(
    host: &H,
    job: &Job,
    installer: &H::Installer,
) -> Result<JobProcess, String> {
    call("the install", installer.install_and_enable())?;
    call("the start", installer.start_daemon())?;
    let mut seen = None;
    let runs = within(host.patience(), || {
        seen = host.process(job, installer);
        seen.is_some() && matches!(installer.status(), Ok(ServiceStatus::Running))
    });
    match seen {
        Some(process) if runs => Ok(process),
        _ => Err(format!(
            "timed out: the job did not run within {} of the start; it has {} and the status {}",
            seconds(host.patience()),
            if seen.is_some() {
                "a process"
            } else {
                "no process"
            },
            describe_status(installer)
        )),
    }
}

/// Fails unless the job keeps the process `first` and reads Running
/// for the whole quiet time.
fn keeps_running<H: ServiceHost>(
    host: &H,
    job: &Job,
    installer: &H::Installer,
    first: &JobProcess,
    after: &str,
) -> Result<(), String> {
    let mut seen = None;
    let mut status = None;
    throughout(host.quiet(), || {
        seen = host.process(job, installer);
        status = installer.status().ok();
        seen.as_ref().is_some_and(|process| process.id == first.id)
            && status == Some(ServiceStatus::Running)
    })
    .map_err(|at| {
        format!(
            "{after}, at {} of a watch of {}, the job had {} and the status {status:?}",
            seconds(at),
            seconds(host.quiet()),
            describe_process(seen.as_ref(), first)
        )
    })
}

/// Waits within the patience of the host for a process of the job other
/// than `first`, with the status Running, and returns it.
fn new_process<H: ServiceHost>(
    host: &H,
    job: &Job,
    installer: &H::Installer,
    first: &JobProcess,
    after: &str,
) -> Result<JobProcess, String> {
    let mut last = None;
    let started = within(host.patience(), || {
        last = host.process(job, installer);
        last.as_ref().is_some_and(|process| process.id != first.id)
            && matches!(installer.status(), Ok(ServiceStatus::Running))
    });
    match last {
        Some(process) if started => Ok(process),
        _ => Err(format!(
            "timed out: the job got no new process within {} of {after}; it has {} and the status {}",
            seconds(host.patience()),
            describe_process(last.as_ref(), first),
            describe_status(installer)
        )),
    }
}

/// Fails unless the job has no process and reads Stopped at once.
fn gone_now<H: ServiceHost>(
    host: &H,
    job: &Job,
    installer: &H::Installer,
    when: &str,
) -> Result<(), String> {
    let process = host.process(job, installer);
    let status = status_of(installer)?;
    expect(
        process.is_none() && status == ServiceStatus::Stopped,
        || {
            format!(
                "{when} the job has {} and the status {status:?}",
                if process.is_some() {
                    "its process still"
                } else {
                    "no process"
                }
            )
        },
    )
}

/// Fails unless the job has no process and reads Stopped within the
/// patience of the host.
fn goes<H: ServiceHost>(
    host: &H,
    job: &Job,
    installer: &H::Installer,
    after: &str,
) -> Result<(), String> {
    let gone = within(host.patience(), || {
        host.process(job, installer).is_none()
            && matches!(installer.status(), Ok(ServiceStatus::Stopped))
    });
    expect(gone, || {
        format!(
            "timed out: {after} the job did not stop within {}; it has {} and the status {}",
            seconds(host.patience()),
            if host.process(job, installer).is_some() {
                "a process"
            } else {
                "no process"
            },
            describe_status(installer)
        )
    })
}

/// Fails unless the job stays without a process, reading Stopped, for
/// the whole quiet time.
fn stays_down<H: ServiceHost>(
    host: &H,
    job: &Job,
    installer: &H::Installer,
    after: &str,
) -> Result<(), String> {
    let mut seen = None;
    let mut status = None;
    throughout(host.quiet(), || {
        seen = host.process(job, installer);
        status = installer.status().ok();
        seen.is_none() && status == Some(ServiceStatus::Stopped)
    })
    .map_err(|at| {
        format!(
            "{after}, at {} of a watch of {}, the job had {} and the status {status:?}",
            seconds(at),
            seconds(host.quiet()),
            if seen.is_some() {
                "a process again"
            } else {
                "no process"
            }
        )
    })
}

fn describe_process(seen: Option<&JobProcess>, first: &JobProcess) -> &'static str {
    match seen {
        None => "no process",
        Some(process) if process.id == first.id => "its first process",
        Some(_) => "a new process",
    }
}

fn describe_status(installer: &impl ServiceInstaller) -> String {
    match installer.status() {
        Ok(status) => format!("{status:?}"),
        Err(error) => format!("unknown ({error})"),
    }
}

fn status_of(installer: &impl ServiceInstaller) -> Result<ServiceStatus, String> {
    installer
        .status()
        .map_err(|error| format!("the status failed: {error}"))
}

fn installed_environment<I: ServiceInstaller>(
    installer: &I,
) -> Result<Vec<(String, String)>, String> {
    installer
        .installed_environment()
        .map_err(|error| format!("the read of the installed environment failed: {error}"))
}

fn call(what: &str, result: Result<(), ServiceInstallError>) -> Result<(), String> {
    result.map_err(|error| format!("{what} failed: {error}"))
}

fn expect(holds: bool, failure: impl FnOnce() -> String) -> Result<(), String> {
    if holds { Ok(()) } else { Err(failure()) }
}

/// How often a wait looks again. A host with no patience is looked at
/// once, so the fake never sleeps.
const POLL: Duration = Duration::from_millis(100);

/// Whether `done` holds at some look within `patience`.
fn within(patience: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + patience;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL);
    }
}

/// Whether `holds` holds at every look for the whole of `quiet`, or
/// how far into `quiet` it stopped holding.
fn throughout(quiet: Duration, mut holds: impl FnMut() -> bool) -> Result<(), Duration> {
    let started = Instant::now();
    loop {
        if !holds() {
            return Err(started.elapsed());
        }
        if started.elapsed() >= quiet {
            return Ok(());
        }
        thread::sleep(POLL);
    }
}

fn seconds(duration: Duration) -> String {
    format!("{:.1} s", duration.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::service::{InMemoryServiceInstaller, ServiceDescriptor};

    /// The fake: no service manager, no process, no time.
    struct FakeHost;

    impl ServiceHost for FakeHost {
        type Installer = InMemoryServiceInstaller;

        fn installer(&self, job: &Job) -> Result<Self::Installer, String> {
            Ok(InMemoryServiceInstaller::new(ServiceDescriptor {
                label: job.label.clone(),
                executable_path: PathBuf::from("/contract/job"),
                arguments: job.arguments.clone(),
                environment: job.environment.clone(),
                stdout_path: Some(PathBuf::from("/contract/stdout.log")),
                stderr_path: Some(PathBuf::from("/contract/stderr.log")),
                keep_alive: job.keep_alive,
            }))
        }

        /// The process gets what its definition says: the fake has no
        /// process to ask.
        fn process(&self, _job: &Job, installer: &Self::Installer) -> Option<JobProcess> {
            let descriptor = installer.descriptor();
            let line = |path: &Option<PathBuf>, text: &str| {
                path.as_ref().map(|_| text.to_string()).unwrap_or_default()
            };
            installer.process_for_testing().map(|id| JobProcess {
                id,
                arguments: descriptor.arguments.clone(),
                environment: descriptor.environment.clone(),
                stdout: line(&descriptor.stdout_path, STDOUT_LINE),
                stderr: line(&descriptor.stderr_path, STDERR_LINE),
            })
        }

        fn end_process(&self, _job: &Job, installer: &Self::Installer) -> Result<(), String> {
            installer.end_process_for_testing();
            Ok(())
        }

        fn remove_definition(&self, _job: &Job, installer: &Self::Installer) -> Result<(), String> {
            installer.lose_definition_for_testing();
            Ok(())
        }

        fn patience(&self) -> Duration {
            Duration::ZERO
        }

        fn quiet(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn the_fake_keeps_every_point_of_the_contract() {
        let verdicts = run(&FakeHost);
        assert_eq!(verdicts.len(), POINTS.len());
        let failed: Vec<String> = verdicts
            .iter()
            .filter(|verdict| !verdict.passed())
            .map(|verdict| format!("{}: {:?}", verdict.point, verdict.failure))
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// A host whose installer forgets the job's variables: the body
    /// must see it, or it proves nothing against a native installer.
    struct LosesVariables;

    impl ServiceHost for LosesVariables {
        type Installer = InMemoryServiceInstaller;

        fn installer(&self, job: &Job) -> Result<Self::Installer, String> {
            FakeHost.installer(job)
        }

        fn process(&self, job: &Job, installer: &Self::Installer) -> Option<JobProcess> {
            FakeHost.process(job, installer).map(|process| JobProcess {
                environment: Vec::new(),
                ..process
            })
        }

        fn end_process(&self, job: &Job, installer: &Self::Installer) -> Result<(), String> {
            FakeHost.end_process(job, installer)
        }

        fn remove_definition(&self, job: &Job, installer: &Self::Installer) -> Result<(), String> {
            FakeHost.remove_definition(job, installer)
        }

        fn patience(&self) -> Duration {
            Duration::ZERO
        }

        fn quiet(&self) -> Duration {
            Duration::ZERO
        }
    }

    /// An installer whose install starts the job, as the native ones do,
    /// and whose start does nothing.
    struct StartDoesNothing(InMemoryServiceInstaller);

    impl ServiceInstaller for StartDoesNothing {
        fn install_and_enable(&self) -> Result<(), crate::service::ServiceInstallError> {
            self.0.install_and_enable()?;
            self.0.start_daemon()
        }
        fn disable_and_uninstall(&self) -> Result<(), crate::service::ServiceInstallError> {
            self.0.disable_and_uninstall()
        }
        fn start_daemon(&self) -> Result<(), crate::service::ServiceInstallError> {
            Ok(())
        }
        fn stop_daemon(&self) -> Result<(), crate::service::ServiceInstallError> {
            self.0.stop_daemon()
        }
        fn kill_daemon(&self) -> Result<(), crate::service::ServiceInstallError> {
            self.0.kill_daemon()
        }
        fn status(&self) -> Result<ServiceStatus, crate::service::ServiceInstallError> {
            self.0.status()
        }
        fn installed_environment(
            &self,
        ) -> Result<Vec<(String, String)>, crate::service::ServiceInstallError> {
            self.0.installed_environment()
        }
        fn held_without_definition(&self) -> Result<bool, crate::service::ServiceInstallError> {
            self.0.held_without_definition()
        }
    }

    struct StartsAtInstall;

    impl ServiceHost for StartsAtInstall {
        type Installer = StartDoesNothing;

        fn installer(&self, job: &Job) -> Result<Self::Installer, String> {
            FakeHost.installer(job).map(StartDoesNothing)
        }

        fn process(&self, job: &Job, installer: &Self::Installer) -> Option<JobProcess> {
            FakeHost.process(job, &installer.0)
        }

        fn end_process(&self, job: &Job, installer: &Self::Installer) -> Result<(), String> {
            FakeHost.end_process(job, &installer.0)
        }

        fn remove_definition(&self, job: &Job, installer: &Self::Installer) -> Result<(), String> {
            FakeHost.remove_definition(job, &installer.0)
        }

        fn patience(&self) -> Duration {
            Duration::ZERO
        }

        fn quiet(&self) -> Duration {
            Duration::ZERO
        }
    }

    #[test]
    fn a_start_that_does_nothing_fails_the_start_point_only() {
        let failed: Vec<&str> = run(&StartsAtInstall)
            .into_iter()
            .filter(|verdict| !verdict.passed())
            .map(|verdict| verdict.point)
            .collect();
        assert_eq!(failed, ["start"]);
    }

    #[test]
    fn a_job_that_lost_its_variables_fails_that_point_only() {
        let failed: Vec<&str> = run(&LosesVariables)
            .into_iter()
            .filter(|verdict| !verdict.passed())
            .map(|verdict| verdict.point)
            .collect();
        assert_eq!(failed, ["environment"]);
    }
}
