//! A `SecretStore` that an external program keeps.
//!
//! `VAPOR_SECRETS_COMMAND` names the program: a `pass` or vault wrapper,
//! an `age` script, whatever the host already keeps its secrets in. It
//! is called with `get <name>`, `set <name>` (the secret on standard
//! input, never as an argument), `delete <name>`, and `list`. Exit 0 is
//! success, and exit 1 says that the secret is not there.
//!
//! When the variable is set, this store is the store, on macOS and on
//! Linux: the keychain or the keyring is not read and not written. A
//! program that is missing or that fails is a store that cannot be
//! asked ([`SecretStoreError::Unavailable`]), never a secret that is
//! gone and never a reason to look somewhere else. So is a program that
//! does not answer within the time limit of a background process.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use vapor_shared::constants;
use vapor_shared::logging::GlobalComponentLogger;

use super::{SecretStore, SecretStoreError};

/// The log of the daemon, the one process whose store has a time limit.
static LOGGER: GlobalComponentLogger =
    GlobalComponentLogger::new("platform", constants::runtime::DAEMON_LOG_FILE_NAME);

#[derive(Debug)]
pub struct CommandSecretStore {
    /// The program and the arguments that come before the verb, as the
    /// variable gives them: split at spaces.
    command: String,
    /// How long one call may take. `None` when a person is at the
    /// process, who can answer the program or stop it.
    limit: Option<Duration>,
    /// Whether the last call ran out of time: the warning is logged one
    /// time for each spell of a program that does not answer.
    out_of_time: AtomicBool,
}

impl CommandSecretStore {
    /// The store that `VAPOR_SECRETS_COMMAND` names, when it names one.
    /// A blank value counts as not set.
    pub fn from_environment() -> Option<Self> {
        Self::named_by(
            std::env::var_os(constants::env::VAPOR_SECRETS_COMMAND)
                .map(|value| value.to_string_lossy().into_owned())
                .as_deref(),
        )
    }

    /// [`Self::from_environment`] for a value in hand. Windows has no
    /// command store yet: the variable is not read there.
    pub fn named_by(value: Option<&str>) -> Option<Self> {
        if !cfg!(any(target_os = "macos", target_os = "linux")) {
            return None;
        }
        value
            .filter(|value| !value.trim().is_empty())
            .map(Self::with_command)
    }

    /// The store behind `command`, for a caller that has the program
    /// in hand.
    pub fn with_command(command: &str) -> Self {
        Self {
            command: command.to_string(),
            limit: None,
            out_of_time: AtomicBool::new(false),
        }
    }

    /// For a background process: a program that does not answer one
    /// call within `limit` is ended, with every process that it
    /// started, and the store counts as one that cannot be asked.
    pub fn with_time_limit(mut self, limit: Duration) -> Self {
        self.limit = Some(limit);
        self
    }

    /// The file name of the program, with no folder and no argument.
    /// What a log line and `vapor doctor` show: an argument can be
    /// anything the user put there.
    fn program_name(&self) -> String {
        self.command
            .split_whitespace()
            .next()
            .and_then(|program| Path::new(program).file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn run(&self, args: &[&str], stdin: Option<&str>) -> Result<Output, SecretStoreError> {
        let mut child = self.start(args, stdin.is_some())?;
        if let Some(limit) = self.limit {
            return self.wait_within(child, stdin, limit, args);
        }
        let written = match (stdin, child.stdin.take()) {
            (Some(text), Some(mut pipe)) => pipe.write_all(text.as_bytes()),
            _ => Ok(()),
        };
        // The program is waited for in every case: one that stopped
        // before it read the whole input says why on its exit status
        // and its standard error.
        let output = child.wait_with_output().map_err(backend)?;
        with_the_input(output, written)
    }

    /// Starts the program with `args` after its own arguments.
    fn start(&self, args: &[&str], takes_input: bool) -> Result<Child, SecretStoreError> {
        let mut parts = self.command.split_whitespace();
        let Some(executable) = parts.next() else {
            return Err(SecretStoreError::Unsupported(
                "VAPOR_SECRETS_COMMAND is empty",
            ));
        };
        let mut command = Command::new(executable);
        command
            .args(parts)
            .args(args)
            .stdin(if takes_input {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // A process group of its own, so that the end of the time ends
        // every process that the program started too.
        #[cfg(unix)]
        if self.limit.is_some() {
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
        }
        command.spawn().map_err(backend)
    }

    /// Waits for `child` until `limit`. Each pipe has a thread of its
    /// own, so a program that writes more than a pipe holds, or that
    /// reads its input late, never stops the clock.
    fn wait_within(
        &self,
        mut child: Child,
        stdin: Option<&str>,
        limit: Duration,
        args: &[&str],
    ) -> Result<Output, SecretStoreError> {
        let deadline = Instant::now() + limit;
        let written = {
            let (pipe, text) = (child.stdin.take(), stdin.map(str::to_owned));
            on_a_thread(move || match (text, pipe) {
                (Some(text), Some(mut pipe)) => pipe.write_all(text.as_bytes()),
                _ => Ok(()),
            })
        };
        let stdout = read_on_a_thread(child.stdout.take());
        let stderr = read_on_a_thread(child.stderr.take());
        // The program is not reaped until the end: until then its pid
        // and the id of its group are its own.
        let mut ended = false;
        while !ended && Instant::now() < deadline {
            ended = has_ended(&mut child).map_err(backend)?;
            if !ended {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let left = || deadline.saturating_duration_since(Instant::now());
        let answered = ended
            .then(|| {
                let stdout = stdout.recv_timeout(left()).ok()?;
                let stderr = stderr.recv_timeout(left()).ok()?;
                let written = written.recv_timeout(left()).ok()?;
                Some((stdout, stderr, written))
            })
            .flatten();
        if let Some((stdout, stderr, written)) = answered {
            let status = child.wait().map_err(backend)?;
            self.out_of_time.store(false, Ordering::Relaxed);
            return with_the_input(
                Output {
                    status,
                    stdout,
                    stderr,
                },
                written,
            );
        }
        // The program ended and a process of its group still holds a
        // pipe, or it did not end: the whole group ends.
        end_the_group(&mut child);
        if !self.out_of_time.swap(true, Ordering::Relaxed) {
            LOGGER.warning(
                "The secret store did not answer in time. Vapor ended the program, and asks \
                 again later; this is logged again only after the store answered",
                &[
                    ("store", self.describe()),
                    (
                        "verb",
                        args.first().copied().unwrap_or_default().to_string(),
                    ),
                    ("limit_seconds", limit.as_secs().to_string()),
                ],
            );
        }
        Err(backend(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!(
                "secret command `{}` did not answer within {} s and was ended",
                self.program_name(),
                limit.as_secs()
            ),
        )))
    }

    fn failure(&self, args: &[&str], output: &Output) -> SecretStoreError {
        SecretStoreError::Backend(Box::new(std::io::Error::other(format!(
            "secret command `{}` {args:?} exited with {}: {}",
            self.program_name(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))))
    }
}

fn backend(error: std::io::Error) -> SecretStoreError {
    SecretStoreError::Backend(Box::new(error))
}

/// `output`, unless the program took less than its whole input and still
/// said that it succeeded.
fn with_the_input(
    output: Output,
    written: std::io::Result<()>,
) -> Result<Output, SecretStoreError> {
    match written {
        Err(error) if output.status.success() => Err(backend(error)),
        _ => Ok(output),
    }
}

fn on_a_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    receiver
}

fn read_on_a_thread(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    on_a_thread(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    })
}

/// Whether the program has ended, without reaping it: a process that is
/// not reaped keeps its pid, so the id of its group cannot name another
/// process when [`end_the_group`] runs.
#[cfg(unix)]
#[allow(unsafe_code)]
fn has_ended(child: &mut Child) -> std::io::Result<bool> {
    let id = libc::id_t::from(child.id());
    // SAFETY: `info` is a zeroed `siginfo_t` that lives through the
    // call, and `waitid` writes into it only. `WNOWAIT` leaves the
    // program unreaped for `Child::wait`. With `WNOHANG` and no change
    // of state, the pid that `waitid` leaves in `info` is 0.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        if libc::waitid(libc::P_PID, id, &mut info, options) == -1 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(info.si_pid() != 0)
    }
}

#[cfg(not(unix))]
fn has_ended(child: &mut Child) -> std::io::Result<bool> {
    child.try_wait().map(|status| status.is_some())
}

/// Ends the program and every process of its group, then reaps it.
#[allow(unsafe_code)]
fn end_the_group(child: &mut Child) {
    #[cfg(unix)]
    if let Ok(group) = libc::pid_t::try_from(child.id()) {
        // SAFETY: `killpg` takes a process group id and a signal number
        // and touches no memory of this process. The program leads the
        // group (`process_group(0)` at its start), and it is not reaped
        // yet, so the id names its group and no other.
        unsafe {
            libc::killpg(group, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

impl SecretStore for CommandSecretStore {
    fn get(&self, name: &str) -> Result<String, SecretStoreError> {
        // A read that could not be made says nothing of the secret: the
        // program did not start, or it failed.
        let could_not_ask = |error: SecretStoreError| match error {
            SecretStoreError::Backend(error) => SecretStoreError::Unavailable(error.to_string()),
            other => other,
        };
        let verb = constants::secrets::COMMAND_VERB_GET;
        let output = self.run(&[verb, name], None).map_err(could_not_ask)?;
        if output.status.code() == Some(1) && output.stdout.is_empty() {
            return Err(SecretStoreError::NotFound(name.to_string()));
        }
        if !output.status.success() {
            return Err(could_not_ask(self.failure(&[verb, name], &output)));
        }
        let mut value = String::from_utf8_lossy(&output.stdout).into_owned();
        if value.ends_with('\n') {
            value.pop();
        }
        if value.is_empty() {
            return Err(SecretStoreError::NotFound(name.to_string()));
        }
        Ok(value)
    }

    fn set(&self, name: &str, value: &str) -> Result<(), SecretStoreError> {
        let verb = constants::secrets::COMMAND_VERB_SET;
        let output = self.run(&[verb, name], Some(value))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(self.failure(&[verb, name], &output))
        }
    }

    fn delete(&self, name: &str) -> Result<(), SecretStoreError> {
        let verb = constants::secrets::COMMAND_VERB_DELETE;
        let output = self.run(&[verb, name], None)?;
        // Deleting a missing secret is not an error.
        if output.status.success() || output.status.code() == Some(1) {
            Ok(())
        } else {
            Err(self.failure(&[verb, name], &output))
        }
    }

    fn list(&self) -> Result<Vec<String>, SecretStoreError> {
        let verb = constants::secrets::COMMAND_VERB_LIST;
        let output = self.run(&[verb], None)?;
        if !output.status.success() && output.status.code() != Some(1) {
            return Err(self.failure(&[verb], &output));
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect())
    }

    fn is_persistent(&self) -> bool {
        true
    }

    fn describe(&self) -> String {
        format!(
            "external command `{}` ({})",
            self.program_name(),
            constants::env::VAPOR_SECRETS_COMMAND
        )
    }
}

#[cfg(all(test, unix))]
pub(super) mod tests {
    use super::*;

    /// Puts a shell script at `script`, with `text` after its first
    /// line, and gives its path. Another process writes it. A file that
    /// this process has open for writing can reach the child of another
    /// test thread, and a program that anything has open for writing
    /// does not start.
    pub(in crate::secrets) fn shell_script(script: &Path, text: &str) -> String {
        let made = Command::new("sh")
            .arg("-c")
            .arg(r#"printf '#!/bin/sh\n%s\n' "$2" > "$1" && chmod 700 "$1""#)
            .arg("sh")
            .arg(script)
            .arg(text)
            .status()
            .expect("make the script");
        assert!(made.success(), "the script is in place");
        script.display().to_string()
    }

    /// A shell script that keeps secrets as files in a directory: the
    /// smallest program that speaks the four verbs. It writes each call
    /// (the arguments, never the input) to `calls.log` next to it.
    pub(in crate::secrets) fn file_backed_command(dir: &Path) -> String {
        shell_script(
            &dir.join("keeper.sh"),
            &format!(
                "store=\"{store}\"\nmkdir -p \"$store\"\necho \"$@\" >> \"{log}\"\ncase \"$1\" in\n  get) [ -f \"$store/$2\" ] || exit 1; cat \"$store/$2\" ;;\n  set) cat > \"$store/$2\" ;;\n  delete) rm -f \"$store/$2\" ;;\n  list) ls \"$store\" ;;\n  *) exit 2 ;;\nesac",
                store = dir.join("secrets").display(),
                log = dir.join("calls.log").display(),
            ),
        )
    }

    #[test]
    fn a_secret_reaches_the_command_on_its_input_and_never_as_an_argument() {
        let temp = tempfile::TempDir::new().expect("temp");
        let store = CommandSecretStore::with_command(&file_backed_command(temp.path()));
        let secret = "tökén ✓ {\"refreshToken\":\"s3cret-value\"}";
        store.set("auth.default.gdrive.token", secret).expect("set");
        assert_eq!(store.get("auth.default.gdrive.token").expect("get"), secret);
        let calls = std::fs::read_to_string(temp.path().join("calls.log")).expect("the calls");
        assert_eq!(
            calls,
            "set auth.default.gdrive.token\nget auth.default.gdrive.token\n"
        );
        assert!(!calls.contains("s3cret-value"));
    }

    #[test]
    fn a_command_that_is_missing_or_fails_is_a_store_that_cannot_be_asked() {
        let name = "auth.default.gdrive.token";
        // No such program.
        let missing = CommandSecretStore::with_command("/nonexistent/vapor-keeper --flag");
        assert!(matches!(
            missing.get(name).expect_err("no program"),
            SecretStoreError::Unavailable(_)
        ));
        assert!(missing.set(name, "value").is_err());
        assert!(missing.list().is_err());

        // A program that fails with something other than "not found".
        let temp = tempfile::TempDir::new().expect("temp");
        let broken = CommandSecretStore::with_command(&shell_script(
            &temp.path().join("broken.sh"),
            "echo 'the vault is sealed' >&2\nexit 3",
        ));
        let error = broken.get(name).expect_err("the program failed");
        assert!(
            matches!(error, SecretStoreError::Unavailable(_)),
            "a failure is not a missing secret: {error}"
        );
        assert!(error.to_string().contains("the vault is sealed"));
        assert!(broken.set(name, "value").is_err());
        // One that stops before it reads a value larger than a pipe
        // holds: the write breaks, and the reason is still its own.
        let error = broken
            .set(name, &"x".repeat(1 << 20))
            .expect_err("the program failed")
            .to_string();
        assert!(error.contains("the vault is sealed"), "{error}");

        // "Not found" is exit 1 with no output, and only that.
        let empty = tempfile::TempDir::new().expect("temp");
        let store = CommandSecretStore::with_command(&file_backed_command(empty.path()));
        assert!(matches!(
            store.get(name).expect_err("nothing stored"),
            SecretStoreError::NotFound(_)
        ));
    }

    #[test]
    fn the_store_is_named_by_its_program_and_never_by_its_arguments() {
        let store = CommandSecretStore::with_command(
            "/opt/tools/vault-wrapper --token hvs.fixture --mount vapor",
        );
        let described = store.describe();
        assert_eq!(
            described,
            "external command `vault-wrapper` (VAPOR_SECRETS_COMMAND)"
        );
        // A failure names the program the same way.
        let temp = tempfile::TempDir::new().expect("temp");
        let program = shell_script(
            &temp.path().join("vault-wrapper"),
            "echo 'the vault is sealed' >&2\nexit 3",
        );
        let store = CommandSecretStore::with_command(&format!("{program} --token hvs.fixture"));
        let error = store
            .set("name", "value")
            .expect_err("the program failed")
            .to_string();
        assert!(
            error.contains("`vault-wrapper`") && error.contains("the vault is sealed"),
            "{error}"
        );
        assert!(!error.contains("hvs.fixture"), "{error}");
    }

    /// The program sleeps for longer than [`FLOOR`], so a call that
    /// waited for it is over the floor.
    #[test]
    fn a_program_that_does_not_answer_in_time_is_a_store_that_cannot_be_asked() {
        let temp = tempfile::TempDir::new().expect("temp");
        let store = CommandSecretStore::with_command(&shell_script(
            &temp.path().join("hangs.sh"),
            "exec sleep 120",
        ))
        .with_time_limit(Duration::from_secs(1));
        let begun = Instant::now();
        let error = store
            .get("auth.default.gdrive.token")
            .expect_err("no answer");
        assert!(begun.elapsed() < FLOOR, "the call waited for the program");
        assert!(
            matches!(error, SecretStoreError::Unavailable(_)),
            "a program that does not answer is not a missing secret: {error}"
        );
        assert!(
            error.to_string().contains("did not answer within 1 s"),
            "{error}"
        );
    }

    #[test]
    fn a_program_that_does_not_answer_in_time_is_ended_with_what_it_started() {
        let temp = tempfile::TempDir::new().expect("temp");
        let (store, child, started) = started_program(temp.path(), "wait");
        assert!(
            !is_gone(started),
            "the process that the program started does not run"
        );
        let error = out_of_time(&store, child);
        assert!(error.contains("did not answer within 1 s"), "{error}");
        assert!(
            holds_within_the_floor(|| is_gone(started)),
            "the process that the program started still runs"
        );
    }

    /// A program that answers and ends, and leaves a process of its
    /// group with its output: the answer never completes, so the call
    /// runs out of time, and that process ends too.
    #[test]
    fn a_process_that_holds_the_answer_after_the_program_ended_is_ended() {
        let temp = tempfile::TempDir::new().expect("temp");
        let (store, mut child, started) = started_program(temp.path(), "echo the-value");
        assert!(
            holds_within_the_floor(|| has_ended(&mut child).expect("the state of the program")),
            "the program did not end"
        );
        assert!(!is_gone(started), "nothing holds the answer");
        let error = out_of_time(&store, child);
        assert!(error.contains("did not answer within 1 s"), "{error}");
        assert!(
            holds_within_the_floor(|| is_gone(started)),
            "the process that held the answer still runs"
        );
    }

    /// How long a test waits for something that comes at once on an
    /// idle machine. Only a test that fails waits this long.
    const FLOOR: Duration = Duration::from_secs(60);

    fn holds_within_the_floor(mut holds: impl FnMut() -> bool) -> bool {
        let until = Instant::now() + FLOOR;
        loop {
            if holds() {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A store with a time limit, and its program, which has started a
    /// process that sleeps and goes on with `then`. The third value is
    /// the pid of that process, which sleeps for longer than the waits
    /// of a test together. The limit counts from the wait and not
    /// from the start, because macOS can take seconds to start a new
    /// script on a busy machine.
    fn started_program(dir: &Path, then: &str) -> (CommandSecretStore, Child, u32) {
        let pid_file = dir.join("started.pid");
        let store = CommandSecretStore::with_command(&shell_script(
            &dir.join("starts.sh"),
            &format!("sleep 300 &\necho $! > \"{}\"\n{then}", pid_file.display()),
        ))
        .with_time_limit(Duration::from_secs(1));
        let child = store
            .start(&[constants::secrets::COMMAND_VERB_GET], false)
            .expect("the program starts");
        let mut pid = String::new();
        assert!(
            holds_within_the_floor(|| {
                pid = std::fs::read_to_string(&pid_file).unwrap_or_default();
                pid.ends_with('\n')
            }),
            "the program did not write the pid"
        );
        (store, child, pid.trim().parse().expect("a pid"))
    }

    /// The error of a call that waits for `child` as long as the limit
    /// of `store` is.
    fn out_of_time(store: &CommandSecretStore, child: Child) -> String {
        let limit = store.limit.expect("a limit");
        store
            .wait_within(child, None, limit, &[constants::secrets::COMMAND_VERB_GET])
            .expect_err("the answer never ends")
            .to_string()
    }

    /// Whether the process ended: it is not there, or it is a zombie.
    fn is_gone(pid: u32) -> bool {
        Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .map(|output| {
                let state = String::from_utf8_lossy(&output.stdout);
                state.trim().is_empty() || state.trim().starts_with('Z')
            })
            .unwrap_or(false)
    }

    #[test]
    fn a_blank_value_of_the_variable_names_no_store() {
        assert!(CommandSecretStore::named_by(None).is_none());
        assert!(CommandSecretStore::named_by(Some("")).is_none());
        assert!(CommandSecretStore::named_by(Some("   ")).is_none());
        assert!(CommandSecretStore::named_by(Some("pass-vapor")).is_some());
    }
}
