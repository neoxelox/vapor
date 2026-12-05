//! A child process with a limit on how long it may run. A command that
//! waits on something nobody answers (a dialog of the OS, a prompt on a
//! terminal that is not there) must fail the run, not hang it.

use std::io::{Read, Write};
use std::process::{Command, ExitStatus, Stdio};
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
    mut command: Command,
    input: Option<&[u8]>,
    limit: Duration,
    what: &str,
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
        .spawn()
        .map_err(|error| Failure::new(format!("could not run {what}: {error}")))?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // A child that exits before it reads shows as its exit status.
        let _ = stdin.write_all(input);
    }
    // Both pipes are read while the child runs, so a child that writes
    // more than a pipe holds never waits on the harness.
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let stdout = std::thread::spawn(move || read_all(out.as_mut()));
    let stderr = std::thread::spawn(move || read_all(err.as_mut()));
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::new(format!(
                    "{what} did not end within {}s and was stopped",
                    limit.as_secs()
                )));
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    Ok(Finished {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

fn read_all(pipe: Option<&mut impl Read>) -> String {
    let mut bytes = Vec::new();
    if let Some(pipe) = pipe {
        let _ = pipe.read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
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
}
