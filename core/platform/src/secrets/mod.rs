//! Secret store trait, the in-memory fake, and the per-OS native store.
//!
//! See `docs/architecture/platform-abstractions.md` §`SecretStore`.
//!
//! On macOS and Linux, `VAPOR_SECRETS_COMMAND` names an external program
//! that keeps the secrets (`command.rs`). When it is set, that program
//! is the store and the store of the OS is not read. With no such
//! variable, macOS stores secrets in the login keychain through Keychain
//! Services (`macos.rs`), and a Linux desktop uses the Secret Service
//! through `secret-tool` (`linux.rs`); a Linux host with neither gets
//! [`SecretStoreError::Unsupported`] naming the way out. Windows
//! (Credential Manager) is not a shipping surface yet, so its constructor
//! returns `Unsupported` and callers fall back to the process-local fake
//! with a visible warning.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::{self, Display};
use std::sync::Mutex;

use vapor_shared::runtime_paths::{SECRET_SCOPE_START, SecretPrefixes};

mod command;
pub use command::CommandSecretStore;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::NativeSecretStore;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::NativeSecretStore;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::NativeSecretStore;

#[derive(Debug)]
pub enum SecretStoreError {
    /// The named secret does not exist in the backing store.
    NotFound(String),
    /// The OS-native store rejected the operation (the user denied
    /// Keychain access, the item names another binary, a write failed).
    Backend(Box<dyn Error + Send + Sync>),
    /// The store could not be asked: a keychain or a keyring that is
    /// locked, a keyring service that gives no answer. It did not say
    /// that the secret is gone, and it may answer later. A caller must
    /// never take this for [`Self::NotFound`]: for a sign-in that would
    /// read as a sign-out.
    Unavailable(String),
    /// Operation is not supported on the current OS yet.
    Unsupported(&'static str),
}

impl Display for SecretStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(name) => write!(f, "secret '{name}' not found"),
            Self::Backend(error) => write!(f, "secret store backend failed: {error}"),
            Self::Unavailable(reason) => write!(f, "secret store did not answer: {reason}"),
            Self::Unsupported(reason) => write!(f, "secret store not supported: {reason}"),
        }
    }
}

impl Error for SecretStoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Backend(error) => Some(&**error),
            _ => None,
        }
    }
}

pub trait SecretStore: Send + Sync {
    fn get(&self, name: &str) -> Result<String, SecretStoreError>;
    fn set(&self, name: &str, value: &str) -> Result<(), SecretStoreError>;
    /// Removing a secret that does not exist is not an error.
    fn delete(&self, name: &str) -> Result<(), SecretStoreError>;
    fn list(&self) -> Result<Vec<String>, SecretStoreError>;

    /// Whether the store takes a write now. A sign-in asks before it
    /// starts, so a person never gives a consent that the store then
    /// refuses. A store with no state of its own answers yes, and its
    /// `set` gives the reason when it fails.
    fn ready_for_write(&self) -> Result<(), SecretStoreError> {
        Ok(())
    }

    /// Whether values written via `set` survive process exit. The
    /// in-memory fake returns `false`; every native store returns
    /// `true`. Surfaces that store user-visible secrets propagate this
    /// flag so a user is never told "stored" about a value that will
    /// vanish at process exit.
    fn is_persistent(&self) -> bool {
        false
    }

    /// Where the secrets live, for `vapor doctor` and `vapor auth`
    /// output: "login keychain", "Secret Service", the shim command.
    fn describe(&self) -> String {
        "in-memory store".to_string()
    }
}

/// The first argument of the daemon binary when another Vapor process
/// runs it to write or remove one secret (`vapord secret set <name>
/// [<namespace>]`, value on standard input; `vapord secret delete
/// <name> [<namespace>]`). The namespace is the one of the store that
/// asks, so a test with a namespace of its own never writes into
/// Vapor's; without one the helper uses the store of this user. On macOS
/// the process that reads an item has to be the one that created it on
/// a build that is signed ad hoc, so the daemon binary does the write.
pub const HELPER_COMMAND: &str = "secret";
pub const HELPER_SET: &str = "set";
pub const HELPER_DELETE: &str = "delete";

/// Runs one helper request in this process: `arguments` are what
/// follows [`HELPER_COMMAND`], and `input` is where the value of a
/// `set` comes from. The store has no scope added: the caller scoped
/// the name already.
pub fn run_helper(
    arguments: &[String],
    input: &mut dyn std::io::Read,
) -> Result<(), SecretStoreError> {
    let (request, namespace) = match arguments {
        [action, name, namespace] if !namespace.is_empty() => {
            (vec![action.clone(), name.clone()], Some(namespace.as_str()))
        }
        other => (other.to_vec(), None),
    };
    let store = helper_store(CommandSecretStore::from_environment(), namespace)?;
    serve_helper_request(store.as_ref(), &request, input)
}

/// The store that a helper request writes to. A command that the user
/// named is the store here too, as in [`open_store`]: the helper never
/// writes a secret into the keychain while the variable names a program.
fn helper_store(
    command: Option<CommandSecretStore>,
    namespace: Option<&str>,
) -> Result<Box<dyn SecretStore>, SecretStoreError> {
    if let Some(command) = command {
        return Ok(Box::new(command));
    }
    Ok(match namespace {
        Some(namespace) => Box::new(NativeSecretStore::helper_store(namespace)?),
        None => Box::new(NativeSecretStore::for_current_user()?),
    })
}

/// How a helper request that failed ends: its exit status and the line
/// it writes to standard error. [`helper_error`] reads them back.
pub fn helper_failure(error: &SecretStoreError) -> (i32, String) {
    use vapor_shared::constants::secrets::{HELPER_EXIT_FAILED, HELPER_EXIT_UNAVAILABLE};
    match error {
        SecretStoreError::Unavailable(reason) => (HELPER_EXIT_UNAVAILABLE, reason.clone()),
        SecretStoreError::Backend(error) => (HELPER_EXIT_FAILED, error.to_string()),
        other => (HELPER_EXIT_FAILED, other.to_string()),
    }
}

/// The error of a helper request that `writer` ran and that ended with
/// `code` and `stderr`. A store that did not answer stays one, so the
/// caller holds and asks for no new sign-in. A refusal carries the
/// reason of the helper alone: a person reads it.
pub fn helper_error(
    writer: &std::path::Path,
    action: &str,
    code: Option<i32>,
    stderr: &str,
) -> SecretStoreError {
    let stderr = stderr.trim();
    if code == Some(vapor_shared::constants::secrets::HELPER_EXIT_UNAVAILABLE) {
        return SecretStoreError::Unavailable(stderr.to_string());
    }
    if !stderr.is_empty() {
        return SecretStoreError::Backend(stderr.into());
    }
    let program = writer.file_name().map_or_else(
        || writer.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    SecretStoreError::Backend(
        match code {
            Some(code) => format!("{program} could not {action} the secret (exit status {code})"),
            None => format!("{program} could not {action} the secret: a signal ended it"),
        }
        .into(),
    )
}

/// The reason the macOS store gives when the home directory of the
/// process has no login keychain: a test or a tool with a home of its
/// own, a service account. macOS answers a write there with a dialog
/// that offers to reset the keychains, so the store never writes.
pub fn no_login_keychain() -> String {
    format!(
        "macOS has no login keychain for the home directory of this process, so it cannot \
         keep a sign-in: run Vapor as a user who has logged in to this Mac, or set {} to a \
         program that keeps secrets",
        vapor_shared::constants::env::VAPOR_SECRETS_COMMAND
    )
}

/// The reason the macOS store gives while the login keychain is locked:
/// how a user unlocks it, in one line.
pub const LOCKED_LOGIN_KEYCHAIN: &str =
    "the login keychain is locked; unlock it in Keychain Access (File > Unlock Keychain \"login\")";

fn serve_helper_request(
    store: &dyn SecretStore,
    arguments: &[String],
    input: &mut dyn std::io::Read,
) -> Result<(), SecretStoreError> {
    match arguments {
        [action, name] if action == HELPER_SET => {
            let mut value = String::new();
            input
                .read_to_string(&mut value)
                .map_err(|error| SecretStoreError::Backend(Box::new(error)))?;
            store.set(name, &value)
        }
        [action, name] if action == HELPER_DELETE => store.delete(name),
        _ => Err(SecretStoreError::Unsupported(
            "usage: secret set <name> [<namespace>] (value on standard input) | secret delete <name> [<namespace>]",
        )),
    }
}

/// How a process may reach the secret store. Neither way opens a
/// dialog: a call that would need one fails, and its error says what
/// to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SecretAccess {
    /// A process that a person runs (`vapor auth login`): on macOS the
    /// daemon binary next to it writes and removes the items, so the
    /// daemon can read them.
    Interactive,
    /// The daemon: it reads and writes in its own process, and a
    /// secrets program gets a time limit.
    Background,
}

/// The secret store of this runtime directory: the program that
/// `VAPOR_SECRETS_COMMAND` names when it names one, else the native
/// store of the OS. Either has the directory's scope on every name when
/// the directory is not the default one, and finds what an older version
/// stored for the same directory under another name
/// ([`vapor_shared::runtime_paths::secret_prefixes`]).
pub fn open_store(access: SecretAccess) -> Result<Box<dyn SecretStore>, SecretStoreError> {
    open_store_behind(CommandSecretStore::from_environment(), access)
}

/// [`open_store`] with `command`, the secrets program that another
/// process of this runtime directory uses, in place of the one that the
/// environment of this process names. `None` is the native store.
pub fn open_store_behind(
    command: Option<CommandSecretStore>,
    access: SecretAccess,
) -> Result<Box<dyn SecretStore>, SecretStoreError> {
    open_store_from(
        command,
        access,
        vapor_shared::runtime_paths::secret_prefixes(
            crate::app_install::account_home().ok().as_deref(),
        ),
        COMMANDS_HAVE_A_TIME_LIMIT
            .load(std::sync::atomic::Ordering::Relaxed)
            .then(|| {
                std::time::Duration::from_secs(
                    vapor_shared::constants::secrets::COMMAND_TIME_LIMIT_SECONDS,
                )
            }),
    )
}

/// Whether a program that `VAPOR_SECRETS_COMMAND` names gets a time
/// limit in this process. The daemon sets it at its start; a CLI never
/// does, also when it opens the store as the daemon does.
static COMMANDS_HAVE_A_TIME_LIMIT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// For the daemon, at its start: from then on a program that
/// `VAPOR_SECRETS_COMMAND` names gets
/// [`COMMAND_TIME_LIMIT_SECONDS`](vapor_shared::constants::secrets::COMMAND_TIME_LIMIT_SECONDS)
/// for each answer. No person is there to answer it or to stop it.
pub fn limit_secret_commands() {
    COMMANDS_HAVE_A_TIME_LIMIT.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// [`open_store`] with what it reads from the process in hand.
///
/// A command that the user named is the store, and the store of the OS
/// is then never built: a sign-in that the keychain holds is not read,
/// and nothing is written there. A command that does not work is not a
/// reason to use the keychain after all. The user chose where the
/// secrets are, and a store that changes with no word would put a token
/// where they did not look for it.
fn open_store_from(
    command: Option<CommandSecretStore>,
    access: SecretAccess,
    prefixes: SecretPrefixes,
    limit: Option<std::time::Duration>,
) -> Result<Box<dyn SecretStore>, SecretStoreError> {
    if let Some(command) = command {
        let command = match limit {
            Some(limit) => command.with_time_limit(limit),
            None => command,
        };
        return Ok(scoped(command, prefixes));
    }
    let native = NativeSecretStore::for_current_user()?;
    let native = match access {
        SecretAccess::Interactive => native.writing_through_the_daemon(),
        SecretAccess::Background => native,
    };
    Ok(scoped(native, prefixes))
}

/// `store` with the names of one runtime directory. A plain install has
/// nothing between it and its store.
fn scoped<S: SecretStore + 'static>(store: S, prefixes: SecretPrefixes) -> Box<dyn SecretStore> {
    if prefixes == SecretPrefixes::default() {
        return Box::new(store);
    }
    Box::new(ScopedSecretStore::with_prefixes(store, prefixes))
}

/// A store that keeps its secrets under a prefix of a shared store, and
/// sees no other.
///
/// Where the prefix of now has no secret, it reads what an older version
/// stored for the same runtime directory under another one. A write goes
/// under the prefix of now, and removes the secret under the others.
#[derive(Debug)]
pub struct ScopedSecretStore<S> {
    inner: S,
    prefixes: SecretPrefixes,
}

impl<S: SecretStore> ScopedSecretStore<S> {
    pub fn new(inner: S, scope: &str) -> Self {
        let now = format!("{scope}.");
        let before = Vec::new();
        Self::with_prefixes(inner, SecretPrefixes { now, before })
    }

    pub fn with_prefixes(inner: S, prefixes: SecretPrefixes) -> Self {
        Self { inner, prefixes }
    }

    /// The name of a secret of this directory, from the one in the store.
    fn own_name<'name>(&self, name: &'name str) -> Option<&'name str> {
        let SecretPrefixes { now, before } = &self.prefixes;
        let with_a_scope = std::iter::once(now)
            .chain(before)
            .filter(|it| !it.is_empty());
        for prefix in with_a_scope {
            if let Some(own) = name.strip_prefix(prefix.as_str()) {
                return Some(own);
            }
        }
        // A plain name is one of this directory only when plain names are, and
        // the scope of another install is no part of a plain name.
        let has_plain_names = now.is_empty() || before.iter().any(String::is_empty);
        (has_plain_names && !name.starts_with(SECRET_SCOPE_START)).then_some(name)
    }

    fn scoped(&self, name: &str) -> String {
        format!("{}{name}", self.prefixes.now)
    }
}

impl<S: SecretStore> SecretStore for ScopedSecretStore<S> {
    fn get(&self, name: &str) -> Result<String, SecretStoreError> {
        for prefix in std::iter::once(&self.prefixes.now).chain(&self.prefixes.before) {
            match self.inner.get(&format!("{prefix}{name}")) {
                Err(SecretStoreError::NotFound(_)) => {}
                // A store that cannot be asked says nothing about the others.
                found => return found,
            }
        }
        Err(SecretStoreError::NotFound(name.to_string()))
    }

    fn set(&self, name: &str, value: &str) -> Result<(), SecretStoreError> {
        self.inner.set(&self.scoped(name), value)?;
        for prefix in &self.prefixes.before {
            // One that stays is never read: the new name comes first.
            let _ = self.inner.delete(&format!("{prefix}{name}"));
        }
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<(), SecretStoreError> {
        // The ones of before first: with an error here the secret of now is
        // still there, and the next sign-out finds all of them again.
        for prefix in &self.prefixes.before {
            self.inner.delete(&format!("{prefix}{name}"))?;
        }
        self.inner.delete(&self.scoped(name))
    }

    fn list(&self) -> Result<Vec<String>, SecretStoreError> {
        let mut found: Vec<String> = Vec::new();
        for name in self.inner.list()? {
            if let Some(own) = self.own_name(&name)
                && !found.iter().any(|other| other == own)
            {
                found.push(own.to_string());
            }
        }
        Ok(found)
    }

    fn ready_for_write(&self) -> Result<(), SecretStoreError> {
        self.inner.ready_for_write()
    }

    fn is_persistent(&self) -> bool {
        self.inner.is_persistent()
    }

    fn describe(&self) -> String {
        self.inner.describe()
    }
}

/// Process-local in-memory secret store. Default for tests and the
/// fallback on OSes without a native store.
#[derive(Debug, Default)]
pub struct InMemorySecretStore {
    inner: Mutex<BTreeMap<String, String>>,
    refusal: Mutex<Option<String>>,
}

impl InMemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// While `reason` is set, the store refuses a write with it, as a
    /// store that cannot be asked does (a locked keychain), and gives
    /// it when asked before a write. What it holds stays.
    pub fn refuse_writes(&self, reason: Option<&str>) {
        *self
            .refusal
            .lock()
            .expect("InMemorySecretStore mutex poisoned") = reason.map(str::to_string);
    }
}

impl SecretStore for InMemorySecretStore {
    fn get(&self, name: &str) -> Result<String, SecretStoreError> {
        self.inner
            .lock()
            .expect("InMemorySecretStore mutex poisoned")
            .get(name)
            .cloned()
            .ok_or_else(|| SecretStoreError::NotFound(name.to_string()))
    }

    fn set(&self, name: &str, value: &str) -> Result<(), SecretStoreError> {
        self.ready_for_write()?;
        self.inner
            .lock()
            .expect("InMemorySecretStore mutex poisoned")
            .insert(name.to_string(), value.to_string());
        Ok(())
    }

    fn ready_for_write(&self) -> Result<(), SecretStoreError> {
        match self
            .refusal
            .lock()
            .expect("InMemorySecretStore mutex poisoned")
            .clone()
        {
            Some(reason) => Err(SecretStoreError::Unavailable(reason)),
            None => Ok(()),
        }
    }

    fn delete(&self, name: &str) -> Result<(), SecretStoreError> {
        self.inner
            .lock()
            .expect("InMemorySecretStore mutex poisoned")
            .remove(name);
        Ok(())
    }

    fn list(&self) -> Result<Vec<String>, SecretStoreError> {
        Ok(self
            .inner
            .lock()
            .expect("InMemorySecretStore mutex poisoned")
            .keys()
            .cloned()
            .collect())
    }

    fn is_persistent(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Contract every `SecretStore` implementation must satisfy. The
    /// fake and the native store both run it, so fake-vs-native drift
    /// shows up here rather than in production.
    fn exercise_contract(store: &dyn SecretStore, prefix: &str) {
        let a = format!("{prefix}.alpha");
        let b = format!("{prefix}.beta");

        assert!(matches!(
            store.get(&a).expect_err("missing before set"),
            SecretStoreError::NotFound(_)
        ));
        store.delete(&a).expect("deleting a missing secret is fine");

        // The answer before a write and the write agree: a store that
        // cannot take one now (a locked keychain) says why, and refuses
        // the write.
        if let Err(refusal) = store.ready_for_write() {
            assert!(
                matches!(&refusal, SecretStoreError::Unavailable(reason) if !reason.is_empty()),
                "{refusal}"
            );
            assert!(
                store.set(&a, "one").is_err(),
                "a store that answered no refuses the write"
            );
            return;
        }
        store.set(&a, "one").expect("set a");
        store.set(&b, "two").expect("set b");
        assert_eq!(store.get(&a).expect("get a"), "one");
        assert_eq!(store.get(&b).expect("get b"), "two");

        store.set(&a, "one-updated").expect("overwrite a");
        assert_eq!(store.get(&a).expect("get a after overwrite"), "one-updated");

        let mut listed: Vec<String> = store
            .list()
            .expect("list")
            .into_iter()
            .filter(|name| name.starts_with(prefix))
            .collect();
        listed.sort();
        assert_eq!(listed, vec![a.clone(), b.clone()]);

        store.delete(&a).expect("delete a");
        assert!(matches!(
            store.get(&a).expect_err("missing after delete"),
            SecretStoreError::NotFound(_)
        ));
        assert_eq!(store.get(&b).expect("b survives a's delete"), "two");
        store.delete(&b).expect("delete b");
        assert!(
            store
                .list()
                .expect("list after cleanup")
                .iter()
                .all(|name| !name.starts_with(prefix))
        );
    }

    #[test]
    fn in_memory_store_satisfies_the_contract() {
        let store = InMemorySecretStore::new();
        exercise_contract(&store, "contract");
        assert!(!store.is_persistent());
    }

    #[test]
    fn a_store_that_refuses_writes_says_so_first_and_keeps_what_it_holds() {
        let store = InMemorySecretStore::new();
        store.set("kept", "stored before").expect("set");
        store.refuse_writes(Some("the login keychain is locked"));
        exercise_contract(&store, "contract");
        assert!(matches!(
            store.set("kept", "new"),
            Err(SecretStoreError::Unavailable(reason)) if reason == "the login keychain is locked"
        ));
        assert_eq!(store.get("kept").expect("kept"), "stored before");

        store.refuse_writes(None);
        exercise_contract(&store, "contract");
    }

    #[test]
    fn in_memory_store_keeps_values_unicode_intact() {
        let store = InMemorySecretStore::new();
        store.set("k", "tökén ✓ {\"json\":true}").expect("set");
        assert_eq!(store.get("k").expect("get"), "tökén ✓ {\"json\":true}");
    }

    #[test]
    fn a_scoped_store_keeps_the_contract_and_sees_only_its_own_secrets() {
        let shared = std::sync::Arc::new(InMemorySecretStore::new());
        shared
            .set("auth.default.gdrive.token", "the real install's")
            .expect("seed");
        let sandbox = ScopedSecretStore::new(SharedStore(shared.clone()), "dir-0123456789abcdef");
        exercise_contract(&sandbox, "contract");

        // The same name in the sandbox is another secret.
        assert!(matches!(
            sandbox.get("auth.default.gdrive.token"),
            Err(SecretStoreError::NotFound(name)) if name == "auth.default.gdrive.token"
        ));
        sandbox
            .set("auth.default.gdrive.token", "the sandbox's")
            .expect("set");
        assert_eq!(
            sandbox.list().expect("list"),
            vec!["auth.default.gdrive.token"]
        );
        sandbox.delete("auth.default.gdrive.token").expect("delete");
        assert_eq!(
            shared.get("auth.default.gdrive.token").expect("untouched"),
            "the real install's"
        );
    }

    const TOKEN_NAME: &str = "auth.main.gdrive.token";

    /// The prefixes of a home folder behind a link, and of one where the
    /// plain names are the ones of now.
    fn with_names_of_before() -> [SecretPrefixes; 2] {
        let scope = "dir-0123456789abcdef.".to_string();
        [
            SecretPrefixes {
                now: scope.clone(),
                before: vec![String::new()],
            },
            SecretPrefixes {
                now: String::new(),
                before: vec![scope],
            },
        ]
    }

    /// The daemon and a shell of an older version had two names for the secret
    /// of one runtime directory. Whoever stored it, both find it now.
    #[test]
    fn a_secret_that_an_older_version_stored_under_another_name_is_found() {
        for prefixes in with_names_of_before() {
            let shared = std::sync::Arc::new(InMemorySecretStore::new());
            let another_install = format!("dir-ffffffffffffffff.{TOKEN_NAME}");
            shared
                .set(&another_install, "of another install")
                .expect("seed");
            let before = format!("{}{TOKEN_NAME}", prefixes.before[0]);
            let now = format!("{}{TOKEN_NAME}", prefixes.now);
            // The way of a process: the prefixes reach the store.
            let store = scoped(SharedStore(shared.clone()), prefixes);
            exercise_contract(store.as_ref(), "contract");

            shared.set(&before, "of before").expect("seed");
            assert_eq!(store.get(TOKEN_NAME).expect("found"), "of before");
            assert_eq!(store.list().expect("list"), [TOKEN_NAME]);

            // With both there, the daemon used the one of now.
            shared.set(&now, "of the daemon").expect("seed");
            assert_eq!(store.get(TOKEN_NAME).expect("found"), "of the daemon");
            assert_eq!(store.list().expect("list"), [TOKEN_NAME]);

            // A new sign-in leaves one secret, under the name of now.
            store.set(TOKEN_NAME, "a new one").expect("set");
            assert_eq!(shared.get(&now).expect("found"), "a new one");
            assert!(shared.get(&before).is_err(), "the old one is still there");

            // A sign-out leaves none, whichever name it had.
            shared.set(&before, "of before").expect("seed");
            store.delete(TOKEN_NAME).expect("delete");
            assert!(matches!(
                store.get(TOKEN_NAME),
                Err(SecretStoreError::NotFound(name)) if name == TOKEN_NAME
            ));
            assert_eq!(
                shared.get(&another_install).expect("untouched"),
                "of another install"
            );
        }
    }

    /// A store that is locked says nothing about the sign-in. It is no
    /// sign-out, and a removal that fails is not over.
    #[test]
    fn a_name_that_cannot_be_asked_is_not_taken_for_one_with_no_secret() {
        for prefixes in with_names_of_before() {
            let names = [&prefixes.now, &prefixes.before[0]].map(|it| format!("{it}{TOKEN_NAME}"));
            for refused in &names {
                let shared = std::sync::Arc::new(InMemorySecretStore::new());
                let store = ScopedSecretStore::with_prefixes(
                    Refusing {
                        inner: SharedStore(shared.clone()),
                        refused: refused.clone(),
                    },
                    prefixes.clone(),
                );
                let asked = store.get(TOKEN_NAME).expect_err("one name is refused");
                assert!(matches!(asked, SecretStoreError::Unavailable(_)), "{asked}");

                for name in &names {
                    shared.set(name, "there").expect("seed");
                }
                let written = store.set(TOKEN_NAME, "a new one");
                assert_eq!(
                    written.is_err(),
                    *refused == names[0],
                    "only the name of now decides whether the secret is stored"
                );
                assert!(
                    written.is_ok() || shared.get(&names[1]).is_ok(),
                    "a write that failed took the sign-in of before away"
                );
                store.delete(TOKEN_NAME).expect_err("one name is refused");
                assert!(
                    shared.get(&names[0]).is_ok(),
                    "the name of now went, and the next sign-out would find nothing"
                );
            }
        }
    }

    /// Refuses each call about one name, as a locked keychain does.
    #[derive(Debug)]
    struct Refusing<S> {
        inner: S,
        refused: String,
    }

    impl<S> Refusing<S> {
        fn check(&self, name: &str) -> Result<(), SecretStoreError> {
            if name == self.refused {
                return Err(SecretStoreError::Unavailable("locked".to_string()));
            }
            Ok(())
        }
    }

    impl<S: SecretStore> SecretStore for Refusing<S> {
        fn get(&self, name: &str) -> Result<String, SecretStoreError> {
            self.check(name)?;
            self.inner.get(name)
        }
        fn set(&self, name: &str, value: &str) -> Result<(), SecretStoreError> {
            self.check(name)?;
            self.inner.set(name, value)
        }
        fn delete(&self, name: &str) -> Result<(), SecretStoreError> {
            self.check(name)?;
            self.inner.delete(name)
        }
        fn list(&self) -> Result<Vec<String>, SecretStoreError> {
            self.inner.list()
        }
    }

    /// A handle on a store that several scopes share.
    struct SharedStore(std::sync::Arc<InMemorySecretStore>);

    impl SecretStore for SharedStore {
        fn get(&self, name: &str) -> Result<String, SecretStoreError> {
            self.0.get(name)
        }
        fn set(&self, name: &str, value: &str) -> Result<(), SecretStoreError> {
            self.0.set(name, value)
        }
        fn delete(&self, name: &str) -> Result<(), SecretStoreError> {
            self.0.delete(name)
        }
        fn list(&self) -> Result<Vec<String>, SecretStoreError> {
            self.0.list()
        }
    }

    /// The command store runs the same contract through a shell
    /// stand-in that keeps each secret as a file of a temporary folder.
    #[cfg(unix)]
    #[test]
    fn command_store_satisfies_the_contract() {
        let temp = tempfile::TempDir::new().expect("temp");
        let store =
            CommandSecretStore::with_command(&command::tests::file_backed_command(temp.path()));
        assert!(store.is_persistent());
        exercise_contract(&store, "contract");
        store.set("k", "tökén ✓ {\"json\":true}").expect("set");
        assert_eq!(store.get("k").expect("get"), "tökén ✓ {\"json\":true}");
    }

    /// With a command, the store of this runtime directory is the
    /// command, for the daemon and for a person at a terminal alike,
    /// and the store of the OS is never built: every secret is in the
    /// folder of the stand-in, under the scope of the directory.
    #[cfg(unix)]
    #[test]
    fn a_named_command_is_the_store_and_the_store_of_the_os_is_not_used() {
        // The daemon calls the program with a time limit, and a CLI
        // with none: the contract holds both ways.
        let limit = Some(std::time::Duration::from_secs(30));
        for (access, limit) in [
            (SecretAccess::Background, limit),
            (SecretAccess::Interactive, None),
        ] {
            let temp = tempfile::TempDir::new().expect("temp");
            let command = command::tests::file_backed_command(temp.path());
            let store = open_store_from(
                CommandSecretStore::named_by(Some(&command)),
                access,
                SecretPrefixes {
                    now: "dir-0123456789abcdef.".to_string(),
                    before: Vec::new(),
                },
                limit,
            )
            .expect("a store");
            assert_eq!(
                store.describe(),
                "external command `keeper.sh` (VAPOR_SECRETS_COMMAND)"
            );
            assert!(store.is_persistent());
            exercise_contract(store.as_ref(), "contract");

            store
                .set("auth.default.gdrive.token", "the sign-in")
                .expect("set");
            let kept = temp
                .path()
                .join("secrets")
                .join("dir-0123456789abcdef.auth.default.gdrive.token");
            assert_eq!(
                std::fs::read_to_string(kept).expect("the command has it"),
                "the sign-in"
            );
        }
    }

    /// A command that does not work never sends the store back to the
    /// keychain: it stays the store, and a read says that it could not
    /// ask.
    #[cfg(unix)]
    #[test]
    fn a_command_that_does_not_work_stays_the_store() {
        let store = open_store_from(
            CommandSecretStore::named_by(Some("/nonexistent/vapor-keeper")),
            SecretAccess::Background,
            SecretPrefixes::default(),
            None,
        )
        .expect("the store is the command, working or not");
        assert_eq!(
            store.describe(),
            "external command `vapor-keeper` (VAPOR_SECRETS_COMMAND)"
        );
        assert!(matches!(
            store
                .get("auth.default.gdrive.token")
                .expect_err("no program"),
            SecretStoreError::Unavailable(_)
        ));
    }

    /// `vapord secret set` writes to the named command too. The store is
    /// checked by its name before anything is written, so a build that
    /// picked the keychain fails here and writes nothing.
    #[cfg(unix)]
    #[test]
    fn a_helper_request_goes_to_the_named_command() {
        let temp = tempfile::TempDir::new().expect("temp");
        let command =
            CommandSecretStore::with_command(&command::tests::file_backed_command(temp.path()));
        let store = helper_store(Some(command), Some("sh.arn.vapor.test")).expect("a store");
        assert_eq!(
            store.describe(),
            "external command `keeper.sh` (VAPOR_SECRETS_COMMAND)"
        );
        let request = vec![HELPER_SET.to_string(), "token".to_string()];
        serve_helper_request(store.as_ref(), &request, &mut "s3cret".as_bytes()).expect("set");
        assert_eq!(
            std::fs::read_to_string(temp.path().join("secrets").join("token"))
                .expect("the command has it"),
            "s3cret"
        );
    }

    /// The helper and the process that runs it agree on how a failure
    /// ends. A store that did not answer stays one across the two
    /// processes, with its reason alone, so the caller holds and asks
    /// for no new sign-in. Anything else is a refusal with the reason of
    /// the helper, and a helper that gave none is named.
    #[test]
    fn a_helper_failure_reaches_its_caller_with_its_kind() {
        let writer = std::path::Path::new("/Applications/Vapor.app/Contents/MacOS/vapord");
        let (code, line) = helper_failure(&SecretStoreError::Unavailable(no_login_keychain()));
        assert!(matches!(
            helper_error(writer, HELPER_SET, Some(code), &format!("{line}\n")),
            SecretStoreError::Unavailable(reason) if reason == no_login_keychain()
        ));

        let (code, line) =
            helper_failure(&SecretStoreError::Backend("keychain error -25244".into()));
        let refused = helper_error(writer, HELPER_SET, Some(code), &line);
        assert!(
            matches!(&refused, SecretStoreError::Backend(reason) if reason.to_string() == "keychain error -25244"),
            "{refused}"
        );
        // A helper that a signal ended has no exit status and no reason.
        let ended = helper_error(writer, HELPER_DELETE, None, "");
        assert!(
            matches!(&ended, SecretStoreError::Backend(reason) if reason.to_string().starts_with("vapord could not")),
            "{ended}"
        );
    }

    /// The native store runs the same contract against the real login
    /// keychain under a throwaway service name, so Vapor's own entries
    /// are never touched and the test leaves nothing behind.
    #[cfg(target_os = "macos")]
    #[test]
    fn keychain_store_satisfies_the_contract() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let service = format!("sh.arn.vapor.test.{}.{nanos}", std::process::id());
        let store = NativeSecretStore::with_namespace(&service);
        assert!(store.is_persistent());
        exercise_contract(&store, "contract");
        // Entries are scoped by service: a sibling namespace sees nothing.
        let other = NativeSecretStore::with_namespace(&format!("{service}.other"));
        store.set("scoped", "v").expect("set");
        assert!(matches!(
            other.get("scoped").expect_err("other namespace is empty"),
            SecretStoreError::NotFound(_)
        ));
        assert!(other.list().expect("list").is_empty());
        store.delete("scoped").expect("cleanup");
    }
    /// The helper request that the daemon binary serves, against the
    /// real keychain under a throwaway service name.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_helper_request_writes_and_removes_one_secret() {
        let service = format!("sh.arn.vapor.test-helper-{}", std::process::id());
        let store = NativeSecretStore::with_namespace(&service);
        let request = |action: &str| vec![action.to_string(), "token".to_string()];

        serve_helper_request(&store, &request(HELPER_SET), &mut "s3cret".as_bytes()).expect("set");
        assert_eq!(store.get("token").expect("the helper wrote it"), "s3cret");

        serve_helper_request(&store, &request(HELPER_DELETE), &mut std::io::empty())
            .expect("delete");
        assert!(matches!(
            store.get("token"),
            Err(SecretStoreError::NotFound(_))
        ));
        assert!(matches!(
            serve_helper_request(&store, &["print".to_string()], &mut std::io::empty()),
            Err(SecretStoreError::Unsupported(_))
        ));
    }
}
