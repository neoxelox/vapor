//! A child process with a limit on how long it may run. A command that
//! waits on something nobody answers (a dialog of the OS, a prompt on a
//! terminal that is not there) must fail the run, not hang it.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::Failure;

#[derive(Debug)]
pub struct Finished {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `command` to its end, with `input` on its standard input, and
/// kills it when it runs longer than `limit`. `what` names the command
/// in a failure; it never holds an argument, so a failure cannot quote
/// one.
pub fn run_bounded(
    command: Command,
    input: Option<&[u8]>,
    limit: Duration,
    what: &str,
) -> Result<Finished, Failure> {
    run_with_a_look(command, input, limit, what, &|_| String::new())
}

/// [`run_bounded`], with a look at the command that reached its limit, before
/// it is ended. `look` gets its process id and gives what the failure says
/// next to the limit.
pub fn run_with_a_look(
    mut command: Command,
    input: Option<&[u8]>,
    limit: Duration,
    what: &str,
    look: &dyn Fn(u32) -> String,
) -> Result<Finished, Failure> {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn_in_turn()
        .map_err(|error| Failure::new(format!("could not run {what}: {error}")))?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // A child that exits before it reads shows as its exit status.
        let _ = stdin.write_all(input);
    }
    // Both pipes are read while the child runs, so a child that writes
    // more than a pipe holds never waits on the harness.
    let stdout = read_on_a_thread(child.stdout.take());
    let stderr = read_on_a_thread(child.stderr.take());
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let seen = look(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::new(format!(
                    "{what} did not end within {}s and was stopped{seen}",
                    limit.as_secs()
                )));
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    // The pipes end with the last process that has them, and that can be
    // another one than the child.
    let rest = || (deadline.saturating_duration_since(Instant::now())).max(END_OF_A_PIPE);
    let (Ok(stdout), Ok(stderr)) = (stdout.recv_timeout(rest()), stderr.recv_timeout(rest()))
    else {
        return Err(Failure::new(format!(
            "{what} ended with {status}, and another process still keeps its output open"
        )));
    };
    Ok(Finished {
        status,
        stdout,
        stderr,
    })
}

/// How long the output of a child that ended gets at least to end too.
const END_OF_A_PIPE: Duration = Duration::from_secs(5);

fn read_on_a_thread(pipe: Option<impl Read + Send + 'static>) -> Receiver<String> {
    let (all, end) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = all.send(String::from_utf8_lossy(&bytes).into_owned());
    });
    end
}

/// The two ways in which the harness starts a process whose output it reads,
/// or that lives long: one start at a time in the whole harness.
///
/// macOS makes a pipe and then marks it as one that no child gets, in two
/// steps. A child that another thread starts between the two has the pipe
/// too. When that child is a daemon, the pipe stays open for as long as the
/// daemon runs, and whoever reads the output of a command waits for it, long
/// after the command ended. Two scenarios that wait for the daemon of each
/// other wait for ever. With 12 threads and no turn, 13 of 18 000 commands
/// waited for a child of another thread. With the turn, none did.
pub trait InTurn {
    /// `Command::spawn`.
    fn spawn_in_turn(&mut self) -> std::io::Result<Child>;
    /// `Command::output`.
    fn output_in_turn(&mut self) -> std::io::Result<Output>;
}

impl InTurn for Command {
    fn spawn_in_turn(&mut self) -> std::io::Result<Child> {
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        self.spawn()
    }

    fn output_in_turn(&mut self) -> std::io::Result<Output> {
        self.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_in_turn()?
            .wait_with_output()
    }
}

/// The daemon of each runtime directory, for the look at a command that hangs.
static DAEMONS: Mutex<BTreeMap<PathBuf, u32>> = Mutex::new(BTreeMap::new());

pub fn note_daemon(runtime_directory: &Path, pid: u32) {
    let mut daemons = DAEMONS.lock().unwrap_or_else(PoisonError::into_inner);
    daemons.insert(runtime_directory.to_path_buf(), pid);
}

pub fn daemon_of(runtime_directory: &Path) -> Option<u32> {
    let daemons = DAEMONS.lock().unwrap_or_else(PoisonError::into_inner);
    daemons.get(runtime_directory).copied()
}

/// What the threads of the process `pid` do now, as the system tells it.
pub fn stacks_of(pid: u32) -> String {
    let mut command = if cfg!(target_os = "macos") {
        let mut sample = Command::new("/usr/bin/sample");
        sample.args([&pid.to_string(), "1", "-mayDie"]);
        sample
    } else {
        let mut threads = Command::new("sh");
        let list = format!(
            "for t in /proc/{pid}/task/*; do echo \"$(cat $t/comm) waits in $(cat $t/wchan)\"; done"
        );
        threads.args(["-c", &list]);
        threads
    };
    command.stdin(Stdio::null());
    match run_bounded(
        command,
        None,
        Duration::from_secs(20),
        "the look at a process",
    ) {
        Ok(seen) => format!("{}{}", seen.stdout, seen.stderr),
        Err(failure) => failure.message,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_command_that_ends_gives_its_output_and_one_that_hangs_is_stopped() {
        let mut echo = Command::new("sh");
        echo.args(["-c", "cat; echo done >&2"]);
        let finished = run_bounded(echo, Some(b"from stdin"), Duration::from_secs(10), "sh")
            .expect("the command ends");
        assert!(finished.status.success());
        assert_eq!(finished.stdout, "from stdin");
        assert_eq!(finished.stderr.trim(), "done");

        let mut hang = Command::new("sh");
        hang.args(["-c", "sleep 30"]);
        let started = Instant::now();
        let error = run_bounded(hang, None, Duration::from_millis(200), "the sleeper")
            .expect_err("the command is stopped");
        assert!(error.message.contains("the sleeper did not end"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_child_that_outlives_the_command_and_keeps_its_output_open_is_named() {
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 20 & echo started"]);
        let began = Instant::now();
        let error = run_bounded(command, None, Duration::from_millis(100), "the parent")
            .expect_err("the output does not end");
        assert!(error.message.contains("keeps its output open"), "{error}");
        assert!(began.elapsed() < Duration::from_secs(18));
    }

    /// One start with no turn is enough to give a pipe of another thread away.
    #[test]
    fn every_process_of_the_harness_starts_in_its_turn() {
        let mut folders = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut wrong = Vec::new();
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).expect("the sources").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                } else if !path.ends_with("process.rs") {
                    let source = std::fs::read_to_string(&path).expect("a source");
                    for (at, line) in source.lines().enumerate() {
                        if line.contains(".spawn()") || line.contains(".output()") {
                            wrong.push(format!("{}:{}", path.display(), at + 1));
                        }
                    }
                }
            }
        }
        assert_eq!(wrong, Vec::<String>::new(), "use `InTurn`");
    }
}
