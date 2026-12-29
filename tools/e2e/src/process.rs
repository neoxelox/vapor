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
/// kills it when it runs longer than `limit`. `what` names the command in a
/// failure. A caller whose arguments can hold a secret leaves them out of it.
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
    end_within(child, limit, what, look)
}

/// Waits for a child that runs, as [`run_with_a_look`] does. A stream that the
/// caller took from it reads as empty.
pub fn end_within(
    mut child: Child,
    limit: Duration,
    what: &str,
    look: &dyn Fn(u32) -> String,
) -> Result<Finished, Failure> {
    // Both pipes are read while the child runs, so a child that writes
    // more than a pipe holds never waits on the harness.
    let stdout = read_on_a_thread(child.stdout.take());
    let stderr = read_on_a_thread(child.stderr.take());
    let deadline = Instant::now() + limit;
    let mut said = None;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let seen = look(child.id());
            let _ = child.kill();
            reap(&mut child);
            return Err(Failure::new(format!(
                "{what} did not end within {}s and was stopped{seen}",
                limit.as_secs()
            )));
        }
        // Most children end at the moment that their output ends, so a short
        // command does not wait for the next poll.
        match said {
            None => said = stdout.recv_timeout(Duration::from_millis(20)).ok(),
            Some(_) => std::thread::sleep(Duration::from_millis(2)),
        }
    };
    // The pipes end with the last process that has them, and that can be
    // another one than the child.
    let rest = || (deadline.saturating_duration_since(Instant::now())).max(END_OF_A_PIPE);
    let stdout = said.or_else(|| stdout.recv_timeout(rest()).ok());
    let (Some(stdout), Ok(stderr)) = (stdout, stderr.recv_timeout(rest())) else {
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

/// Collects a child that got its end. One that sits in a call of the kernel
/// does not go, and the harness goes on without it.
fn reap(child: &mut Child) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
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

static TURN: Mutex<()> = Mutex::new(());

/// Runs `make`, which starts a process or makes a pipe or a socket, while
/// nothing else in the harness does so.
///
/// macOS makes a pipe or a socket and then marks it as one that no child gets,
/// in two steps. A child that another thread starts between the two has it
/// too. When that child is a daemon, the pipe stays open for as long as the
/// daemon runs, and whoever reads the output of a command waits for it, long
/// after the command ended. Two scenarios that wait for the daemon of each
/// other wait for ever. With 12 threads and no turn, 13 of 18 000 commands
/// waited for a child of another thread. With the turn, none did.
pub fn in_turn<T>(make: impl FnOnce() -> T) -> T {
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    make()
}

/// The starts of a process whose output is read, or that lives long. A start
/// with `Command::status` takes no turn: it makes no pipe, and such a process
/// ends at once, so a pipe that it got is not open for long.
pub trait InTurn {
    /// `Command::spawn`.
    fn spawn_in_turn(&mut self) -> std::io::Result<Child>;
    /// `Command::output`.
    fn output_in_turn(&mut self) -> std::io::Result<Output>;
}

impl InTurn for Command {
    fn spawn_in_turn(&mut self) -> std::io::Result<Child> {
        in_turn(|| self.spawn())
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

/// Takes a daemon out that ended: the system can give its process id away.
pub fn forget_daemon(runtime_directory: &Path, pid: u32) {
    let mut daemons = DAEMONS.lock().unwrap_or_else(PoisonError::into_inner);
    if daemons.get(runtime_directory) == Some(&pid) {
        daemons.remove(runtime_directory);
    }
}

pub fn daemon_of(runtime_directory: &Path) -> Option<u32> {
    let daemons = DAEMONS.lock().unwrap_or_else(PoisonError::into_inner);
    daemons.get(runtime_directory).copied()
}

/// What the threads of the process `pid` do now, as the system tells it.
pub fn stacks_of(pid: u32) -> String {
    let mut command = if cfg!(target_os = "macos") {
        let mut sample = Command::new("/usr/bin/sample");
        // With no file named, it leaves one in the temporary folder too.
        sample.args([&pid.to_string(), "1", "-mayDie", "-file", "/dev/stdout"]);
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
    let limit = crate::wait::scaled(Duration::from_secs(30));
    match run_bounded(command, None, limit, "the look at a process") {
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
        // A read gets `END_OF_A_PIPE` in every case, so this limit costs no
        // time, and a slow machine has it to start the shell.
        let error = run_bounded(command, None, END_OF_A_PIPE, "the parent")
            .expect_err("the output does not end");
        assert!(error.message.contains("keeps its output open"), "{error}");
        assert!(began.elapsed() < Duration::from_secs(18));
    }

    #[test]
    fn a_start_waits_for_its_turn() {
        let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let (started, starts) = mpsc::channel();
        let other = std::thread::spawn(move || {
            let output = Command::new("true").output_in_turn();
            let _ = started.send(output.is_ok_and(|output| output.status.success()));
        });
        assert!(starts.recv_timeout(Duration::from_millis(300)).is_err());
        drop(turn);
        assert_eq!(starts.recv_timeout(Duration::from_secs(60)), Ok(true));
        other.join().expect("the other thread");
    }

    /// One start with no turn is enough to give a pipe of another thread away.
    #[test]
    fn every_process_of_the_harness_starts_in_its_turn() {
        let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let here = sources.join("process.rs");
        let mut folders = vec![sources];
        let mut wrong = Vec::new();
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).expect("the sources").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                } else if path != here {
                    let source = std::fs::read_to_string(&path).expect("a source");
                    for (at, line) in source.lines().enumerate() {
                        if [".spawn()", ".output()", ".accept()"]
                            .iter()
                            .any(|start| line.contains(start) && !line.contains("in_turn("))
                        {
                            wrong.push(format!("{}:{}", path.display(), at + 1));
                        }
                    }
                }
            }
        }
        assert_eq!(wrong, Vec::<String>::new(), "use `InTurn`");
    }
}
