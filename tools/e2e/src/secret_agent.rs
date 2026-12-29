//! The secret store of a sandbox: in the memory of the harness, and
//! nowhere else.
//!
//! The product keeps a sign-in in the secret store of the OS, or in an
//! external program when `VAPOR_SECRETS_COMMAND` names one. A sandbox
//! of a Google Drive scenario gets the second kind: this module is the
//! program. [`SandboxSecrets`] holds the values of one sandbox in the
//! process that runs the scenario and answers on a Unix socket. The
//! harness binary itself is the command the product calls
//! (`vapor-e2e secrets <socket> get|set|delete|list [<name>]`), and it
//! only carries one request to that socket.
//!
//! So the sign-in of the test account is in no file and in no keychain,
//! a scenario cannot reach the store of another one, and everything is
//! gone when the scenario ends.
//!
//! The socket is in a folder of its own under the temporary directory
//! of the user, open to that user alone. A socket path has a short
//! limit (about 104 bytes on macOS), which a sandbox path is over; the
//! product moves its own socket there for the same reason. The folder
//! holds no data and goes with the store.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use vapor_shared::constants::secrets::{
    COMMAND_VERB_DELETE, COMMAND_VERB_GET, COMMAND_VERB_LIST, COMMAND_VERB_SET,
};

use crate::Failure;

/// The exit codes of the command, as the product reads them: 1 says
/// that the secret is not there, anything else that the store failed.
pub const EXIT_OK: u8 = 0;
pub const EXIT_NOT_FOUND: u8 = 1;
pub const EXIT_FAILED: u8 = 2;

// The store answers on a Unix socket, so what follows exists on Unix
// only. Another host gets a store that refuses to start.

/// The first line of an answer.
#[cfg(unix)]
const ANSWER_OK: &str = "ok";
#[cfg(unix)]
const ANSWER_NOT_FOUND: &str = "missing";
#[cfg(unix)]
const ANSWER_FAILED: &str = "failed";

/// How long one side waits for the other. A request is a few bytes on
/// a local socket.
#[cfg(unix)]
const REQUEST_LIMIT: Duration = Duration::from_secs(10);

type Values = Arc<Mutex<BTreeMap<String, String>>>;

/// The secret store of one sandbox, alive while this value is.
pub struct SandboxSecrets {
    folder: PathBuf,
    socket: PathBuf,
    /// A link to the harness binary next to the socket: the product
    /// calls it, and a path of the checkout with a space in it stays
    /// out of the command.
    carrier: PathBuf,
    values: Values,
    stop: Arc<AtomicBool>,
    server: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for SandboxSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxSecrets")
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

impl SandboxSecrets {
    /// Starts a store. It holds nothing.
    #[cfg(unix)]
    pub fn start() -> Result<Self, Failure> {
        use std::os::unix::fs::DirBuilderExt;
        use std::os::unix::net::UnixListener;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let folder = std::env::temp_dir().join(format!(
            "vapor-e2e-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&folder);
        // Only this user may reach the socket.
        std::fs::DirBuilder::new().mode(0o700).create(&folder)?;
        let socket = folder.join("s");
        let harness = std::env::current_exe()
            .map_err(|error| Failure::new(format!("cannot find the harness binary: {error}")))?;
        let carrier = folder.join(harness.file_name().unwrap_or_default());
        std::os::unix::fs::symlink(&harness, &carrier)?;
        let listener = UnixListener::bind(&socket).map_err(|error| {
            Failure::new(format!(
                "cannot make the socket of the sandbox secret store at {}: {error}",
                socket.display()
            ))
        })?;
        listener.set_nonblocking(true)?;
        let values = Values::default();
        let stop = Arc::new(AtomicBool::new(false));
        let server = {
            let (values, stop) = (values.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match crate::process::in_turn(|| listener.accept()) {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(REQUEST_LIMIT));
                            let _ = stream.set_write_timeout(Some(REQUEST_LIMIT));
                            let mut request = String::new();
                            let answer = match stream.read_to_string(&mut request) {
                                Ok(_) => answer(&values, &request),
                                Err(error) => format!("{ANSWER_FAILED}\n{error}"),
                            };
                            let _ = stream.write_all(answer.as_bytes());
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(20)),
                    }
                }
            })
        };
        Ok(Self {
            folder,
            socket,
            carrier,
            values,
            stop,
            server: Some(server),
        })
    }

    #[cfg(not(unix))]
    pub fn start() -> Result<Self, Failure> {
        Err(Failure::new(
            "the secret store of a sandbox needs Unix sockets",
        ))
    }

    /// The value of `VAPOR_SECRETS_COMMAND` that sends the product to
    /// this store: the link to the harness binary and the socket, both
    /// in the temporary directory of the user. The product splits the
    /// value at spaces, so that directory may hold none.
    pub fn command(&self) -> Result<String, Failure> {
        let command = format!(
            "{} {SECRETS_SUBCOMMAND} {}",
            self.carrier.display(),
            self.socket.display()
        );
        if command.split_whitespace().count() != 3 {
            return Err(Failure::new(format!(
                "the temporary directory holds a space, and the product splits the command of \
                 the sandbox secret store at spaces: {command}"
            )));
        }
        Ok(command)
    }

    /// The value of the one secret the store holds, for the caller
    /// that made the store to receive exactly one. `None` with no
    /// secret or with several.
    pub fn the_one_value(&self) -> Option<String> {
        let values = self
            .values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match values.len() {
            1 => values.values().next().cloned(),
            _ => None,
        }
    }

    /// The names of the secrets the store holds now. Never a value.
    pub fn names(&self) -> Vec<String> {
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .keys()
            .cloned()
            .collect()
    }
}

impl Drop for SandboxSecrets {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_file(&self.carrier);
        let _ = vapor_platform::fs_ops::remove_empty_folder(&self.folder);
    }
}

/// Fails unless the product behind `cli` says that its secrets are in
/// an external program, which for a sandbox is this store. Asked
/// before every sign-in: a product that went to the store of the OS
/// instead would wait on a dialog of the system when it writes one.
///
/// `vapor doctor` runs on a runtime directory with no profile. With a
/// profile that needs a sign-in it would list the store, and the store
/// is what is not proved yet. The choice of the store depends on the
/// environment only, so the answer holds for the home of `cli`.
pub fn ensure_in_use(cli: &crate::cli::Cli) -> Result<(), Failure> {
    let mut command = std::process::Command::new(&cli.bin);
    command.args(["doctor", "--json"]);
    cli.home.apply_env(&mut command);
    let unconfigured = cli.home.dir.with_file_name(format!(
        "{}-store-check",
        cli.home
            .dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    command.env(vapor_shared::constants::env::VAPOR_DIR, &unconfigured);
    let finished = crate::process::run_bounded(
        command,
        None,
        crate::scenario::SIGN_IN_LIMIT,
        "vapor doctor",
    )?;
    let doctor: serde_json::Value = serde_json::from_str(&finished.stdout).map_err(|error| {
        Failure::new(format!("vapor doctor --json did not print JSON: {error}"))
    })?;
    let row = doctor["checks"].as_array().and_then(|checks| {
        checks
            .iter()
            .find(|check| check["name"] == vapor_shared::constants::doctor::CHECK_SECRET_STORE)
    });
    let detail = row
        .and_then(|row| row["detail"].as_str())
        .unwrap_or_default();
    // The program is this harness: a person's own program is no store
    // of a sandbox.
    if detail.starts_with(&harness_store()) {
        return Ok(());
    }
    Err(Failure::new(format!(
        "vapor doctor does not name the secret store of the sandbox ({detail:?}), so no sign-in \
         is written"
    )))
}

/// How the product names the store of the harness: in the row of
/// `vapor doctor` and in the line that a daemon logs at its start.
pub fn harness_store() -> String {
    let harness = std::env::current_exe()
        .ok()
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "vapor-e2e".to_string());
    format!("external command `{harness}`")
}

/// The lines in which a daemon names its store at each start, with a
/// store and with none.
pub const DAEMON_STORE_LINES: [&str; 2] = [
    "Sign-ins are kept in this store",
    "This host has no store for a sign-in",
];

/// The line of a daemon that started, after the one that names its
/// store.
pub const DAEMON_STARTED_LINE: &str = "vapord started";

/// The value of `VAPOR_SECRETS_COMMAND` for a process that needs no
/// secret and outlives no store of the harness (a soak run, a manual
/// sandbox, the check of the binaries): `false` answers "not there" to
/// every read and refuses every write. Such a process reaches no
/// keychain and no secret program of the person.
pub const NO_STORE: &str = "false";

/// The subcommand of the harness binary that carries one request.
pub const SECRETS_SUBCOMMAND: &str = "secrets";

/// Answers one request: the verb on the first line, the name on the
/// second, and for `set` the value in the rest.
#[cfg(unix)]
fn answer(values: &Values, request: &str) -> String {
    let mut parts = request.splitn(3, '\n');
    let verb = parts.next().unwrap_or_default();
    let name = parts.next().unwrap_or_default();
    let value = parts.next().unwrap_or_default();
    let mut values = values
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match verb {
        COMMAND_VERB_GET => match values.get(name) {
            Some(value) => format!("{ANSWER_OK}\n{value}"),
            None => format!("{ANSWER_NOT_FOUND}\n"),
        },
        COMMAND_VERB_SET if !name.is_empty() => {
            values.insert(name.to_string(), value.to_string());
            format!("{ANSWER_OK}\n")
        }
        COMMAND_VERB_DELETE => {
            values.remove(name);
            format!("{ANSWER_OK}\n")
        }
        COMMAND_VERB_LIST => format!(
            "{ANSWER_OK}\n{}",
            values
                .keys()
                .map(|name| format!("{name}\n"))
                .collect::<String>()
        ),
        _ => format!("{ANSWER_FAILED}\nusage: get|set|delete <name>, or list"),
    }
}

/// The command side: carries one request to the store behind `socket`.
/// A value to store comes from `input`; what the store gives goes to
/// `output`. Returns the exit code of the command.
#[cfg(unix)]
pub fn carry_request(
    socket: &Path,
    verb: &str,
    name: Option<&str>,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> Result<u8, Failure> {
    use std::os::unix::net::UnixStream;
    let mut request = format!("{verb}\n{}\n", name.unwrap_or_default());
    if verb == COMMAND_VERB_SET {
        input.read_to_string(&mut request)?;
    }
    let mut stream = UnixStream::connect(socket).map_err(|error| {
        Failure::new(format!(
            "the sandbox secret store at {} does not answer: {error}",
            socket.display()
        ))
    })?;
    stream.set_read_timeout(Some(REQUEST_LIMIT))?;
    stream.set_write_timeout(Some(REQUEST_LIMIT))?;
    stream.write_all(request.as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    let (status, body) = answer.split_once('\n').unwrap_or((answer.as_str(), ""));
    match status {
        ANSWER_OK => {
            output.write_all(body.as_bytes())?;
            Ok(EXIT_OK)
        }
        ANSWER_NOT_FOUND => Ok(EXIT_NOT_FOUND),
        _ => Err(Failure::new(format!(
            "the sandbox secret store refused the request: {body}"
        ))),
    }
}

#[cfg(not(unix))]
pub fn carry_request(
    _socket: &Path,
    _verb: &str,
    _name: Option<&str>,
    _input: &mut dyn Read,
    _output: &mut dyn Write,
) -> Result<u8, Failure> {
    Err(Failure::new(
        "the secret store of a sandbox needs Unix sockets",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn ask(store: &SandboxSecrets, verb: &str, name: Option<&str>, value: &str) -> (u8, String) {
        let mut output = Vec::new();
        let code = carry_request(
            &store.socket,
            verb,
            name,
            &mut value.as_bytes(),
            &mut output,
        )
        .expect("the store answers");
        (code, String::from_utf8(output).expect("text"))
    }

    #[test]
    fn a_sandbox_store_answers_the_four_verbs_and_keeps_its_values_in_memory() {
        let store = SandboxSecrets::start().expect("a store");
        let name = "dir-0123.auth.default.gdrive.token";
        assert_eq!(
            ask(&store, COMMAND_VERB_GET, Some(name), ""),
            (EXIT_NOT_FOUND, String::new())
        );
        assert_eq!(ask(&store, COMMAND_VERB_DELETE, Some(name), "").0, EXIT_OK);

        let document = "{\"accessToken\":\"a\\nb\",\"refreshToken\":\"tökén ✓\"}";
        assert_eq!(
            ask(&store, COMMAND_VERB_SET, Some(name), document).0,
            EXIT_OK
        );
        assert_eq!(
            ask(&store, COMMAND_VERB_GET, Some(name), ""),
            (EXIT_OK, document.to_string())
        );
        assert_eq!(
            ask(&store, COMMAND_VERB_SET, Some("other"), "second").0,
            EXIT_OK
        );
        assert_eq!(
            ask(&store, COMMAND_VERB_LIST, None, ""),
            (EXIT_OK, format!("{name}\nother\n"))
        );
        assert_eq!(store.names(), vec![name.to_string(), "other".to_string()]);
        assert_eq!(ask(&store, COMMAND_VERB_DELETE, Some(name), "").0, EXIT_OK);
        assert_eq!(
            ask(&store, COMMAND_VERB_GET, Some(name), "").0,
            EXIT_NOT_FOUND
        );

        // Nothing of it is on disk: the folder holds the socket and the
        // link to the harness binary.
        let mut entries: Vec<_> = std::fs::read_dir(&store.folder)
            .expect("the folder")
            .flatten()
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        let mut expected = vec![store.carrier.clone(), store.socket.clone()];
        expected.sort();
        assert_eq!(entries, expected);
        assert!(
            std::fs::symlink_metadata(&store.carrier)
                .expect("the link")
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn two_sandboxes_never_see_the_secrets_of_each_other_and_a_store_leaves_nothing() {
        let first = SandboxSecrets::start().expect("a store");
        let second = SandboxSecrets::start().expect("a store");
        assert_eq!(
            ask(&first, COMMAND_VERB_SET, Some("token"), "of the first").0,
            EXIT_OK
        );
        assert_eq!(
            ask(&second, COMMAND_VERB_GET, Some("token"), "").0,
            EXIT_NOT_FOUND
        );
        assert!(second.names().is_empty());

        let (folder, socket) = (first.folder.clone(), first.socket.clone());
        drop(first);
        assert!(!folder.exists(), "the folder of the socket stayed");
        let gone = carry_request(
            &socket,
            COMMAND_VERB_GET,
            Some("token"),
            &mut std::io::empty(),
            &mut Vec::new(),
        );
        assert!(gone.is_err(), "a store that ended still answers");
    }

    #[test]
    fn the_command_of_a_store_is_the_harness_binary_and_the_socket() {
        let store = SandboxSecrets::start().expect("a store");
        let command = store.command().expect("a command");
        let words: Vec<&str> = command.split_whitespace().collect();
        assert_eq!(words.len(), 3);
        assert_eq!(words[1], SECRETS_SUBCOMMAND);
        assert_eq!(Path::new(words[2]), store.socket);
        // A socket path has a short limit; the temporary directory
        // keeps the store under it.
        assert!(words[2].len() < 100, "{}", words[2]);
    }

    #[test]
    fn a_request_that_the_store_cannot_read_is_a_failure_and_not_a_missing_secret() {
        let store = SandboxSecrets::start().expect("a store");
        let refused = carry_request(
            &store.socket,
            "rotate",
            Some("token"),
            &mut std::io::empty(),
            &mut Vec::new(),
        );
        assert!(refused.is_err());
        assert!(
            carry_request(
                &store.socket,
                COMMAND_VERB_SET,
                None,
                &mut "value".as_bytes(),
                &mut Vec::new()
            )
            .is_err(),
            "a value with no name is refused"
        );
    }
}
