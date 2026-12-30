//! One look into a cloud, for the commands that set a profile up.
//!
//! The daemon binary looks into an account, because it is the one that
//! can read a stored sign-in (`vapord cloud`). The disks of this
//! device are looked at in this process.

use std::io::{IsTerminal, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use vapor_daemon::cloud_look::{
    self, CloudAnswer, CloudLook, CloudRefusal, CloudRequest, HELPER_COMMAND,
};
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
    // The user said yes and waits. Each other look has its own words.
    let (limit, _line) = match &request.look {
        CloudLook::Source { path, .. } => (
            codes::SOURCE_LOOK_TIMEOUT_SECONDS,
            Some(LaterLine::on_a_terminal(format!(
                "Vapor looks into the cloud folder {path}, to know which folder your yes is for."
            ))),
        ),
        _ => (codes::LOOK_TIMEOUT_SECONDS, None),
    };
    let limit = Duration::from_secs(limit);
    match daemon {
        Some(daemon) => ask_the_daemon_binary(&daemon.path, request, limit),
        None => answer_here(request, limit),
    }
}

/// A line for a person who waits: it comes on the standard error, and only
/// when this lives longer than a moment.
struct LaterLine {
    /// Dropped with this, which ends the thread that waits to say it.
    _done: Option<mpsc::Sender<()>>,
}

impl LaterLine {
    const MOMENT: Duration = Duration::from_secs(1);

    fn on_a_terminal(line: String) -> Self {
        if !std::io::stderr().is_terminal() {
            return Self { _done: None };
        }
        Self::after(Self::MOMENT, move || eprintln!("{line}"))
    }

    fn after(moment: Duration, say: impl FnOnce() + Send + 'static) -> Self {
        let (done, waits) = mpsc::channel();
        std::thread::spawn(move || {
            if waits.recv_timeout(moment) == Err(RecvTimeoutError::Timeout) {
                say();
            }
        });
        Self { _done: Some(done) }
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
    let (input, to_the_child) = match std::io::pipe() {
        Ok(pipe) => pipe,
        Err(error) => return failed(format!("cannot run {program}: {error}")),
    };
    let for_the_child = match input.try_clone() {
        Ok(input) => input,
        Err(error) => return failed(format!("cannot run {program}: {error}")),
    };
    let mut child = match Command::new(daemon)
        .arg(HELPER_COMMAND)
        .stdin(for_the_child)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return failed(format!("cannot run {program}: {error}")),
    };
    // A program that does not read holds only this thread. The end that it
    // reads from stays open here too: a write to a pipe with no reader ends
    // `vapor` with a signal.
    let asked = request.clone();
    std::thread::spawn(move || {
        let _ = serde_json::to_writer(&to_the_child, &asked);
        drop(to_the_child);
        drop(input);
    });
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
                email: Some("a@example.test".to_string()),
                picture: None,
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
        let pid = temp.path().join("pid");
        let script = format!("echo $$ > '{}'; exec sleep 600", pid.display());
        let silent = daemon_that_runs(&temp, &script);
        // It does not read the request, which is more than a pipe holds.
        let long = CloudRequest {
            look: CloudLook::Folder {
                path: "a".repeat(1 << 20),
                spelling: cloud_look::Spelling::Exact,
            },
            ..request()
        };
        let answer = ask_the_daemon_binary(&silent, &long, Duration::from_secs(2));
        assert_eq!(code(&answer), codes::REFUSAL_NO_ANSWER, "{answer:?}");
        // The process of the look is ended when the answer is there.
        let pid = std::fs::read_to_string(pid).expect("it ran");
        let is_there = Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .expect("kill");
        assert!(!is_there.success(), "process {} stays", pid.trim());

        let broken = daemon_that_runs(&temp, "exit 7");
        let answer = ask_the_daemon_binary(&broken, &long, Duration::from_secs(30));
        assert_eq!(code(&answer), codes::REFUSAL_FAILED, "{answer:?}");

        let gone = temp.path().join("nothing");
        let answer = ask_the_daemon_binary(&gone, &request(), Duration::from_secs(30));
        assert_eq!(code(&answer), codes::REFUSAL_FAILED, "{answer:?}");
    }

    #[test]
    fn a_line_for_a_person_who_waits_comes_only_after_a_moment() {
        let (said, line) = mpsc::channel();
        let say = |what: &'static str| {
            let said = said.clone();
            move || said.send(what).expect("the test listens")
        };
        drop(LaterLine::after(
            Duration::from_secs(600),
            say("a short look"),
        ));
        let waits = LaterLine::after(Duration::from_millis(1), say("a long look"));
        assert_eq!(line.recv(), Ok("a long look"));
        drop(waits);
        assert!(line.try_recv().is_err());
    }

    #[test]
    fn a_look_in_this_process_ends_at_the_limit_or_with_its_failure() {
        let (_open, waits) = mpsc::channel::<()>();
        let blocked = move || {
            let _ = waits.recv();
            CloudAnswer::Account {
                email: None,
                picture: None,
            }
        };
        let answer = within(&request(), Duration::from_millis(50), blocked);
        assert_eq!(code(&answer), codes::REFUSAL_NO_ANSWER, "{answer:?}");

        let answer = within(&request(), Duration::from_secs(30), || {
            panic!("a look that breaks")
        });
        assert_eq!(code(&answer), codes::REFUSAL_FAILED, "{answer:?}");
    }
}
