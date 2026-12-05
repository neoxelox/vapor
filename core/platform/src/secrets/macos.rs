//! macOS `SecretStore` backed by Keychain Services.
//!
//! Every secret is one generic-password item in the user's login
//! keychain: the service attribute is Vapor's namespace and the account
//! attribute is the secret name, so `vapor auth login` from the CLI and a
//! token refresh inside `vapord` read and write the same item.
//!
//! Keychain items carry an access list naming the applications allowed
//! to read them without a prompt. A new item is created with the calling
//! binary plus its companions (`vapor` and `vapord`, in the bundled
//! layout or side by side in a build directory). The list is not
//! enough for a build with no team signature, so a process that a
//! person runs hands the write to the daemon binary
//! ([`NativeSecretStore::writing_through_the_daemon`]) and the daemon
//! never waits on a "vapord wants to use your keychain" dialog for a
//! token the CLI stored. The access list uses `SecAccessCreate`, which Apple has
//! deprecated in favour of the data-protection keychain; that keychain
//! needs a signed access-group entitlement on both binaries and rejects
//! unsigned development builds outright, so the legacy list stays the
//! practical choice until the release trust chain is in place.
//!
//! The store never opens a keychain dialog, in any process. Nobody sees
//! a dialog that the daemon opens, and one that a sign-in opens can
//! offer to reset the user's keychains. A call that would need one
//! fails, and its error says what to do. Turning the interaction of
//! the process off is not enough on its own: a change of an item's
//! attributes by a binary that did not create it still asks for the
//! keychain password, so the store never changes attributes, and it
//! looks at the default keychain before a write.
//!
//! FFI is kept to the calls below. Each `unsafe` block states the
//! invariant it relies on.
#![allow(unsafe_code)]

use std::ffi::{CString, c_char};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Once;

use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::OSStatus;
use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::data::CFData;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};
use security_framework_sys::base::{
    SecCopyErrorMessageString, errSecDuplicateItem, errSecItemNotFound, errSecSuccess,
};
use security_framework_sys::item::{
    kSecAttrAccount, kSecAttrLabel, kSecAttrService, kSecClass, kSecClassGenericPassword,
    kSecMatchLimit, kSecMatchLimitAll, kSecReturnAttributes, kSecReturnData, kSecValueData,
};
use security_framework_sys::keychain_item::{
    SecItemAdd, SecItemCopyMatching, SecItemDelete, SecItemUpdate,
};
use vapor_shared::constants;

use super::{SecretStore, SecretStoreError};

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecAttrAccess: CFStringRef;
    static kSecUseAuthenticationUI: CFStringRef;
    static kSecUseAuthenticationUIFail: CFStringRef;
    fn SecAccessCreate(
        descriptor: CFStringRef,
        trusted_list: CFArrayRef,
        access: *mut CFTypeRef,
    ) -> OSStatus;
    fn SecTrustedApplicationCreateFromPath(path: *const c_char, app: *mut CFTypeRef) -> OSStatus;
    fn SecKeychainSetUserInteractionAllowed(state: u8) -> OSStatus;
    fn SecKeychainGetStatus(keychain: CFTypeRef, status: *mut u32) -> OSStatus;
}

/// The bit of `SecKeychainGetStatus` that is set while a keychain is
/// unlocked (`kSecUnlockStateStatus`).
const UNLOCK_STATE: u32 = 1;

/// Turns the keychain dialogs of this process off, once, before its
/// first keychain call: a call that would open one fails with
/// `errSecInteractionNotAllowed`. Building a store calls nothing.
fn without_dialogs() {
    static OFF: Once = Once::new();
    OFF.call_once(|| {
        // SAFETY: the call takes a flag by value and changes only the
        // keychain session state of this process.
        let _ = unsafe { SecKeychainSetUserInteractionAllowed(0) };
    });
}

/// The state of the default keychain, the login keychain of the user
/// whose home directory the process has.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DefaultKeychain {
    Unlocked,
    Locked,
    /// There is none: a home directory where nobody logged in. macOS
    /// answers a write there with a dialog that offers to reset the
    /// keychains.
    Missing,
    /// Its state cannot be read.
    Unknown,
}

fn default_keychain() -> DefaultKeychain {
    let mut state: u32 = 0;
    // SAFETY: a null keychain reference names the default keychain,
    // and `state` is a valid out-pointer for the length of the call.
    let status = unsafe { SecKeychainGetStatus(ptr::null(), &mut state) };
    match status {
        SUCCESS if state & UNLOCK_STATE == 0 => DefaultKeychain::Locked,
        SUCCESS => DefaultKeychain::Unlocked,
        NO_DEFAULT_KEYCHAIN | NO_SUCH_KEYCHAIN => DefaultKeychain::Missing,
        _ => DefaultKeychain::Unknown,
    }
}

/// A refused read, told apart from a keychain that is locked. A locked
/// keychain is a store that cannot be asked: it did not say that this
/// binary may not have the item. The keychain is looked at only for a
/// refusal. With no keychain at all a read finds no item, which is true:
/// there is no sign-in to read, and the sign-in that follows gives the
/// reason.
fn with_lock_state(
    error: SecretStoreError,
    keychain: impl FnOnce() -> DefaultKeychain,
) -> SecretStoreError {
    match error {
        SecretStoreError::Backend(_) if keychain() == DefaultKeychain::Locked => {
            SecretStoreError::Unavailable(super::LOCKED_LOGIN_KEYCHAIN.to_string())
        }
        error => error,
    }
}

/// Whether a write can go ahead. A write to a keychain that is missing
/// or locked is refused before anything is removed: a locked keychain
/// removes an item and then refuses the new one.
fn ready_to_write(keychain: DefaultKeychain) -> Result<(), SecretStoreError> {
    match keychain {
        DefaultKeychain::Missing => Err(SecretStoreError::Unavailable(super::no_login_keychain())),
        DefaultKeychain::Locked => Err(SecretStoreError::Unavailable(
            super::LOCKED_LOGIN_KEYCHAIN.to_string(),
        )),
        DefaultKeychain::Unlocked | DefaultKeychain::Unknown => Ok(()),
    }
}

/// Whether a sign-in can store its token. After an unlock the person
/// signs in again; a write of the daemon keeps the stored sign-in, so
/// only this answer says so.
fn ready_to_sign_in(keychain: DefaultKeychain) -> Result<(), SecretStoreError> {
    match keychain {
        DefaultKeychain::Locked => Err(SecretStoreError::Unavailable(format!(
            "{}, then sign in again",
            super::LOCKED_LOGIN_KEYCHAIN
        ))),
        keychain => ready_to_write(keychain),
    }
}

/// What a removal of an item is for.
#[derive(Clone, Copy, Debug)]
enum Removal {
    /// The item goes, and nothing takes its place.
    Delete,
    /// The item goes to make room for a new value.
    Replace,
}

/// The result of a removal: an item that is not there counts as
/// removed.
fn removed(status: OSStatus, name: &str, removal: Removal) -> Result<(), SecretStoreError> {
    let label = format!("Vapor {name}");
    match (status, removal) {
        // The access list of the item names an owner that is not this
        // binary, so only that owner may remove it. An update would
        // keep the list that closes it to this daemon.
        (NOT_OWNER, Removal::Delete) => Err(backend(format!(
            "macOS does not let Vapor remove the keychain item '{label}'; remove the item in \
             Keychain Access"
        ))),
        (NOT_OWNER, Removal::Replace) => Err(backend(format!(
            "macOS does not let Vapor replace the keychain item '{label}'; remove the item in \
             Keychain Access, then sign in again"
        ))),
        (status, _) => match check(status, name) {
            Err(SecretStoreError::NotFound(_)) => Ok(()),
            other => other,
        },
    }
}

/// Keychain-backed store. Cheap to construct; every call goes straight
/// to Keychain Services, so two processes never disagree about a value.
#[derive(Debug)]
pub struct NativeSecretStore {
    namespace: String,
    /// The daemon binary that writes and removes items for this
    /// process, when it does (see [`Self::writing_through_the_daemon`]).
    writer: Option<PathBuf>,
}

impl NativeSecretStore {
    pub fn for_current_user() -> Result<Self, SecretStoreError> {
        Ok(Self::with_namespace(constants::secrets::STORE_NAMESPACE))
    }

    /// Store scoped to an explicit keychain service name. Tests use a
    /// throwaway namespace so they never touch Vapor's real entries.
    pub fn with_namespace(namespace: &str) -> Self {
        Self {
            namespace: namespace.to_string(),
            writer: None,
        }
    }

    /// The store a helper request names by its namespace.
    pub fn helper_store(namespace: &str) -> Result<Self, SecretStoreError> {
        Ok(Self::with_namespace(namespace))
    }

    /// For a process a person runs (`vapor auth login`): an item is
    /// written and removed by the daemon binary next to this one, when
    /// there is one, and not by this process.
    ///
    /// The keychain lets a process read an item with no dialog when the
    /// process is on the item's access list and in its partition list.
    /// The partition list is set from the code signature of the process
    /// that creates the item: a team for a build signed with one, and
    /// the hash of the one binary for a build that is signed ad hoc,
    /// which every prerelease is. An item that `vapor` creates on such
    /// a build is therefore closed to `vapord`, whatever its access
    /// list says, and the daemon, which never asks, would hold for a
    /// sign-in right after one. So the binary that reads the item
    /// creates it.
    pub fn writing_through_the_daemon(mut self) -> Self {
        let own = std::env::current_exe()
            .ok()
            .and_then(|path| vapor_shared::paths::canonicalize(&path).ok());
        self.writer = companion_binaries().into_iter().find(|path| {
            path.file_name().and_then(|name| name.to_str())
                == Some(constants::runtime::DAEMON_BINARY_NAME)
                && Some(path) != own.as_ref()
        });
        self
    }

    /// Runs the daemon binary as the writer: `secret set <name>` with
    /// the value on its standard input, or `secret delete <name>`. The
    /// value is never an argument.
    fn write_through(
        &self,
        writer: &Path,
        action: &str,
        name: &str,
        value: Option<&str>,
    ) -> Result<(), SecretStoreError> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new(writer)
            .args([super::HELPER_COMMAND, action, name, &self.namespace])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| backend(format!("cannot run {}: {error}", writer.display())))?;
        if let Some(mut input) = child.stdin.take() {
            // A write that fails shows as the exit status of the child.
            let _ = input.write_all(value.unwrap_or_default().as_bytes());
        }
        let output = child
            .wait_with_output()
            .map_err(|error| backend(format!("cannot wait for {}: {error}", writer.display())))?;
        if output.status.success() {
            return Ok(());
        }
        Err(super::helper_error(
            writer,
            action,
            output.status.code(),
            &String::from_utf8_lossy(&output.stderr),
        ))
    }

    fn base_query(&self, name: &str) -> Vec<(CFString, CFType)> {
        vec![
            (
                key(unsafe_key(&raw const kSecClass)),
                key(unsafe_key(&raw const kSecClassGenericPassword)).as_CFType(),
            ),
            (
                key(unsafe_key(&raw const kSecAttrService)),
                CFString::new(&self.namespace).as_CFType(),
            ),
            (
                key(unsafe_key(&raw const kSecAttrAccount)),
                CFString::new(name).as_CFType(),
            ),
        ]
    }

    fn add(&self, name: &str, value: &str) -> Result<(), SecretStoreError> {
        let mut pairs = self.base_query(name);
        pairs.push((
            key(unsafe_key(&raw const kSecValueData)),
            CFData::from_buffer(value.as_bytes()).as_CFType(),
        ));
        pairs.push((
            key(unsafe_key(&raw const kSecAttrLabel)),
            CFString::new(&format!("Vapor {name}")).as_CFType(),
        ));
        if let Some(access) = create_access(&format!("Vapor {name}")) {
            pairs.push((key(unsafe_key(&raw const kSecAttrAccess)), access));
        }
        let attributes = CFDictionary::from_CFType_pairs(&pairs);
        // SAFETY: `attributes` is a live CFDictionary for the duration of
        // the call and we pass a null result pointer, so Keychain
        // Services returns nothing we would have to release.
        let status = unsafe { SecItemAdd(attributes.as_concrete_TypeRef(), ptr::null_mut()) };
        check(status, name)
    }

    fn remove(&self, name: &str, removal: Removal) -> Result<(), SecretStoreError> {
        without_dialogs();
        let query = CFDictionary::from_CFType_pairs(&self.base_query(name));
        // SAFETY: `query` outlives the call; `SecItemDelete` only reads it.
        let status = unsafe { SecItemDelete(query.as_concrete_TypeRef()) };
        removed(status, name, removal)
    }

    fn update(&self, name: &str, value: &str) -> Result<(), SecretStoreError> {
        let query = CFDictionary::from_CFType_pairs(&self.base_query(name));
        let changes = CFDictionary::from_CFType_pairs(&[(
            key(unsafe_key(&raw const kSecValueData)),
            CFData::from_buffer(value.as_bytes()).as_CFType(),
        )]);
        // SAFETY: both dictionaries outlive the call; `SecItemUpdate`
        // only reads them.
        let status =
            unsafe { SecItemUpdate(query.as_concrete_TypeRef(), changes.as_concrete_TypeRef()) };
        check(status, name)
    }
}

impl SecretStore for NativeSecretStore {
    fn get(&self, name: &str) -> Result<String, SecretStoreError> {
        without_dialogs();
        let mut pairs = self.base_query(name);
        pairs.push((
            key(unsafe_key(&raw const kSecReturnData)),
            CFBoolean::true_value().as_CFType(),
        ));
        // Covers the items of the data-protection keychain, which the
        // interaction flag of the process does not.
        pairs.push((
            key(unsafe_key(&raw const kSecUseAuthenticationUI)),
            key(unsafe_key(&raw const kSecUseAuthenticationUIFail)).as_CFType(),
        ));
        let query = CFDictionary::from_CFType_pairs(&pairs);
        let mut result: CFTypeRef = ptr::null();
        // SAFETY: `query` outlives the call and `result` is a valid
        // out-pointer. On success Keychain Services hands us a +1
        // reference that `wrap_under_create_rule` releases on drop.
        let status = unsafe { SecItemCopyMatching(query.as_concrete_TypeRef(), &mut result) };
        check(status, name).map_err(|error| with_lock_state(error, default_keychain))?;
        if result.is_null() {
            return Err(SecretStoreError::NotFound(name.to_string()));
        }
        // SAFETY: `result` is non-null and owned by us (create rule).
        let value = unsafe { CFType::wrap_under_create_rule(result) };
        let data = value
            .downcast_into::<CFData>()
            .ok_or_else(|| backend(format!("keychain returned a non-data value for '{name}'")))?;
        String::from_utf8(data.bytes().to_vec())
            .map_err(|_| backend(format!("secret '{name}' is not valid UTF-8")))
    }

    fn set(&self, name: &str, value: &str) -> Result<(), SecretStoreError> {
        if let Some(writer) = &self.writer {
            return self.write_through(writer, super::HELPER_SET, name, Some(value));
        }
        without_dialogs();
        ready_to_write(default_keychain())?;
        // Replace the item, do not update it. Only a new item gets the
        // access list that names the binaries of this build. An item
        // that an older build wrote keeps its old list through an
        // update, and the daemon of this build, which never prompts,
        // could then not read the token that a new sign-in just stored.
        // The binary at the path of the one that wrote the item may
        // remove it, so an update of the app keeps this to one sign-in.
        self.remove(name, Removal::Replace)?;
        match self.add(name, value) {
            // Lost a create race against another Vapor process; the
            // item exists now, so the update path applies.
            Err(SecretStoreError::Backend(error))
                if error.to_string().contains(DUPLICATE_MARKER) =>
            {
                self.update(name, value)
            }
            other => other,
        }
    }

    /// Asked in the process of the sign-in, also when the daemon
    /// binary does the write: both have the same home directory.
    fn ready_for_write(&self) -> Result<(), SecretStoreError> {
        without_dialogs();
        ready_to_sign_in(default_keychain())
    }

    fn delete(&self, name: &str) -> Result<(), SecretStoreError> {
        if let Some(writer) = &self.writer {
            return self.write_through(writer, super::HELPER_DELETE, name, None);
        }
        self.remove(name, Removal::Delete)
    }

    fn list(&self) -> Result<Vec<String>, SecretStoreError> {
        without_dialogs();
        let query = CFDictionary::from_CFType_pairs(&[
            (
                key(unsafe_key(&raw const kSecClass)),
                key(unsafe_key(&raw const kSecClassGenericPassword)).as_CFType(),
            ),
            (
                key(unsafe_key(&raw const kSecAttrService)),
                CFString::new(&self.namespace).as_CFType(),
            ),
            (
                key(unsafe_key(&raw const kSecReturnAttributes)),
                CFBoolean::true_value().as_CFType(),
            ),
            (
                key(unsafe_key(&raw const kSecMatchLimit)),
                key(unsafe_key(&raw const kSecMatchLimitAll)).as_CFType(),
            ),
        ]);
        let mut result: CFTypeRef = ptr::null();
        // SAFETY: as in `get`; the +1 result is an array of attribute
        // dictionaries that we own and release on drop.
        let status = unsafe { SecItemCopyMatching(query.as_concrete_TypeRef(), &mut result) };
        match check(status, "*").map_err(|error| with_lock_state(error, default_keychain)) {
            Ok(()) => {}
            Err(SecretStoreError::NotFound(_)) => return Ok(Vec::new()),
            Err(error) => return Err(error),
        }
        if result.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: with `kSecMatchLimitAll` and attributes requested the
        // result is a CFArray of CFDictionary; we own the reference.
        let entries: CFArray<CFDictionary<CFString, CFType>> =
            unsafe { CFArray::wrap_under_create_rule(result as CFArrayRef) };
        let account_key = key(unsafe_key(&raw const kSecAttrAccount));
        let mut names: Vec<String> = entries
            .iter()
            .filter_map(|entry| {
                entry
                    .find(&account_key)
                    .and_then(|value| value.downcast::<CFString>())
                    .map(|account| account.to_string())
            })
            .collect();
        names.sort();
        Ok(names)
    }

    fn is_persistent(&self) -> bool {
        true
    }

    fn describe(&self) -> String {
        "login keychain".to_string()
    }
}

const DUPLICATE_MARKER: &str = "[duplicate]";

fn backend(message: String) -> SecretStoreError {
    SecretStoreError::Backend(message.into())
}

/// Reads an `extern static` CFString constant. Split out so every
/// call site is one obviously-correct expression.
fn unsafe_key(constant: *const CFStringRef) -> CFStringRef {
    // SAFETY: the pointer names a Security.framework constant that is
    // initialised at load time and never changes.
    unsafe { *constant }
}

fn key(reference: CFStringRef) -> CFString {
    // SAFETY: framework constants are owned by the framework; the get
    // rule retains a reference we release on drop.
    unsafe { CFString::wrap_under_get_rule(reference) }
}

const SUCCESS: OSStatus = errSecSuccess;
const NOT_FOUND: OSStatus = errSecItemNotFound;
const DUPLICATE: OSStatus = errSecDuplicateItem;
/// `errSecNoDefaultKeychain`.
const NO_DEFAULT_KEYCHAIN: OSStatus = -25307;
/// `errSecNoSuchKeychain`: the default keychain names a file that is
/// gone.
const NO_SUCH_KEYCHAIN: OSStatus = -25294;
/// `errSecInvalidOwnerEdit`: the item names another binary as the one
/// that may remove it.
const NOT_OWNER: OSStatus = -25244;

fn check(status: OSStatus, name: &str) -> Result<(), SecretStoreError> {
    match status {
        SUCCESS => Ok(()),
        NOT_FOUND => Err(SecretStoreError::NotFound(name.to_string())),
        DUPLICATE => Err(backend(format!(
            "{DUPLICATE_MARKER} keychain item '{name}' already exists"
        ))),
        other => Err(backend(format!(
            "keychain error {other} for '{name}': {}",
            describe(other)
        ))),
    }
}

fn describe(status: OSStatus) -> String {
    // SAFETY: a null reserved pointer is the documented calling
    // convention; the returned string is +1 and released on drop.
    let message = unsafe { SecCopyErrorMessageString(status, ptr::null_mut()) };
    if message.is_null() {
        return "unknown error".to_string();
    }
    // SAFETY: non-null CFStringRef owned by us.
    unsafe { CFString::wrap_under_create_rule(message) }.to_string()
}

/// Builds the access list for a new item: this binary plus every
/// companion Vapor binary found next to it. `None` falls back to the
/// keychain default (creator only): the item is written, and only the
/// binary that wrote it reads it.
fn create_access(descriptor: &str) -> Option<CFType> {
    let mut apps: Vec<CFType> = Vec::new();
    // A null path means "the calling application".
    if let Some(app) = trusted_application(None) {
        apps.push(app);
    }
    for path in companion_binaries() {
        if let Some(app) = trusted_application(Some(&path)) {
            apps.push(app);
        }
    }
    if apps.is_empty() {
        return None;
    }
    let trusted = CFArray::from_CFTypes(&apps);
    let descriptor = CFString::new(descriptor);
    let mut access: CFTypeRef = ptr::null();
    // SAFETY: descriptor and array outlive the call; `access` is a valid
    // out-pointer receiving a +1 reference.
    let status = unsafe {
        SecAccessCreate(
            descriptor.as_concrete_TypeRef(),
            trusted.as_concrete_TypeRef(),
            &mut access,
        )
    };
    if status != errSecSuccess || access.is_null() {
        return None;
    }
    // SAFETY: non-null, owned by us.
    Some(unsafe { CFType::wrap_under_create_rule(access) })
}

fn trusted_application(path: Option<&Path>) -> Option<CFType> {
    let c_path = match path {
        Some(path) => Some(CString::new(path.as_os_str().as_encoded_bytes()).ok()?),
        None => None,
    };
    let mut app: CFTypeRef = ptr::null();
    // SAFETY: `c_path` (or null) is a valid NUL-terminated path for the
    // duration of the call; `app` receives a +1 reference on success.
    let status = unsafe {
        SecTrustedApplicationCreateFromPath(
            c_path.as_ref().map_or(ptr::null(), |p| p.as_ptr()),
            &mut app,
        )
    };
    if status != errSecSuccess || app.is_null() {
        return None;
    }
    // SAFETY: non-null, owned by us.
    Some(unsafe { CFType::wrap_under_create_rule(app) })
}

/// The other Vapor executables that share this store: siblings in a
/// build directory, or `Contents/Helpers/vapor` and
/// `Contents/MacOS/vapord` inside the app bundle.
fn companion_binaries() -> Vec<PathBuf> {
    // The real path of this binary: the installer puts a link to the
    // CLI on the `PATH`, and next to that link there is no daemon.
    std::env::current_exe()
        .ok()
        .map(|path| vapor_shared::paths::canonicalize(&path).unwrap_or(path))
        .map_or_else(Vec::new, |current| companions_of(&current))
}

fn companions_of(current: &Path) -> Vec<PathBuf> {
    let Some(parent) = current.parent() else {
        return Vec::new();
    };
    let cli = constants::runtime::CLI_BINARY_NAME;
    let daemon = constants::runtime::DAEMON_BINARY_NAME;
    let mut candidates = vec![parent.join(cli), parent.join(daemon)];
    if let Some(contents) = parent.parent() {
        candidates.push(contents.join("Helpers").join(cli));
        candidates.push(contents.join("MacOS").join(daemon));
    }
    let mut found = Vec::new();
    for candidate in candidates {
        if candidate == current
            || !candidate.is_file()
            || !listed(&candidate)
            || found.contains(&candidate)
        {
            continue;
        }
        found.push(candidate);
    }
    found
}

/// Whether the folder of `path` lists that exact name. On a volume that
/// folds case, `Contents/MacOS/vapor` opens the app binary `Vapor`,
/// which reads no secret and must not be on an access list.
fn listed(path: &Path) -> bool {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    std::fs::read_dir(folder)
        .is_ok_and(|entries| entries.flatten().any(|entry| entry.file_name() == name))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The state that the store reads agrees with a write that skips
    /// the look at it: the write works exactly when the keychain reads
    /// as unlocked. Nothing assumes that the keychain of the host is
    /// unlocked, and a misread state would refuse every sign-in.
    #[test]
    fn the_state_of_the_keychain_agrees_with_a_write() {
        let service = format!("sh.arn.vapor.test-lock-{}", std::process::id());
        let store = NativeSecretStore::with_namespace(&service);
        without_dialogs();
        // A write with no keychain is the one that asks to reset the
        // keychains; the store never makes it.
        if default_keychain() == DefaultKeychain::Missing {
            return;
        }
        let written = store.add("probe", "v");
        let state = default_keychain();
        if written.is_ok() {
            store.delete("probe").expect("cleanup");
        }
        assert_eq!(
            written.is_ok(),
            state == DefaultKeychain::Unlocked,
            "write {written:?}, state {state:?}"
        );
    }

    /// The bundle holds the app binary `Vapor` and no CLI next to the
    /// daemon. On a volume that folds case `MacOS/vapor` still opens
    /// `Vapor`, and the app binary, which reads no secret, is no
    /// companion all the same.
    #[test]
    fn the_app_binary_is_no_companion_of_the_daemon() {
        let bundle = tempfile::TempDir::new().expect("bundle");
        let contents = vapor_shared::paths::canonicalize(bundle.path())
            .expect("real path")
            .join("Contents");
        for (folder, name) in [
            ("MacOS", "Vapor"),
            ("MacOS", "vapord"),
            ("Helpers", "vapor"),
        ] {
            std::fs::create_dir_all(contents.join(folder)).expect("folder");
            std::fs::write(contents.join(folder).join(name), b"").expect("binary");
        }
        assert_eq!(
            companions_of(&contents.join("MacOS").join("vapord")),
            [contents.join("Helpers").join("vapor")]
        );
    }

    /// A locked keychain is a store that cannot be asked, never a
    /// refusal: the daemon holds and asks for no new sign-in. A write
    /// with no keychain, or a locked one, is refused before anything is
    /// removed. The keychain itself is not called.
    #[test]
    fn a_missing_or_locked_keychain_is_a_store_that_cannot_be_asked() {
        let not_found = || SecretStoreError::NotFound("token".to_string());
        let refused = || backend("keychain error -25293".to_string());

        assert!(matches!(
            with_lock_state(refused(), || DefaultKeychain::Locked),
            SecretStoreError::Unavailable(reason) if reason == crate::secrets::LOCKED_LOGIN_KEYCHAIN
        ));
        // An open keychain refused: the item names another build, which
        // a new sign-in replaces.
        assert!(matches!(
            with_lock_state(refused(), || DefaultKeychain::Unlocked),
            SecretStoreError::Backend(_)
        ));
        // An item that is not there is no sign-in, with a keychain or
        // with none, and needs no look at the keychain.
        assert!(matches!(
            with_lock_state(not_found(), || unreachable!(
                "a missing item is not a refusal"
            )),
            SecretStoreError::NotFound(_)
        ));

        assert!(matches!(
            ready_to_write(DefaultKeychain::Missing),
            Err(SecretStoreError::Unavailable(_))
        ));
        // A write of the daemon keeps the stored sign-in, so only a
        // sign-in is told to sign in again after the unlock.
        assert!(matches!(
            ready_to_write(DefaultKeychain::Locked),
            Err(SecretStoreError::Unavailable(reason)) if reason == crate::secrets::LOCKED_LOGIN_KEYCHAIN
        ));
        assert!(matches!(
            ready_to_sign_in(DefaultKeychain::Locked),
            Err(SecretStoreError::Unavailable(reason))
                if reason == format!("{}, then sign in again", crate::secrets::LOCKED_LOGIN_KEYCHAIN)
        ));
        assert!(matches!(
            ready_to_sign_in(DefaultKeychain::Missing),
            Err(SecretStoreError::Unavailable(_))
        ));
        assert!(ready_to_write(DefaultKeychain::Unlocked).is_ok());
        assert!(ready_to_sign_in(DefaultKeychain::Unlocked).is_ok());
    }

    /// Only the owner of an item may remove it. A sign-out is told how
    /// to remove it; a sign-in is also told to sign in again after.
    #[test]
    fn an_item_of_another_owner_says_what_to_do() {
        let reason = |removal| match removed(NOT_OWNER, "token", removal) {
            Err(SecretStoreError::Backend(reason)) => reason.to_string(),
            other => panic!("an item of another owner is a refusal: {other:?}"),
        };
        assert_eq!(
            reason(Removal::Delete),
            "macOS does not let Vapor remove the keychain item 'Vapor token'; remove the item in \
             Keychain Access"
        );
        assert_eq!(
            reason(Removal::Replace),
            "macOS does not let Vapor replace the keychain item 'Vapor token'; remove the item in \
             Keychain Access, then sign in again"
        );
        assert!(removed(NOT_FOUND, "token", Removal::Delete).is_ok());
    }
}
