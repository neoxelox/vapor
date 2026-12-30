//! The removal of a profile, which a stop can interrupt at any moment.
//!
//! `vapor profiles remove` writes an order at
//! `state/removals/<profile id>.json`, then takes the profile out of
//! `vapor.json`. The second write is the commit, and one lock of the
//! configuration covers both. From then on the order stands until
//! [`carry_out`] deleted everything that Vapor keeps about the profile:
//! its sync state and its sign-in. The daemon carries an order out once
//! nothing of it uses the profile any more; with no daemon the command
//! does. The order goes last and each step can run again, so a removal
//! that a stop cut short ends at the next start. No step touches a file
//! of the user or a trash, but for the old files that a stop left under a
//! temporary name ([`crate::files_aside`]).
//!
//! An order says whether it reached its commit. One that did stands,
//! also when its id comes back to `vapor.json`: that is another profile,
//! which starts with nothing of the old one and waits until the removal
//! is over. One that did not, and whose profile is in `vapor.json`,
//! orders nothing, and the daemon deletes it.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use vapor_platform::{SecretStore, SecretStoreError};
use vapor_shared::config::{VaporConfig, VaporConfigLoadResult};
use vapor_shared::constants;

use crate::config_reload::{FileStamp, file_stamp};
use crate::left_cloud_folders::{every_disk_folder, look_into, still_open};
use crate::logging;
use crate::profiles::{is_valid_profile_id, resolve_profiles};
use crate::root_identity::read_stored;

/// What an order says. Its file name is the id of the profile; the rest
/// helps to carry it out.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RemovalOrder {
    #[serde(skip)]
    pub profile_id: String,
    /// `None` when `vapor.json` did not name the profile any more: it
    /// can have had any provider, and a sign-in with it.
    pub provider: Option<String>,
    /// The name and the folders that the profile had. `vapor.json` does
    /// not name them any more, so whoever reports about the removal
    /// reads them here. `None` for one that was not known.
    pub name: Option<String>,
    pub local_root: Option<String>,
    pub cloud_root: Option<String>,
    /// Whether the profile is known to have left `vapor.json` for this
    /// removal. A stop right after the commit leaves it false; who takes
    /// the order up then sets it.
    pub committed: bool,
    /// Why the last try did not end the removal.
    pub waits_for: Option<WaitsFor>,
}

impl RemovalOrder {
    /// Whether the removal goes on, for what `vapor.json` says now.
    /// `None` when only the file can tell, and it does not.
    pub fn stands(&self, load: &VaporConfigLoadResult) -> Option<bool> {
        if self.committed {
            return Some(true);
        }
        can_name_profiles(load).then(|| !is_in_the_configuration(&load.config, &self.profile_id))
    }
}

/// What keeps a removal open: one of the `REMOVAL_WAITS_FOR_*` codes of
/// [`constants::profile`], and the reason in words.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WaitsFor {
    pub code: String,
    pub message: String,
}

impl WaitsFor {
    fn new(code: &str, message: String) -> Self {
        Self {
            code: code.to_string(),
            message,
        }
    }

    /// The daemon did not say yet that a try failed: it waits for the
    /// last work of the profile, or is at it now.
    pub fn work() -> Self {
        Self::new(
            constants::profile::REMOVAL_WAITS_FOR_WORK,
            "the last work of the profile is not over".to_string(),
        )
    }

    /// A try of `profile_id` that takes longer than its caller waits: the
    /// step that it is at.
    pub fn longer(state_directory: &Path, profile_id: &str) -> Self {
        let database =
            vapor_shared::runtime_paths::profile_database_path_in(state_directory, profile_id);
        if database.exists() {
            Self::state(&"the disk does not answer")
        } else {
            Self::sign_in(&"the secret store does not answer")
        }
    }

    pub fn state(error: &dyn std::fmt::Display) -> Self {
        Self::new(
            constants::profile::REMOVAL_WAITS_FOR_STATE,
            format!("Vapor cannot delete the sync state of the profile: {error}"),
        )
    }

    fn sign_in(error: &dyn std::fmt::Display) -> Self {
        Self::new(
            constants::profile::REMOVAL_WAITS_FOR_SIGN_IN,
            format!("the sign-in of the profile cannot be deleted: {error}"),
        )
    }
}

/// How a removal gets the store that holds the sign-ins.
pub type OpenSecrets = dyn Fn() -> Result<Arc<dyn SecretStore>, SecretStoreError> + Send + Sync;

fn order_path(state_directory: &Path, profile_id: &str) -> PathBuf {
    state_directory
        .join(constants::runtime::REMOVALS_DIRECTORY_NAME)
        .join(format!("{profile_id}.json"))
}

/// Writes `order`. The caller holds the lock of `vapor.json` until the
/// profile left the file too.
pub fn write_order(state_directory: &Path, order: &RemovalOrder) -> io::Result<()> {
    vapor_shared::runtime_paths::write_private_document(
        &order_path(state_directory, &order.profile_id),
        &serde_json::to_value(order)?,
    )
}

/// Deletes the order for `profile_id`, when there is one.
pub fn delete_order(state_directory: &Path, profile_id: &str) -> io::Result<()> {
    let path = order_path(state_directory, profile_id);
    match std::fs::remove_file(&path) {
        Ok(()) => {
            vapor_shared::runtime_paths::sync_directory_of(&path);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// The order for `profile_id`, whether or not its profile left
/// `vapor.json`. One whose text cannot be read still stands: its name
/// says which profile goes.
pub fn read_order(state_directory: &Path, profile_id: &str) -> Option<RemovalOrder> {
    let path = order_path(state_directory, profile_id);
    if !is_valid_profile_id(profile_id) || !path.is_file() {
        return None;
    }
    let order = std::fs::read(&path)
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default();
    Some(RemovalOrder {
        profile_id: profile_id.to_string(),
        ..order
    })
}

/// Every order, by profile id, with the stamp of its file. The stamp
/// changes when the removal is asked for again.
pub(crate) fn orders(state_directory: &Path) -> Vec<(RemovalOrder, FileStamp)> {
    let directory = state_directory.join(constants::runtime::REMOVALS_DIRECTORY_NAME);
    let mut orders: Vec<_> = std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let stamp = file_stamp(&entry.path());
            let name = entry.file_name();
            let order = read_order(state_directory, name.to_str()?.strip_suffix(".json")?)?;
            Some((order, stamp))
        })
        .collect();
    orders.sort_by(|(one, _), (other, _)| one.profile_id.cmp(&other.profile_id));
    orders
}

/// Whether `load` says which profiles there are. A file that cannot be
/// read does not, an empty one lost what it held, and one that is not
/// there can be between two steps of an editor: with such a file, a
/// profile that is not in it is not a profile that left.
fn can_name_profiles(load: &VaporConfigLoadResult) -> bool {
    !load.empty && !load.missing && crate::profiles::unusable_configuration(load).is_empty()
}

/// Whether `config` has a profile or an entry with the id `profile_id`.
/// An entry whose id no profile can have counts too.
pub fn is_in_the_configuration(config: &VaporConfig, profile_id: &str) -> bool {
    if config.profiles.is_empty() {
        return resolve_profiles(config)
            .iter()
            .any(|profile| profile.id == profile_id);
    }
    config
        .profiles
        .iter()
        .any(|entry| entry.id.trim() == profile_id)
}

/// The removals that are not over.
pub fn open_removals(state_directory: &Path, load: &VaporConfigLoadResult) -> Vec<RemovalOrder> {
    orders(state_directory)
        .into_iter()
        .map(|(order, _)| order)
        .filter(|order| order.stands(load) == Some(true))
        .collect()
}

/// Whether the removal of `profile_id` is not over.
pub fn is_open(state_directory: &Path, load: &VaporConfigLoadResult, profile_id: &str) -> bool {
    read_order(state_directory, profile_id).is_some_and(|order| order.stands(load) == Some(true))
}

/// Carries `order` out: puts back what a stopped deletion took out of
/// the cloud folder of the profile, deletes its sync state and its
/// sign-in, and deletes the order last. What stops it goes into the
/// order, with one warning, and the removal stays open.
///
/// Nothing may use the profile any more, and no daemon may start on
/// this state directory meanwhile. It waits for disks and for the
/// secret store, so the tick thread never calls it.
pub fn carry_out(
    state_directory: &Path,
    order: &RemovalOrder,
    open_secrets: &OpenSecrets,
) -> Result<(), FailedTry> {
    match try_to_carry_out(state_directory, order, open_secrets) {
        Ok(()) => {
            logging::info(
                "Removed a profile: deleted its sync state and its sign-in",
                &[("profile_id", order.profile_id.clone())],
            );
            Ok(())
        }
        Err(waits_for) => Err(FailedTry {
            noted: note_failure(state_directory, order, &waits_for),
            waits_for,
        }),
    }
}

/// A try that did not end a removal.
#[derive(Debug)]
pub struct FailedTry {
    pub waits_for: WaitsFor,
    /// Whether the order says so. One that then has no reason was
    /// written after the try: the removal was asked for again.
    pub(crate) noted: bool,
}

/// Logs why a try did not end the removal, and notes it in the order,
/// where every command reads it. Whether the note was written.
fn note_failure(state_directory: &Path, order: &RemovalOrder, waits_for: &WaitsFor) -> bool {
    logging::warning(
        "The removal of a profile is not over; it is tried again at the next start of the daemon and at the next `vapor profiles remove`",
        &[
            ("profile_id", order.profile_id.clone()),
            ("waits_for", waits_for.code.clone()),
            ("reason", waits_for.message.clone()),
        ],
    );
    let noted = RemovalOrder {
        waits_for: Some(waits_for.clone()),
        ..order.clone()
    };
    let written = write_order(state_directory, &noted);
    if let Err(error) = &written {
        logging::warning(
            "Could not write into its order why a removal is not over",
            &[
                ("profile_id", order.profile_id.clone()),
                ("error", error.to_string()),
            ],
        );
    }
    written.is_ok()
}

/// [`carry_out`] panicked with `panic` on its worker.
pub(crate) fn note_panic(state_directory: &Path, order: &RemovalOrder, panic: &str) -> FailedTry {
    let waits_for = WaitsFor::state(&panic);
    FailedTry {
        noted: note_failure(state_directory, order, &waits_for),
        waits_for,
    }
}

/// The stamp of the order for `profile_id`.
pub(crate) fn order_stamp(state_directory: &Path, profile_id: &str) -> FileStamp {
    file_stamp(&order_path(state_directory, profile_id))
}

fn try_to_carry_out(
    state_directory: &Path,
    order: &RemovalOrder,
    open_secrets: &OpenSecrets,
) -> Result<(), WaitsFor> {
    let profile_id = &order.profile_id;
    if !is_valid_profile_id(profile_id) {
        return Err(WaitsFor::state(&format!("'{profile_id}' is no profile id")));
    }
    put_back_what_waits_in_the_cloud(state_directory, order);
    end_the_old_files(state_directory, order);
    delete_state(state_directory, profile_id).map_err(|error| WaitsFor::state(&error))?;
    // Numbers with no name in them: they never hold a removal.
    if let Err(error) = crate::statistics::forget_in_the_file(state_directory, profile_id) {
        logging::info(
            "Could not delete the statistics of a removed profile",
            &[
                ("profile_id", profile_id.clone()),
                ("error", error.to_string()),
            ],
        );
    }
    match delete_sign_ins(profile_id, open_secrets) {
        Ok(()) => {}
        // With a provider that needs no sign-in, one can be left only
        // from a provider that the profile had before. A host with no
        // secret store that works must still remove its profiles.
        Err(error)
            if order.provider.as_deref().is_some_and(|provider| {
                !constants::provider::SIGN_IN_REQUIRED.contains(&provider)
            }) =>
        {
            logging::info(
                "Could not look for a sign-in that a removed profile had with an earlier provider",
                &[
                    ("profile_id", profile_id.clone()),
                    ("reason", error.to_string()),
                ],
            );
        }
        Err(error) => return Err(WaitsFor::sign_in(&error)),
    }
    // A look into the cloud keeps no picture after the sign-in is gone.
    crate::account_picture::forget(state_directory, profile_id)
        .map_err(|error| WaitsFor::state(&error))?;
    delete_order(state_directory, profile_id).map_err(|error| WaitsFor::state(&error))
}

/// Puts back each object that a deletion of the profile took out of a
/// cloud folder on a disk to compare, and that a stop left there: in
/// the folder that the profile has, and in each one that it left. Only
/// the state database names them, so this comes before the database
/// goes. A disk that is away, or that does not answer, holds no
/// removal: what waits on it stays there.
fn put_back_what_waits_in_the_cloud(state_directory: &Path, order: &RemovalOrder) {
    let database =
        vapor_shared::runtime_paths::profile_database_path_in(state_directory, &order.profile_id);
    let configured = order
        .cloud_root
        .as_deref()
        .filter(|_| order.provider.as_deref() == Some(constants::provider::FILESYSTEM));
    let folders = match read_stored(&database, |state_db| {
        every_disk_folder(state_db, configured)
    }) {
        Ok(folders) => folders.unwrap_or_default(),
        Err(error) => {
            log_cloud_folder_left(order, None, &error);
            return;
        }
    };
    let wait = Duration::from_secs(constants::profile::REMOVAL_DISK_WAIT_SECONDS);
    let looks = look_into(&order.profile_id, &folders, wait, |_| false);
    for (cloud_root, reason) in still_open(&folders, &looks) {
        log_cloud_folder_left(order, Some(cloud_root), reason);
    }
}

/// Ends the old files that a stop left in the local folder until no program
/// has them open. Only the state database names them.
fn end_the_old_files(state_directory: &Path, order: &RemovalOrder) {
    let now = std::time::SystemTime::now();
    if let Err(error) =
        crate::files_aside::end_what_a_stop_left(state_directory, &order.profile_id, now)
    {
        logging::info(
            "Could not look for old files of a removed profile; one that a stop left stays in its folder under a temporary name",
            &[("profile_id", order.profile_id.clone()), ("reason", error)],
        );
    }
}

fn log_cloud_folder_left(order: &RemovalOrder, cloud_root: Option<&str>, reason: &str) {
    logging::info(
        "Could not look into a cloud folder of a removed profile; a file that a stopped deletion took out there to compare stays in the comparing area of its trash",
        &[
            ("profile_id", order.profile_id.clone()),
            ("cloud_root", cloud_root.unwrap_or_default().to_string()),
            ("reason", reason.to_string()),
        ],
    );
}

/// Deletes the sync state of the profile. The database of the first
/// profile (`DEFAULT_PROFILE_ID`) is in `state/` itself, next to files
/// that belong to no profile, so only the files named after it go.
/// Every other profile owns the directory `state/profiles/<id>/`.
///
/// The database file goes first. Its index is what deletions are
/// decided from, and one without the last writes of its log would be an
/// older index.
fn delete_state(state_directory: &Path, profile_id: &str) -> io::Result<()> {
    let database =
        vapor_shared::runtime_paths::profile_database_path_in(state_directory, profile_id);
    unless_gone(std::fs::remove_file(&database))?;
    let Some(directory) = database.parent() else {
        return Ok(());
    };
    if profile_id != constants::profile::DEFAULT_PROFILE_ID {
        return unless_gone(std::fs::remove_dir_all(directory));
    }
    let Some(name) = database.file_name().and_then(|name| name.to_str()) else {
        return Ok(());
    };
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => return unless_gone(Err(error)),
    };
    for entry in entries {
        let entry = entry?;
        let is_named_after_the_database = entry
            .file_name()
            .to_str()
            .is_some_and(|file| file.starts_with(name));
        if is_named_after_the_database && entry.file_type()?.is_file() {
            unless_gone(std::fs::remove_file(entry.path()))?;
        }
    }
    Ok(())
}

fn unless_gone(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Deletes the sign-ins of the profile, with every provider that it
/// had. A host with no secret store holds none.
fn delete_sign_ins(profile_id: &str, open_secrets: &OpenSecrets) -> Result<(), SecretStoreError> {
    let store = match open_secrets() {
        Ok(store) => store,
        Err(SecretStoreError::Unsupported(_)) => return Ok(()),
        Err(error) => return Err(error),
    };
    let prefix = crate::profiles::secrets_prefix(profile_id);
    for name in store.list()? {
        if name.starts_with(&prefix) {
            match store.delete(&name) {
                Ok(()) | Err(SecretStoreError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

/// Why a sign-in is not kept.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SignInRefused {
    /// The removal of a profile with this id is not over, and it would
    /// delete the sign-in.
    RemovalOpen { profile_id: String },
    /// `vapor.json` does not name the profile any more.
    ProfileRemoved { profile_id: String },
}

impl std::fmt::Display for SignInRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RemovalOpen { profile_id } => f.write_str(&removal_open_message(profile_id)),
            Self::ProfileRemoved { profile_id } => write!(
                f,
                "profile `{profile_id}` was removed meanwhile, so Vapor kept no sign-in for it"
            ),
        }
    }
}

impl std::error::Error for SignInRefused {}

/// What a command says when it would give something to a profile id
/// whose removal is not over.
pub fn removal_open_message(profile_id: &str) -> String {
    format!(
        "the removal of profile `{profile_id}` is not over yet; `vapor profiles list` shows what \
         it waits for"
    )
}

/// A sign-in for one profile, from before its first step until the store
/// holds it. A person can take minutes for it, and the profile can be
/// removed meanwhile.
pub struct SignInWatch {
    state_directory: PathBuf,
    config_path: PathBuf,
    profile_id: String,
    is_of_a_profile: bool,
}

impl SignInWatch {
    pub fn state_directory(&self) -> &Path {
        &self.state_directory
    }

    /// Refuses when the removal of `profile_id` is not over.
    /// `is_of_a_profile` is whether the caller has the id from
    /// `vapor.json`: the sign-in is then refused too when the file does
    /// not name the profile any more. A profile that gets its sign-in
    /// before its folders is not in the file yet.
    pub fn begin(
        state_directory: &Path,
        config_path: &Path,
        profile_id: &str,
        is_of_a_profile: bool,
    ) -> Result<Self, SignInRefused> {
        let watch = Self {
            state_directory: state_directory.to_path_buf(),
            config_path: config_path.to_path_buf(),
            profile_id: profile_id.to_string(),
            is_of_a_profile,
        };
        watch.still_wanted()?;
        Ok(watch)
    }

    /// Stores a sign-in with `store`, unless the profile was removed
    /// since [`Self::begin`]. A removal that comes while the store
    /// writes can have looked for sign-ins before this one was there, so
    /// the question is asked again after the write, and `forget` then
    /// takes the sign-in out. No lock is held meanwhile: a store can
    /// wait for a person.
    pub fn keep<T, E: From<SignInRefused>>(
        &self,
        store: impl FnOnce() -> Result<T, E>,
        forget: impl FnOnce() -> Result<(), E>,
    ) -> Result<T, E> {
        self.still_wanted()?;
        let stored = store()?;
        if let Err(refused) = self.still_wanted() {
            forget()?;
            return Err(refused.into());
        }
        Ok(stored)
    }

    fn still_wanted(&self) -> Result<(), SignInRefused> {
        let load = vapor_shared::config::load_from(&self.config_path);
        let profile_id = self.profile_id.clone();
        if is_open(&self.state_directory, &load, &profile_id) {
            return Err(SignInRefused::RemovalOpen { profile_id });
        }
        if self.is_of_a_profile
            && can_name_profiles(&load)
            && !is_in_the_configuration(&load.config, &profile_id)
        {
            return Err(SignInRefused::ProfileRemoved { profile_id });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::secret_key;
    use tempfile::TempDir;
    use vapor_platform::InMemorySecretStore;

    fn order(profile_id: &str, provider: Option<&str>) -> RemovalOrder {
        RemovalOrder {
            profile_id: profile_id.to_string(),
            provider: provider.map(str::to_string),
            ..RemovalOrder::default()
        }
    }

    fn database(state: &Path, profile_id: &str) -> PathBuf {
        vapor_shared::runtime_paths::profile_database_path_in(state, profile_id)
    }

    /// Writes the state files of `profile_id`, and signs it in.
    fn seed(state: &Path, store: &InMemorySecretStore, profile_id: &str) {
        store
            .set(&secret_key(profile_id, "gdrive", "token"), "secret")
            .expect("sign-in");
        let database = database(state, profile_id);
        std::fs::create_dir_all(database.parent().expect("parent")).expect("directory");
        for suffix in ["", "-wal", ".corrupt-1000"] {
            let mut name = database.clone().into_os_string();
            name.push(suffix);
            std::fs::write(name, b"x").expect("state file");
        }
    }

    #[test]
    fn a_removal_takes_the_picture_of_its_account_and_no_other_one() {
        use crate::account_picture;
        let temp = TempDir::new().expect("temp");
        let state = temp.path();
        for profile in ["work", "home"] {
            let mark = account_picture::begin_a_look(state, profile).expect("a mark");
            let kept = account_picture::keep(state, profile, &mark, b"\xff\xd8\xff");
            assert!(kept.expect("keep").is_some());
        }
        let store = Arc::new(InMemorySecretStore::new());
        let open = move || Ok(store.clone() as Arc<dyn SecretStore>);
        carry_out(state, &order("work", Some("gdrive")), &open).expect("removed");
        assert_eq!(account_picture::of(state, "work"), None);
        assert!(account_picture::of(state, "home").is_some());
    }

    #[test]
    fn a_removal_takes_what_belongs_to_its_profile_and_leaves_the_others() {
        let temp = TempDir::new().expect("temp");
        let state = temp.path();
        let store = Arc::new(InMemorySecretStore::new());
        for profile in ["work", "home", constants::profile::DEFAULT_PROFILE_ID] {
            seed(state, &store, profile);
        }
        std::fs::write(state.join("lifecycle.json"), b"{}").expect("seed");
        crate::statistics::seed_history(
            state,
            &["work", "home", constants::profile::DEFAULT_PROFILE_ID],
        );
        let secrets = store.clone();
        let open = move || Ok(secrets.clone() as Arc<dyn SecretStore>);
        let has_state = |profile: &str| database(state, profile).exists();
        let signed_in = |profile: &str| store.get(&secret_key(profile, "gdrive", "token")).is_ok();

        // A filesystem profile can have a sign-in of an earlier
        // provider, or one that waits for the change of its provider.
        for (profile, provider) in [
            ("work", "filesystem"),
            (constants::profile::DEFAULT_PROFILE_ID, "gdrive"),
        ] {
            let order = order(profile, Some(provider));
            write_order(state, &order).expect("order");
            carry_out(state, &order, &open).expect("removed");
            assert!(!has_state(profile) && !signed_in(profile), "{profile}");
            let counted = crate::statistics::read_history(state).expect("history");
            assert!(counted.rows.iter().all(|row| row.profile != profile));
            assert!(counted.rows.iter().any(|row| row.profile == "home"));
            assert_eq!(read_order(state, profile), None);
            assert!(has_state("home") && signed_in("home"));
        }
        assert!(!state.join("profiles").join("work").exists());
        // The first profile's database sits next to files that belong
        // to no profile: only what is named after the database goes.
        let mut left: Vec<String> = std::fs::read_dir(state)
            .expect("read")
            .map(|entry| {
                let name = entry.expect("entry").file_name();
                name.to_string_lossy().into_owned()
            })
            .collect();
        left.sort();
        // The files of its log. The removal moved the log into the file.
        let history = constants::runtime::STATISTICS_DATABASE_FILE_NAME;
        left.retain(|name| *name != format!("{history}-shm"));
        let log = format!("{history}-wal");
        assert_eq!(std::fs::metadata(state.join(&log)).expect("log").len(), 0);
        left.retain(|name| *name != log);
        assert_eq!(left, ["lifecycle.json", "profiles", "removals", history]);

        // Again, with nothing left to delete.
        carry_out(state, &order("work", None), &open).expect("removed");
        carry_out(state, &order("Not Valid!", None), &open).expect_err("no profile id");
    }

    #[test]
    fn a_store_that_does_not_answer_holds_only_a_removal_that_can_have_a_sign_in() {
        let temp = TempDir::new().expect("temp");
        let state = temp.path();
        let locked = || Err(SecretStoreError::Unavailable("locked".to_string()));
        for (provider, ends) in [
            (Some("filesystem"), true),
            (Some("gdrive"), false),
            // Nothing says which provider a leftover had.
            (None, false),
        ] {
            let order = order("work", provider);
            write_order(state, &order).expect("order");
            let outcome = carry_out(state, &order, &locked);
            assert_eq!(outcome.is_ok(), ends, "{provider:?}");
            assert_eq!(
                read_order(state, "work").and_then(|order| order.waits_for),
                outcome.err().map(|failed| failed.waits_for),
                "{provider:?}"
            );
        }
        // No store at all holds no sign-in.
        let none = || Err(SecretStoreError::Unsupported("no store"));
        carry_out(state, &order("work", Some("gdrive")), &none).expect("removed");
    }

    #[test]
    fn a_try_that_fails_keeps_the_name_and_the_folders_in_the_order() {
        let temp = TempDir::new().expect("temp");
        let state = temp.path();
        let asked_for = RemovalOrder {
            name: Some("Work".to_string()),
            local_root: Some("/Users/alice/Work".to_string()),
            cloud_root: Some("/Work".to_string()),
            committed: true,
            ..order("work", Some("gdrive"))
        };
        write_order(state, &asked_for).expect("order");
        let locked = || Err(SecretStoreError::Unavailable("locked".to_string()));
        let failed = carry_out(state, &asked_for, &locked).expect_err("the store is locked");
        assert_eq!(
            read_order(state, "work"),
            Some(RemovalOrder {
                waits_for: Some(failed.waits_for),
                ..asked_for
            })
        );

        // An order with no name and no local folder still stands.
        std::fs::write(
            order_path(state, "work"),
            r#"{"provider": "gdrive", "cloudRoot": "/Work", "committed": true}"#,
        )
        .expect("order");
        assert_eq!(
            read_order(state, "work"),
            Some(RemovalOrder {
                cloud_root: Some("/Work".to_string()),
                committed: true,
                ..order("work", Some("gdrive"))
            })
        );
    }

    fn load_of(config: &VaporConfig) -> VaporConfigLoadResult {
        VaporConfigLoadResult {
            config: config.clone(),
            ..VaporConfigLoadResult::default()
        }
    }

    #[test]
    fn an_order_stands_by_its_name_and_is_open_once_the_file_does_not_name_the_profile() {
        let temp = TempDir::new().expect("temp");
        let state = temp.path();
        for profile in ["work", constants::profile::DEFAULT_PROFILE_ID, "home"] {
            write_order(state, &order(profile, Some("gdrive"))).expect("order");
        }
        let directory = state.join(constants::runtime::REMOVALS_DIRECTORY_NAME);
        std::fs::write(directory.join("home.json"), b"cut sho").expect("damage");
        std::fs::write(directory.join("home.json.tmp-1"), b"{}").expect("a temp file");
        std::fs::write(directory.join("Not Valid!.json"), b"{}").expect("no profile id");
        let open = |load: &VaporConfigLoadResult| -> Vec<(String, Option<String>)> {
            open_removals(state, load)
                .into_iter()
                .map(|order| (order.profile_id, order.provider))
                .collect()
        };
        let gdrive = Some("gdrive".to_string());
        // In the order of the ids.
        assert_eq!(
            open(&VaporConfigLoadResult::default()),
            [
                ("home".to_string(), None),
                (
                    constants::profile::DEFAULT_PROFILE_ID.to_string(),
                    gdrive.clone()
                ),
                ("work".to_string(), gdrive.clone()),
            ]
        );

        // The implicit profile, and an entry, are in the file.
        let implicit = VaporConfig {
            local_root: Some("/tmp/local".to_string()),
            ..VaporConfig::default()
        };
        assert!(!is_open(
            state,
            &load_of(&implicit),
            constants::profile::DEFAULT_PROFILE_ID
        ));
        assert!(is_open(state, &load_of(&implicit), "work"));
        let listed = VaporConfig {
            profiles: vec![vapor_shared::config::ProfileConfig {
                id: " work ".to_string(),
                ..Default::default()
            }],
            ..implicit
        };
        let listed = load_of(&listed);
        assert!(is_open(
            state,
            &listed,
            constants::profile::DEFAULT_PROFILE_ID
        ));
        assert!(!is_open(state, &listed, "work"));

        // A file that does not tell which profiles there are decides
        // nothing. A committed order needs no file, also when its id is
        // in it again.
        let tells_nothing = [
            VaporConfigLoadResult {
                missing: true,
                ..Default::default()
            },
            VaporConfigLoadResult {
                empty: true,
                ..Default::default()
            },
        ];
        for load in &tells_nothing {
            assert_eq!(open(load), []);
        }
        let committed = RemovalOrder {
            committed: true,
            ..order("work", Some("gdrive"))
        };
        write_order(state, &committed).expect("order");
        for load in tells_nothing.iter().chain([&listed]) {
            assert!(is_open(state, load, "work"));
        }
    }

    #[test]
    fn a_sign_in_is_kept_unless_its_profile_was_removed_while_it_ran() {
        let temp = TempDir::new().expect("temp");
        let state = temp.path().join("state");
        let config_path = temp.path().join("vapor.json");
        let write = |text: &str| std::fs::write(&config_path, text).expect("config");
        let (with, without) = (r#"{"profiles": [{"id": "work"}]}"#, "{}");
        let store = InMemorySecretStore::new();
        let begin = |id: &str| SignInWatch::begin(&state, &config_path, id, id == "work");
        let keep = |watch: &SignInWatch, during: &dyn Fn()| {
            watch.keep::<(), SignInRefused>(
                || {
                    store.set("token", "t").expect("set");
                    during();
                    Ok(())
                },
                || {
                    store.delete("token").expect("delete");
                    Ok(())
                },
            )
        };
        let holds = || store.get("token").is_ok();
        let removed = Err(SignInRefused::ProfileRemoved {
            profile_id: "work".to_string(),
        });
        let open = SignInRefused::RemovalOpen {
            profile_id: "work".to_string(),
        };

        write(with);
        let watch = begin("work").expect("the profile is there");
        keep(&watch, &|| {}).expect("kept");
        assert!(holds());
        store.delete("token").expect("delete");

        // An empty file, or none, does not say that the profile is gone.
        write("");
        keep(&watch, &|| {}).expect("kept");
        store.delete("token").expect("delete");
        std::fs::remove_file(&config_path).expect("no file");
        keep(&watch, &|| {}).expect("kept");
        store.delete("token").expect("delete");
        // The removal is over before the sign-in is, or before it
        // starts.
        write(without);
        assert_eq!(keep(&watch, &|| {}), removed);
        assert!(!holds());
        assert_eq!(begin("work").map(|_| ()), removed);
        // It comes while the store writes.
        write(with);
        assert_eq!(keep(&watch, &|| write(without)), removed);
        assert!(!holds());
        // It is not over.
        write(with);
        let ordered = || write_order(&state, &order("work", Some("gdrive"))).expect("order");
        assert_eq!(
            keep(&watch, &|| {
                ordered();
                write(without);
            }),
            Err(open.clone())
        );
        assert!(!holds());
        assert_eq!(begin("work").err(), Some(open));

        // A file that cannot be read does not say that the profile is
        // gone, and a profile that is not written yet can sign in.
        write("{");
        keep(&watch, &|| {}).expect("kept");
        write(without);
        let early = begin("later").expect("no profile yet");
        keep(&early, &|| {}).expect("kept");
        assert!(holds());
    }
}
