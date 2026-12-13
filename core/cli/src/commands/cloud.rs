//! One look into a cloud, for the commands that set a profile up.
//!
//! The daemon binary looks into an account, because it is the one that
//! can read a stored sign-in (`vapord cloud`). The disks of this
//! device are looked at in this process.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use vapor_daemon::cloud_look::{self, CloudAnswer, CloudRefusal, CloudRequest, HELPER_COMMAND};
use vapor_shared::constants::{folders as codes, provider as kinds};

use super::daemon_binary::{self, DaemonBinarySource};

/// Asks for one look. The commands take it as a value, so that a test
/// gives a script.
pub type Ask<'a> = dyn FnMut(&CloudRequest) -> CloudAnswer + 'a;

pub fn ask(request: &CloudRequest) -> CloudAnswer {
    // A `vapord` that is only on the `PATH` can be of another build,
    // and one that does not know the request starts a daemon.
    let daemon = daemon_binary::locate()
        .filter(|daemon| daemon.source != DaemonBinarySource::SearchPath)
        .filter(|_| request.provider != kinds::FILESYSTEM);
    let limit = Duration::from_secs(codes::LOOK_TIMEOUT_SECONDS);
    match daemon {
        Some(daemon) => ask_the_daemon_binary(&daemon.path, request, limit),
        None => answer_here(request, limit),
    }
}

/// Looks in this process, on a thread, so that a look that hangs ends
/// at the same limit.
fn answer_here(request: &CloudRequest, limit: Duration) -> CloudAnswer {
    let asked = request.clone();
    within(request, limit, move || cloud_look::answer(&asked))
}

/// The answer of `look`, which runs on a thread until it returns, or a
/// refusal when it gives none within `limit`.
fn within(
    request: &CloudRequest,
    limit: Duration,
    look: impl FnOnce() -> CloudAnswer + Send + 'static,
) -> CloudAnswer {
    let (sender, answer) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(look());
    });
    match answer.recv_timeout(limit) {
        Ok(answer) => answer,
        Err(RecvTimeoutError::Timeout) => no_answer(request, limit),
        // The thread ended with no answer: the look panicked.
        Err(RecvTimeoutError::Disconnected) => CloudAnswer::Refused(CloudRefusal::new(
            codes::REFUSAL_FAILED,
            format!(
                "the look into {} failed",
                kinds::display_name(&request.provider)
            ),
        )),
    }
}

fn no_answer(request: &CloudRequest, limit: Duration) -> CloudAnswer {
    CloudAnswer::Refused(CloudRefusal::new(
        codes::REFUSAL_NO_ANSWER,
        format!(
            "{} gave no answer in {} seconds",
            kinds::display_name(&request.provider),
            limit.as_secs()
        ),
    ))
}

fn ask_the_daemon_binary(daemon: &Path, request: &CloudRequest, limit: Duration) -> CloudAnswer {
    let refused = |code, message: String| CloudAnswer::Refused(CloudRefusal::new(code, message));
    let failed = |message| refused(codes::REFUSAL_FAILED, message);
    let program = daemon.display();
    let mut child = match Command::new(daemon)
        .arg(HELPER_COMMAND)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return failed(format!("cannot run {program}: {error}")),
    };
    if let Some(input) = child.stdin.take() {
        // A write that fails shows as an answer that is not there.
        let _ = serde_json::to_writer(input, request);
    }
    let output = child.stdout.take();
    let (sender, answer) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut output) = output {
            let _ = output.read_to_string(&mut text);
        }
        let _ = sender.send(text);
    });
    let answer = answer.recv_timeout(limit);
    if answer == Err(RecvTimeoutError::Timeout) {
        let _ = child.kill();
    }
    let ended = child.wait();
    match answer {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| {
            failed(match ended {
                Ok(status) => format!("{program} gave no answer ({status})"),
                Err(error) => format!("{program} gave no answer: {error}"),
            })
        }),
        Err(_) => no_answer(request, limit),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use vapor_daemon::cloud_look::CloudLook;

    /// A program in place of `vapord` that runs `script`. Another
    /// process writes it: a file that a thread of this one has open for
    /// writing does not start.
    fn daemon_that_runs(temp: &TempDir, script: &str) -> std::path::PathBuf {
        let path = temp.path().join("vapord");
        let made = Command::new("sh")
            .arg("-c")
            .arg(r#"printf '#!/bin/sh\n%s\n' "$2" > "$1" && chmod 700 "$1""#)
            .args(["sh".as_ref(), path.as_os_str(), script.as_ref()])
            .status()
            .expect("sh");
        assert!(made.success());
        path
    }

    fn request() -> CloudRequest {
        CloudRequest {
            provider: kinds::GDRIVE.to_string(),
            profile_id: "default".to_string(),
            look: CloudLook::Account,
        }
    }

    fn code(answer: &CloudAnswer) -> &str {
        match answer {
            CloudAnswer::Refused(refusal) => &refusal.code,
            _ => "",
        }
    }

    /// The request is on the standard input, and no argument holds any
    /// of it.
    #[test]
    fn the_daemon_binary_gets_the_request_on_its_input_and_answers_on_its_output() {
        let temp = TempDir::new().expect("temp");
        let seen = temp.path().join("seen");
        let daemon = daemon_that_runs(
            &temp,
            &format!(
                "echo \"$@\" > '{0}'; cat >> '{0}'\necho '{{\"answer\":\"account\",\"email\":\"a@example.test\"}}'",
                seen.display()
            ),
        );
        let answer = ask_the_daemon_binary(&daemon, &request(), Duration::from_secs(30));
        assert_eq!(
            answer,
            CloudAnswer::Account {
                email: Some("a@example.test".to_string())
            }
        );
        assert_eq!(
            std::fs::read_to_string(seen).expect("seen"),
            "cloud\n{\"provider\":\"gdrive\",\"profileId\":\"default\",\"look\":{\"at\":\"account\"}}"
        );
    }

    #[test]
    fn a_daemon_binary_that_gives_no_answer_ends_at_the_limit_or_with_its_failure() {
        let temp = TempDir::new().expect("temp");
        let silent = daemon_that_runs(&temp, "exec sleep 600");
        let answer = ask_the_daemon_binary(&silent, &request(), Duration::from_millis(50));
        assert_eq!(code(&answer), codes::REFUSAL_NO_ANSWER, "{answer:?}");

        let broken = daemon_that_runs(&temp, "exit 7");
        let answer = ask_the_daemon_binary(&broken, &request(), Duration::from_secs(30));
        assert_eq!(code(&answer), codes::REFUSAL_FAILED, "{answer:?}");

        let gone = temp.path().join("nothing");
        let answer = ask_the_daemon_binary(&gone, &request(), Duration::from_secs(30));
        assert_eq!(code(&answer), codes::REFUSAL_FAILED, "{answer:?}");
    }

    #[test]
    fn a_look_in_this_process_ends_at_the_limit_or_with_its_failure() {
        let (_open, waits) = mpsc::channel::<()>();
        let blocked = move || {
            let _ = waits.recv();
            CloudAnswer::Account { email: None }
        };
        let answer = within(&request(), Duration::from_millis(50), blocked);
        assert_eq!(code(&answer), codes::REFUSAL_NO_ANSWER, "{answer:?}");

        let answer = within(&request(), Duration::from_secs(30), || {
            panic!("a look that breaks")
        });
        assert_eq!(code(&answer), codes::REFUSAL_FAILED, "{answer:?}");
    }
}
