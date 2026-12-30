//! The supervisor: the one process that restarts a crashed daemon.
//!
//! Its program is `vapors`, next to the CLI, so a list of processes shows
//! what it is. The job of the service manager names the CLI
//! (`vapor service check --loop`), and never `vapors`: a job file that an
//! older build wrote stays right, and an older build that comes back finds
//! a job that it can run. The CLI becomes `vapors`, in the same process.
//! With no `vapors` of its own build next to it, in the middle of an install,
//! the CLI does the work itself until the program is there.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use vapor_shared::constants;

use super::service::BinaryStamp;
use super::version;

/// What the job starts the CLI with.
pub const JOB_ARGUMENTS: [&str; 3] = ["service", "check", "--loop"];

/// The options of the loop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoopOptions {
    pub interval: Duration,
    pub json: bool,
}

/// What `vapors` was started for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Start {
    Loop(LoopOptions),
    Version,
    /// Nothing that the CLI starts it with. Holds the line for the person.
    Refused(String),
}

impl LoopOptions {
    pub fn new(interval_seconds: Option<u64>, json: bool) -> Self {
        let seconds = interval_seconds.unwrap_or(constants::service::HEALTH_TICK_INTERVAL_SECONDS);
        Self {
            interval: Duration::from_secs(seconds),
            json,
        }
    }

    /// The arguments that give `vapors` these options.
    pub fn arguments(&self) -> Vec<OsString> {
        let mut arguments: Vec<OsString> = JOB_ARGUMENTS.iter().map(OsString::from).collect();
        arguments.push("--interval".into());
        arguments.push(self.interval.as_secs().to_string().into());
        if self.json {
            arguments.push("--json".into());
        }
        arguments
    }
}

/// Reads the arguments of `vapors`. A person who starts it by hand gets a
/// line, and nothing is touched: only the arguments that the CLI gives
/// start the loop.
pub fn read_arguments(arguments: impl IntoIterator<Item = OsString>) -> Start {
    let given: Vec<String> = arguments
        .into_iter()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let mut words = given.iter().map(String::as_str);
    if given.len() == 1 && matches!(given[0].as_str(), "--version" | "-V") {
        return Start::Version;
    }
    let refused = || {
        Start::Refused(format!(
            "this is a part of Vapor that starts by itself; use `{} service status` to see it",
            constants::runtime::CLI_BINARY_NAME,
        ))
    };
    if !JOB_ARGUMENTS
        .iter()
        .all(|expected| words.next() == Some(expected))
    {
        return refused();
    }
    let (mut interval, mut json) = (None, false);
    while let Some(word) = words.next() {
        match word {
            "--json" => json = true,
            "--interval" => match words.next().map(str::parse::<u64>) {
                Some(Ok(seconds)) if seconds > 0 => interval = Some(seconds),
                _ => return refused(),
            },
            _ => return refused(),
        }
    }
    Start::Loop(LoopOptions::new(interval, json))
}

/// Where the program of the supervisor belongs: next to the CLI.
pub fn program_next_to(cli: &Path) -> PathBuf {
    cli.with_file_name(format!(
        "{}{}",
        constants::runtime::SUPERVISOR_BINARY_NAME,
        std::env::consts::EXE_SUFFIX
    ))
}

/// The programs that this supervisor came from. An install replaces them,
/// and the supervisor of before then ends, so that the service manager
/// starts the new one.
#[derive(Debug)]
pub struct Programs(Vec<(PathBuf, BinaryStamp)>);

impl Programs {
    /// The CLI that the job names, and the program next to it. Both, because
    /// an install that stopped in the middle can have replaced only one.
    pub fn of(cli: &Path) -> Self {
        let paths = [cli.to_path_buf(), program_next_to(cli)];
        Self(
            paths
                .into_iter()
                .map(|path| {
                    let stamp = BinaryStamp::of(&path);
                    (path, stamp)
                })
                .collect(),
        )
    }

    /// Whether one of them is another file now, or came where none was.
    pub fn changed(&self) -> bool {
        self.0.iter().any(|(path, before)| {
            let now = BinaryStamp::of(path);
            before.replaced_by(&now) || before.came_with(&now)
        })
    }
}

/// `vapor service check --loop`: becomes `vapors` where the program is
/// there. Returns when it is not, when it does not start, and when it is of
/// another build; the caller then supervises itself.
pub fn become_supervisor(cli: &Path, options: LoopOptions) {
    let program = program_next_to(cli);
    if !program.is_file() {
        return;
    }
    let reason = match starts_as_this_build(&program, VERSION_LIMIT) {
        Ok(()) => {
            vapor_platform::process::become_program(&program, &options.arguments()).to_string()
        }
        Err(reason) => reason,
    };
    eprintln!(
        "vapor: warning: {} is not used ({reason}); this process does its work",
        program.display()
    );
}

/// How long `vapors --version` may take. macOS checks a new program at its
/// first start, and a Mac is slow right after a login. After a refusal the
/// CLI does the work until the next login or the next install.
const VERSION_LIMIT: Duration = Duration::from_secs(30);

/// Asks the program for its version. macOS ends a program with a damaged
/// signature only when it runs, in the place of the one that became it, and
/// launchd would start that again and again.
fn starts_as_this_build(program: &Path, limit: Duration) -> Result<(), String> {
    let mut child = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("it does not start: {error}"))?;
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("it does not say its version".to_string());
            }
        }
    };
    if !status.success() {
        return Err(format!("it ended with {status}"));
    }
    let mut said = String::new();
    if let Some(mut output) = child.stdout.take() {
        output
            .read_to_string(&mut said)
            .map_err(|error| format!("its version cannot be read: {error}"))?;
    }
    if said.trim_end() == version::of(constants::runtime::SUPERVISOR_BINARY_NAME) {
        Ok(())
    } else {
        Err(format!("it is another build, {}", said.trim_end()))
    }
}

/// Supervises the daemon until a signal, an update, or the end of the job.
/// `programs` are the ones that it started from.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn run(
    programs: Option<Programs>,
    options: LoopOptions,
) -> Result<std::process::ExitCode, String> {
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{daemon_binary, ipc, service};

    let daemon = daemon_binary::for_a_service()?;
    let service = service::native_service(daemon).map_err(|error| error.to_string())?;
    // A supervisor that the service manager started always reaches it; one
    // run by hand with another HOME has nothing to supervise.
    let jobs = match &service.jobs {
        Ok(jobs) => jobs,
        Err(reason) => {
            eprintln!("vapor: {reason}");
            return Ok(ExitCode::SUCCESS);
        }
    };
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    vapor_platform::ProcessSupervisor::register_shutdown_handler(
        &vapor_platform::NativeProcessSupervisor::new(),
        move || flag.store(true, Ordering::SeqCst),
    )
    .map_err(|error| error.to_string())?;
    // A supervisor that starts after an update is the new build: a daemon of
    // the old one still runs, and is replaced here. The supervisor of the
    // old build ended itself when it saw a program replaced, which is what
    // started this one. An error here (a daemon slow to exit) does not end
    // the supervisor: the replacement left the daemon meant to run, and the
    // ticks below start it.
    let watch = service::SupervisorWatch::every(options.interval);
    if let Err(error) = service::replace_an_older_daemon_in_turn(
        &service.manager,
        jobs,
        &ipc::running_daemon_build,
        watch.change_limit,
        &stop,
    ) {
        eprintln!("vapor: warning: replacing the daemon of another build: {error}");
    }
    service::check_loop(
        &service.manager,
        jobs.daemon.as_ref(),
        watch,
        options.json,
        &stop,
        &service::SupervisorLooks {
            updated: &|| programs.as_ref().is_some_and(Programs::changed),
            answers: &|| ipc::daemon_answers(),
            change: &jobs.change,
        },
    )
    .map_err(|error| error.to_string())?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn read(arguments: &[&str]) -> Start {
        read_arguments(arguments.iter().map(OsString::from))
    }

    #[test]
    fn only_what_the_cli_gives_starts_the_loop() {
        for options in [
            LoopOptions::new(None, false),
            LoopOptions::new(Some(7), true),
        ] {
            assert_eq!(read_arguments(options.arguments()), Start::Loop(options));
        }
        assert_eq!(read(&["--version"]), Start::Version);
        for by_hand in [
            &[][..],
            &["--help"],
            &["service"],
            &["service", "check"],
            &["service", "stop"],
            &["service", "check", "--loop", "--interval"],
            &["service", "check", "--loop", "--interval", "0"],
            &["service", "check", "--loop", "--interval", "soon"],
            &["service", "check", "--loop", "now"],
            &["--version", "service", "check", "--loop"],
        ] {
            assert!(
                matches!(read(by_hand), Start::Refused(_)),
                "{by_hand:?} starts something"
            );
        }
    }

    /// A program that never ends must not hold up the supervision.
    #[cfg(unix)]
    #[test]
    fn a_program_that_does_not_say_its_version_is_ended_and_not_used() {
        let temp = TempDir::new().expect("temp");
        let program = temp.path().join("vapors");
        // Another process writes it: one that this process has open for
        // writing can reach the child of another test, and does not start.
        let made = Command::new("sh")
            .arg("-c")
            .arg(r#"printf '#!/bin/sh\necho $$ > "$0.pid"\nexec sleep 600\n' > "$1" && chmod 700 "$1""#)
            .arg("sh")
            .arg(&program)
            .status()
            .expect("make the script");
        assert!(made.success());
        let pid = temp.path().join("vapors.pid");
        let mut refused = Ok(());
        // The limit only has to be longer than the start of the script.
        while !pid.exists() {
            refused = starts_as_this_build(&program, Duration::from_millis(500));
        }
        let refused = refused.expect_err("it never ends");
        assert!(refused.contains("does not say its version"), "{refused}");
        let pid = fs::read_to_string(&pid).expect("its number");
        let runs = Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .expect("kill");
        assert!(!runs.success(), "it still runs");
    }

    /// An install replaces the programs one after the other, and can stop
    /// between two of them.
    #[test]
    fn a_program_that_came_or_was_replaced_ends_the_supervisor_and_one_that_went_does_not() {
        let temp = TempDir::new().expect("temp");
        let cli = temp.path().join(constants::runtime::CLI_BINARY_NAME);
        let own = program_next_to(&cli);
        fs::write(&cli, b"old").expect("cli");

        // `vapors` was not there yet: the CLI does the work until it is.
        let without = Programs::of(&cli);
        assert!(!without.changed());
        fs::write(&own, b"old").expect("vapors");
        assert!(without.changed());

        for replaced in [&cli, &own] {
            let programs = Programs::of(&cli);
            assert!(!programs.changed());
            // In the middle of an install the file is gone for a moment.
            fs::remove_file(replaced).expect("remove");
            assert!(!programs.changed(), "{} went", replaced.display());
            fs::write(replaced, b"a new build").expect("replace");
            assert!(programs.changed(), "{} is another one", replaced.display());
            fs::write(replaced, b"old").expect("back");
        }
    }
}
