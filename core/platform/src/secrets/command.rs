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
//! gone and never a reason to look somewhere else.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use vapor_shared::constants;

use super::{SecretStore, SecretStoreError};

#[derive(Debug)]
pub struct CommandSecretStore {
    /// The program and the arguments that come before the verb, as the
    /// variable gives them: split at spaces.
    command: String,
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
        }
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
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| SecretStoreError::Backend(Box::new(error)))?;
        let written = match (stdin, child.stdin.take()) {
            (Some(text), Some(mut pipe)) => pipe.write_all(text.as_bytes()),
            _ => Ok(()),
        };
        // The program is waited for in every case: one that stopped
        // before it read the whole input says why on its exit status and
        // its standard error.
        let output = child
            .wait_with_output()
            .map_err(|error| SecretStoreError::Backend(Box::new(error)))?;
        match written {
            Err(error) if output.status.success() => {
                Err(SecretStoreError::Backend(Box::new(error)))
            }
            _ => Ok(output),
        }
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

    #[test]
    fn a_blank_value_of_the_variable_names_no_store() {
        assert!(CommandSecretStore::named_by(None).is_none());
        assert!(CommandSecretStore::named_by(Some("")).is_none());
        assert!(CommandSecretStore::named_by(Some("   ")).is_none());
        assert!(CommandSecretStore::named_by(Some("pass-vapor")).is_some());
    }
}
