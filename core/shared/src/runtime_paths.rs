use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::constants;
use crate::paths;

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

pub fn vapor_directory() -> PathBuf {
    if let Some(configured) = env::var_os(constants::env::VAPOR_DIR)
        && let Some(path) = normalize_override_path(PathBuf::from(configured))
    {
        return path;
    }

    // `VAPOR_ENV=dev` (what the repository scripts set) picks the
    // repo-local `./.vapor`; nothing else moves the directory.
    let use_dev_directory = env::var(constants::env::VAPOR_ENV)
        .is_ok_and(|value| value.trim().eq_ignore_ascii_case("dev"));
    if use_dev_directory && let Ok(current_directory) = env::current_dir() {
        return current_directory.join(constants::runtime::VAPOR_DIRECTORY_NAME);
    }

    unset_vapor_directory()
}

/// The runtime directory of a build that ships, when nothing sets one:
/// `~/.vapor`.
#[cfg(not(debug_assertions))]
fn unset_vapor_directory() -> PathBuf {
    if let Some(home) = default_vapor_directory() {
        return home;
    }
    env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(constants::runtime::VAPOR_DIRECTORY_NAME)
}

/// The runtime directory of a debug build, when nothing sets one: the
/// `.vapor` of the checkout that built it. A debug build never ships, so
/// a test binary or a `cargo run` never writes under the runtime
/// directory of the real install. The path of the checkout is compiled
/// into debug builds only.
#[cfg(debug_assertions)]
fn unset_vapor_directory() -> PathBuf {
    let shared_crate = Path::new(env!("CARGO_MANIFEST_DIR"));
    shared_crate
        .parent()
        .and_then(Path::parent)
        .unwrap_or(shared_crate)
        .join(constants::runtime::VAPOR_DIRECTORY_NAME)
}

/// `~/.vapor`: the runtime directory of a real install when nothing
/// sets another one.
pub fn default_vapor_directory() -> Option<PathBuf> {
    home_directory().map(|home| home.join(constants::runtime::VAPOR_DIRECTORY_NAME))
}

/// Whether two spellings name the same directory: through symlinks when
/// they exist, and by their normalized spelling when one does not exist
/// yet. A directory that does not exist is an answer, never an error.
pub fn same_directory(left: &Path, right: &Path) -> bool {
    match (
        normalize_override_path(left.to_path_buf()),
        normalize_override_path(right.to_path_buf()),
    ) {
        (Some(left), Some(right)) => left == right,
        _ => left == right,
    }
}

/// Runs `body` while holding an exclusive advisory lock on a sidecar
/// (`<config_path>.lock`), serializing `vapor.json` read-modify-write
/// across every surface (CLI, daemon, app) and process. Without it two
/// writers can each read the same document and the last rename silently
/// drops the other's change. The lock releases when `body` returns.
pub fn with_config_lock<T, E>(
    config_path: &std::path::Path,
    body: impl FnOnce() -> Result<T, E>,
) -> Result<T, E>
where
    E: From<std::io::Error>,
{
    let lock_file = open_config_lock(config_path).map_err(E::from)?;
    // Blocking exclusive advisory lock (flock on Unix, LockFileEx on
    // Windows).
    lock_file.lock().map_err(E::from)?;
    let result = body();
    // A child that this process starts holds a copy of the open file
    // until its exec, so only an explicit unlock frees the lock at once.
    let _ = lock_file.unlock();
    result
}

/// [`with_config_lock`] for a thread that must not wait: `None` while
/// another writer holds the lock.
pub fn try_with_config_lock<T>(
    config_path: &std::path::Path,
    body: impl FnOnce() -> T,
) -> std::io::Result<Option<T>> {
    let lock_file = open_config_lock(config_path)?;
    match lock_file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(error)) => return Err(error),
    }
    let result = body();
    let _ = lock_file.unlock();
    Ok(Some(result))
}

fn open_config_lock(config_path: &std::path::Path) -> std::io::Result<fs::File> {
    let mut lock_path = config_path.as_os_str().to_owned();
    lock_path.push(".lock");
    let lock_path = PathBuf::from(lock_path);
    if let Some(parent) = lock_path.parent() {
        ensure_private_directory(parent)?;
    }
    fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
}

/// Reads the text of `vapor.json`. Every reader goes through here. An
/// editor's byte-order mark at the start is not a part of the document,
/// so it is dropped, and [`write_config_document`] never writes one.
pub fn read_config_text(path: &std::path::Path) -> std::io::Result<String> {
    let mut text = fs::read_to_string(path)?;
    if text.starts_with('\u{feff}') {
        text.drain(..'\u{feff}'.len_utf8());
    }
    Ok(text)
}

/// Writes a whole `vapor.json` document with [`write_private_document`].
/// Every writer (CLI, daemon, lifecycle store, device-id persistence)
/// goes through here so the file mode and the staging discipline cannot
/// drift. Callers hold [`with_config_lock`] around their
/// read-modify-write.
pub fn write_config_document(
    path: &std::path::Path,
    document: &serde_json::Value,
) -> std::io::Result<()> {
    write_private_document(path, document)
}

/// Writes a JSON document atomically with private permissions: 0700
/// parent, pretty JSON plus a trailing newline staged in a per-writer
/// temp file created 0600, synced to disk, then renamed into place.
/// Without the sync a power loss after the rename can leave an empty
/// file under the real name.
pub fn write_private_document(
    path: &std::path::Path,
    document: &serde_json::Value,
) -> std::io::Result<()> {
    let mut serialized = serde_json::to_string_pretty(document)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    serialized.push('\n');
    write_private_bytes(path, serialized.as_bytes())
}

/// [`write_private_document`] for a file of any kind.
pub fn write_private_bytes(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_private_directory(parent)?;
    }
    let temp = unique_temp_path(path);
    write_private_file(&temp, contents)?;
    fs::rename(&temp, path)?;
    sync_directory_of(path);
    Ok(())
}

/// Makes a rename or a removal in the directory of `path` durable. A
/// directory cannot be opened for a sync on every OS, so this is best
/// effort.
pub fn sync_directory_of(path: &std::path::Path) {
    if let Some(parent) = path.parent()
        && let Ok(directory) = fs::File::open(parent)
    {
        let _ = directory.sync_all();
    }
}

fn write_private_file(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(constants::runtime::PRIVATE_FILE_MODE);
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

/// A unique temp path next to `target` for an atomic write, so concurrent
/// writers never collide on one shared staging filename.
pub fn unique_temp_path(target: &std::path::Path) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(format!(
        "{}{}",
        constants::provider::TEMP_FILE_PREFIX,
        std::process::id()
    ));
    PathBuf::from(name)
}

pub fn logs_directory() -> PathBuf {
    vapor_directory().join(constants::runtime::LOGS_DIRECTORY_NAME)
}

/// Where the daemon binds its IPC socket and the CLI dials it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IpcSocketLocation {
    /// The path both sides use.
    pub path: PathBuf,
    /// Set when the canonical `<vapor_dir>/vapord.sock` exceeded the
    /// socket-address byte budget and the path was relocated. Holds the
    /// canonical path that was passed over, for logs and diagnostics.
    pub relocated_from: Option<PathBuf>,
}

/// Resolve the IPC socket location for the current `vapor_dir`.
///
/// Unix sockets carry a hard address-length cap (`sun_path`: 104 bytes
/// on macOS/BSD, 108 on Linux). The canonical location is
/// `<vapor_dir>/vapord.sock`, but with a deep `vapor_dir` binding it
/// fails outright, which would leave a running daemon with no IPC
/// endpoint and a `vapor status` that reports it as not running. When
/// the canonical path exceeds [`constants::ipc::MAX_SOCKET_PATH_BYTES`],
/// both sides deterministically relocate to
/// `<os-temp>/vapor-<fnv1a64(vapor_dir)>/vapord.sock`: same `vapor_dir`
/// → same socket path in every process, distinct `vapor_dir`s cannot
/// collide, and the daemon's one-socket-per-`vapor_dir` invariant is
/// preserved.
pub fn ipc_socket_location() -> IpcSocketLocation {
    ipc_socket_location_of(&vapor_directory())
}

/// Where the IPC socket of the runtime directory `vapor_dir` is: for a
/// process that stands in for the daemon of another directory than its
/// own.
pub fn ipc_socket_location_of(vapor_dir: &std::path::Path) -> IpcSocketLocation {
    resolve_ipc_socket_location(vapor_dir, &env::temp_dir())
}

fn resolve_ipc_socket_location(
    vapor_dir: &std::path::Path,
    temp_dir: &std::path::Path,
) -> IpcSocketLocation {
    let canonical = vapor_dir.join(constants::ipc::SOCKET_FILE_NAME);
    if canonical.as_os_str().len() <= constants::ipc::MAX_SOCKET_PATH_BYTES {
        return IpcSocketLocation {
            path: canonical,
            relocated_from: None,
        };
    }
    let hash = fnv1a64(vapor_dir.as_os_str().as_encoded_bytes());
    IpcSocketLocation {
        path: temp_dir
            .join(format!("vapor-{hash:016x}"))
            .join(constants::ipc::SOCKET_FILE_NAME),
        relocated_from: Some(canonical),
    }
}

/// What the names of the secrets of one runtime directory begin with.
///
/// The OS secret store is one per user. A second runtime directory (a
/// development daemon on `./.vapor`, a test sandbox) is a second install
/// with the same profile ids, so its secret names carry a scope: it never
/// reads, replaces, or deletes the sign-in of the first. The default
/// directory keeps plain names.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SecretPrefixes {
    /// The one of every process, which is the one that the service of an
    /// older version had. Empty for the directory in the home of the account.
    pub now: String,
    /// What other processes of `1.0.0-alpha.2` and older versions had for
    /// this directory. They took the path as it was spelled, and with a home
    /// folder behind a link a shell and the service spell it in two ways.
    /// None of them when there is no link, and never the plain names for a
    /// directory that is not the one of the account.
    pub before: Vec<String>,
}

/// The start of the name of a secret that carries a scope.
pub const SECRET_SCOPE_START: &str = "dir-";

/// The prefixes of this runtime directory. `account_home` is the home folder
/// of this account in the user database, which is `HOME` for a service.
pub fn secret_prefixes(account_home: Option<&Path>) -> SecretPrefixes {
    let directory = vapor_directory();
    let directory = std::path::absolute(&directory).unwrap_or(directory);
    secret_prefixes_of(
        &directory,
        default_vapor_directory().as_deref(),
        account_home,
    )
}

fn secret_prefixes_of(
    directory: &Path,
    default_directory: Option<&Path>,
    account_home: Option<&Path>,
) -> SecretPrefixes {
    let prefix = |directory: &Path, default_directory: Option<&Path>| {
        secrets_scope_for(directory, default_directory)
            .map(|scope| format!("{scope}."))
            .unwrap_or_default()
    };
    let canonical = paths::canonicalize_ahead(directory);
    let of_the_account =
        account_home.map(|home| home.join(constants::runtime::VAPOR_DIRECTORY_NAME));
    // `HOME` has no part in it: a service gets its own from the user database.
    let now = prefix(&canonical, of_the_account.as_deref().or(default_directory));
    // `None` when nothing says where the home of the account is.
    let is_the_one_of_the_account =
        of_the_account.map(|it| paths::canonicalize_ahead(&it) == canonical);
    // A process of an older version went by its `HOME`, and had one of the
    // first two: without and with `VAPOR_DIR`. The last one is what a shell
    // of the account's install had.
    let mut older = vec![
        prefix(directory, default_directory),
        prefix(&canonical, default_directory),
    ];
    if is_the_one_of_the_account == Some(true) {
        older.push(String::new());
    }
    let mut before = Vec::new();
    for prefix in older {
        // Plain names are the ones of the account's install. A sandbox with a
        // `HOME` of its own never reads or removes what that install stored,
        // also when an older version of it used these names.
        let belongs_to_another_install =
            prefix.is_empty() && is_the_one_of_the_account == Some(false);
        if prefix != now && !before.contains(&prefix) && !belongs_to_another_install {
            before.push(prefix);
        }
    }
    SecretPrefixes { now, before }
}

/// A short tag of this runtime directory, for a name that every install
/// on the device shares a space with. No path is in it.
pub fn install_tag() -> String {
    install_tag_of(&vapor_directory(), default_vapor_directory().as_deref())
}

/// The tag of `directory`, on a device with this default directory. A
/// service gets the directory in its canonical spelling and a shell in
/// the one of `HOME`, so both are compared in the canonical one.
pub fn install_tag_of(directory: &Path, default_directory: Option<&Path>) -> String {
    let default_directory = default_directory.map(paths::canonicalize_ahead);
    secrets_scope_for(
        &paths::canonicalize_ahead(directory),
        default_directory.as_deref(),
    )
    .unwrap_or_else(|| "default".to_string())
}

fn secrets_scope_for(
    directory: &std::path::Path,
    default_directory: Option<&std::path::Path>,
) -> Option<String> {
    if default_directory == Some(directory) {
        return None;
    }
    let hash = fnv1a64(directory.as_os_str().as_encoded_bytes());
    Some(format!("{SECRET_SCOPE_START}{hash:016x}"))
}

/// The folder of this install in the trash folder of a volume, from
/// the device id of `vapor.json`: 16 hex digits. Each install has its
/// own device id, also two devices with one user name and one disk
/// that moves between them. A hash, so a value set by hand is never a
/// path. `None` for an empty id: an install with no device id has
/// discarded nothing on a volume.
pub fn volume_trash_scope(device_id: &str) -> Option<String> {
    let device_id = device_id.trim();
    if device_id.is_empty() {
        return None;
    }
    Some(format!("{:016x}", fnv1a64(device_id.as_bytes())))
}

/// FNV-1a 64-bit. Implemented here (six lines) instead of relying on
/// `DefaultHasher` because the CLI and daemon are separate binaries that
/// may be built by different compiler versions during upgrade skew, and
/// `DefaultHasher`'s algorithm is explicitly not guaranteed stable. The
/// socket rendezvous only works if every build hashes identically.
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub fn state_directory() -> PathBuf {
    vapor_directory().join(constants::runtime::STATE_DIRECTORY_NAME)
}

pub fn sqlite_database_path() -> PathBuf {
    state_directory().join(constants::runtime::SQLITE_DATABASE_FILE_NAME)
}

/// Durable state DB for a profile. The database of the first profile
/// (`DEFAULT_PROFILE_ID`) sits in `state/` itself; every other profile
/// gets an isolated database under `state/profiles/<id>/`.
pub fn profile_database_path(profile_id: &str) -> PathBuf {
    profile_database_path_in(&state_directory(), profile_id)
}

/// [`profile_database_path`] under a given state directory.
pub fn profile_database_path_in(state_directory: &std::path::Path, profile_id: &str) -> PathBuf {
    let directory = if profile_id == crate::constants::profile::DEFAULT_PROFILE_ID {
        state_directory.to_path_buf()
    } else {
        state_directory
            .join(constants::runtime::PROFILES_DIRECTORY_NAME)
            .join(profile_id)
    };
    directory.join(crate::constants::runtime::SQLITE_DATABASE_FILE_NAME)
}

/// The managed trash root, `vapor_dir/trash`.
pub fn trash_directory() -> PathBuf {
    vapor_directory().join(constants::runtime::TRASH_DIRECTORY_NAME)
}

/// One profile's managed trash, `vapor_dir/trash/<profile id>`.
pub fn profile_trash_directory(profile_id: &str) -> PathBuf {
    trash_directory().join(profile_id)
}

/// Durable daemon-lifecycle side-file (crash-loop bookkeeping +
/// supervision expectations). Lives under `vapor_dir/state/` per the
/// runtime data directory policy (AGENTS.md §8.5).
pub fn lifecycle_state_path() -> PathBuf {
    state_directory().join(constants::runtime::LIFECYCLE_STATE_FILE_NAME)
}

/// The lock of a change of the jobs of this install.
pub fn jobs_lock_path() -> PathBuf {
    state_directory().join(constants::runtime::JOBS_LOCK_FILE_NAME)
}

/// Cross-platform home directory resolution.
///
/// Unix honors `HOME`. Windows honors `USERPROFILE` (preferred) and falls
/// back to `HOME` when set (e.g., MSYS2 / Git Bash sessions). The `vapor_dir`
/// runtime override (`VAPOR_DIR` env var) takes precedence and is handled
/// separately in [`vapor_directory`].
pub fn home_directory() -> Option<PathBuf> {
    let home = env::var_os("HOME");
    let user_profile = env::var_os("USERPROFILE");
    resolve_home_directory_from(home.as_deref(), user_profile.as_deref())
}

fn resolve_home_directory_from(
    home: Option<&std::ffi::OsStr>,
    user_profile: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    // Windows prefers `USERPROFILE` because git-bash / MSYS2 expose `HOME`
    // pointing at a POSIX-style mount that may not match real Windows ACLs.
    if cfg!(windows)
        && let Some(profile) = user_profile
        && !profile.is_empty()
    {
        return Some(PathBuf::from(profile));
    }

    if let Some(home) = home
        && !home.is_empty()
    {
        return Some(PathBuf::from(home));
    }

    if let Some(profile) = user_profile
        && !profile.is_empty()
    {
        return Some(PathBuf::from(profile));
    }

    None
}

#[cfg(unix)]
pub fn ensure_private_directory(path: &std::path::Path) -> std::io::Result<()> {
    fs::DirBuilder::new()
        .mode(constants::runtime::PRIVATE_DIRECTORY_MODE)
        .recursive(true)
        .create(path)?;
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(constants::runtime::PRIVATE_DIRECTORY_MODE),
    )
}

#[cfg(not(unix))]
pub fn ensure_private_directory(path: &std::path::Path) -> std::io::Result<()> {
    // Windows lacks POSIX `0o700` semantics. Inherited NTFS DACLs already
    // restrict the per-user vapor directory to the current user; the engine
    // does not run elevated, so a child process from the same user is
    // intended access. A future hardening pass can tighten the DACL via
    // `windows-acl` (tracked under `core/platform`).
    fs::create_dir_all(path)
}

/// Makes `path` when it is not there, and limits it to this user.
///
/// A file that is there is never opened. A process that closes one
/// descriptor of a file loses every POSIX lock that it holds on the
/// file, also the locks of another open connection to a SQLite
/// database. A program that looks at the database then takes itself for
/// the last user and removes the write-ahead log, and the connection
/// goes on writing to a file that no one can read.
#[cfg(unix)]
pub fn ensure_private_file(path: &std::path::Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_private_directory(parent)?;
    }
    if !path.is_file() {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(constants::runtime::PRIVATE_FILE_MODE)
            .open(path)?;
    }
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(constants::runtime::PRIVATE_FILE_MODE),
    )
}

#[cfg(not(unix))]
pub fn ensure_private_file(path: &std::path::Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_private_directory(parent)?;
    }
    // Inherited DACLs on Windows scope the file to the current user. See the
    // note on `ensure_private_directory` above for the per-OS hardening plan.
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map(|_| ())
}

fn normalize_override_path(path: PathBuf) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }

    let path = expand_tilde(path)?;

    let candidate = if path.is_absolute() {
        path
    } else {
        env::current_dir().ok()?.join(path)
    };

    // Resolve through the filesystem so equivalent spellings of the
    // same directory (symlinked vs real, `..` crossing a symlink)
    // converge on one canonical path. This is not cosmetic: the IPC
    // socket relocation hashes the vapor_dir spelling, so a daemon
    // launched with one spelling (say, a launchd plist) and a CLI with
    // another would compute different socket paths and never find each
    // other.
    if let Ok(canonical) = paths::canonicalize(&candidate) {
        return Some(canonical);
    }

    // The directory does not (fully) exist yet: normalize lexically,
    // then canonicalize the deepest existing ancestor so the directory,
    // once created, still lands under the canonical spelling. A `..`
    // crossing a symlinked component inside the not-yet-existing tail
    // resolves lexically here: the one case where a consistent
    // VAPOR_DIR spelling across surfaces still matters.
    let lexical = normalize_absolute_path(candidate)?;
    Some(canonicalize_deepest_existing_ancestor(lexical))
}

/// Canonicalizes the deepest existing ancestor of `path` (which must
/// already be lexically normalized, no `.` / `..` components) and
/// re-appends the missing tail. Falls back to the input when nothing
/// on the path can be canonicalized.
fn canonicalize_deepest_existing_ancestor(path: PathBuf) -> PathBuf {
    let mut missing_tail: Vec<std::ffi::OsString> = Vec::new();
    let mut ancestor = path.as_path();
    loop {
        if let Ok(canonical) = paths::canonicalize(ancestor) {
            let mut resolved = canonical;
            for name in missing_tail.iter().rev() {
                resolved.push(name);
            }
            return resolved;
        }
        match (ancestor.parent(), ancestor.file_name()) {
            (Some(parent), Some(name)) => {
                missing_tail.push(name.to_os_string());
                ancestor = parent;
            }
            _ => return path,
        }
    }
}

/// Expands a leading `~` / `~/…` against the home directory so
/// `VAPOR_DIR=~/vapor-dir` behaves identically on every surface (the
/// Swift app expands tildes too). Without this, launchd-style contexts
/// that don't go through a shell would resolve `~/x` to a literal `./~/x`
/// directory. Returns `None` when a tilde is present but no home
/// directory can be resolved.
fn expand_tilde(path: PathBuf) -> Option<PathBuf> {
    let Some(text) = path.to_str() else {
        return Some(path);
    };

    if text == "~" {
        return home_directory();
    }

    if let Some(suffix) = text.strip_prefix("~/") {
        return Some(home_directory()?.join(suffix));
    }

    Some(path)
}

fn normalize_absolute_path(path: PathBuf) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }

    // On Windows we keep the drive-letter / UNC prefix so absolute paths like
    // `C:\Users\alex\.vapor` survive normalization. `Component::Prefix` is
    // never produced on Unix, so the cross-platform branches are mutually
    // exclusive at runtime.
    let mut normalized = PathBuf::new();
    let mut has_root = false;
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => {
                normalized.push(prefix.as_os_str());
            }
            std::path::Component::RootDir => {
                normalized.push(component.as_os_str());
                has_root = true;
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    return None;
                }
            }
            std::path::Component::Normal(part) => normalized.push(part),
        }
    }

    if !has_root && !cfg!(windows) {
        // On Unix the loop above must have observed a `RootDir` for an
        // absolute path; this is a defensive guard if `is_absolute()` ever
        // accepts something that does not start with `/`.
        return None;
    }

    Some(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The folder of an install on a volume stays the same from one
    /// version to the next: FNV-1a of the trimmed device id.
    #[test]
    fn the_scope_of_a_volume_trash_is_a_fixed_hash_of_the_device_id() {
        assert_eq!(volume_trash_scope("a").as_deref(), Some("af63dc4c8601ec8c"));
        assert_eq!(
            volume_trash_scope(" mac-studio-k3x9 \n").as_deref(),
            Some("65834ef5ed3534b1")
        );
        assert_eq!(volume_trash_scope("  "), None);
    }

    /// The state of the first profile sits in `state/` itself. An entry
    /// with the id that an earlier version gave to it, `default`, is a
    /// profile like any other: it never opens the state of `main`.
    #[test]
    fn only_the_first_profile_keeps_its_state_in_the_state_directory_itself() {
        let state = Path::new("/v/state");
        assert_eq!(
            profile_database_path_in(state, constants::profile::DEFAULT_PROFILE_ID),
            state.join("vapor.sqlite")
        );
        assert_eq!(
            profile_database_path_in(state, "default"),
            state.join("profiles").join("default").join("vapor.sqlite")
        );
    }

    #[test]
    fn the_default_runtime_directory_has_no_secret_scope_and_every_other_one_has_its_own() {
        let home = std::path::Path::new("/home/sam");
        let default = home.join(".vapor");
        assert_eq!(secrets_scope_for(&default, Some(&default)), None);

        let checkout = secrets_scope_for(
            std::path::Path::new("/home/sam/code/vapor/.vapor"),
            Some(&default),
        )
        .expect("a development directory is scoped");
        let sandbox = secrets_scope_for(std::path::Path::new("/tmp/sandbox/home"), Some(&default))
            .expect("a sandbox is scoped");
        assert_ne!(checkout, sandbox);
        assert!(
            checkout.starts_with("dir-") && checkout.len() == "dir-".len() + 16,
            "{checkout}"
        );
        // The same directory gives the same scope in every process.
        assert_eq!(
            secrets_scope_for(std::path::Path::new("/tmp/sandbox/home"), Some(&default)),
            Some(sandbox)
        );
        // With no home directory to compare with, every directory is scoped.
        assert!(secrets_scope_for(&default, None).is_some());
    }

    use tempfile::TempDir;

    /// The home folder can be a link, and the daemon gets the directory
    /// with the links followed.
    #[cfg(unix)]
    #[test]
    fn every_spelling_of_a_runtime_directory_has_one_tag() {
        let temp = TempDir::new().expect("temp dir");
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".vapor")).expect("home");
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&home, &link).expect("link");
        let (canonical, linked) = (
            paths::canonicalize(&home.join(".vapor")).expect("canonical"),
            link.join(".vapor"),
        );
        for directory in [&canonical, &linked] {
            for default in [&canonical, &linked] {
                assert_eq!(install_tag_of(directory, Some(default)), "default");
            }
        }
        // A directory that is not there yet has the tag that it will have.
        let later = [home.join("other"), link.join("other")]
            .map(|directory| install_tag_of(&directory, Some(&linked)));
        assert_eq!(later[0], later[1]);
        assert_ne!(later[0], "default");
    }

    /// A stored sign-in is found by its name only, so the scope of a path is
    /// the one that `1.0.0-alpha.2` gave it.
    #[test]
    fn the_scope_of_a_path_never_changes() {
        for (path, scope) in [
            ("/Users/sam/.vapor", "dir-5f988e19b073925b"),
            ("/Volumes/Home/sam/.vapor", "dir-25e9f7f14cc21e2a"),
        ] {
            assert_eq!(
                secrets_scope_for(Path::new(path), None).as_deref(),
                Some(scope)
            );
        }
    }

    /// With a home folder behind a link, the service of an older version has
    /// the path with the link followed, and a shell the other one. Every
    /// process reads the sign-in of the service first, because the daemon
    /// used that one.
    #[cfg(unix)]
    #[test]
    fn every_spelling_of_a_runtime_directory_gives_its_secrets_one_name() {
        let temp = TempDir::new().expect("temp dir");
        let real = paths::canonicalize(temp.path())
            .expect("canonical")
            .join("home");
        std::fs::create_dir_all(real.join(".vapor")).expect("home");
        std::fs::create_dir_all(real.join("dev")).expect("another directory");
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("link");
        let of = |directory: &Path, home: &Path, account_home: &Path| {
            secret_prefixes_of(directory, Some(&home.join(".vapor")), Some(account_home))
        };
        let scope = |path: &Path| format!("{}.", secrets_scope_for(path, None).expect("a scope"));
        let prefixes = |now: &str, before: &[&str]| SecretPrefixes {
            now: now.to_string(),
            before: before.iter().map(ToString::to_string).collect(),
        };
        let of_the_service = scope(&real.join(".vapor"));

        // The account's home is the link: the service had the scope of the
        // real path, and a shell plain names.
        for (who, directory, home) in [
            ("the service", real.join(".vapor"), &link),
            ("a shell", link.join(".vapor"), &link),
            ("a shell with the other HOME", real.join(".vapor"), &real),
        ] {
            assert_eq!(
                of(&directory, home, &link),
                prefixes(&of_the_service, &[""]),
                "{who}"
            );
        }
        // The account's home is the real path: the service had plain names. A
        // shell with the link in `HOME` had a scope when it set `VAPOR_DIR`.
        assert_eq!(of(&real.join(".vapor"), &real, &real), prefixes("", &[]));
        assert_eq!(
            of(&link.join(".vapor"), &link, &real),
            prefixes("", &[&of_the_service])
        );
        assert_eq!(
            of(&real.join(".vapor"), &link, &real),
            prefixes("", &[&of_the_service])
        );

        // Another directory has one scope in every spelling.
        let dev = scope(&real.join("dev"));
        assert_eq!(of(&real.join("dev"), &link, &link), prefixes(&dev, &[]));
        let of_a_shell = scope(&link.join("dev"));
        assert_eq!(
            of(&link.join("dev"), &link, &link),
            prefixes(&dev, &[&of_a_shell])
        );

        // Whatever `HOME` says, the runtime directory of the account has the
        // name that its service has.
        let elsewhere = temp.path().join("elsewhere");
        let plain = of(&real.join(".vapor"), &elsewhere, &real);
        assert_eq!(plain, prefixes("", &[&of_the_service]));
        // A sandbox with a home of its own has a scope, and never the plain
        // names of the account's install.
        let account = temp.path().join("account");
        for (directory, home) in [
            (real.join(".vapor"), &link),
            (link.join(".vapor"), &link),
            (real.join(".vapor"), &real),
        ] {
            let sandbox = of(&directory, home, &account);
            assert_eq!(sandbox, prefixes(&of_the_service, &[]));
        }
        // With no word about the home of the account, `HOME` decides.
        let unknown = |home: &Path| {
            let directory = home.join(".vapor");
            secret_prefixes_of(&directory, Some(&directory), None)
        };
        assert_eq!(unknown(&real), prefixes("", &[]));
        assert_eq!(unknown(&link), prefixes(&of_the_service, &[""]));
    }

    #[test]
    fn each_device_id_has_a_volume_trash_scope_that_is_never_a_path() {
        let mac = volume_trash_scope("sams-macbook-pro-k3x9").expect("a scope");
        let other = volume_trash_scope("sams-macbook-pro-q7m2").expect("a scope");
        assert_ne!(mac, other, "two devices of one user");
        assert_eq!(
            volume_trash_scope(" sams-macbook-pro-k3x9 "),
            Some(mac.clone())
        );
        for set_by_hand in ["../..", "a/b", "a\\b", "..", "/"] {
            let scope = volume_trash_scope(set_by_hand).expect("a scope");
            assert!(
                scope.len() == 16 && scope.chars().all(|c| c.is_ascii_hexdigit()),
                "{set_by_hand} gives {scope}"
            );
        }
        assert_eq!(volume_trash_scope(""), None);
        assert_eq!(volume_trash_scope("  "), None);
    }

    #[test]
    fn config_lock_serializes_concurrent_read_modify_write() {
        // Each thread runs read-count → increment → write under the lock. If
        // the lock did not actually serialize the cycle, interleaved readers
        // would share a base value and the last writer would clobber the
        // others, leaving a final count below the thread count.
        let dir = TempDir::new().expect("tempdir");
        let path = std::sync::Arc::new(dir.path().join("vapor.json"));
        fs::write(path.as_path(), b"{\"count\":0}\n").expect("seed");

        const THREADS: u64 = 12;
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || {
                    with_config_lock::<(), std::io::Error>(&path, || {
                        let text = fs::read_to_string(path.as_path())?;
                        let mut doc: serde_json::Value = serde_json::from_str(&text).unwrap();
                        let current = doc["count"].as_u64().unwrap();
                        doc["count"] = serde_json::json!(current + 1);
                        let tmp = unique_temp_path(&path);
                        fs::write(&tmp, format!("{doc}\n").as_bytes())?;
                        fs::rename(&tmp, path.as_path())?;
                        Ok(())
                    })
                    .expect("locked write");
                })
            })
            .collect();
        for handle in handles {
            handle.join().expect("thread joins");
        }

        let final_text = fs::read_to_string(path.as_path()).expect("read back");
        let doc: serde_json::Value = serde_json::from_str(&final_text).expect("parse");
        assert_eq!(doc["count"].as_u64(), Some(THREADS));
    }

    #[test]
    fn unique_temp_path_sits_next_to_the_target() {
        let target = PathBuf::from("/tmp/vapor/vapor.json");
        let temp = unique_temp_path(&target);
        assert_eq!(temp.parent(), target.parent());
        assert!(
            temp.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("vapor.json.vapor-tmp-"),
            "temp name was {temp:?}"
        );
    }

    #[test]
    fn tilde_override_expands_against_home_directory() {
        // `expand_tilde` reads the real HOME/USERPROFILE; assert only the
        // structural property (prefix replaced) so the test is hermetic.
        let Some(home) = home_directory() else {
            return;
        };
        let expanded =
            normalize_override_path(PathBuf::from("~/vapor-tilde-test")).expect("expanded");
        assert_eq!(expanded, home.join("vapor-tilde-test"));

        let bare = normalize_override_path(PathBuf::from("~")).expect("expanded bare tilde");
        assert_eq!(bare, home);
    }

    #[test]
    fn relative_vapor_dir_override_is_normalized_against_current_directory() {
        let current_directory = env::current_dir().expect("current dir");
        let normalized = normalize_override_path(PathBuf::from("./nested/../.vapor-test"))
            .expect("normalized override");

        assert_eq!(normalized, current_directory.join(".vapor-test"));
    }

    #[test]
    fn absolute_override_with_parent_traversal_is_normalized() {
        // Use an OS-appropriate absolute path so the test runs the same on
        // every supported runner (no Unix-only `/` prefix).
        let mut absolute = env::current_dir().expect("current dir");
        absolute.push("a");
        absolute.push("..");
        absolute.push("b");

        let normalized = normalize_absolute_path(absolute).expect("normalized");
        assert_eq!(
            normalized,
            env::current_dir().expect("current dir").join("b")
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_and_real_spellings_of_the_vapor_dir_converge() {
        use std::os::unix::fs::symlink;
        let temp = TempDir::new().expect("tempdir");
        let base = paths::canonicalize(temp.path()).expect("canonical temp");
        let real = base.join("real-vapor-dir");
        fs::create_dir_all(&real).expect("real dir");
        symlink(&real, base.join("vapor-link")).expect("symlink");

        // Both spellings must resolve to the same path, else the daemon
        // and CLI would hash different socket relocations.
        let via_link = normalize_override_path(base.join("vapor-link")).expect("via link");
        let via_real = normalize_override_path(real.clone()).expect("via real");
        assert_eq!(via_link, via_real);

        // A not-yet-existing directory under a symlinked ancestor also
        // lands under the canonical spelling.
        let nested = normalize_override_path(base.join("vapor-link/nested/.vapor"))
            .expect("nested under link");
        assert_eq!(nested, real.join("nested/.vapor"));
    }

    #[cfg(unix)]
    #[test]
    fn two_spellings_of_one_directory_are_the_same_directory() {
        use std::os::unix::fs::symlink;
        let temp = TempDir::new().expect("tempdir");
        let base = paths::canonicalize(temp.path()).expect("canonical temp");
        let real = base.join("real");
        fs::create_dir_all(&real).expect("real dir");
        symlink(&real, base.join("link")).expect("symlink");

        assert!(same_directory(&base.join("link"), &real));
        assert!(same_directory(&base.join("link/."), &base.join("real/")));
        // A directory that does not exist yet compares by its spelling,
        // through the part of the path that exists.
        assert!(same_directory(
            &base.join("link/missing"),
            &real.join("missing")
        ));
        assert!(same_directory(
            &base.join("a/../missing"),
            &base.join("missing")
        ));
        assert!(!same_directory(&real, &base.join("missing")));
        assert!(!same_directory(&base.join("one"), &base.join("two")));
    }

    #[cfg(unix)]
    #[test]
    fn private_directory_and_file_helpers_apply_restrictive_permissions() {
        let temp_dir = TempDir::new().expect("temp dir");
        let directory = temp_dir.path().join("runtime/state");
        let file = directory.join("vapor.sqlite");

        ensure_private_directory(&directory).expect("ensure private directory");
        ensure_private_file(&file).expect("ensure private file");

        let directory_mode = fs::metadata(&directory)
            .expect("directory metadata")
            .permissions()
            .mode()
            & 0o777;
        let file_mode = fs::metadata(&file)
            .expect("file metadata")
            .permissions()
            .mode()
            & 0o777;

        assert_eq!(directory_mode, constants::runtime::PRIVATE_DIRECTORY_MODE);
        assert_eq!(file_mode, constants::runtime::PRIVATE_FILE_MODE);
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_file_makes_a_file_that_is_there_private_and_never_opens_it() {
        let temp_dir = TempDir::new().expect("temp dir");
        let file = temp_dir.path().join("vapor.sqlite");
        fs::write(&file, b"kept").expect("file");
        // Wider than private first. Then no permission at all, which
        // refuses an open and lets a change of the mode through.
        for before in [0o666, 0o000] {
            fs::set_permissions(&file, fs::Permissions::from_mode(before)).expect("mode");

            ensure_private_file(&file).expect("the file is not opened");

            let mode = fs::metadata(&file).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, constants::runtime::PRIVATE_FILE_MODE, "{before:o}");
            assert_eq!(fs::read(&file).expect("read"), b"kept");
        }
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_directory_tightens_intermediate_components_on_create() {
        let temp_dir = TempDir::new().expect("temp dir");
        let intermediate = temp_dir.path().join("vapor-root");
        let target = intermediate.join("state");

        ensure_private_directory(&target).expect("ensure private directory with intermediates");

        let intermediate_mode = fs::metadata(&intermediate)
            .expect("intermediate directory metadata")
            .permissions()
            .mode()
            & 0o777;
        let target_mode = fs::metadata(&target)
            .expect("target directory metadata")
            .permissions()
            .mode()
            & 0o777;

        assert_eq!(
            intermediate_mode,
            constants::runtime::PRIVATE_DIRECTORY_MODE
        );
        assert_eq!(target_mode, constants::runtime::PRIVATE_DIRECTORY_MODE);
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_file_creates_with_restrictive_mode_atomically() {
        let temp_dir = TempDir::new().expect("temp dir");
        let file = temp_dir.path().join("vapor-state/new-file.log");

        ensure_private_file(&file).expect("ensure private file from fresh creation");

        let file_mode = fs::metadata(&file)
            .expect("file metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, constants::runtime::PRIVATE_FILE_MODE);
    }

    #[cfg(not(unix))]
    #[test]
    fn ensure_private_directory_creates_directories_without_unix_mode_assertions() {
        let temp_dir = TempDir::new().expect("temp dir");
        let target = temp_dir.path().join("runtime/state");

        ensure_private_directory(&target).expect("ensure private directory on non-unix");
        assert!(target.is_dir());
    }

    #[cfg(not(unix))]
    #[test]
    fn ensure_private_file_creates_file_without_unix_mode_assertions() {
        let temp_dir = TempDir::new().expect("temp dir");
        let file = temp_dir.path().join("vapor-state/new-file.log");

        ensure_private_file(&file).expect("ensure private file on non-unix");
        assert!(file.is_file());
    }

    #[test]
    fn ipc_socket_stays_canonical_when_within_the_address_budget() {
        let vapor_dir = PathBuf::from("/Users/alex/.vapor");
        let location = resolve_ipc_socket_location(&vapor_dir, &PathBuf::from("/tmp"));
        assert_eq!(location.path, vapor_dir.join("vapord.sock"));
        assert_eq!(location.relocated_from, None);
    }

    #[test]
    fn ipc_socket_relocation_triggers_exactly_past_the_budget() {
        // Build a vapor_dir whose canonical socket path is exactly at
        // the budget, then one byte past it.
        let file_len = constants::ipc::SOCKET_FILE_NAME.len() + 1; // "/vapord.sock"
        let at_budget = PathBuf::from(format!(
            "/{}",
            "d".repeat(constants::ipc::MAX_SOCKET_PATH_BYTES - file_len - 1)
        ));
        let over_budget = PathBuf::from(format!(
            "/{}",
            "d".repeat(constants::ipc::MAX_SOCKET_PATH_BYTES - file_len)
        ));
        let temp = PathBuf::from("/tmp");

        let at = resolve_ipc_socket_location(&at_budget, &temp);
        assert_eq!(at.relocated_from, None, "at-budget path must not relocate");

        let over = resolve_ipc_socket_location(&over_budget, &temp);
        assert_eq!(
            over.relocated_from,
            Some(over_budget.join("vapord.sock")),
            "over-budget path must relocate and report the canonical path"
        );
        assert!(
            over.path.as_os_str().len() <= constants::ipc::MAX_SOCKET_PATH_BYTES,
            "relocated path must itself fit the budget: {}",
            over.path.display()
        );
        assert!(over.path.starts_with(&temp));
        assert!(over.path.ends_with("vapord.sock"));
    }

    #[test]
    fn ipc_socket_relocation_is_deterministic_and_collision_free() {
        let temp = PathBuf::from("/tmp");
        let deep_a = PathBuf::from(format!("/{}/a", "d".repeat(120)));
        let deep_b = PathBuf::from(format!("/{}/b", "d".repeat(120)));

        let first = resolve_ipc_socket_location(&deep_a, &temp);
        let second = resolve_ipc_socket_location(&deep_a, &temp);
        assert_eq!(
            first.path, second.path,
            "same vapor_dir must resolve to the same socket in every process"
        );

        let other = resolve_ipc_socket_location(&deep_b, &temp);
        assert_ne!(
            first.path, other.path,
            "distinct vapor_dirs must not share a socket"
        );
    }

    #[test]
    fn home_resolution_returns_home_on_unix_when_only_home_is_set() {
        let resolved = resolve_home_directory_from(Some(std::ffi::OsStr::new("/home/alex")), None);
        assert_eq!(resolved, Some(PathBuf::from("/home/alex")));
    }

    #[test]
    fn home_resolution_returns_none_when_neither_env_var_is_set() {
        assert!(resolve_home_directory_from(None, None).is_none());
    }

    #[test]
    fn home_resolution_skips_empty_values() {
        let resolved = resolve_home_directory_from(
            Some(std::ffi::OsStr::new("")),
            Some(std::ffi::OsStr::new("")),
        );
        assert!(resolved.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn home_resolution_prefers_user_profile_on_windows() {
        let resolved = resolve_home_directory_from(
            Some(std::ffi::OsStr::new("/c/Users/alex")),
            Some(std::ffi::OsStr::new("C:\\Users\\alex")),
        );
        assert_eq!(resolved, Some(PathBuf::from("C:\\Users\\alex")));
    }

    #[cfg(windows)]
    #[test]
    fn home_resolution_falls_back_to_user_profile_when_home_is_empty_on_windows() {
        let resolved =
            resolve_home_directory_from(None, Some(std::ffi::OsStr::new("C:\\Users\\alex")));
        assert_eq!(resolved, Some(PathBuf::from("C:\\Users\\alex")));
    }
}
