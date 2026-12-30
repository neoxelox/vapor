//! Google Drive provider.
//!
//! Implements the full [`Provider`] contract against the Drive v3 API
//! through the injectable HTTP transport (`crate::http`), so every flow
//! is testable offline. Highlights:
//!
//! - **Auth**: profile-scoped tokens from the `SecretStore`
//!   (`auth.{profile}.gdrive.token`), proactive refresh 60s
//!   before expiry, `invalid_grant` → `Authentication` (user
//!   re-consent), one forced-refresh retry on a 401.
//! - **Root handling**: `ensure_cloud_root`
//!   resolves or creates the configured folder chain; failures surface
//!   as actionable errors and the engine blocks sync until it works.
//! - **Uploads**: multipart for small payloads, resumable
//!   chunked sessions for large ones, chunk size tuned across
//!   sessions, rate-limit aware classification throughout.
//! - **Changes**: `changes.list` with a persisted page token;
//!   a 410 maps to `ChangesPoll::CursorExpired`, which the engine
//!   answers with a whole-scope reconcile + re-baseline.
//! - **Deletes** move files to the Drive trash (recoverable) rather
//!   than purging: consistent with Vapor's data-preservation posture.
//! - **Names made twice**: Drive lets two objects in one folder have
//!   one name, and two devices can make the same new one at the same
//!   moment. The name stands for the object that Drive made first, and
//!   the device that made the later one takes it out again (the
//!   `twins` module).
//!
//! Op-ids ride in `appProperties.vaporOpId`; content hashes use Drive's
//! metadata `md5Checksum` (the engine's hash stage follows
//! [`HashAlgorithm::Md5`] for this provider).

mod account;
mod deletions;
mod folders;
mod landing;
mod moves;
mod new_names;
pub mod oauth;
mod one_read;
mod twins;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use md5::{Digest as Md5Digest, Md5};
use serde::{Deserialize, Serialize};
use vapor_platform::SecretStore;

use crate::http::{HttpRequest, HttpResponse, HttpTransport, HttpTransportError};
use crate::requests::{RequestAnswer, RequestCount, RequestCounter, RequestKind};
use crate::{
    ChangesPoll, DeleteOutcome, DownloadRequest, FollowUpChange, HashAlgorithm, PlannedHash,
    Provider, ProviderCapabilities, ProviderError, RemoteChange, RemoteChangeKind,
    RemoteChangesPage, RemoteEntry, RemoteEntryKind, RemoteIdentity, RemotePath,
    RemotePrecondition, RemovalLook, RootMerge, TransferOutcome, TransferSession, TransferStep,
    UploadRequest, logging,
};
use oauth::StoredTokens;

const API_BASE: &str = "https://www.googleapis.com/drive/v3";
const UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
const GOOGLE_APPS_MIME_PREFIX: &str = "application/vnd.google-apps.";
const OP_ID_PROPERTY: &str = "vaporOpId";
/// Set by a move next to [`OP_ID_PROPERTY`], to a digest of the op-id
/// of that move ([`moved_mark`]). A move tags an object and writes no
/// content. The check for a replaced version reads this property: an
/// op-id with its digest here never wrote the content of the object.
/// An upload leaves the property as it is, and its own op-id has
/// another digest.
const OP_MOVED_PROPERTY: &str = "vaporMoved";

/// The body of a request that moves an entry out of a folder in the
/// trash. Google Drive marks the entries of such a folder as in the
/// trash a moment after the folder went. An entry that it marked stays
/// in the trash in its new folder, where no listing of live entries
/// shows it. This body takes the entry out with the move. Every move
/// sends it: the old folder can go to the trash between the look that
/// found the entry and the move. Alone, it brings back an entry that
/// keeps such a mark under live folders
/// ([`GoogleDriveProvider::restore_hidden`]).
fn out_of_the_trash() -> serde_json::Value {
    serde_json::json!({ "trashed": false })
}

/// The value of [`OP_MOVED_PROPERTY`] for a move with the tag `op_id`.
/// A digest, because Drive takes 124 bytes for the name and the value
/// of a property together, and an op-id can be most of that.
fn moved_mark(op_id: &str) -> String {
    md5_hex_of_bytes(op_id.as_bytes())
}

/// Where a file or a folder of the changes feed is.
enum ChangedPath {
    InScope(ResolvedChangePath),
    /// Outside the sync root.
    OutOfScope,
    /// A folder above it could not be read (the cloud did not answer),
    /// so its place is not known. The feed does not say it again.
    Unknown,
}

/// The verdict that a file is outside the sync root: the folder that
/// held the file when it was judged, and when.
struct OutOfScope {
    parent: Option<String>,
    recorded: SystemTime,
}

/// A changed file's freshly-resolved path, plus the stale cached path it
/// moved from (a rename/move) when that differs.
struct ResolvedChangePath {
    new_path: String,
    old_path: Option<String>,
    /// Whether the changed file is the one its path names. Drive lets
    /// two files in one folder have one name; the path names one of
    /// them, and a change of the other one is not a change of the path.
    names_the_path: bool,
    /// The request that says which object the path names failed. The
    /// path keeps the object it had, and the folder is walked: a
    /// listing says what the feed entry could not.
    binding_unknown: bool,
}

/// What a file that the changes feed reported is to its path.
enum Binding {
    /// The path names it.
    ThePath,
    /// The path names another object: the file is the second one of
    /// its name, or it is in a second folder of one name.
    Another,
    /// A request failed, and nothing says which of the two it is.
    Unknown,
}

/// What an entry of the feed that ends the place of an object found.
enum EndedPlace {
    /// The cache held no place for the object, or not the one asked.
    Unknown,
    /// Another object holds the path that the object had: the path
    /// names that one. The object has no place now.
    Taken,
    /// The object left this path, and the path names no object now.
    Left(String),
}

/// Where a walk of a lookup starts ([`GoogleDriveProvider::look_up`]).
#[derive(Clone, Copy)]
enum WalkFrom {
    /// The root. A removal, and the look before one, confirm each
    /// folder of the path at that moment, with a read of each cached
    /// folder by its id up to the root, or a list in each folder from
    /// the root: a folder confirmed a moment ago can have moved since.
    Root,
    /// The deepest folder on the way that a request confirmed within
    /// this time, or the root when there is none.
    Confirmed(Duration),
}

/// What a lookup of a path found.
struct Found {
    /// The object at the path, when there is one.
    file: Option<GdFile>,
    /// The lookup read the object, or a folder above it, in a folder of
    /// this device that joins the folder of its name and has not moved
    /// into it yet ([`twins`]).
    joined: bool,
    /// The folders of this device that join `file`.
    joining: Vec<String>,
    /// Where the walk found no live entry, when it found none.
    missing: Option<Missing>,
    /// The folders above `file` that the lookup resolved, from the top
    /// down, each with its id. A folder read in a folder that joins is
    /// not one of them: it is not where its path says.
    folders: Vec<(String, String)>,
    /// When the oldest request that the path of `file` rests on went
    /// out: a folder that the lookup found stands from then.
    confirmed_at: std::time::Instant,
    /// The count of dropped trusts that the lookup noted before its
    /// first request ([`GoogleDriveProvider::bind_in`]).
    seen: u64,
}

/// The name of a path that a walk found no live entry for.
struct Missing {
    /// The folder that holds no live entry of the name.
    folder_id: String,
    /// Which name of the path it is, from the top.
    at: usize,
}

/// The entries that a look for a removal went through although they
/// are in the trash: no one put them there
/// ([`GoogleDriveProvider::look_for_removal`]).
struct HiddenPath {
    /// The ids of those entries, from the top down.
    marked: Vec<String>,
    /// One of them is a folder.
    marks_a_folder: bool,
    /// The object at the path.
    entry: RemoteEntry,
    found_at: std::time::Instant,
}

/// Google-native objects (Docs, Sheets, Slides, shortcuts, …) other than
/// folders. They have no byte content or md5, so they cannot sync as
/// files: enumeration/stat/the changes feed must exclude them, otherwise
/// each one materializes as a phantom 0-byte local file (and deleting
/// that phantom would trash the real Doc).
fn is_google_native_non_folder(mime_type: &str) -> bool {
    mime_type.starts_with(GOOGLE_APPS_MIME_PREFIX) && mime_type != FOLDER_MIME
}

/// Whether a listing shows the engine the entry `entry` of a folder. A
/// Google Doc and a name that cannot be a segment of a path are in no
/// listing.
fn a_listing_shows(entry: &GdFile) -> bool {
    is_a_path_segment(&entry.name) && !is_google_native_non_folder(&entry.mime_type)
}

/// The object `entry`, which no listing shows the engine, as a
/// deletion names it.
fn unlisted_object(entry: &GdFile) -> crate::UnlistedObject {
    let folder = entry.mime_type == FOLDER_MIME;
    crate::UnlistedObject {
        id: entry.id.clone(),
        name: entry.name.clone(),
        modified_at_ms: modified_at_ms(entry),
        // A shortcut and a folder have no size. The listing that finds
        // the object and the read before its removal both ask for it.
        size: entry
            .size
            .as_deref()
            .filter(|_| !folder)
            .and_then(|size| size.parse().ok()),
        folder,
    }
}

/// When `entry` last changed, in milliseconds since the epoch; 0 when
/// Drive gave no time that parses.
fn modified_at_ms(entry: &GdFile) -> u64 {
    entry
        .modified_time
        .as_deref()
        .and_then(parse_rfc3339_millis)
        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_millis() as u64)
}

/// Whether `now` is the object `named` that a question named in the
/// folder `folder_id`: the same id, kind, name, folder, size, and
/// modification time, and not in the trash.
fn is_the_named_object(now: &GdFile, folder_id: &str, named: &crate::UnlistedObject) -> bool {
    !now.trashed
        && now.parents.iter().any(|parent| parent == folder_id)
        && unlisted_object(now) == *named
}

/// Whether `now` is the object that the caller saw as `seen`: the same
/// id and kind, and for a file the same bytes. The modification time
/// is not compared: Drive sets it for changes that leave the bytes as
/// they are.
fn is_the_object_seen(now: &RemoteEntry, seen: &RemoteEntry) -> bool {
    now.kind == seen.kind
        && (seen.id.is_none() || now.id == seen.id)
        && (now.kind == RemoteEntryKind::Directory
            || (now.size_bytes == seen.size_bytes && now.content_hash == seen.content_hash))
}

/// Payloads at or under this size upload in one multipart request.
const SIMPLE_UPLOAD_MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Resumable chunks must be multiples of 256 KiB per the API contract.
const CHUNK_GRANULARITY: u64 = 256 * 1024;
const CHUNK_MIN: u64 = 256 * 1024;
const CHUNK_MAX: u64 = 64 * 1024 * 1024;
const CHUNK_START: u64 = 8 * 1024 * 1024;
/// Refresh this long before the recorded expiry.
const TOKEN_REFRESH_MARGIN_MS: u64 = 60_000;
/// How long a file id stays remembered as outside the sync root. The
/// changes feed is Drive-wide, so a busy out-of-scope file (a colleague's
/// doc edited every minute) would otherwise re-walk its whole parent
/// chain on every poll. The memory holds for the folder the file was
/// in: a file that is in another folder now is judged again, and so is
/// every file when a folder comes into the sync root.
const OUT_OF_SCOPE_TTL: std::time::Duration = std::time::Duration::from_secs(300);
/// Cap on the out-of-scope negative cache so a churny wider Drive cannot
/// grow it without bound; oldest entries are pruned first.
const OUT_OF_SCOPE_MAX_ENTRIES: usize = 4096;

#[derive(Clone)]
pub struct GdriveConfig {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub profile_id: String,
}

impl GdriveConfig {
    /// The secret-store entry holding this profile's tokens
    /// (profile-scoped namespacing).
    pub fn token_secret_name(&self) -> String {
        format!("auth.{}.gdrive.token", self.profile_id)
    }
}

/// How long the tokens in memory stand with no look at the secret
/// store. `vapor auth` tells a daemon that runs of a sign-out and of a
/// new sign-in. This look finds the ones that nobody told it of.
const TOKEN_STORE_CHECK: Duration = Duration::from_secs(30);
/// How long a store with no tokens must go on saying so before the
/// profile counts as signed out. One read is not enough: the keychain
/// replaces an item by a delete and an add, and a read between the two
/// finds nothing.
const TOKEN_SIGN_OUT_CONFIRM: Duration = Duration::from_secs(2);

/// What the provider knows of the secret store behind the tokens it
/// holds in memory.
struct StoreLook {
    /// When the store is read next. `None`: at the next call.
    due: Option<std::time::Instant>,
    /// Since when the store says that it holds no tokens.
    missing_since: Option<std::time::Instant>,
    /// [`TOKEN_STORE_CHECK`] and [`TOKEN_SIGN_OUT_CONFIRM`], which a
    /// test shortens.
    check: Duration,
    confirm: Duration,
}

/// Tokens of a sign-in, with the count of sign-in changes from before the
/// read of the store that they come from. They stand only while the count
/// is the same, so it does not matter how late a worker writes them into
/// memory.
#[derive(Clone)]
struct HeldTokens {
    tokens: StoredTokens,
    changes: u64,
}

impl HeldTokens {
    /// Whether the access token is not over, and not near its end.
    fn is_fresh(&self) -> bool {
        self.tokens.expires_at_ms > TokenManager::now_ms() + TOKEN_REFRESH_MARGIN_MS
    }
}

struct TokenManager {
    config: GdriveConfig,
    secrets: Arc<dyn SecretStore>,
    transport: Arc<dyn HttpTransport>,
    cached: Mutex<Option<HeldTokens>>,
    look: Mutex<StoreLook>,
    /// How often the engine said that the user signed out or in again. A
    /// number, so the engine takes no lock: a worker can hold one for as
    /// long as the store takes to answer.
    sign_in_changes: AtomicU64,
    /// The refresh token Google last refused. While the secret store
    /// still holds it, a call fails without another token request; a
    /// new sign-in stores a different one and the next call uses it.
    rejected_refresh_token: Mutex<Option<String>>,
    /// Held for the length of a token refresh, so only one runs.
    refreshing: Mutex<()>,
    /// The requests sent to Drive, by the provider and its sessions.
    requests: RequestCounter,
    /// The moments with a rate-limit answer of the account of the sign-in.
    account: account::RefusedMoments,
}

impl TokenManager {
    fn now_ms() -> u64 {
        crate::time::wall()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0)
    }

    fn signed_out(&self) -> ProviderError {
        ProviderError::authentication(format!(
            "no Google Drive credentials for profile '{}'; {}",
            self.config.profile_id,
            self.sign_in_hint()
        ))
    }

    /// The store holds the tokens in memory: the next look is a whole
    /// check time away.
    fn note_confirmed(&self) {
        let mut look = self
            .look
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        look.due = Some(crate::time::instant() + look.check);
        look.missing_since = None;
    }

    /// The tokens in memory, when the secret store still stands behind
    /// them. The store is the record of the sign-in: tokens that left
    /// it are not used again, and tokens of another sign-in take the
    /// place of the ones in memory.
    fn cached_and_still_stored(&self) -> Result<Option<HeldTokens>, ProviderError> {
        let Some(held) = self.held() else {
            return Ok(None);
        };
        let now = crate::time::instant();
        let mut look = self
            .look
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if look.due.is_some_and(|due| now < due) {
            return Ok(Some(held));
        }
        let answer = self.secrets.get(&self.config.token_secret_name());
        // The next look counts from the answer. A store that took its
        // whole time limit to fail is not asked again at once.
        let answered = crate::time::instant();
        match answer {
            Err(vapor_platform::SecretStoreError::NotFound(_)) => match look.missing_since {
                // The store said so before, and says so still: the user
                // signed this profile out.
                Some(since) if crate::time::since(since) >= look.confirm => {
                    drop(look);
                    self.forget_the_sign_in();
                    Err(self.signed_out())
                }
                Some(since) => {
                    look.due = Some(since + look.confirm);
                    Ok(Some(held))
                }
                None => {
                    look.missing_since = Some(now);
                    look.due = Some(now + look.confirm);
                    Ok(Some(held))
                }
            },
            Ok(raw) => {
                look.due = Some(answered + look.check);
                look.missing_since = None;
                match serde_json::from_str::<StoredTokens>(&raw) {
                    // Another sign-in: the next read takes it.
                    Ok(stored) if stored.refresh_token != held.tokens.refresh_token => {
                        drop(look);
                        self.forget_the_sign_in();
                        Ok(None)
                    }
                    _ => Ok(Some(held)),
                }
            }
            // The store did not answer (a locked keychain). It did not
            // say that the sign-in is gone.
            Err(_) => {
                look.due = Some(answered + look.check);
                Ok(Some(held))
            }
        }
    }

    /// The tokens in memory, unless the user signed out or in again since
    /// they were read: then they go.
    fn held(&self) -> Option<HeldTokens> {
        let mut cached = self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cached.as_ref().is_some_and(|held| !self.stands(held)) {
            // Under the lock: nobody has read the new sign-in yet.
            *cached = None;
            self.account.leave();
        }
        cached.clone()
    }

    /// Whether nobody signed out or in again since these tokens were read.
    fn stands(&self, held: &HeldTokens) -> bool {
        held.changes == self.sign_in_changes.load(Ordering::SeqCst)
    }

    /// Keeps tokens in memory, unless they are of a sign-in from before a
    /// change: those would take the place of the new one.
    fn keep(&self, held: &HeldTokens) {
        let mut cached = self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.stands(held) {
            *cached = Some(held.clone());
        }
    }

    fn load(&self) -> Result<HeldTokens, ProviderError> {
        // The look into the store can take its time, and the user can sign
        // out meanwhile.
        if let Some(held) = self.cached_and_still_stored()?
            && self.stands(&held)
        {
            return Ok(held);
        }
        let stored = self.read_store()?;
        self.keep(&stored);
        Ok(stored)
    }

    fn read_store(&self) -> Result<HeldTokens, ProviderError> {
        let (changes, answer) = loop {
            let changes = self.sign_in_changes.load(Ordering::SeqCst);
            let answer = self.secrets.get(&self.config.token_secret_name());
            // An answer from before a change is about another sign-in.
            if self.sign_in_changes.load(Ordering::SeqCst) == changes {
                break (changes, answer);
            }
        };
        let raw = answer.map_err(|error| match error {
            vapor_platform::SecretStoreError::NotFound(_) => self.signed_out(),
            // The store could not be asked (a locked keychain, a
            // keyring service that is away). The sign-in may be
            // there, and a new one would not help: the call is
            // tried again.
            vapor_platform::SecretStoreError::Unavailable(reason) => ProviderError::new(
                vapor_shared::ProviderErrorKind::StoreUnavailable,
                format!(
                    "the sign-in of profile '{}' cannot be read now: {reason}",
                    self.config.profile_id
                ),
            ),
            // The store holds something and did not give it: the
            // keychain would have asked, or it failed. A new
            // sign-in writes an item this build can read.
            refused => ProviderError::authentication(format!(
                "the Google Drive credentials for profile '{}' could not be read ({refused}); {}",
                self.config.profile_id,
                self.sign_in_hint()
            )),
        })?;
        let tokens: StoredTokens = serde_json::from_str(&raw).map_err(|_| {
            ProviderError::authentication(format!(
                "stored Google Drive credentials are unreadable; {}",
                self.sign_in_hint()
            ))
        })?;
        self.note_confirmed();
        Ok(HeldTokens { tokens, changes })
    }

    /// Writes the tokens of a refresh that came with a new refresh token,
    /// which the next start of the daemon needs. Google gives the same one
    /// on, so this write does not happen today. It goes only over the
    /// sign-in with the `replaced` one: a store that the user emptied, or
    /// that holds another sign-in, stays as it is.
    fn store_in_place_of(&self, replaced: &str, held: &HeldTokens) {
        let name = self.config.token_secret_name();
        let is_replaced = self.secrets.get(&name).is_ok_and(|raw| {
            serde_json::from_str::<StoredTokens>(&raw)
                .is_ok_and(|stored| stored.refresh_token.as_deref() == Some(replaced))
        });
        if is_replaced
            && self.stands(held)
            && let Ok(serialized) = serde_json::to_string(&held.tokens)
            && let Err(error) = self.secrets.set(&name, &serialized)
        {
            logging::warning(
                "Could not persist refreshed Google Drive tokens",
                &[("error", error.to_string())],
            );
        }
    }

    fn access_token(&self) -> Result<String, ProviderError> {
        let held = self.load()?;
        if held.is_fresh() {
            return Ok(held.tokens.access_token);
        }
        // One refresh at a time. Several workers find the token near its
        // end at the same moment; the first one asks, and the others
        // take what it got.
        let _refreshing = self
            .refreshing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let held = self.load()?;
        if held.is_fresh() {
            return Ok(held.tokens.access_token);
        }
        self.force_refresh(&held)
    }

    /// A request with `rejected` as its access token got a 401. One
    /// refresh runs at a time: workers that were refused together wait
    /// here, and each one after the first takes the token the first
    /// one got.
    fn refresh_after_rejection(&self, rejected: &str) -> Result<String, ProviderError> {
        let _refreshing = self
            .refreshing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // The store is read again: another process may have stored a
        // newer sign-in. With the same one, the tokens in memory are the
        // newer ones, because a refresh keeps its token there. They go
        // only when the store answered. A store that cannot be asked says
        // nothing, and the refresh token in memory is then the one to try.
        let held = self.held();
        let current = match (self.read_store(), held) {
            (Ok(stored), Some(held))
                if held.changes == stored.changes
                    && held.tokens.refresh_token == stored.tokens.refresh_token =>
            {
                held
            }
            (Ok(stored), _) => {
                self.keep(&stored);
                stored
            }
            (Err(error), Some(held))
                if error.kind == vapor_shared::ProviderErrorKind::StoreUnavailable =>
            {
                held
            }
            (Err(error), _) => {
                self.invalidate();
                return Err(error);
            }
        };
        if current.tokens.access_token != rejected && current.is_fresh() {
            return Ok(current.tokens.access_token);
        }
        self.force_refresh(&current)
    }

    /// Refreshes the access token, and keeps the new one in memory. The
    /// store holds the sign-in, and a refresh writes nothing there: such a
    /// write could undo a sign-out or a new sign-in of that moment. A
    /// daemon that starts asks for a token of its own.
    ///
    /// When Google refuses the refresh
    /// token, the cache is dropped so the next call reads the secret
    /// store again: that is how a daemon picks up a new
    /// `vapor auth login` without a restart.
    fn force_refresh(&self, current: &HeldTokens) -> Result<String, ProviderError> {
        let Some(refresh_token) = current.tokens.refresh_token.as_deref() else {
            self.invalidate();
            return Err(ProviderError::authentication(format!(
                "Google Drive access token expired and no refresh token is stored; {}",
                self.sign_in_hint()
            )));
        };
        if self
            .rejected_refresh_token
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_deref()
            == Some(refresh_token)
        {
            self.invalidate();
            return Err(ProviderError::authentication(format!(
                "Google Drive refused this sign-in; {}",
                self.sign_in_hint()
            )));
        }
        let answer = oauth::refresh_tokens(
            self.transport.as_ref(),
            &self.config.client_id,
            self.config.client_secret.as_deref(),
            refresh_token,
            Self::now_ms(),
        );
        if !self.stands(current) {
            // The user signed out or in again while the refresh ran. After
            // a sign-out the store gives the reason, and after a sign-in
            // the next try uses the new one.
            self.load()?;
            return Err(ProviderError::transient(
                "the sign-in of this profile changed during a token refresh",
            ));
        }
        let tokens = match answer {
            Ok(tokens) => tokens,
            Err(error) => {
                if error.kind == vapor_shared::ProviderErrorKind::Authentication {
                    *self
                        .rejected_refresh_token
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                        Some(refresh_token.to_string());
                    self.invalidate();
                }
                return Err(error);
            }
        };
        let refreshed = HeldTokens {
            tokens,
            changes: current.changes,
        };
        if refreshed.tokens.refresh_token.as_deref() != Some(refresh_token) {
            self.store_in_place_of(refresh_token, &refreshed);
        }
        self.keep(&refreshed);
        Ok(refreshed.tokens.access_token)
    }

    fn sign_in_hint(&self) -> String {
        format!(
            "sign in again with `vapor auth login --profile {} --provider {}`",
            self.config.profile_id,
            vapor_shared::constants::provider::GDRIVE
        )
    }

    /// The sign-in that the tokens in memory are of has ended: the
    /// user signed out, or signed in again, maybe to another account.
    fn forget_the_sign_in(&self) {
        self.invalidate();
        self.account.leave();
    }

    fn invalidate(&self) {
        *self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        let mut look = self
            .look
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        look.due = None;
        look.missing_since = None;
    }
}

// ---------------------------------------------------------------------
// Wire shapes
// ---------------------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
struct GdFile {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default, rename = "mimeType")]
    mime_type: String,
    #[serde(default)]
    size: Option<String>,
    #[serde(default, rename = "md5Checksum")]
    md5_checksum: Option<String>,
    #[serde(default, rename = "appProperties")]
    app_properties: Option<BTreeMap<String, String>>,
    #[serde(default)]
    parents: Vec<String>,
    #[serde(default)]
    trashed: bool,
    /// In the trash by a request for this object, and not only because
    /// a folder above it is there. Asked for where it is needed.
    #[serde(default, rename = "explicitlyTrashed")]
    explicitly_trashed: bool,
    #[serde(default, rename = "modifiedTime")]
    modified_time: Option<String>,
    #[serde(default, rename = "createdTime")]
    created_time: Option<String>,
    /// The id of the version that holds the name. Asked for where a
    /// check reads it ([`FILE_FIELDS_WITH_THE_VERSION`]).
    #[serde(default, rename = "headRevisionId")]
    head_revision_id: Option<String>,
    /// The name that Drive got the file under. A new name leaves it as it
    /// is. Asked for where it is needed.
    #[serde(default, rename = "originalFilename")]
    first_name: Option<String>,
    /// The file belongs to the account of the sign-in. Asked for where it is
    /// needed.
    #[serde(default, rename = "ownedByMe")]
    owned_by_me: Option<bool>,
    /// More people than the owner can open it, or a link does. Asked for where
    /// it is needed.
    #[serde(default)]
    shared: Option<bool>,
}

impl GdFile {
    /// The id of the version that holds the name, when the answer
    /// carried one.
    fn version_id(&self) -> Option<&str> {
        self.head_revision_id.as_deref().filter(|id| !id.is_empty())
    }

    /// The op-id tag that the last upload or move of Vapor left.
    fn tag(&self) -> Option<&str> {
        let properties = self.app_properties.as_ref()?;
        properties.get(OP_ID_PROPERTY).map(String::as_str)
    }

    /// Whether a move left that tag ([`OP_MOVED_PROPERTY`]).
    fn tag_is_of_a_move(&self) -> bool {
        let mark = self
            .app_properties
            .as_ref()
            .and_then(|properties| properties.get(OP_MOVED_PROPERTY));
        self.tag()
            .is_some_and(|tag| mark.is_some_and(|mark| *mark == moved_mark(tag)))
    }
}

#[derive(Debug, Deserialize)]
struct GdFileList {
    #[serde(default)]
    files: Vec<GdFile>,
    #[serde(default, rename = "nextPageToken")]
    next_page_token: Option<String>,
}

/// Who the sign-in is for: the user of `about`, read for the key of
/// its account and nothing else.
#[derive(Debug, Deserialize)]
struct GdAbout {
    #[serde(default)]
    user: Option<GdAboutUser>,
}

#[derive(Debug, Deserialize)]
struct GdAboutUser {
    #[serde(default, rename = "permissionId")]
    permission_id: Option<String>,
    #[serde(default, rename = "emailAddress")]
    email_address: Option<String>,
    #[serde(default, rename = "photoLink")]
    photo_link: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GdStartPageToken {
    #[serde(default, rename = "startPageToken")]
    start_page_token: String,
}

#[derive(Debug, Deserialize)]
struct GdChange {
    #[serde(default, rename = "fileId")]
    file_id: String,
    #[serde(default)]
    removed: bool,
    #[serde(default)]
    file: Option<GdFile>,
}

#[derive(Debug, Deserialize)]
struct GdChangeList {
    #[serde(default)]
    changes: Vec<GdChange>,
    #[serde(default, rename = "nextPageToken")]
    next_page_token: Option<String>,
    #[serde(default, rename = "newStartPageToken")]
    new_start_page_token: Option<String>,
}

macro_rules! file_fields {
    () => {
        "id,name,mimeType,size,md5Checksum,appProperties,parents,trashed,modifiedTime,createdTime"
    };
}

const FILE_FIELDS: &str = file_fields!();
/// The page of a folder is this and its id. A person opens it in a browser,
/// and Vapor never asks for it.
pub(crate) const FOLDER_PAGE: &str = "https://drive.google.com/drive/folders/";
/// The alias of the top of My Drive in a request. An answer names that
/// folder by its id.
const MY_DRIVE: &str = "root";
/// [`FILE_FIELDS`] and the id of the version that holds the name. The
/// check for a version that an upload replaced knows a version by its
/// id ([`ReplacedCheck`]), and the id comes in three answers that the
/// provider reads anyway: the last look of an overwrite at its file,
/// the answer of its commit, and the read of the file in the check. A
/// listing and the feed do not ask for it.
const FILE_FIELDS_WITH_THE_VERSION: &str = concat!(file_fields!(), ",headRevisionId");

/// One stored version of a file's content.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
struct GdRevision {
    #[serde(default)]
    id: String,
    #[serde(default, rename = "md5Checksum")]
    md5_checksum: Option<String>,
    #[serde(default, rename = "modifiedTime")]
    modified_time: Option<String>,
    #[serde(default)]
    size: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GdRevisionList {
    #[serde(default)]
    revisions: Vec<GdRevision>,
    #[serde(default, rename = "nextPageToken")]
    next_page_token: Option<String>,
}

const REVISION_FIELDS: &str = "nextPageToken,revisions(id,md5Checksum,modifiedTime,size)";
/// The most pages of a file's versions one check reads. Drive keeps
/// 100 versions of a file, 200 with the ones kept for good.
const REVISION_PAGES_MAX: usize = 5;

/// Work that keeps a version an upload replaced without having seen
/// it. Drive has no conditional write of content: the guard of an
/// upload is a read followed by a write, and a second device can write
/// between the two. Both writes then land, and the first is a version
/// of the file that no device holds under the name any more. Drive
/// still has it, as a stored version, and this work gives it a name of
/// its own.
#[derive(Clone, Debug)]
enum ReplacedWork {
    /// Read the versions of the file after a guarded upload of it
    /// landed ([`ReplacedCheck`]).
    Check,
    /// Copy one version into a file next to the one it belongs to.
    Copy(Box<RevisionCopy>),
}

/// The check that follows one guarded upload. It is also what the
/// daemon stores for the check, so that a daemon that stops before the
/// work ends does it after the next start ([`FollowUpRecord`]). It
/// holds ids, hashes, and the name of the file: no token and no
/// address of an upload session.
///
/// An upload reports the check two times. The first record goes out
/// before the commit, with the time of the last look at the file
/// (`looked_at_ms`): a daemon that stops while the commit is on its
/// way has stored it by then, unless the stop came in the same tick.
/// The second replaces the first when the answer of the commit is
/// back, with the time that the commit took.
///
/// A write that left no record at all gets the same check
/// ([`Provider::note_unrecorded_write`]): nobody measured its commit,
/// so [`UNRECORDED_COMMIT_TOOK`] stands for the time.
///
/// The check knows the two versions of the upload by their ids, where
/// an answer of Drive gave them, and by their content where none did:
/// a write whose answer did not come, a write that left no record, and
/// a record that a build from before the ids stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplacedCheck {
    /// The cloud root the upload wrote into. A provider that syncs
    /// another folder now writes nothing next to this file.
    root_id: String,
    file_id: String,
    /// The folder and the name that the file had at the upload. A
    /// copy of a replaced version goes there when the file has no
    /// place under the cloud root any more.
    parent_id: String,
    file_name: String,
    /// What the upload meant to replace.
    base_md5: String,
    /// What it wrote.
    own_md5: String,
    /// From the re-verification before the commit to the answer of the
    /// commit: the time in which another write could land unseen.
    commit_took_ms: u64,
    /// The tag the upload put on the file. A file that still has it
    /// was not written again by a device that runs Vapor.
    op_id: String,
    /// When the answer of the commit came, or did not come, in
    /// milliseconds since the Unix epoch. For a record from before the
    /// commit, when the upload last looked at the file.
    landed_at_ms: u64,
    /// Set in a record from before the commit, and in the one of a
    /// commit whose answer did not come: when Drive answered the last
    /// look at the file, on the clock of Drive. Nobody measured such a
    /// commit. In the first record, the time of the version that it wrote
    /// says how long it took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    looked_at_ms: Option<u64>,
    /// A time on the clock of this device after which the upload left:
    /// the time when the daemon recorded the upload, before it went
    /// out, or of the last look at the file when its answer carried no
    /// time. The check puts it on the clock of Drive with
    /// the time of its own answer. The version of the upload is dated
    /// after it, and the commit took at least the time from it to that
    /// version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sent_after_ms: Option<u64>,
    /// The id of the version that the upload meant to replace: the one
    /// that held the name at its last look at the file. The same
    /// content can be in the list of the versions more than one time,
    /// and the id names one of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_revision_id: Option<String>,
    /// The id of the version that the upload wrote, from the answer of
    /// its commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    own_revision_id: Option<String>,
    /// The upload got no answer, and the versions of the file hold none that it
    /// wrote. Drive can still make that write ([`LATE_WRITE_WITHIN`]). Until
    /// then the check asks for nothing, and the feed wakes it when it names the
    /// file ([`ReplacedState::waiting`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    late: Option<Box<LateWrite>>,
}

/// What a check knows of a write that Drive can make long after the upload was
/// given up.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LateWrite {
    /// The feed named the file since the last list: the write can be there.
    may_be_in: bool,
    /// When Drive gave the last list of versions, which did not hold the write, on
    /// the clock of Drive.
    listed_at_ms: Option<u64>,
    /// The time of the newest version in that list.
    newest_ms: Option<u64>,
    /// The ids of the last versions that this device wrote since. A late write that
    /// goes over one of them takes nothing away from another device, also after a
    /// stop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    own_since: Vec<String>,
    /// The ids of the versions that later tries of the same text wrote. None of them
    /// is the late write, however many saves came after it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    same_text: Vec<String>,
}

impl LateWrite {
    fn note_an_own_version(&mut self, id: &str, has_the_same_text: bool) {
        let ids = match has_the_same_text {
            true => &mut self.same_text,
            false => &mut self.own_since,
        };
        ids.retain(|known| known != id);
        ids.push(id.to_string());
        let too_many = ids.len().saturating_sub(OWN_VERSIONS_SINCE_MAX);
        ids.drain(..too_many);
    }
}

impl ReplacedCheck {
    /// This check, for the time in which it waits. `revisions` does not hold its
    /// write.
    fn waits_after(
        &self,
        revisions: &[GdRevision],
        own_writes: &[WrittenVersion<'_>],
        saves: &[WrittenVersion<'_>],
        drive_ahead_ms: Option<i64>,
    ) -> Self {
        let mut late = LateWrite {
            may_be_in: false,
            listed_at_ms: drive_ahead_ms
                .map(|ahead| epoch_millis_now().saturating_add_signed(ahead)),
            newest_ms: revisions.iter().filter_map(version_time_ms).max(),
            ..*self.late.clone().unwrap_or_default()
        };
        for revision in revisions {
            let has_the_same_text = revision.md5_checksum.as_deref() == Some(&self.own_md5);
            // The late write of another try is known too, and it is no save.
            if is_a_known_write(revision, if has_the_same_text { own_writes } else { saves }) {
                late.note_an_own_version(&revision.id, has_the_same_text);
            }
        }
        Self {
            late: Some(Box::new(late)),
            ..self.clone()
        }
    }

    /// Whether Drive makes the write of this check no more, at `now`.
    fn is_too_old_to_wait(&self, now: SystemTime) -> bool {
        let now_ms = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis());
        // A clock that was ahead gives no check more time.
        now_ms.abs_diff(u128::from(self.landed_at_ms)) > LATE_WRITE_WITHIN.as_millis()
    }

    /// What the upload meant to replace, as the check looks for it.
    fn base(&self) -> WrittenVersion<'_> {
        WrittenVersion {
            md5: &self.base_md5,
            id: self.base_revision_id.as_deref(),
        }
    }

    /// What the upload wrote, as the check looks for it.
    fn own(&self) -> WrittenVersion<'_> {
        WrittenVersion {
            md5: &self.own_md5,
            id: self.own_revision_id.as_deref(),
        }
    }
}

/// One of the two versions of an upload, as its check knows it: by its
/// content, and by its id when an answer of Drive gave one.
#[derive(Clone, Copy, Debug)]
struct WrittenVersion<'a> {
    md5: &'a str,
    id: Option<&'a str>,
}

impl WrittenVersion<'_> {
    /// Whether `revision` is this version. With an id, the id decides:
    /// another version with the same content is another write.
    fn is(&self, revision: &GdRevision) -> bool {
        match self.id {
            Some(id) => revision.id == id,
            None => revision.md5_checksum.as_deref() == Some(self.md5),
        }
    }
}

/// The check for a write whose outcome the daemon did not record
/// ([`Provider::note_unrecorded_write`]), when the provider did not
/// know the ids of the file as the daemon asked. The poll reads them
/// by the path and makes the check of a [`ReplacedCheck`] from there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplacedCheckAtPath {
    /// The cloud root the path is in.
    root_id: String,
    path: String,
    base_md5: String,
    own_md5: String,
    /// The tag that the write put on the file.
    op_id: String,
    /// When the daemon asked, in milliseconds since the Unix epoch.
    noted_at_ms: u64,
    /// [`ReplacedCheck::sent_after_ms`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sent_after_ms: Option<u64>,
}

/// What this provider gives the daemon to store
/// ([`Provider::take_follow_up_changes`]). The name of the variant is
/// in the stored text, so a record of a kind that this build does not
/// know is not taken back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum FollowUpRecord {
    ReplacedCheck(ReplacedCheck),
    ReplacedCheckAtPath(ReplacedCheckAtPath),
}

/// One record of each kind that this provider stores, with every field
/// set, as a test of the records of two providers needs them.
#[cfg(test)]
pub(crate) fn follow_up_records_of_each_kind(now_ms: u64) -> Vec<String> {
    let checks = [
        FollowUpRecord::ReplacedCheck(ReplacedCheck {
            root_id: "root-id".to_string(),
            file_id: "file-e".to_string(),
            parent_id: "folder-docs".to_string(),
            file_name: "e.txt".to_string(),
            base_md5: "5d41402abc4b2a76b9719d911017c592".to_string(),
            own_md5: "7d793037a0760186574b0282f2f435e7".to_string(),
            commit_took_ms: 20,
            op_id: "op-e".to_string(),
            landed_at_ms: now_ms,
            looked_at_ms: Some(now_ms),
            sent_after_ms: Some(now_ms),
            base_revision_id: Some("revision-1".to_string()),
            own_revision_id: Some("revision-2".to_string()),
            late: Some(Box::new(LateWrite {
                may_be_in: true,
                listed_at_ms: Some(now_ms),
                newest_ms: Some(now_ms),
                own_since: vec!["revision-3".to_string()],
                same_text: vec!["revision-4".to_string()],
            })),
        }),
        FollowUpRecord::ReplacedCheckAtPath(ReplacedCheckAtPath {
            root_id: "root-id".to_string(),
            path: "/docs/f.txt".to_string(),
            base_md5: "5d41402abc4b2a76b9719d911017c592".to_string(),
            own_md5: "7d793037a0760186574b0282f2f435e7".to_string(),
            op_id: "op-f".to_string(),
            noted_at_ms: now_ms,
            sent_after_ms: Some(now_ms),
        }),
    ];
    let mut records = deletions::records_of_each_kind(now_ms);
    records.push(moves::a_record(now_ms));
    records
        .into_iter()
        .chain(twins::records_of_each_kind(now_ms))
        .chain(
            checks
                .iter()
                .map(|check| serde_json::to_string(check).expect("a record serializes")),
        )
        .collect()
}

impl FollowUpRecord {
    fn root_id(&self) -> &str {
        match self {
            Self::ReplacedCheck(check) => &check.root_id,
            Self::ReplacedCheckAtPath(check) => &check.root_id,
        }
    }

    /// The name of the file, for a line of the log.
    fn file_name(&self) -> &str {
        match self {
            Self::ReplacedCheck(check) => &check.file_name,
            Self::ReplacedCheckAtPath(check) => &check.path,
        }
    }

    /// The time the age of the check counts from.
    fn since_ms(&self) -> u64 {
        match self {
            Self::ReplacedCheck(check) => check.landed_at_ms,
            Self::ReplacedCheckAtPath(check) => check.noted_at_ms,
        }
    }

    /// Whether the check is older than Drive keeps the versions it
    /// would read ([`REPLACED_CHECK_MAX_AGE`]). A time that far ahead
    /// of the clock, or one that is no time at all, is no better: the
    /// record came from a clock that was wrong or from a damaged
    /// entry, and its age would never run out.
    fn is_out_of_date(&self, now: SystemTime) -> bool {
        let Some(since) =
            SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(self.since_ms()))
        else {
            return true;
        };
        let apart = match now.duration_since(since) {
            Ok(age) => age,
            Err(ahead) => ahead.duration(),
        };
        apart > REPLACED_CHECK_MAX_AGE
    }

    /// Whether `other` is the check for the same write: the same file,
    /// the same base, and the same content over it. A check that knows
    /// its file by the id and one that knows it by the path are never
    /// the same here. The poll finds the copy that the first of them
    /// made, and makes no second one.
    fn is_for_the_write_of(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::ReplacedCheck(one), Self::ReplacedCheck(two)) => {
                (&one.root_id, &one.file_id, &one.base_md5, &one.own_md5)
                    == (&two.root_id, &two.file_id, &two.base_md5, &two.own_md5)
            }
            (Self::ReplacedCheckAtPath(one), Self::ReplacedCheckAtPath(two)) => {
                (&one.root_id, &one.path, &one.base_md5, &one.own_md5)
                    == (&two.root_id, &two.path, &two.base_md5, &two.own_md5)
            }
            _ => false,
        }
    }

    /// Whether `other` is a check for the same file. A check that
    /// knows its file by the id and one that knows it by the path are
    /// never the same here.
    fn is_for_the_file_of(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::ReplacedCheck(one), Self::ReplacedCheck(two)) => {
                (&one.root_id, &one.file_id) == (&two.root_id, &two.file_id)
            }
            (Self::ReplacedCheckAtPath(one), Self::ReplacedCheckAtPath(two)) => {
                (&one.root_id, &one.path) == (&two.root_id, &two.path)
            }
            _ => false,
        }
    }
}

/// A check and its stored text. Each piece of work carries the one it
/// is, or the one it follows from: the record ends when the last piece
/// does.
#[derive(Debug)]
struct ReplacedOrigin {
    check: FollowUpRecord,
    record: String,
    /// When a poll of this run first read the versions of the file and
    /// found none that the upload wrote, on the clock that does not
    /// jump ([`OWN_VERSION_LISTED_WITHIN`]).
    first_read_without_the_upload: std::sync::OnceLock<std::time::Instant>,
}

impl ReplacedOrigin {
    fn new(check: FollowUpRecord) -> Self {
        let record = serde_json::to_string(&check).expect("a check serializes");
        Self {
            check,
            record,
            first_read_without_the_upload: std::sync::OnceLock::new(),
        }
    }

    /// The check of a stored record, or the record when this build
    /// cannot read it. The text is kept as it came: the daemon finds
    /// its entry by it.
    fn from_record(record: String) -> Result<Self, String> {
        match serde_json::from_str(&record) {
            Ok(check) => Ok(Self {
                check,
                record,
                first_read_without_the_upload: std::sync::OnceLock::new(),
            }),
            Err(_) => Err(record),
        }
    }
}

/// One piece of [`ReplacedWork`] in the line, with the tries it has
/// had.
#[derive(Clone, Debug)]
struct ReplacedEntry {
    origin: Arc<ReplacedOrigin>,
    work: ReplacedWork,
    attempts: u32,
}

/// The work for replaced versions that is left, and what the daemon
/// has not been told about it yet. One lock holds both, so a record
/// is reported as started before a poll can report it as finished.
#[derive(Debug, Default)]
struct ReplacedState {
    queue: std::collections::VecDeque<ReplacedEntry>,
    changes: Vec<FollowUpChange>,
    /// The check whose piece a poll took out of the line and works on.
    running: Option<Arc<ReplacedOrigin>>,
    /// The check whose copy the engine runs as a transfer
    /// ([`Provider::take_owed_transfer`]). One copy is out at a time.
    copying: Option<Arc<ReplacedOrigin>>,
    /// The checks whose write Drive can still make. They are not in
    /// the line: they hold up no other check, and they ask for nothing.
    waiting: Vec<WaitingCheck>,
}

#[derive(Debug)]
struct WaitingCheck {
    check: ReplacedCheck,
    record: String,
    /// When the feed named the file, on the clock that does not jump.
    named_at: Option<std::time::Instant>,
}

impl WaitingCheck {
    fn is_named(&mut self) {
        self.check.late.get_or_insert_default().may_be_in = true;
        self.named_at.get_or_insert_with(crate::time::instant);
    }
}

impl ReplacedState {
    /// Puts `check` among the ones that wait, in place of its stored `record`.
    fn wait_for_the_feed(&mut self, check: ReplacedCheck, record: &str) {
        let new = ReplacedOrigin::new(FollowUpRecord::ReplacedCheck(check.clone())).record;
        self.replace_the_record(record, &new);
        self.waiting.push(WaitingCheck {
            check,
            record: new,
            named_at: None,
        });
        if self.waiting.len() > WAITING_CHECKS_MAX {
            // One that the feed named is the most likely to have its write.
            let oldest = (0..self.waiting.len()).min_by_key(|at| {
                let entry = &self.waiting[*at];
                (entry.named_at.is_some(), entry.check.landed_at_ms)
            });
            let oldest = oldest.map(|at| self.waiting.remove(at));
            (self.changes).extend(oldest.map(|oldest| FollowUpChange::Finished(oldest.record)));
        }
    }

    /// The daemon hears of the new record first: whenever it stops between the
    /// two, it holds one.
    fn replace_the_record(&mut self, old: &str, new: &str) {
        if old != new {
            let [old, new] = [old, new].map(str::to_string);
            self.changes.push(FollowUpChange::Started(new));
            self.changes.push(FollowUpChange::Finished(old));
        }
    }

    /// Changes each waiting check that `which` names, and its stored record.
    /// Returns whether there is one.
    fn change_waiting(
        &mut self,
        which: impl Fn(&ReplacedCheck) -> bool,
        change: impl Fn(&mut WaitingCheck),
    ) -> bool {
        let mut found = false;
        let mut waiting = std::mem::take(&mut self.waiting);
        for entry in waiting.iter_mut().filter(|entry| which(&entry.check)) {
            found = true;
            change(entry);
            let check = FollowUpRecord::ReplacedCheck(entry.check.clone());
            let new = ReplacedOrigin::new(check).record;
            self.replace_the_record(&entry.record, &new);
            entry.record = new;
        }
        self.waiting = waiting;
        found
    }

    /// Whether another upload of the same text into the same file got no answer
    /// either, and its check has not ended.
    fn has_another_try_of(&self, check: &ReplacedCheck) -> bool {
        let in_the_line = self
            .queue
            .iter()
            .filter_map(|entry| match &entry.origin.check {
                FollowUpRecord::ReplacedCheck(check) => Some(check),
                FollowUpRecord::ReplacedCheckAtPath(_) => None,
            });
        let waiting = self.waiting.iter().map(|entry| &entry.check);
        in_the_line.chain(waiting).any(|other| {
            other.file_id == check.file_id
                && other.own_md5 == check.own_md5
                && other.op_id != check.op_id
                && other.own_revision_id.is_none()
        })
    }

    /// Takes up the waiting checks whose file the feed named, once the engine had
    /// its time. One whose write Drive makes no more looks one last time in the same
    /// way: this device can have been away. Returns the file and the content of the
    /// write of each of them.
    fn take_up_the_waiting(
        &mut self,
        engine_repairs_within: Duration,
        now: SystemTime,
    ) -> Vec<(String, String)> {
        let mut known = Vec::new();
        let mut waiting = std::mem::take(&mut self.waiting);
        waiting.retain_mut(|entry| {
            if entry.check.is_too_old_to_wait(now) {
                entry.named_at.get_or_insert_with(crate::time::instant);
            }
            let is_due = |at: std::time::Instant| crate::time::since(at) >= engine_repairs_within;
            if !entry.named_at.is_some_and(is_due) {
                return true;
            }
            known.push((entry.check.file_id.clone(), entry.check.own_md5.clone()));
            let check = FollowUpRecord::ReplacedCheck(entry.check.clone());
            self.queue.push_back(ReplacedEntry {
                origin: Arc::new(ReplacedOrigin::new(check)),
                work: ReplacedWork::Check,
                attempts: 0,
            });
            false
        });
        self.waiting = waiting;
        known
    }

    /// Whether a check for the write of `check` has not ended yet: one
    /// in the line, the one a poll works on, or the one whose copy is
    /// out.
    fn owes_the_check_of(&self, check: &FollowUpRecord) -> bool {
        self.queue
            .iter()
            .map(|entry| &entry.origin)
            .chain(&self.running)
            .chain(&self.copying)
            .any(|origin| origin.check.is_for_the_write_of(check))
    }

    /// Takes the next check out of the line. A check waits behind a
    /// copy of the same file: the copy is of an earlier save, and its
    /// record must not end after the record of a later one.
    fn next_check(&mut self) -> Option<ReplacedEntry> {
        let mut copied: Vec<&FollowUpRecord> =
            self.copying.iter().map(|origin| &origin.check).collect();
        let mut next = None;
        for (index, entry) in self.queue.iter().enumerate() {
            let of_a_copied_file = copied
                .iter()
                .any(|check| check.is_for_the_file_of(&entry.origin.check));
            match entry.work {
                ReplacedWork::Copy(_) => copied.push(&entry.origin.check),
                ReplacedWork::Check if !of_a_copied_file => {
                    next = Some(index);
                    break;
                }
                ReplacedWork::Check => {}
            }
        }
        self.queue.remove(next?)
    }

    /// Takes the next copy out of the line, when no copy is out and no
    /// earlier piece of the same file waits or runs.
    fn next_copy(&mut self) -> Option<ReplacedEntry> {
        if self.copying.is_some() {
            return None;
        }
        let mut before: Vec<&FollowUpRecord> =
            self.running.iter().map(|origin| &origin.check).collect();
        let mut next = None;
        for (index, entry) in self.queue.iter().enumerate() {
            let after_a_piece_of_its_file = before
                .iter()
                .any(|check| check.is_for_the_file_of(&entry.origin.check));
            if matches!(entry.work, ReplacedWork::Copy(_)) && !after_a_piece_of_its_file {
                next = Some(index);
                break;
            }
            before.push(&entry.origin.check);
        }
        let entry = self.queue.remove(next?)?;
        self.copying = Some(entry.origin.clone());
        Some(entry)
    }

    /// Puts back the pieces that follow a piece of `origin`, and ends
    /// its record when nothing of the check is left. The caller has
    /// cleared the piece from `running` or `copying`.
    fn put_back(&mut self, origin: &Arc<ReplacedOrigin>, pieces: Vec<ReplacedEntry>, waits: bool) {
        if waits {
            self.put_at_the_end(pieces);
        } else {
            for entry in pieces.into_iter().rev() {
                self.queue.push_front(entry);
            }
        }
        // The last piece of a check ended: the daemon forgets the
        // record. A daemon that stopped before this line does the
        // check again, and finds the copies that are there.
        let left = self
            .queue
            .iter()
            .map(|entry| &entry.origin)
            .chain(&self.running)
            .chain(&self.copying)
            .any(|other| Arc::ptr_eq(other, origin));
        if !left {
            self.changes
                .push(FollowUpChange::Finished(origin.record.clone()));
        }
    }

    /// Puts pieces that wait for a later poll at the end of the line,
    /// and behind them every piece for the same file that the line
    /// holds. The checks of one file keep their order that way. A
    /// check knows the saves of this device by the records of the
    /// checks that are still owed: if the check of a later save ended
    /// first, a stop of the daemon would leave the earlier check
    /// alone, and it would read that later save as a write of another
    /// device.
    fn put_at_the_end(&mut self, waiting: Vec<ReplacedEntry>) {
        let Some(check) = waiting.first().map(|entry| entry.origin.clone()) else {
            return;
        };
        let (of_the_file, others): (Vec<ReplacedEntry>, Vec<ReplacedEntry>) = self
            .queue
            .drain(..)
            .partition(|entry| entry.origin.check.is_for_the_file_of(&check.check));
        self.queue.extend(others);
        self.queue.extend(waiting);
        self.queue.extend(of_the_file);
    }
}

#[derive(Clone, Debug)]
struct RevisionCopy {
    file_id: String,
    revision: GdRevision,
    /// The folder and the name that the file had at the upload.
    parent_id: String,
    file_name: String,
    /// What the check read of the file a moment ago: its name, its
    /// folder, and whether it is in the trash. The copy goes by it. A
    /// copy that is tried again reads the file again.
    file_now: Option<GdFile>,
    /// Where the copy goes, chosen when it starts. It stands for as
    /// long as the copy has a session.
    target: Option<CopyTarget>,
    /// The resumable session of the copy and how far it is, for a
    /// version too large for one request.
    upload: Option<(String, u64)>,
}

impl RevisionCopy {
    fn size(&self) -> u64 {
        self.revision
            .size
            .as_deref()
            .and_then(|size| size.parse().ok())
            .unwrap_or(0)
    }

    /// How many bytes the resumable session of the copy has taken.
    fn sent(&self) -> u64 {
        self.upload.as_ref().map_or(0, |(_, sent)| *sent)
    }
}

/// The copy of a version that an upload replaced unseen, as a transfer
/// that the engine runs ([`Provider::take_owed_transfer`]). A step is
/// one step of [`GoogleDriveProvider::advance_revision_copy`]: the whole
/// copy for a version that fits one request, else one chunk of no more
/// than the step may move.
struct RevisionCopySession {
    provider: Arc<GoogleDriveProvider>,
    /// The piece, until it ends or goes back to the line.
    entry: Option<ReplacedEntry>,
}

impl RevisionCopySession {
    fn copy(&self) -> Option<&RevisionCopy> {
        match &self.entry.as_ref()?.work {
            ReplacedWork::Copy(copy) => Some(copy),
            ReplacedWork::Check => None,
        }
    }

    /// Hands the piece back to the line with `pieces` in its place, and
    /// ends the record of its check when nothing of it is left.
    fn give_back(&mut self, pieces: Vec<(ReplacedWork, u32)>, waits: bool) {
        let Some(entry) = self.entry.take() else {
            return;
        };
        let mut state = self
            .provider
            .replaced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.copying = None;
        let pieces = pieces
            .into_iter()
            .map(|(work, attempts)| ReplacedEntry {
                origin: entry.origin.clone(),
                work,
                attempts,
            })
            .collect();
        state.put_back(&entry.origin, pieces, waits);
    }
}

impl TransferSession for RevisionCopySession {
    fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
        let Some(ReplacedEntry {
            origin,
            work,
            attempts,
        }) = self.entry.clone()
        else {
            return Err(ProviderError::permanent("the copy has ended"));
        };
        let sent_before = self.copy().map_or(0, RevisionCopy::sent);
        match self
            .provider
            .advance_replaced_work(&origin, work.clone(), max_bytes)
        {
            Ok(Advance::Then(mut next)) => match (next.pop(), next.is_empty()) {
                (Some(ReplacedWork::Copy(copy)), true) => {
                    let moved = copy.sent().saturating_sub(sent_before);
                    if let Some(entry) = self.entry.as_mut() {
                        entry.work = ReplacedWork::Copy(copy);
                    }
                    Ok(TransferStep::Progressed {
                        bytes_transferred: moved,
                    })
                }
                _ => {
                    let outcome = TransferOutcome {
                        bytes_total: self.copy().map_or(0, RevisionCopy::size),
                        content_hash: self
                            .copy()
                            .and_then(|copy| copy.revision.md5_checksum.clone())
                            .unwrap_or_default(),
                        remote_modified_at: None,
                        remote_id: None,
                        folder_ids: Vec::new(),
                        left_its_name: false,
                    };
                    self.give_back(Vec::new(), false);
                    Ok(TransferStep::Completed(outcome))
                }
            },
            // A copy has nothing to wait for. It goes to the end of the
            // line like a piece that failed.
            Ok(Advance::Later | Advance::Waits(_)) => {
                self.give_back(vec![(work, attempts)], true);
                Err(ProviderError::transient(
                    "the copy of a replaced version waits for a later turn",
                ))
            }
            Err(error) => {
                let waits = error.kind != vapor_shared::ProviderErrorKind::NotFound;
                let again =
                    self.provider
                        .after_a_failed_piece(&origin, work, attempts, error.clone());
                self.give_back(again.into_iter().collect(), waits);
                Err(error)
            }
        }
    }

    fn step_bytes(&self) -> u64 {
        match self.copy() {
            Some(copy) if copy.size() <= SIMPLE_UPLOAD_MAX_BYTES => copy.size().max(1),
            _ => CHUNK_START,
        }
    }

    fn remaining_bytes(&self) -> Option<u64> {
        self.copy()
            .map(|copy| copy.size().saturating_sub(copy.sent()).max(1))
    }

    /// The copy goes back to the front of the line as far as it got: a
    /// held or cancelled transfer is no failure, and its session stays
    /// open at Drive.
    fn abort(&mut self) {
        if let Some(entry) = self.entry.clone() {
            self.give_back(vec![(entry.work, entry.attempts)], false);
        }
    }
}

impl Drop for RevisionCopySession {
    fn drop(&mut self) {
        self.abort();
    }
}

/// The place and the name of the copy of a version.
#[derive(Clone, Debug)]
struct CopyTarget {
    parent_id: String,
    /// The name of the file that the copy is named after.
    file_name: String,
    /// The name of the copy.
    name: String,
}

/// Whether `revision` is the version that the upload `own` wrote. An upload with no
/// answer goes by its content, and another upload of this device can have sent the
/// same content: the ids that this device knows tell the two apart.
fn is_the_write_of(
    own: WrittenVersion<'_>,
    revision: &GdRevision,
    own_writes: &[WrittenVersion<'_>],
) -> bool {
    own.is(revision) && !(own.id.is_none() && is_a_known_write(revision, own_writes))
}

/// The versions that the write `own`, which got no answer, can have gone over when
/// Drive made it late. A write goes over one version: the one that had the name at
/// that moment.
///
/// - Drive dated the write when it made it. That version is the one right before it.
/// - Drive dated the write when it had the bytes, long before it made it. A list
///   that did not hold the write yet says so. Each version that is as new as the
///   newest one of that list can be the one then.
///
/// `can_be_missing` says of a version whether it can be on no side then.
fn versions_under_a_late_write(
    revisions: &[GdRevision],
    own: &GdRevision,
    late: Option<&LateWrite>,
    left_after: Option<u64>,
    is_the_base: impl Fn(&GdRevision) -> bool,
    can_be_missing: impl Fn(&GdRevision) -> bool,
) -> Vec<GdRevision> {
    let is_not_before = |revision: &GdRevision, since: Option<u64>| {
        let at = version_time_ms(revision);
        at.zip(since).is_some_and(|(at, since)| at >= since)
    };
    let slack = u64::try_from(REPLACED_VERSION_SLACK_BEFORE.as_millis()).unwrap_or(u64::MAX);
    let since_the_look = left_after.map(|at| at.saturating_sub(slack));
    let own_at = revisions.iter().position(|revision| revision.id == own.id);
    // With no time of the look, what is listed after the base is no history.
    let right_before = own_at.and_then(|at| {
        let revision = revisions[..at].last()?;
        let is_no_history = match since_the_look {
            Some(_) => is_not_before(revision, since_the_look),
            None => revisions[..at - 1].iter().any(&is_the_base),
        };
        is_no_history.then_some(revision)
    });
    let made_after_a_list = late.filter(|late| !is_not_before(own, late.listed_at_ms));
    let since_the_list = revisions.iter().filter(|revision| {
        made_after_a_list.is_some_and(|late| is_not_before(revision, late.newest_ms))
    });
    let mut under: Vec<GdRevision> = Vec::new();
    for revision in since_the_list.chain(right_before) {
        if can_be_missing(revision) && !under.iter().any(|known| known.id == revision.id) {
            under.push(revision.clone());
        }
    }
    under
}

/// Whether `revision` is one of `writes`, by its id.
fn is_a_known_write(revision: &GdRevision, writes: &[WrittenVersion<'_>]) -> bool {
    writes
        .iter()
        .any(|write| write.id == Some(revision.id.as_str()))
}

/// What one piece of [`ReplacedWork`] leaves to do.
enum Advance {
    /// The piece ended, and these pieces follow it.
    Then(Vec<ReplacedWork>),
    /// The write of the check is not in the list of versions and can come late:
    /// the check waits for the feed.
    Waits(Box<ReplacedCheck>),
    /// The piece cannot be done yet, and nothing failed: it is asked
    /// again at a later poll.
    Later,
}

impl Advance {
    fn done() -> Self {
        Self::Then(Vec::new())
    }
}

/// How many times one piece of that work is tried after a failure that
/// time alone does not mend, before it is given up with a warning that
/// says where the version is. A cloud that cannot be reached, a rate
/// limit, and a sign-in that is needed spend none: the work waits for
/// as long as they last.
const REPLACED_WORK_ATTEMPTS: u32 = 20;
/// The most checks one poll reads: the poll is the feed, and it must
/// stay quick. A check is one request or two. A copy moves bytes, and
/// the engine runs it as a transfer ([`Provider::take_owed_transfer`]).
const REPLACED_WORK_PER_POLL: usize = 8;
/// How long a check stays worth making. Drive can remove a version
/// that is older than 30 days, so a check of that age finds nothing it
/// could keep. This is also what ends a check that can never be made:
/// a sign-in that never comes back spends none of its tries.
const REPLACED_CHECK_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Room on top of what the time of a commit says about the versions
/// another device wrote at the same moment. A version that the upload
/// replaced was committed after the upload last looked at the file, and
/// Drive gives a version its time when its bytes are in, some time
/// before it commits the write: about a second for a small file.
const REPLACED_VERSION_SLACK_BEFORE: Duration = Duration::from_secs(30);
/// A version that carries a later time than the upload's own and was
/// replaced by it got that time before the upload committed. This is
/// room for the clocks of Drive only: each second of it is a second in
/// which the next save of another device reads as a write of this
/// moment.
const REPLACED_VERSION_SLACK_AFTER: Duration = Duration::from_secs(1);
/// What stands for the time of a commit that left no record at all
/// ([`Provider::note_unrecorded_write`]). An upload reports its check
/// before the commit goes out, and the daemon stores the record in the
/// tick that ends next. A write that landed and left no record had
/// all its bytes out before that tick ended, so its body did not wait
/// on a slow link. With the test account, the slowest of 99 commits
/// over a fast link took 3.0 seconds from the last look at the file
/// to the answer, for bodies from 100 bytes to 8 MiB. The rest of
/// this time is room for a tick that ends late.
const UNRECORDED_COMMIT_TOOK: Duration = Duration::from_secs(10);

fn unrecorded_commit_took_ms() -> u64 {
    u64::try_from(UNRECORDED_COMMIT_TOOK.as_millis()).unwrap_or(u64::MAX)
}

/// How long after the time of its version a commit can still be on
/// its way. Drive gives a version its time when the last byte of the
/// body is in, and answers the commit about a second later: 0.8 to
/// 1.0 seconds in the runs with the test account, for a body that
/// took 30 and 90 seconds to send. It counts for a commit that
/// nobody measured to its end ([`CommitSpan::Since`]).
const COMMIT_AFTER_ITS_BYTES: Duration = Duration::from_secs(3);

/// How long the list of a file's versions may be behind a write. A
/// check that finds no version of its upload in the list asks again
/// at later polls, and ends when a read that came this long after the
/// first one still finds none: the write did not land. The time runs
/// from that first read, on the clock that does not jump, because the
/// time of the write is no measure of it: a slow commit lands long
/// after its record was made. In the runs with the test account the
/// list was never behind: 166 reads, each sent the moment the answer
/// of a commit was back, held the version of that commit. The slowest
/// of those reads took 1.7 seconds, and this is room on top of it.
const OWN_VERSION_LISTED_WITHIN: Duration = Duration::from_secs(10);

/// How long after an upload that got no answer Drive can still make its write.
const LATE_WRITE_WITHIN: Duration =
    Duration::from_millis(vapor_shared::constants::state::REQUEST_LANDS_WITHIN_MILLIS);
/// How long a waiting check gives the engine after the feed named the file. The
/// engine sees the late write too. When it has the version that the write went
/// over, it puts that one back, and nothing is left to keep.
const ENGINE_REPAIRS_WITHIN: Duration = Duration::from_secs(60);
/// How many checks wait at most. A stop that cuts an upload before its commit
/// leaves one, and most of them never get a write.
const WAITING_CHECKS_MAX: usize = 256;
/// How many ids of later versions of this device a waiting check keeps.
const OWN_VERSIONS_SINCE_MAX: usize = 4;

/// When Drive answered the last look of an upload at a file, and on
/// which clock.
#[derive(Clone, Copy, Debug)]
enum LookTime {
    /// The time in the answer, on the clock that dates the versions,
    /// in milliseconds since the Unix epoch.
    Drive(u64),
    /// The time of this device: the answer carried none.
    Device(u64),
}

/// What a check knows of the time that its commit took.
#[derive(Clone, Copy, Debug)]
enum CommitSpan {
    /// The upload measured it, from its last look at the file to the
    /// answer of its write.
    Took(Duration),
    /// Nobody measured it to its end. The last look at the file was
    /// answered at this time, in milliseconds since the Unix epoch,
    /// and the version of the upload carries the time at which its
    /// bytes were in.
    Since(u64),
}

/// Whether a name in Drive can be one segment of a sync path.
fn is_a_path_segment(name: &str) -> bool {
    RemotePath::root().join(name).is_ok()
}

/// The time of the clock in milliseconds since the Unix epoch.
fn epoch_millis_now() -> u64 {
    crate::deletion_checks::millis_of(crate::time::wall())
}

/// How many uploads this provider remembers as its own
/// ([`GoogleDriveProvider::own_writes`]).
const OWN_WRITES_MAX: usize = 512;
/// How many moves of this provider it remembers
/// ([`GoogleDriveProvider::own_moves`]).
const OWN_MOVES_MAX: usize = 512;

/// One upload that this provider made: the file, what it wrote, and
/// the id of the version when the answer of the commit gave one.
#[derive(Clone, Debug, PartialEq)]
struct OwnWrite {
    file_id: String,
    md5: String,
    revision_id: Option<String>,
    /// The upload with no answer whose check found this version.
    found_for: Option<String>,
}

impl OwnWrite {
    fn version(&self) -> WrittenVersion<'_> {
        WrittenVersion {
            md5: &self.md5,
            id: self.revision_id.as_deref(),
        }
    }
}

/// What the versions of a file say about the moment of a guarded
/// upload of it.
#[derive(Debug, Default, PartialEq, Eq)]
struct SameMoment {
    /// The version the upload wrote.
    own: Option<GdRevision>,
    /// The versions another writer put in at that moment. One of them
    /// can hold the name; each of the others is on no device under the
    /// name any more.
    others: Vec<GdRevision>,
    /// The versions of that moment that hold the content of the base
    /// and are not the base: another writer put that content back.
    /// Only a check that knows the base by its id finds them. The
    /// upload meant to replace that content, so none of them is kept
    /// as a copy, but for the one that a late write went over
    /// ([`versions_under_a_late_write`]). One of them can hold the name,
    /// and then the upload's own version was replaced unseen.
    base_again: Vec<GdRevision>,
}

impl SameMoment {
    /// Adds versions that another writer made, each one time.
    fn add(&mut self, others: impl IntoIterator<Item = GdRevision>) {
        for revision in others {
            if !self.others.iter().any(|known| known.id == revision.id) {
                self.others.push(revision);
            }
        }
    }

    /// Whether the list shows no write of another writer at that
    /// moment: nothing was replaced unseen.
    fn has_one_writer(&self) -> bool {
        self.others.is_empty() && self.base_again.is_empty()
    }

    /// The versions to keep as copies, given the version that holds
    /// the name now: its content, and its id when the read of the file
    /// gave one. With an id, the id says which version that is: the
    /// same content can be a write of this moment and a write of a
    /// later day.
    ///
    /// Which of the writes of one moment holds the name is not in the
    /// list of the versions: the one that committed last does, and it
    /// can carry the older time. That one is not lost. Every other
    /// write of another device is.
    ///
    /// The upload's own version is lost too when another write of that
    /// moment holds the name. The device that wrote the head keeps it,
    /// when that device runs Vapor: its upload put its own tag on the
    /// file. `no_other_upload_tagged_the_head` says that no such tag
    /// is there: the file still has the tag of this upload, or a tag
    /// that a move put on it. The head then came from a program that
    /// does not check what it replaces, or nothing says who wrote it,
    /// and nobody else is known to keep this version.
    ///
    /// A version of that moment with the content of the base can hold
    /// the name too. No upload of a device that runs Vapor writes the
    /// content that it found, so the upload that wrote that version did
    /// not start from the base: its check looks at another moment and
    /// keeps nothing of this one. The upload's own version is kept,
    /// whatever tag the file has.
    ///
    /// The name can also hold a version that is not of this moment: the
    /// check ran late, and a later write is there. Nothing says which
    /// write of the moment that one replaced, so each of them is kept,
    /// the upload's own too. One of those copies is then of a version
    /// that its next writer saw. Only another writer in the moment
    /// leads here: with no such version, nothing is kept.
    ///
    /// A version whose content is under the name is never kept,
    /// whichever version holds the name: nothing of it is missing.
    fn into_kept(
        self,
        head_md5: Option<&str>,
        head_revision_id: Option<&str>,
        no_other_upload_tagged_the_head: bool,
    ) -> Vec<GdRevision> {
        let holds_the_name = |revision: &GdRevision| match head_revision_id {
            Some(id) => revision.id == id,
            None => head_md5.is_some_and(|head| revision.md5_checksum.as_deref() == Some(head)),
        };
        let content_is_under_the_name = |revision: &GdRevision| {
            head_md5.is_some_and(|head| revision.md5_checksum.as_deref() == Some(head))
        };
        let another_writer_wrote_then = !self.has_one_writer();
        let another_write_holds_the_name = self.others.iter().any(holds_the_name);
        let the_base_put_back_holds_the_name = self.base_again.iter().any(holds_the_name);
        let own_holds_the_name = self.own.as_ref().is_some_and(holds_the_name);
        let the_read_named_a_version = head_md5.is_some() || head_revision_id.is_some();
        let a_later_write_holds_the_name = the_read_named_a_version
            && !another_write_holds_the_name
            && !the_base_put_back_holds_the_name
            && !own_holds_the_name;
        let nobody_else_keeps_the_own_version = (another_write_holds_the_name
            && no_other_upload_tagged_the_head)
            || the_base_put_back_holds_the_name
            || a_later_write_holds_the_name;
        let mut keep: Vec<GdRevision> = Vec::new();
        for revision in self.others {
            if content_is_under_the_name(&revision) {
                continue;
            }
            // One content gets one copy, of the version listed last.
            keep.retain(|earlier| earlier.md5_checksum != revision.md5_checksum);
            keep.push(revision);
        }
        if another_writer_wrote_then
            && nobody_else_keeps_the_own_version
            && let Some(own) = self.own
            && !content_is_under_the_name(&own)
        {
            keep.push(own);
        }
        keep
    }
}

/// Reads the list of a file's versions after a guarded upload of it:
/// `base` is what the upload meant to replace, `own` what it wrote,
/// and `commit` what is known of the time from its last look at the
/// file to the answer of its write. `own_writes` holds the other
/// uploads of this file that this provider made: its next save is no
/// write of another device, however soon it came. A version with the
/// content of the upload is not listed: nothing of it is missing.
///
/// A version with an id is that version and no other one. A version
/// that the check knows by its content alone is the last one listed
/// with that content, for the upload, and every one with that content,
/// for the base and for the other uploads of this device.
///
/// The answer holds no version of the upload when the list cannot say
/// what the upload replaced: it has no version of the upload, or none
/// of the base.
fn versions_of_the_same_moment(
    revisions: &[GdRevision],
    base: WrittenVersion<'_>,
    own: WrittenVersion<'_>,
    commit: CommitSpan,
    own_writes: &[WrittenVersion<'_>],
) -> SameMoment {
    // Drive lists the versions by their times, oldest first, and by
    // nothing else: no field of a version and no order of the ids says
    // when Drive committed it. A version gets the time at which Drive
    // had its bytes, or the time its writer set (Drive for desktop
    // sets the time the file has on its disk).
    let md5 = |revision: &GdRevision| revision.md5_checksum.clone().unwrap_or_default();
    let time_ms = |revision: &GdRevision| version_time_ms(revision).map(u128::from);
    let is_own = |revision: &GdRevision| is_the_write_of(own, revision, own_writes);
    let Some(own_at) = revisions.iter().rposition(is_own) else {
        return SameMoment::default();
    };
    // The base is listed before the upload when Drive gave both their
    // times. A base that its writer dated after the upload (a clock
    // that is ahead) is listed after it: its place then says nothing,
    // and the times alone decide. With no version of the base in the
    // list (Drive dropped it), the list cannot say what came after it.
    let base_before = revisions[..own_at]
        .iter()
        .rposition(|revision| base.is(revision));
    if base_before.is_none()
        && !revisions[own_at + 1..]
            .iter()
            .any(|revision| base.is(revision))
    {
        return SameMoment::default();
    }
    // The place in the list is not enough. When the base carries a
    // time its writer set, every version Drive stored before it is
    // listed after it; and of two writes of one moment, the one that
    // committed second can carry the older time. The times bound the
    // moment: a write that the upload did not see was committed inside
    // the time of the commit, so its time is at most that long after
    // the time of the upload's own version, and not much longer before
    // it.
    let own_ms = time_ms(&revisions[own_at]);
    let took = match commit {
        CommitSpan::Took(took) => took.as_millis(),
        // The time of the look is on the clock of Drive when the answer
        // carried one, and on the clock of this device when it did
        // not. A device clock that is ahead puts the look after the
        // version, and the time between them is then worth nothing: at
        // the least, the commit counts as one that left no record.
        CommitSpan::Since(looked_at_ms) => UNRECORDED_COMMIT_TOOK.as_millis().max(
            own_ms.map_or(0, |own| own.saturating_sub(u128::from(looked_at_ms)))
                + COMMIT_AFTER_ITS_BYTES.as_millis(),
        ),
    };
    let of_the_moment = |revision: &GdRevision| match (own_ms, time_ms(revision)) {
        (Some(own), Some(at)) => {
            at + 2 * took + REPLACED_VERSION_SLACK_BEFORE.as_millis() >= own
                && at <= own + took + REPLACED_VERSION_SLACK_AFTER.as_millis()
        }
        _ => true,
    };
    let mut moment = SameMoment {
        own: Some(revisions[own_at].clone()),
        ..SameMoment::default()
    };
    for (index, revision) in revisions.iter().enumerate() {
        let content = md5(revision);
        if base_before.is_some_and(|base| index <= base)
            || index == own_at
            || content.is_empty()
            || base.is(revision)
            || content == own.md5
            || own_writes.iter().any(|write| write.is(revision))
            || !of_the_moment(revision)
        {
            continue;
        }
        // The content of the base under another id: only a check that
        // knows the base by its id comes here with it.
        if content == base.md5 {
            moment.base_again.push(revision.clone());
        } else {
            moment.others.push(revision.clone());
        }
    }
    moment
}

/// The time of a version in milliseconds since the Unix epoch, on the
/// clock of Drive or of its writer.
fn version_time_ms(revision: &GdRevision) -> Option<u64> {
    revision
        .modified_time
        .as_deref()
        .and_then(parse_rfc3339_millis)
        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|age| u64::try_from(age.as_millis()).unwrap_or(u64::MAX))
}

/// The address of the lookup of `name` in the folder `parent_id`.
/// Drive allows many children with one name in one folder, and the
/// page is large enough to hold every file of that name: with a page
/// of two, a third file made the choice depend on the order Drive
/// answered in.
fn named_children_url(parent_id: &str, name: &str) -> String {
    let query = format!(
        "'{}' in parents and name = '{}' and trashed = false",
        escape_query(parent_id),
        escape_query(name)
    );
    format!(
        "{API_BASE}/files?q={}&fields=files({FILE_FIELDS})&pageSize={DUPLICATE_NAME_PAGE}",
        oauth::url_encode(&query)
    )
}

/// The object that `name` stands for among what a lookup of it
/// answered ([`names_the_path_first`]).
fn the_one_the_name_stands_for<'a>(found: &'a [GdFile], name: &'a str) -> Option<&'a GdFile> {
    are_shown_as(found, name).min_by(|one, other| names_the_path_first(one, other))
}

/// What the listing would show under `name` among what a lookup of it
/// answered. The query may answer for another spelling of the name, and
/// for a Google Doc, which has no bytes and which the listing skips: a
/// lookup that bound a path to either one would act on a file the
/// engine never saw under that path.
fn are_shown_as<'a>(found: &'a [GdFile], name: &'a str) -> impl Iterator<Item = &'a GdFile> {
    (found.iter())
        .filter(move |file| file.name == name && !is_google_native_non_folder(&file.mime_type))
}

/// What a walk to a folder takes for each name on the way
/// ([`GoogleDriveProvider::ensure_folders`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OnTheWay {
    /// The object that the name stands for, as an upload does.
    TheNamedObject,
    /// A folder only, as the put-back of a lost removal walks. A file
    /// of the name is passed over, and the folder is made next to it
    /// when the name has none. The walk trusts no cached folder, and a
    /// folder that it makes is not one that the engine has.
    FoldersOnly,
}

// ---------------------------------------------------------------------
// Provider
// ---------------------------------------------------------------------

/// How many files of one name in one folder a lookup reads. The name
/// stands for one of them ([`names_the_path_first`]).
const DUPLICATE_NAME_PAGE: usize = 100;

/// Where an object is that a look did not find at its path ([`GoogleDriveProvider::where_is`]).
enum Whereabouts {
    /// At this path, which stands for it.
    At(RemotePath, Box<GdFile>),
    /// Alive in the cloud root, and no path stands for it: another object has its name or the
    /// one of a folder above it, or no sync path can carry such a name.
    Shadowed,
    /// In the trash by a request of its own: somebody removed it.
    Removed,
    /// In the trash with its folder or by a mark, gone for good, or out of the cloud root.
    Away,
}

/// Which of two objects under one name in one folder the name stands
/// for: the one that Drive made first, and the one with the lower id
/// when Drive gives both one time. `Less` when it is `left`.
///
/// Drive allows many objects under one name in one folder, and a path
/// names one of them. The choice must be the same at every call, after
/// every restart, and on every device: a binding that flips makes
/// endless keep-both conflicts in `two-way` and a mirror that never
/// converges in `push-only`. The time is the one that Drive gives an
/// object when it makes it. No upload of Vapor sets it, so of two
/// objects that two devices made under one name, the later one is the
/// one whose device still holds the record of its create
/// ([`twins`]). An object with no time that can be read counts as made
/// last.
fn names_the_path_first(left: &GdFile, right: &GdFile) -> std::cmp::Ordering {
    let made = |file: &GdFile| file.created_time.as_deref().and_then(parse_rfc3339_millis);
    let by_time = match (made(left), made(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    };
    by_time.then_with(|| left.id.cmp(&right.id))
}

/// How long a folder id that a request confirmed stands without another
/// request. A path lookup would otherwise confirm every folder above it
/// again: a stat five folders deep cost six requests, and an upload
/// into that folder about fifteen. The changes feed drops a folder from
/// the cache as soon as it reports the folder changed, so the window
/// only covers a change the feed has not delivered yet.
///
/// It holds for a read. A write trusts a folder for a shorter time
/// ([`FOLDER_WRITE_TRUST`]).
const FOLDER_ID_TRUST: Duration = Duration::from_secs(60);

/// The same trust for a write. When another device moved or trashed the
/// folder in this time, and the feed did not say so yet, the upload goes along
/// to its new place. One that lands in the trash is sent again when the question
/// after it says so ([`landing`]). The answer to that question confirms each folder
/// on the way, so while files go into a folder, one upload after the other, no walk
/// is needed for the next one.
const FOLDER_WRITE_TRUST: Duration = Duration::from_secs(5);

/// The same trust for a folder that this device just made, or for one below
/// it, while its check for a second folder of the name is owed. Another device
/// can have made one first, and then the name stands for that one.
const NEW_FOLDER_TRUST: Duration = Duration::from_secs(5);

/// How long the answer "each entry of this name in this folder is in
/// the trash by a request of its own" saves the query for the trash of
/// a look for a removal. A folder that a user put in the trash takes
/// every file in it out of the listings, and a look for each of them
/// asks about the same folder.
const TRASHED_BY_REQUEST_TRUST: Duration = Duration::from_secs(60);

/// How many notes of the trash the provider keeps
/// ([`GoogleDriveProvider::trashed_by_request`]). The feed writes one
/// for each file that a person puts in the trash, and a look uses it
/// once. At the cap every note goes, which costs queries and never an
/// answer. A note holds a folder id and a name: about 200 bytes with a
/// name of 20 bytes, about 4 MB at the cap.
const TRASH_NOTES_MAX: usize = 20_000;

/// How long the entries that a look for a removal found hidden stand
/// for the restore that follows the look.
const HIDDEN_PATH_TRUST: Duration = Duration::from_secs(10);

/// Why a look for a removal can skip its query for the trash of a name
/// in a folder: each entry of the name there went to the trash by a
/// request of its own ([`GoogleDriveProvider::marked_child`]). A change
/// that the feed reports for the name in that folder ends the note.
#[derive(Clone, Debug)]
enum TrashNote {
    /// A look read the trash at this moment. The note stands for
    /// [`TRASHED_BY_REQUEST_TRUST`].
    Looked(std::time::Instant),
    /// The feed reported that a person put the entry that held the path,
    /// the object with this id, in the trash. One look uses it.
    Reported(String),
}

/// A folder on the way to the cloud root, as a walk of the path found
/// it. The changes feed says when this changes.
#[derive(Clone, Debug)]
struct RootFolder {
    id: String,
    name: String,
    /// The id of the folder that holds it. A change names the top of
    /// My Drive by its id, never by the alias `root` of a walk.
    parent: String,
}

impl RootFolder {
    /// `found` at `name` in the folder `parent`, as a walk found it.
    fn found(found: &GdFile, name: &str, parent: &str) -> Self {
        Self {
            id: found.id.clone(),
            name: name.to_string(),
            parent: found
                .parents
                .first()
                .cloned()
                .unwrap_or_else(|| parent.to_string()),
        }
    }

    /// Whether `file` has this folder's name in this folder's place.
    fn place_is_taken_by(&self, file: &GdFile) -> bool {
        file.name == self.name && file.parents.first() == Some(&self.parent)
    }
}

/// The folders on the way to the cloud root, and the walk that found
/// them.
#[derive(Default)]
struct RootChain {
    /// The number of that walk: a walk takes the next one at its start.
    walk: u64,
    folders: Vec<RootFolder>,
}

/// Whether the path of a name stands for the object of an id, by a listing of its folder.
type StandsFor<'a> = &'a dyn Fn(&str, &str) -> bool;

/// A name that two objects in one folder have.
#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct SharedName {
    folder_id: String,
    name: String,
}

/// The names that one object shares, each with whether the feed told that the object
/// left it.
type SharedNames = BTreeMap<SharedName, bool>;

pub struct GoogleDriveProvider {
    tokens: Arc<TokenManager>,
    /// Resolved id of the configured cloud root folder.
    root_id: Mutex<Option<String>>,
    /// Each folder on the way to the cloud root, the root last, as the
    /// walk of its path that started last found them.
    root_chain: Mutex<RootChain>,
    /// How many walks of the root's path have started.
    root_walks: AtomicU64,
    /// Path → file-id cache; pruned on deletes/renames. A start fills
    /// it with the ids that the engine stored
    /// ([`Provider::restore_remote_ids`]).
    id_by_path: Mutex<BTreeMap<String, String>>,
    /// File-id → path cache for changes mapping, filled the same way.
    /// A call that holds both maps locks this one first. An upload that made a
    /// file notes it here ([`GdriveUploadSession::note_the_place`]).
    path_by_id: Arc<Mutex<BTreeMap<String, String>>>,
    /// The folders that the engine has, each with its place there:
    /// this device made or moved it, a feed entry gave it to the
    /// engine, or the index had it at the start. Only the entry of such
    /// a folder, at that place, is an echo. A listing proves nothing: a
    /// walk can list a folder for one name in it and compare no other.
    engine_has: Mutex<BTreeMap<String, String>>,
    /// The last read of the feed that gave a page: the cursor that it
    /// read from, the folders that it put in `engine_has`, and the twin
    /// walks that it gave. The engine saves each cursor that it takes a
    /// page for, so a read from that cursor again means that the engine
    /// did not take the page: those records prove nothing, and those
    /// walks are owed again.
    last_read: Mutex<Option<LastRead>>,
    /// File ids the changes feed has resolved to be outside the sync root,
    /// with the time they were last confirmed so the entry can expire.
    out_of_scope: Mutex<BTreeMap<String, OutOfScope>>,
    /// Learned resumable chunk size, shared across sessions.
    chunk_hint: Arc<Mutex<u64>>,
    /// Ids of files this provider leaves in the cloud and has said so
    /// about: one that shares its name with another file in the same
    /// folder and lost the choice, and one whose name cannot be a sync
    /// path. Each is reported one time.
    reported_duplicates: Mutex<std::collections::BTreeSet<String>>,
    /// The folders that no path stands for, each with the time of the requests that said so.
    /// It stands for [`FOLDER_ID_TRUST`], so the files of one folder ask one time.
    shadowed_folders: Mutex<BTreeMap<String, std::time::Instant>>,
    /// The objects that share a name with another one, by their id, as the
    /// last read of the name showed them: the one that the path stands for,
    /// and each one that stays in the cloud only. One that left its name since
    /// is here until the feed told of it.
    sharing_a_name: Mutex<BTreeMap<String, SharedNames>>,
    /// For each cached folder path, the id of the folder that requests
    /// confirmed there, and the time of the oldest of them
    /// ([`FOLDER_ID_TRUST`]). It stands only while the cache binds the
    /// path to that id.
    folder_confirmed_at: Mutex<BTreeMap<String, (String, std::time::Instant)>>,
    /// How many times paths lost the trust of their folders, counted
    /// under the lock of [`Self::folder_confirmed_at`]. A walk notes it
    /// before its first request and writes into the cache only while it
    /// stays the same: the feed can end the place of a folder on the way
    /// while a request of the walk runs.
    trust_changes: Arc<AtomicU64>,
    /// The names in the trash by a request of their own, each with the
    /// id of the folder that holds it ([`TrashNote`]).
    trashed_by_request: Mutex<BTreeMap<(String, String), TrashNote>>,
    /// What the last look for a removal of each path went through
    /// ([`HIDDEN_PATH_TRUST`]).
    hidden_paths: Mutex<BTreeMap<String, HiddenPath>>,
    /// The names that a walk looks up and makes a folder for at this moment,
    /// each with the id of the folder that holds it. Drive allows two folders
    /// with one name, so two uploads into one new folder must not both find it
    /// missing and both create it. Other folders are made next to it.
    folder_makes: one_read::FolderReads,
    /// The folders that a walk reads at this moment.
    folder_reads: one_read::FolderReads,
    /// What is left to do for versions that uploads replaced. An
    /// upload adds to it when it lands, and the changes poll works it
    /// off. The daemon stores a record for each check, and hands back
    /// at the start the ones whose work did not end.
    replaced: Arc<Mutex<ReplacedState>>,
    /// Held by the one poll that works the line off. A piece that a
    /// poll took out is in no list while it runs, and the record of a
    /// check ends with its last piece: two polls at a time could end
    /// it with a piece still running.
    replaced_running: Mutex<()>,
    /// The last uploads this provider made: the file, the content,
    /// and the id of the version where the commit answered with one.
    /// The check for a replaced version reads it: the next save of
    /// this device is in the list of the versions too, and it is no
    /// write of another device.
    own_writes: Arc<Mutex<std::collections::VecDeque<OwnWrite>>>,
    /// The tags of the last moves that this provider asked for, also of one
    /// whose answer was lost: Drive can make it later. The last check of an
    /// overwrite reads it. A file that this device moved is another one than
    /// the upload means, and one that another device renamed is the same.
    own_moves: Arc<Mutex<std::collections::VecDeque<String>>>,
    /// [`OWN_VERSION_LISTED_WITHIN`], as a value that a test can set.
    own_version_listed_within: Duration,
    /// [`ENGINE_REPAIRS_WITHIN`], as a value that a test can set.
    engine_repairs_within: Duration,
    /// [`SIMPLE_UPLOAD_MAX_BYTES`], as a value that a test can set.
    simple_upload_max_bytes: u64,
    /// The creates of this provider whose checks are owed, and what
    /// its uploads write into at this moment ([`twins`]). An upload
    /// and the creation of a folder add to it, and the changes poll
    /// works it off.
    twins: Arc<Mutex<twins::TwinState>>,
    /// Held by the one poll that works on those checks.
    twins_running: Mutex<()>,
    /// The compared deletions whose comparison has not ended
    /// ([`deletions`]). A deletion adds to it, and the changes poll
    /// works it off.
    deletions: crate::deletion_checks::SharedChecks<deletions::DriveDeletion>,
    /// The moves whose outcome nobody heard ([`moves`]). A move adds to it, and the
    /// changes poll works it off.
    moves: crate::deletion_checks::SharedChecks<moves::DriveMove>,
    /// Whether the folders above the last writes are still there
    /// ([`landing`]).
    landings: Arc<landing::Landings>,
}

impl GoogleDriveProvider {
    pub fn new(
        config: GdriveConfig,
        secrets: Arc<dyn SecretStore>,
        transport: Arc<dyn HttpTransport>,
    ) -> Self {
        let trust_changes = Arc::new(AtomicU64::new(0));
        Self {
            tokens: Arc::new(TokenManager {
                config,
                secrets,
                transport,
                cached: Mutex::new(None),
                sign_in_changes: AtomicU64::new(0),
                look: Mutex::new(StoreLook {
                    due: None,
                    missing_since: None,
                    check: TOKEN_STORE_CHECK,
                    confirm: TOKEN_SIGN_OUT_CONFIRM,
                }),
                rejected_refresh_token: Mutex::new(None),
                refreshing: Mutex::new(()),
                requests: RequestCounter::default(),
                account: account::RefusedMoments::default(),
            }),
            root_id: Mutex::new(None),
            root_chain: Mutex::new(RootChain::default()),
            root_walks: AtomicU64::new(0),
            id_by_path: Mutex::new(BTreeMap::new()),
            path_by_id: Arc::default(),
            engine_has: Mutex::new(BTreeMap::new()),
            last_read: Mutex::new(None),
            reported_duplicates: Mutex::new(std::collections::BTreeSet::new()),
            shadowed_folders: Mutex::default(),
            sharing_a_name: Mutex::default(),
            folder_confirmed_at: Mutex::new(BTreeMap::new()),
            trust_changes: trust_changes.clone(),
            trashed_by_request: Mutex::new(BTreeMap::new()),
            hidden_paths: Mutex::new(BTreeMap::new()),
            folder_makes: one_read::FolderReads::default(),
            folder_reads: one_read::FolderReads::default(),
            out_of_scope: Mutex::new(BTreeMap::new()),
            chunk_hint: Arc::new(Mutex::new(CHUNK_START)),
            replaced: Arc::default(),
            replaced_running: Mutex::new(()),
            own_writes: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            own_moves: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            own_version_listed_within: OWN_VERSION_LISTED_WITHIN,
            engine_repairs_within: ENGINE_REPAIRS_WITHIN,
            simple_upload_max_bytes: SIMPLE_UPLOAD_MAX_BYTES,
            twins: Arc::default(),
            twins_running: Mutex::new(()),
            deletions: Arc::default(),
            moves: Arc::default(),
            landings: Arc::new(landing::Landings::new(trust_changes)),
        }
    }

    /// Sends each file of more than `bytes` in parts, so that a test needs no large one.
    #[cfg(any(test, feature = "scripted-transport"))]
    pub fn sends_in_parts_above(mut self, bytes: u64) -> Self {
        self.simple_upload_max_bytes = bytes;
        self
    }

    /// A provider for one look into an account, with a sign-in that the
    /// caller read. The tokens never leave this process, and a refresh
    /// is not written to the store of the user.
    pub fn with_sign_in(profile_id: &str, tokens_json: &str) -> Result<Self, ProviderError> {
        let client = oauth::client_credentials().ok_or_else(|| {
            ProviderError::authentication(format!(
                "this build has no Google Drive OAuth client and {} is not set",
                vapor_shared::constants::env::VAPOR_GDRIVE_CLIENT_ID
            ))
        })?;
        let config = GdriveConfig {
            client_id: client.client_id,
            client_secret: client.client_secret,
            profile_id: profile_id.to_string(),
        };
        let secrets = vapor_platform::InMemorySecretStore::new();
        secrets
            .set(&config.token_secret_name(), tokens_json)
            .map_err(|error| ProviderError::permanent(error.to_string()))?;
        Ok(Self::new(
            config,
            Arc::new(secrets),
            Arc::new(crate::http::NativeHttpTransport::default()),
        ))
    }

    /// Production constructor: native transport + native secret store,
    /// and the OAuth client from [`oauth::client_credentials`] (built
    /// in, or overridden by the environment; see
    /// `docs/operations/provider-auth-operations.md`).
    pub fn for_profile(profile_id: &str) -> Result<Self, ProviderError> {
        let client = oauth::client_credentials().ok_or_else(|| {
            ProviderError::authentication(format!(
                "this build has no Google Drive OAuth client and {} is not set",
                vapor_shared::constants::env::VAPOR_GDRIVE_CLIENT_ID
            ))
        })?;
        // The provider runs inside the daemon: a read of the tokens that
        // would open a keychain dialog fails instead, and the profile
        // holds for a sign-in.
        let secrets = vapor_platform::open_store(vapor_platform::SecretAccess::Background)
            .map(Arc::<dyn SecretStore>::from)
            .map_err(|error| {
                ProviderError::authentication(format!("secret store unavailable: {error}"))
            })?;
        Ok(Self::new(
            GdriveConfig {
                client_id: client.client_id,
                client_secret: client.client_secret,
                profile_id: profile_id.to_string(),
            },
            secrets,
            Arc::new(crate::http::NativeHttpTransport::default()),
        ))
    }

    // -- HTTP plumbing ------------------------------------------------

    fn execute_authed(
        &self,
        method: &'static str,
        url: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> Result<HttpResponse, ProviderError> {
        execute_authed_with(&self.tokens, method, url, headers, body)
    }

    fn handle(&self) -> ProviderHandle {
        ProviderHandle {
            tokens: self.tokens.clone(),
        }
    }

    fn api_json<T: for<'de> Deserialize<'de>>(
        &self,
        method: &'static str,
        url: String,
        body: Option<serde_json::Value>,
    ) -> Result<T, ProviderError> {
        self.handle().api_json(method, url, body)
    }

    /// Asks Drive to move `file` into the folder `into`, as `name`, with `check` as the
    /// record of the move. The answer does not say if the folder was still there, so the
    /// caller asks for that and ends the check.
    fn send_the_move(
        &self,
        file: &GdFile,
        (into, name): (&str, &str),
        op_id: &str,
        check: Option<moves::OpenMove>,
    ) -> Result<Option<moves::OpenMove>, ProviderError> {
        let was_in = file.parents.first().map_or("", String::as_str);
        let mut url = format!("{API_BASE}/files/{}?fields=id", file.id);
        if into != was_in {
            url.push_str(&format!(
                "&addParents={}&removeParents={}",
                oauth::url_encode(into),
                oauth::url_encode(was_in)
            ));
        }
        let mut body = out_of_the_trash();
        body["name"] = serde_json::json!(name);
        body["appProperties"] = serde_json::json!({
            OP_ID_PROPERTY: op_id,
            OP_MOVED_PROPERTY: moved_mark(op_id),
        });
        {
            let mut own_moves = self
                .own_moves
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            own_moves.push_back(op_id.to_string());
            while own_moves.len() > OWN_MOVES_MAX {
                own_moves.pop_front();
            }
        }
        self.landings.note_no_answer(op_id);
        let Err(error) = self.api_json::<GdFile>("PATCH", url, Some(body)) else {
            return Ok(check);
        };
        let can_land = GdriveUploadSession::commit_can_have_landed(&error);
        if !can_land {
            self.landings.note_outcome(op_id);
        }
        match check {
            Some(check) if can_land => check.has_no_answer(),
            Some(check) => check.left_it_at_home(),
            None => {}
        }
        Err(error)
    }

    /// The folder that `file` moved into left in that moment, with the object in
    /// it. The object goes back to where the move found it: a folder can hold
    /// what this device does not, and nobody removed that. Whether it is back: with no
    /// answer, the record of the move brings it back later ([`moves`]).
    fn take_back_out(&self, file: &GdFile, from: &str, to: &str) -> bool {
        if from == to {
            return true;
        }
        let property = |name: &str| file.app_properties.as_ref().and_then(|all| all.get(name));
        let mut body = out_of_the_trash();
        body["name"] = serde_json::json!(file.name);
        body["appProperties"] = serde_json::json!({
            OP_ID_PROPERTY: property(OP_ID_PROPERTY),
            OP_MOVED_PROPERTY: property(OP_MOVED_PROPERTY),
        });
        let url = format!(
            "{API_BASE}/files/{}?fields=id&addParents={}&removeParents={}",
            file.id,
            oauth::url_encode(to),
            oauth::url_encode(from)
        );
        let back = self.api_json::<GdFile>("PATCH", url, Some(body));
        if let Err(error) = &back {
            crate::logging::info(
                "An object that moved into a folder in the trash of Google Drive could not go back yet; Vapor looks for it again",
                &[("error", error.message.clone())],
            );
        }
        back.is_ok()
    }

    // -- Versions that uploads replaced --------------------------------

    /// Works off a part of the line of [`ReplacedState`]. A piece that
    /// fails goes to the end of the line and is tried at a later poll.
    fn keep_replaced_versions(&self) {
        let _running = match self.replaced_running.try_lock() {
            Ok(running) => running,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        let known = self
            .replaced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take_up_the_waiting(self.engine_repairs_within, crate::time::wall());
        // Hours can be between the upload and this moment. The saves of this device
        // since then can have pushed it out of the memory.
        for (file_id, own_md5) in known {
            self.remember_own_write(&file_id, &own_md5);
        }
        for _ in 0..REPLACED_WORK_PER_POLL {
            let next = {
                let mut state = self
                    .replaced
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let next = state.next_check();
                state.running = next.as_ref().map(|entry| entry.origin.clone());
                next
            };
            let Some(ReplacedEntry {
                origin,
                work,
                attempts,
            }) = next
            else {
                return;
            };
            // Set when the piece goes to the end of the line and this
            // poll does no more of the work: it failed, or it cannot
            // be done yet.
            let mut waits = false;
            let pieces: Vec<(ReplacedWork, u32)> =
                match self.advance_replaced_work(&origin, work.clone(), u64::MAX) {
                    // What follows keeps the tries of the piece it
                    // follows: a copy that opens a session each time
                    // and never ends must run out of them too.
                    Ok(Advance::Then(follow_up)) => {
                        follow_up.into_iter().map(|work| (work, attempts)).collect()
                    }
                    Ok(Advance::Later) => {
                        waits = true;
                        vec![(work, attempts)]
                    }
                    Ok(Advance::Waits(check)) => {
                        let mut state = self
                            .replaced
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        state.running = None;
                        state.wait_for_the_feed(*check, &origin.record);
                        continue;
                    }
                    Err(error) => {
                        waits = error.kind != vapor_shared::ProviderErrorKind::NotFound;
                        self.after_a_failed_piece(&origin, work, attempts, error)
                            .into_iter()
                            .collect()
                    }
                };
            let mut state = self
                .replaced
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.running = None;
            let pieces = pieces
                .into_iter()
                .map(|(work, attempts)| ReplacedEntry {
                    origin: origin.clone(),
                    work,
                    attempts,
                })
                .collect();
            state.put_back(&origin, pieces, waits);
            drop(state);
            // One piece that waits is enough for one poll: the next
            // piece in the line could be the same one.
            if waits {
                return;
            }
        }
    }

    /// What follows a piece of `origin` that failed with `error`: the
    /// piece again, to be tried at a later turn, or nothing when the
    /// version is gone or the piece ran out of tries.
    fn after_a_failed_piece(
        &self,
        origin: &ReplacedOrigin,
        work: ReplacedWork,
        attempts: u32,
        error: ProviderError,
    ) -> Option<(ReplacedWork, u32)> {
        // The file or the version is gone: nothing is left to keep,
        // and no try will find it.
        if error.kind == vapor_shared::ProviderErrorKind::NotFound {
            crate::logging::debug(
                "A version that an upload replaced is gone from Google Drive",
                &[("error", error.message)],
            );
            return None;
        }
        let waits_for_the_cloud = matches!(
            error.kind,
            vapor_shared::ProviderErrorKind::Transient
                | vapor_shared::ProviderErrorKind::RateLimited { .. }
                | vapor_shared::ProviderErrorKind::Authentication
                | vapor_shared::ProviderErrorKind::StoreUnavailable
                | vapor_shared::ProviderErrorKind::CloudRootUnavailable
                | vapor_shared::ProviderErrorKind::StorageFull
        );
        let attempts = if waits_for_the_cloud {
            attempts
        } else {
            attempts + 1
        };
        if attempts < REPLACED_WORK_ATTEMPTS {
            crate::logging::debug(
                "Could not keep a version that an upload replaced yet; trying again",
                &[("error", error.message)],
            );
            // A copy starts again from its first byte: nothing of a
            // resumable session is a file until its end. It also reads
            // again where the file is: what the check read is from an
            // earlier poll by then.
            let work = match work {
                ReplacedWork::Copy(mut copy) => {
                    copy.upload = None;
                    copy.file_now = None;
                    ReplacedWork::Copy(copy)
                }
                check => check,
            };
            return Some((work, attempts));
        }
        match &work {
            // Nothing says that a version was replaced.
            ReplacedWork::Check => self.log_no_verdict(
                &origin.check,
                &format!("it failed too many times: {}", error.message),
            ),
            ReplacedWork::Copy(copy) => crate::logging::warning(
                "Two writes of one file landed in Google Drive at the same moment, and the version that lost the name could not be kept as a copy; it is in the version history of the file in Google Drive",
                &[("file", copy.file_name.clone()), ("error", error.message)],
            ),
        }
        None
    }

    /// Does one piece of the work of `check` and answers with what
    /// follows it. A step of a copy moves no more than `max_bytes`
    /// when the version needs more than one request.
    fn advance_replaced_work(
        &self,
        origin: &ReplacedOrigin,
        work: ReplacedWork,
        max_bytes: u64,
    ) -> Result<Advance, ProviderError> {
        let check = &origin.check;
        if check.is_out_of_date(crate::time::wall()) {
            self.log_no_verdict(check, "Google Drive keeps no version that long");
            return Ok(Advance::done());
        }
        // A copy goes into the cloud root that the upload wrote into.
        // Nothing is written there when the profile syncs another
        // folder now.
        let root_id = self
            .root_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        match root_id {
            Some(root_id) if root_id == check.root_id() => {}
            Some(_) => {
                self.log_no_verdict(check, "the profile syncs another cloud folder now");
                return Ok(Advance::done());
            }
            None => {
                return Err(ProviderError::cloud_root_unavailable(
                    "the Google Drive sync root has not been ensured yet",
                ));
            }
        }
        let owed = check;
        match work {
            ReplacedWork::Check => {
                let read_by_the_path;
                let check = match owed {
                    FollowUpRecord::ReplacedCheck(check) => check,
                    FollowUpRecord::ReplacedCheckAtPath(at_path) => {
                        match self.replaced_check_at(at_path)? {
                            Some(check) => {
                                read_by_the_path = check;
                                &read_by_the_path
                            }
                            // No file is at the path: nothing has
                            // versions to read.
                            None => return Ok(Advance::done()),
                        }
                    }
                };
                let ReplacedCheck {
                    file_id,
                    parent_id,
                    file_name,
                    op_id,
                    ..
                } = check;
                let (base, own) = (check.base(), check.own());
                let (revisions, drive_ahead_ms) = match self.list_revisions(file_id) {
                    Ok(listed) => listed,
                    // The file is gone, and its versions with it.
                    Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                        return Ok(Advance::done());
                    }
                    Err(error) => return Err(error),
                };
                // The upload left after this time, on the clock of
                // Drive: a version with its content that is dated
                // before it is another write. With no time in the
                // answer, a time of this device cannot be put on that
                // clock, and it bounds nothing.
                let sent_after_on_drive = check
                    .sent_after_ms
                    .zip(drive_ahead_ms)
                    .map(|(at, ahead)| at.saturating_add_signed(ahead));
                let left_after = check.looked_at_ms.or(sent_after_on_drive);
                let (found_before, own_writes): (Vec<OwnWrite>, Vec<OwnWrite>) = self
                    .own_writes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .iter()
                    .filter(|write| write.file_id == *file_id)
                    .cloned()
                    .partition(|write| write.found_for.as_ref() == Some(op_id));
                let late = check.late.iter();
                let own_versions =
                    late.flat_map(|late| late.own_since.iter().chain(&late.same_text));
                let own_versions = own_versions.map(|id| WrittenVersion {
                    md5: "",
                    id: Some(id),
                });
                // The ones whose answer named the version.
                let saves: Vec<WrittenVersion<'_>> = (own_writes.iter())
                    .filter(|write| write.found_for.is_none() && write.revision_id.is_some())
                    .map(OwnWrite::version)
                    .chain(own_versions)
                    .collect();
                let own_writes: Vec<WrittenVersion<'_>> =
                    (own_writes.iter().map(OwnWrite::version))
                        .chain(saves.iter().copied())
                        .collect();
                let is_after_it_left = |revision: &GdRevision| {
                    left_after
                        .is_none_or(|after| version_time_ms(revision).is_none_or(|at| at >= after))
                };
                let own_is_listed = revisions.iter().any(|revision| {
                    is_the_write_of(own, revision, &own_writes) && is_after_it_left(revision)
                });
                let waits = || {
                    Advance::Waits(Box::new(check.waits_after(
                        &revisions,
                        &own_writes,
                        &saves,
                        drive_ahead_ms,
                    )))
                };
                if !own_is_listed && check.late.is_some() {
                    // The feed named the file for another change.
                    return Ok(match check.is_too_old_to_wait(crate::time::wall()) {
                        true => Advance::done(),
                        false => waits(),
                    });
                }
                if !own_is_listed {
                    // The write did not land, or the list is behind
                    // it. One read does not say which: the check asks
                    // again, and a read that comes long enough after
                    // the first one is the answer. A write that left
                    // long ago gets the second read too: the list can
                    // be behind a commit that came at its end.
                    let Some(first) = origin.first_read_without_the_upload.get() else {
                        let _ = origin
                            .first_read_without_the_upload
                            .set(crate::time::instant());
                        return Ok(Advance::Later);
                    };
                    if crate::time::since(*first) < self.own_version_listed_within {
                        return Ok(Advance::Later);
                    }
                    // With no answer, Drive can still make the write.
                    if own.id.is_none() && !check.is_too_old_to_wait(crate::time::wall()) {
                        return Ok(waits());
                    }
                    if check.sent_after_ms.is_some() {
                        // A stop cut the upload before its commit,
                        // which is common at a start.
                        crate::logging::debug(
                            "An upload that left no record of its outcome did not land",
                            &[("file", file_name.clone())],
                        );
                    } else {
                        self.log_no_verdict(
                            owed,
                            "the versions of the file hold none that the upload wrote",
                        );
                    }
                    return Ok(Advance::done());
                }
                // A time of this device that Drive could not put on its
                // own clock bounds nothing: a device clock that is
                // behind would widen the moment. The commit then counts
                // as one that left no record.
                let commit = match (left_after, check.sent_after_ms) {
                    // An upload whose answer was lost measured how long it waited for
                    // it. The write can have come at any moment of that time.
                    _ if check.looked_at_ms.is_some() && check.commit_took_ms > 0 => {
                        CommitSpan::Took(Duration::from_millis(check.commit_took_ms))
                    }
                    (Some(left_after), _) => CommitSpan::Since(left_after),
                    (None, Some(_)) => CommitSpan::Took(UNRECORDED_COMMIT_TOOK),
                    (None, None) => CommitSpan::Took(Duration::from_millis(check.commit_took_ms)),
                };
                let mut same_moment =
                    versions_of_the_same_moment(&revisions, base, own, commit, &own_writes);
                // The text of the base or of this upload can come from another device
                // too: it takes the edit back, or makes the same one. Where the ids
                // are known, they tell that. Another try of this upload that got no
                // answer has no id that this device knows.
                let another_try_is_open = self
                    .replaced
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .has_another_try_of(check);
                let is_of_another_writer = |revision: &GdRevision| {
                    let content = revision.md5_checksum.as_deref().unwrap_or_default();
                    let is_a_known_text = content == own.md5 && another_try_is_open
                        || content == base.md5 && base.id.is_none();
                    !(content.is_empty() || is_a_known_text || base.is(revision))
                        && !own_writes
                            .iter()
                            .any(|write| write.md5 != own.md5 && write.is(revision))
                        && !is_a_known_write(revision, &own_writes)
                };
                // The last save of this device can lie under the late write as well,
                // but for the one that the upload meant to replace. The engine puts it
                // back, but not when somebody wrote over the late one first.
                let last_own = revisions
                    .iter()
                    .rfind(|revision| is_a_known_write(revision, &saves))
                    .filter(|revision| revision.md5_checksum.as_deref() != Some(own.md5))
                    .filter(|revision| !base.is(revision));
                let is_the_last_own =
                    |revision: &GdRevision| last_own.is_some_and(|last| last.id == revision.id);
                // With no answer, only the list says when the write was made.
                let no_answer = (revisions.iter())
                    .rfind(|revision| is_the_write_of(own, revision, &own_writes))
                    .filter(|_| own.id.is_none());
                // An earlier check of this upload ended with a version that it noted. The
                // engine can name the upload again after that. The noted version can be
                // one of another device with the same text, and the upload can still
                // land. So this check ends only when no other version can be the upload.
                let is_noted = |revision: &GdRevision| {
                    let mut noted = found_before.iter();
                    noted.any(|write| write.revision_id.as_ref() == Some(&revision.id))
                };
                let mut can_be_it = revisions.iter().filter(|revision| {
                    is_the_write_of(own, revision, &own_writes) && is_after_it_left(revision)
                });
                if no_answer.is_some() && can_be_it.all(is_noted) {
                    return Ok(Advance::done());
                }
                let mut may_be_on_top_of = None;
                if let Some(own) = no_answer {
                    let under = versions_under_a_late_write(
                        &revisions,
                        own,
                        check.late.as_deref(),
                        left_after,
                        // With no record of the upload, the tag alone says that the
                        // write is of this device. It can be of another Mac with the
                        // same data, and that one knew what it replaced.
                        |revision| check.sent_after_ms.is_some() && base.is(revision),
                        |revision| {
                            revision.id != own.id
                                && (is_of_another_writer(revision) || is_the_last_own(revision))
                        },
                    );
                    if !under.is_empty() {
                        same_moment.own.get_or_insert_with(|| own.clone());
                    }
                    same_moment.add(under);
                    // Drive lists the versions by their times. When the write has
                    // the name all the same, each version that is dated after it
                    // was made before it.
                    may_be_on_top_of = revisions
                        .iter()
                        .skip_while(|revision| revision.id != own.id)
                        .skip(1)
                        .filter(|revision| is_of_another_writer(revision))
                        .last();
                }
                // The next upload with the same content is not this one.
                let ends = || {
                    if let Some(own) = no_answer {
                        self.remember_the_version_of(file_id, op_id, own);
                    }
                };
                if same_moment.own.is_none() {
                    ends();
                    self.log_no_verdict(
                        owed,
                        "the versions of the file hold none of what the upload replaced",
                    );
                    return Ok(Advance::done());
                }
                // The common answer, and it costs the one request.
                if same_moment.has_one_writer() && may_be_on_top_of.is_none() {
                    ends();
                    return Ok(Advance::done());
                }
                let url =
                    format!("{API_BASE}/files/{file_id}?fields={FILE_FIELDS_WITH_THE_VERSION}");
                let head: GdFile = match self.api_json("GET", url, None) {
                    Ok(head) => head,
                    Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                        return Ok(Advance::done());
                    }
                    Err(error) => return Err(error),
                };
                ends();
                if no_answer.is_some_and(|own| head.version_id() == Some(own.id.as_str())) {
                    same_moment.others.retain(|other| !is_the_last_own(other));
                    same_moment.add(may_be_on_top_of.cloned());
                }
                if same_moment.has_one_writer() {
                    return Ok(Advance::done());
                }
                let property = |name: &str| {
                    head.app_properties
                        .as_ref()
                        .and_then(|properties| properties.get(name))
                };
                // The tag came from a move of this device, and a move
                // writes no content. What the file holds is the write
                // of somebody else: this device owes no check for it,
                // and a copy would be of a version that nobody lost.
                if property(OP_MOVED_PROPERTY).is_some_and(|mark| *mark == moved_mark(op_id)) {
                    crate::logging::debug(
                        "Ended the check for a version that an upload replaced: the tag of the file came from a move, which wrote no content",
                        &[("file", file_name.clone())],
                    );
                    return Ok(Advance::done());
                }
                // The tag says who wrote the content only when an
                // upload put it there. A move by any device since the
                // upload changed the tag and wrote nothing: the content
                // can be from a program that does not look at what it
                // replaces, and then nobody else keeps this version.
                let no_other_upload_tagged_the_head = property(OP_ID_PROPERTY).is_some_and(|tag| {
                    tag == op_id
                        || property(OP_MOVED_PROPERTY).is_some_and(|mark| *mark == moved_mark(tag))
                });
                // This device gave the write up, and what it did after it counts: no
                // copy of a late write is kept.
                let this_device_went_on = check.late.is_some()
                    || no_answer.is_some()
                        && (revisions.iter()).any(|revision| {
                            is_a_known_write(revision, &own_writes)
                                && version_time_ms(revision) >= left_after
                        });
                let is_an_old_text = |revision: &GdRevision| {
                    this_device_went_on && no_answer.is_some_and(|own| own.id == revision.id)
                };
                Ok(Advance::Then(
                    same_moment
                        .into_kept(
                            head.md5_checksum.as_deref(),
                            head.version_id(),
                            no_other_upload_tagged_the_head,
                        )
                        .into_iter()
                        .filter(|revision| !is_an_old_text(revision))
                        .map(|revision| {
                            ReplacedWork::Copy(Box::new(RevisionCopy {
                                file_id: file_id.clone(),
                                revision,
                                parent_id: parent_id.clone(),
                                file_name: file_name.clone(),
                                file_now: Some(head.clone()),
                                target: None,
                                upload: None,
                            }))
                        })
                        .collect(),
                ))
            }
            ReplacedWork::Copy(copy) => self.advance_revision_copy(*copy, max_bytes),
        }
    }

    /// Notes that `version` is the one that the upload `op_id` of this device, which
    /// got no answer, wrote into the file `file_id`: another upload with the same content, which
    /// got no answer either, can still come.
    fn remember_the_version_of(&self, file_id: &str, op_id: &str, version: &GdRevision) {
        self.push_own_write(OwnWrite {
            file_id: file_id.to_string(),
            md5: version.md5_checksum.clone().unwrap_or_default(),
            revision_id: Some(version.id.clone()),
            found_for: Some(op_id.to_string()),
        });
    }

    /// One line for a check that ended and could not say whether a
    /// version was replaced. The line names the file by its path when
    /// this provider knows one.
    fn log_no_verdict(&self, check: &FollowUpRecord, reason: &str) {
        let known_path = match check {
            FollowUpRecord::ReplacedCheck(check) => self
                .path_by_id
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&check.file_id)
                .cloned(),
            FollowUpRecord::ReplacedCheckAtPath(_) => None,
        };
        logging::info(
            "The check for a version that an upload replaced ended with no verdict",
            &[
                (
                    "file",
                    known_path.unwrap_or_else(|| check.file_name().to_string()),
                ),
                ("reason", reason.to_string()),
            ],
        );
    }

    /// The check for the file that is at the path of `at_path` now,
    /// with the ids that a request reads. `None` when no file is there.
    fn replaced_check_at(
        &self,
        at_path: &ReplacedCheckAtPath,
    ) -> Result<Option<ReplacedCheck>, ProviderError> {
        let Ok(path) = RemotePath::new(at_path.path.as_str()) else {
            return Ok(None);
        };
        let Some(file) = self.resolve(&path)? else {
            return Ok(None);
        };
        let Some(parent_id) = file.parents.first().cloned() else {
            return Ok(None);
        };
        if file.mime_type.starts_with(GOOGLE_APPS_MIME_PREFIX) {
            return Ok(None);
        }
        self.remember_own_write(&file.id, &at_path.own_md5);
        Ok(Some(ReplacedCheck {
            root_id: at_path.root_id.clone(),
            file_id: file.id,
            parent_id,
            file_name: file.name,
            base_md5: at_path.base_md5.clone(),
            own_md5: at_path.own_md5.clone(),
            commit_took_ms: unrecorded_commit_took_ms(),
            op_id: at_path.op_id.clone(),
            landed_at_ms: at_path.noted_at_ms,
            looked_at_ms: None,
            sent_after_ms: at_path.sent_after_ms,
            base_revision_id: None,
            own_revision_id: None,
            late: None,
        }))
    }

    /// Drops every id and every path that this provider holds for an
    /// object: what requests of this run found, and what the engine
    /// handed back at the start.
    fn forget_the_objects_it_knows(&self) {
        // The count first: a walk that binds after the clear would write
        // what it read under the root that went.
        let mut confirmed = self
            .folder_confirmed_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        confirmed.clear();
        self.trust_changes.fetch_add(1, Ordering::SeqCst);
        drop(confirmed);
        for cache in [&self.id_by_path, &*self.path_by_id, &self.engine_has] {
            cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
        }
        self.out_of_scope
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.forget_what_the_trash_held();
    }

    /// Notes content that this device put into the file `file_id`
    /// with a write that left no record, so no answer named its
    /// version ([`Self::own_writes`]).
    fn remember_own_write(&self, file_id: &str, content_md5: &str) {
        self.push_own_write(OwnWrite {
            file_id: file_id.to_string(),
            md5: content_md5.to_string(),
            revision_id: None,
            found_for: None,
        });
    }

    fn push_own_write(&self, write: OwnWrite) {
        let mut own_writes = self
            .own_writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if own_writes.contains(&write) {
            return;
        }
        own_writes.push_back(write);
        while own_writes.len() > OWN_WRITES_MAX {
            own_writes.pop_front();
        }
    }

    /// The versions of the file `file_id`, oldest first, and how far
    /// the clock of Drive was ahead of the clock of this device at the
    /// first answer, in milliseconds (`None` when the answer carried no
    /// time). The `Date` of an answer counts whole seconds and leaves
    /// before the answer reaches this device, so the figure is at most
    /// the true one: a time of this device moved by it is never later
    /// on the clock of Drive than it was.
    fn list_revisions(
        &self,
        file_id: &str,
    ) -> Result<(Vec<GdRevision>, Option<i64>), ProviderError> {
        let mut revisions = Vec::new();
        let mut drive_ahead_ms = None;
        let mut page_token: Option<String> = None;
        for page_number in 0..REVISION_PAGES_MAX {
            let mut url = format!(
                "{API_BASE}/files/{file_id}/revisions?pageSize=1000&fields={REVISION_FIELDS}"
            );
            if let Some(token) = &page_token {
                url.push_str(&format!("&pageToken={}", oauth::url_encode(token)));
            }
            let response = self.execute_authed("GET", url, Vec::new(), Vec::new())?;
            if page_number == 0 {
                let here_ms = i64::try_from(epoch_millis_now()).unwrap_or(i64::MAX);
                drive_ahead_ms = response
                    .header("Date")
                    .and_then(parse_http_date_millis)
                    .and_then(|at| i64::try_from(at).ok())
                    .map(|at| at - here_ms);
            }
            if response.status >= 300 {
                return Err(classify_api_failure(&response));
            }
            let page: GdRevisionList = serde_json::from_slice(&response.body)
                .map_err(|error| unparsable("Drive API response", &error))?;
            revisions.extend(page.revisions);
            page_token = page.next_page_token;
            if page_token.is_none() {
                break;
            }
        }
        Ok((revisions, drive_ahead_ms))
    }

    /// The folder that the copy of a version goes into, and the name
    /// of the file that it is named after: next to the file, where the
    /// file is now. A file in the trash or outside the cloud root has
    /// no such place. Its copy goes into the folder that held the file
    /// at the upload, under the name it had then, and into the cloud
    /// root when that folder is gone too: a copy outside the root
    /// would reach no device.
    fn place_of_a_copy(&self, copy: &mut RevisionCopy) -> Result<(String, String), ProviderError> {
        let root_id = self.require_root_id()?;
        let file = match copy.file_now.take() {
            Some(file) => file,
            None => {
                let url = format!("{API_BASE}/files/{}?fields={FILE_FIELDS}", copy.file_id);
                self.api_json("GET", url, None)?
            }
        };
        let folder_now = file
            .parents
            .first()
            .filter(|_| !file.trashed && is_a_path_segment(&file.name));
        if let Some(folder) = folder_now
            && self.handle().folder_is_under_the_root(folder, &root_id)?
        {
            return Ok((folder.clone(), file.name));
        }
        // The folder of the upload was judged a moment ago when the
        // file is still in it.
        if folder_now != Some(&copy.parent_id)
            && self
                .handle()
                .folder_is_under_the_root(&copy.parent_id, &root_id)?
        {
            return Ok((copy.parent_id.clone(), copy.file_name.clone()));
        }
        Ok((root_id, copy.file_name.clone()))
    }

    /// Copies one stored version into a file of its own, named as a
    /// conflict copy of the file it belongs to. A small version goes
    /// in one request; a large one moves one chunk per call through a
    /// resumable session, of no more than `max_bytes` and no less than
    /// the 256 KiB that Drive takes as the least chunk.
    fn advance_revision_copy(
        &self,
        mut copy: RevisionCopy,
        max_bytes: u64,
    ) -> Result<Advance, ProviderError> {
        let replaced_at_ms = copy
            .revision
            .modified_time
            .as_deref()
            .and_then(parse_rfc3339_millis)
            .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|age| age.as_millis() as u64)
            .unwrap_or(0);
        let target = match copy.target.clone() {
            Some(target) if copy.upload.is_some() => target,
            _ => {
                let (parent_id, file_name) = self.place_of_a_copy(&mut copy)?;
                // Two versions of one millisecond, or two with no time,
                // would have one name. A name that other content holds
                // already is not this version's copy: the next number
                // is tried.
                let mut sequence = None;
                let name = loop {
                    let name = vapor_shared::conflict::copy_name(
                        &file_name,
                        vapor_shared::constants::conflict::REPLACED_VERSION,
                        replaced_at_ms,
                        sequence,
                    );
                    match self
                        .find_child(&parent_id, &name)
                        .map_err(Self::the_copy_starts_again)?
                    {
                        None => break name,
                        // A copy of this version that is there already
                        // (another device kept it, or a try of this one
                        // got that far) is enough.
                        Some(existing) if existing.md5_checksum == copy.revision.md5_checksum => {
                            return Ok(Advance::done());
                        }
                        Some(_) if sequence.unwrap_or(1) >= 8 => {
                            return Err(ProviderError::permanent(
                                "every name for the copy of a replaced version is taken",
                            ));
                        }
                        Some(_) => sequence = Some(sequence.map_or(2, |number| number + 1)),
                    }
                };
                let target = CopyTarget {
                    parent_id,
                    file_name,
                    name,
                };
                copy.target = Some(target.clone());
                target
            }
        };
        let size: u64 = copy
            .revision
            .size
            .as_deref()
            .and_then(|size| size.parse().ok())
            .unwrap_or(0);
        let media = format!(
            "{API_BASE}/files/{}/revisions/{}?alt=media",
            copy.file_id, copy.revision.id
        );
        let metadata = serde_json::json!({ "name": target.name, "parents": [target.parent_id] });

        if copy.upload.is_none() {
            if size <= SIMPLE_UPLOAD_MAX_BYTES {
                let response = self.execute_authed("GET", media, Vec::new(), Vec::new())?;
                if response.status >= 300 {
                    return Err(classify_api_failure(&response));
                }
                let content = response.body;
                if let Some(expected) = copy.revision.md5_checksum.as_deref()
                    && md5_hex_of_bytes(&content) != expected
                {
                    return Err(ProviderError::transient(
                        "a stored version came down with other bytes than Drive described",
                    ));
                }
                let boundary = multipart_boundary_absent_in(&content);
                let mut body = Vec::new();
                body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
                body.extend_from_slice(b"Content-Type: application/json; charset=UTF-8\r\n\r\n");
                body.extend_from_slice(metadata.to_string().as_bytes());
                body.extend_from_slice(format!("\r\n--{boundary}\r\n").as_bytes());
                body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
                body.extend_from_slice(&content);
                body.extend_from_slice(format!("\r\n--{boundary}--").as_bytes());
                let response = self.execute_authed(
                    "POST",
                    format!("{UPLOAD_BASE}/files?uploadType=multipart&fields=id"),
                    vec![(
                        "Content-Type".to_string(),
                        format!("multipart/related; boundary={boundary}"),
                    )],
                    body,
                )?;
                if response.status >= 300 {
                    return Err(Self::the_copy_starts_again(classify_api_failure(&response)));
                }
                self.the_copy_stays(&target)?;
                self.report_kept_copy(&target);
                return Ok(Advance::done());
            }
            let response = self.execute_authed(
                "POST",
                format!("{UPLOAD_BASE}/files?uploadType=resumable&fields=id"),
                vec![
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("X-Upload-Content-Length".to_string(), size.to_string()),
                ],
                metadata.to_string().into_bytes(),
            )?;
            if response.status >= 300 {
                return Err(Self::the_copy_starts_again(classify_api_failure(&response)));
            }
            let session_url = response
                .header("Location")
                .map(ToOwned::to_owned)
                .ok_or_else(|| {
                    ProviderError::transient("resumable initiation returned no session URI")
                })?;
            copy.upload = Some((session_url, 0));
            return Ok(Advance::Then(vec![ReplacedWork::Copy(Box::new(copy))]));
        }

        let (session_url, sent) = copy.upload.clone().expect("checked above");
        if sent >= size {
            return Err(ProviderError::transient(
                "the copy of a stored version sent every byte and did not finish",
            ));
        }
        // Every chunk but the last is a multiple of 256 KiB.
        let chunk = (max_bytes.max(CHUNK_GRANULARITY) / CHUNK_GRANULARITY * CHUNK_GRANULARITY)
            .min(CHUNK_START)
            .min(size - sent);
        let last = sent + chunk - 1;
        let response = self.execute_authed(
            "GET",
            media,
            vec![("Range".to_string(), format!("bytes={sent}-{last}"))],
            Vec::new(),
        )?;
        if response.status >= 300 {
            return Err(classify_api_failure(&response));
        }
        if response.body.len() as u64 != chunk {
            return Err(ProviderError::transient(format!(
                "a stored version answered {} bytes for a range of {chunk}",
                response.body.len()
            )));
        }
        let response = self.execute_authed(
            "PUT",
            session_url.clone(),
            vec![(
                "Content-Range".to_string(),
                format!("bytes {sent}-{last}/{size}"),
            )],
            response.body,
        )?;
        match response.status {
            308 => {
                let acked = response
                    .header("Range")
                    .and_then(parse_resumable_range_end)
                    .map(|end| end + 1)
                    .unwrap_or(last + 1);
                copy.upload = Some((session_url, acked.min(size)));
                Ok(Advance::Then(vec![ReplacedWork::Copy(Box::new(copy))]))
            }
            200 | 201 => {
                self.the_copy_stays(&target)?;
                self.report_kept_copy(&target);
                Ok(Advance::done())
            }
            _ => Err(Self::the_copy_starts_again(classify_api_failure(&response))),
        }
    }

    /// A copy whose session or folder is gone starts again: it reads
    /// the place of the file again and opens a new session. Only the
    /// file or the version that is gone ends the work, because then
    /// nothing is left to keep. The error counts as a try, so a copy
    /// that can never be made ends with its warning.
    fn the_copy_starts_again(error: ProviderError) -> ProviderError {
        if error.kind == vapor_shared::ProviderErrorKind::NotFound {
            ProviderError::permanent(format!(
                "the folder or the session of the copy is gone: {}",
                error.message
            ))
        } else {
            error
        }
    }

    /// A copy is a new file, and Drive makes one in a folder in the trash too
    /// ([`landing`]). When the folder of the copy left, the copy is made again,
    /// at the place that the file has by then. That counts as a try, and the
    /// check stays owed until a copy landed or the tries are over.
    fn the_copy_stays(&self, target: &CopyTarget) -> Result<(), ProviderError> {
        let root_id = self.require_root_id()?;
        match (self.landings).is_there(&self.handle(), &target.parent_id, &root_id)? {
            true => Ok(()),
            false => Err(Self::the_copy_starts_again(ProviderError::not_found(
                "the folder went to the trash in that moment",
            ))),
        }
    }

    fn report_kept_copy(&self, target: &CopyTarget) {
        crate::logging::warning(
            "Two writes of one file landed in Google Drive at the same moment; kept the version that lost the name as a copy",
            &[
                ("file", target.file_name.clone()),
                ("copy", target.name.clone()),
            ],
        );
    }

    // -- Path/id resolution --------------------------------------------

    /// The number of a walk of the root's path that starts now.
    fn start_root_walk(&self) -> u64 {
        self.root_walks.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Keeps what the walk `walk` found, unless a walk that started
    /// after it was first: a probe that the engine gave up on still
    /// ends, and it read the path before the change that the later one
    /// saw.
    fn remember_root_chain(&self, walk: u64, folders: Vec<RootFolder>) {
        let mut chain = self
            .root_chain
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if walk > chain.walk {
            *chain = RootChain { walk, folders };
        }
    }

    /// Whether `change` is about a folder on the way to the cloud root,
    /// and whether it can move the root: that folder is gone, in the
    /// trash, renamed, or moved, or another object took the name and
    /// the place of one of them. A walk of the path could then find no
    /// folder, or that object.
    fn root_path_change(&self, change: &GdChange) -> (bool, bool) {
        let chain = self
            .root_chain
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(folder) = chain
            .folders
            .iter()
            .find(|folder| folder.id == change.file_id)
        {
            let still_there = !change.removed
                && change
                    .file
                    .as_ref()
                    .is_some_and(|file| !file.trashed && folder.place_is_taken_by(file));
            return (true, !still_there);
        }
        // A lookup of a name reads neither what is in the trash nor a
        // Google document.
        let twin = change.file.as_ref().is_some_and(|file| {
            !change.removed
                && !file.trashed
                && !is_google_native_non_folder(&file.mime_type)
                && chain
                    .folders
                    .iter()
                    .any(|folder| folder.place_is_taken_by(file))
        });
        (false, twin)
    }

    fn require_root_id(&self) -> Result<String, ProviderError> {
        self.root_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or_else(|| {
                ProviderError::permanent(
                    "the Google Drive sync root has not been ensured yet; configuration must be validated before sync work starts",
                )
            })
    }

    fn cache_mapping(&self, path: &str, id: &str) {
        self.bind_in(None, path, id);
    }

    /// [`Self::cache_mapping`] for a walk that noted `seen` before its
    /// first request: it binds nothing once a folder lost its trust
    /// since then. A drop of trust that this binding makes itself is no
    /// change for the walk, and moves `seen` along. Gives whether the
    /// walk can go on writing. The feed ends a place before it drops
    /// the trust there, so a binding can slip in between the two. It is
    /// then one that the feed moves along with the rest, or one that no
    /// confirmation backs and that a read checks by its id.
    fn bind_in(&self, seen: Option<&mut u64>, path: &str, id: &str) -> bool {
        self.bind_over(seen, path, id, |_| true)
    }

    /// [`Self::bind_in`], when `may_replace` says so of the id that the path stands for at
    /// this moment.
    fn bind_over(
        &self,
        seen: Option<&mut u64>,
        path: &str,
        id: &str,
        may_replace: impl FnOnce(Option<&String>) -> bool,
    ) -> bool {
        let mut path_by_id = self
            .path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut id_by_path = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if seen
            .as_ref()
            .is_some_and(|seen| **seen != self.trust_changes_so_far())
            || !may_replace(id_by_path.get(path))
        {
            return false;
        }
        let had = path_by_id.insert(id.to_string(), path.to_string());
        // An object is at one path. The path that it had is free
        // again: a binding left there would stand for an object that
        // is gone from it, and a new file under that name would read
        // as a second file of one name.
        let moved = had.filter(|old| old != path);
        if let Some(old) = &moved
            && id_by_path.get(old).is_some_and(|bound| bound == id)
        {
            id_by_path.remove(old);
        }
        // Another object that holds the old place now can have its own
        // objects cached under it, and the cache cannot tell them from
        // the ones that went along with this object.
        let old_is_taken = moved
            .as_ref()
            .is_some_and(|old| id_by_path.contains_key(old));
        let before = id_by_path.insert(path.to_string(), id.to_string());
        let another_object = before.as_ref().is_some_and(|before| before != id);
        // The object that the path stood for lost it for good: when
        // this one leaves the path too, the path is not its place again.
        let lost = before.filter(|before| {
            before != id && path_by_id.get(before).is_some_and(|known| known == path)
        });
        if let Some(before) = &lost {
            path_by_id.remove(before);
        }
        drop(id_by_path);
        drop(path_by_id);
        // The drops of trust that this binding makes, and the count
        // after the last one.
        let mut own_drops = 0;
        let mut count = None;
        // The folders that a request confirmed under the path are in
        // the object that it stood for.
        if another_object {
            count = Some(self.distrust_folders_at(path));
            own_drops += 1;
        }
        let mut engine_has = self
            .engine_has
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(before) = &lost {
            engine_has.remove(before);
        }
        if let Some(old) = moved {
            // What the cache holds under the old place hangs off this
            // object and went along with it. The engine has none of it
            // at the new place: the object itself, and what is under
            // it, give a walk at their next entry.
            let below = format!("{old}/");
            engine_has.retain(|known, place| known != id && !place.starts_with(&below));
            drop(engine_has);
            if !old_is_taken {
                // A walk that reads under the old place reads a place
                // that is gone.
                count = Some(self.distrust_folders_at(&old));
                own_drops += 1;
                self.reroot_under(&old, path);
            }
        }
        match (seen, count) {
            (Some(seen), Some(count)) => {
                // Another drop in between is a change for the walk.
                let goes_on = count == *seen + own_drops;
                if goes_on {
                    *seen = count;
                }
                goes_on
            }
            _ => true,
        }
    }

    /// Notes that the object `id` is at `path`, and binds the path to
    /// nothing: a feed entry of the object finds where it was, and a
    /// look reads the name.
    fn keep_the_place_of(&self, path: &str, id: &str) {
        self.path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id.to_string(), path.to_string());
    }

    /// Whether the cache binds `path` to the file `id`.
    fn path_is_bound_to(&self, path: &str, id: &str) -> bool {
        self.id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(path)
            .is_some_and(|bound| bound == id)
    }

    /// Forgets where the file `id` lives, and leaves the path it had to
    /// the file that path is bound to.
    fn forget_file(&self, id: &str) {
        for map in [&*self.path_by_id, &self.engine_has] {
            map.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(id);
        }
    }

    /// Records that the engine has the folder `id` at `path`, when the
    /// cache holds that place for it. Each record is a place of the
    /// cache: every change of the cache that moves or drops an id moves
    /// or drops its record too, so the records never outnumber the
    /// cache. Says whether it set the record.
    fn note_the_engine_has(&self, path: &str, id: &str) -> bool {
        let places = self
            .path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !places.get(id).is_some_and(|place| place == path) {
            return false;
        }
        self.engine_has
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id.to_string(), path.to_string());
        true
    }

    /// Before a read of the feed from `cursor`: when the last read was
    /// from the same cursor, the engine did not take its page. Drops the
    /// records that the read set, and gives back the twin walks that it
    /// gave, which are owed again.
    fn forget_a_page_the_engine_did_not_take(&self, cursor: &str) -> Vec<RemoteChange> {
        let Some(read) = self
            .last_read
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .filter(|read| read.from == cursor)
        else {
            return Vec::new();
        };
        let mut engine_has = self
            .engine_has
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for id in &read.recorded {
            engine_has.remove(id);
        }
        read.twin_walks
    }

    fn remember_the_read(&self, read: Option<LastRead>) {
        *self
            .last_read
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = read;
    }

    /// [`Self::note_the_engine_has`] for an entry of the read under
    /// way: a record that it sets goes with the read.
    fn note_in_this_read(&self, path: &str, id: &str) {
        if !self.note_the_engine_has(path, id) {
            return;
        }
        if let Some(read) = self
            .last_read
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
        {
            read.recorded.push(id.to_string());
        }
    }

    /// Whether the engine has the folder `id` at `path`. A place that a
    /// lookup found, on its way down a path under the folder, is not
    /// one: no walk compared the folder there.
    fn the_engine_has(&self, id: &str, path: &str) -> bool {
        self.engine_has
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(id)
            .is_some_and(|place| place == path)
    }

    /// Records where a file the changes feed reported lives, and says
    /// whether that file is the one the path names. Drive lets two
    /// files in one folder have one name. A path is bound to the one
    /// that `find_child` chooses ([`names_the_path_first`]). A change
    /// of the other file must not rebind the path, must not read as a
    /// change of the path, and its removal later must not read as the
    /// removal of the file the path names.
    fn bind_changed_file(&self, path: &str, file: &GdFile) -> Binding {
        if self.path_is_bound_to(path, &file.id) {
            return Binding::ThePath;
        }
        let Some(parent_id) = file.parents.first() else {
            self.cache_mapping(path, &file.id);
            return Binding::ThePath;
        };
        // Two folders can have one name too, and the path of a file
        // is built from the names above it. A file in the folder that
        // lost the name has the text of a path and is not the object
        // at it.
        match self.is_the_folder_above(path, parent_id) {
            Ok(true) => {}
            Ok(false) => {
                self.forget_file(&file.id);
                return Binding::Another;
            }
            Err(_) => return Binding::Unknown,
        }
        let bound = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(path);
        // The echo of a file that this device made, at the place that
        // its create gave it. The check of the create reads the name in
        // its folder, and binds the path then: the object gets its
        // place, and until the check a look reads the name as it does
        // for a path that nothing holds.
        if !bound && self.is_an_unchecked_create(file) {
            self.keep_the_place_of(path, &file.id);
            return Binding::ThePath;
        }
        // The path is bound to another object, or to none: one lookup
        // says which object the name stands for.
        let found = self.children_of_a_name(parent_id, &file.name);
        let kept = found.map(|found| {
            self.note_who_shares(parent_id, &file.name, &found);
            the_one_the_name_stands_for(&found, &file.name).cloned()
        });
        match kept {
            Ok(Some(kept)) if kept.id != file.id => {
                self.cache_mapping(path, &kept.id);
                self.forget_file(&file.id);
                // Equal files become one by themselves, so there is nothing to say of them.
                if !twins::is_a_young_pair(&kept, file, crate::time::wall())
                    && !twins::equal::are_equal(&kept, file)
                {
                    self.report_duplicate(path, file);
                }
                Binding::Another
            }
            Ok(_) => {
                self.cache_mapping(path, &file.id);
                Binding::ThePath
            }
            // The lookup failed, and the path has an object: it keeps
            // it. The changed file can be the second one of its name,
            // and a path bound to that one would bring its content
            // down over the file of the first, and take a removal of
            // it for the removal of the path.
            Err(_) if bound => Binding::Unknown,
            // A path with no object yet takes the changed file, as a
            // folder with one file of that name would.
            Err(_) => {
                self.cache_mapping(path, &file.id);
                Binding::ThePath
            }
        }
    }

    /// Whether `folder_id` is the folder that the path above `path`
    /// names. The maps answer when they hold that folder. When they
    /// hold another id for it, they are out of date or the folder is
    /// the second one of its name, and a request says which.
    fn is_the_folder_above(&self, path: &str, folder_id: &str) -> Result<bool, ProviderError> {
        let Some((folder_path, _)) = path.rsplit_once('/') else {
            return Ok(true);
        };
        let known = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(folder_path)
            .cloned();
        match known {
            None => Ok(true),
            Some(known) if known == folder_id => Ok(true),
            Some(_) => {
                let Ok(folder) = RemotePath::new(folder_path) else {
                    return Ok(true);
                };
                Ok(self
                    .resolve_folder_id(&folder, WalkFrom::Confirmed(FOLDER_ID_TRUST))?
                    .is_some_and(|(id, _)| id == folder_id))
            }
        }
    }

    /// Keeps which objects share a name in the folder `folder_id`: `sharing` gives
    /// each one by its id and its name. A whole listing of the folder comes with
    /// `stands_for`, and it ends what the folder shares no more. An object that left
    /// its name stays noted until the feed told of it: the listing can be one that no
    /// walk asked for, such as the one before a removal of the folder. A lookup of one
    /// name only adds what it saw: the object that is not in it any more can have its
    /// entry later in the same page of the feed.
    fn note_the_shared_names<'a>(
        &self,
        folder_id: &str,
        stands_for: Option<StandsFor<'_>>,
        sharing: impl Iterator<Item = (&'a str, &'a str)>,
    ) {
        let mut noted =
            (self.sharing_a_name.lock()).unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(stands_for) = stands_for {
            noted.retain(|id, names| {
                names.retain(|shared, is_told| {
                    let waits_for_the_feed = !*is_told && !stands_for(&shared.name, id);
                    shared.folder_id != folder_id || waits_for_the_feed
                });
                !names.is_empty()
            });
        }
        for (id, name) in sharing {
            let shared = SharedName {
                folder_id: folder_id.to_string(),
                name: name.to_string(),
            };
            noted
                .entry(id.to_string())
                .or_default()
                .insert(shared, false);
        }
    }

    /// The same from what a lookup of `name` `found`. A young pair is not noted,
    /// as in a listing: the device of the later object takes it out.
    fn note_who_shares(&self, folder_id: &str, name: &str, found: &[GdFile]) {
        let now = crate::time::wall();
        let kept = the_one_the_name_stands_for(found, name);
        let is_another = |file: &&GdFile| {
            kept.is_some_and(|kept| kept.id != file.id && !twins::is_a_young_pair(kept, file, now))
        };
        let others: Vec<&GdFile> = are_shown_as(found, name).filter(is_another).collect();
        let kept = kept.filter(|_| !others.is_empty());
        let sharing = (others.into_iter().chain(kept)).map(|file| (&*file.id, name));
        self.note_the_shared_names(folder_id, None, sharing);
    }

    /// The shared names that the object of `change` had and does not have any
    /// more. The path can stand for another object then, or for one alone, and
    /// no other entry of the feed says so. What it shared stays noted until the
    /// next listing of the folder: the engine can read this page of the feed
    /// again.
    fn shared_names_that_end(&self, change: &GdChange) -> Vec<SharedName> {
        let mut noted =
            (self.sharing_a_name.lock()).unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut ended = Vec::new();
        for (shared, is_told) in noted.get_mut(&change.file_id).into_iter().flatten() {
            let has_it = change.file.as_ref().is_some_and(|file| {
                !change.removed
                    && !file.trashed
                    && file.name == shared.name
                    && file.parents.contains(&shared.folder_id)
            });
            if !has_it {
                *is_told = true;
                ended.push(shared.clone());
            }
        }
        ended
    }

    /// Says one time that a file shares its name with another one in
    /// the same folder and is left in the cloud.
    fn report_duplicate(&self, path: &str, left: &GdFile) {
        let first_report = self
            .reported_duplicates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(left.id.clone());
        if first_report {
            logging::warning(
                "Two files in the cloud folder share one name; Vapor syncs the one that Google Drive made first",
                &[("path", path.to_string())],
            );
        }
    }

    fn evict_path(&self, path: &str) {
        if let Some(id) = self.unbind_path(path) {
            // Only when the file is still known under this path: a
            // listing can have found it under another one since, and
            // that knowledge stays.
            let mut path_by_id = self
                .path_by_id
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if path_by_id.get(&id).is_some_and(|known| known == path) {
                path_by_id.remove(&id);
                self.engine_has
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&id);
            }
        }
    }

    /// Takes `path` from the object `id`, which is in the trash or gone.
    /// One that can be a folder `keeps_its_place` until its entry in
    /// the feed: with no place, that entry would say nothing, and
    /// nobody else tells the engine that a folder is gone. The engine
    /// does not have it any more. When it comes back before that
    /// entry, the entry asks for a walk of it.
    fn unbind_what_left(&self, path: &str, id: &str, keeps_its_place: bool) {
        if !keeps_its_place {
            self.evict_path(path);
            return;
        }
        self.engine_has
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(id);
        self.unbind_path(path);
    }

    /// Takes `path` from the object it stood for, and gives that
    /// object's id. Where the object was stays known: its entry in the
    /// feed can still name the place that it left.
    fn unbind_path(&self, path: &str) -> Option<String> {
        let id = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(path);
        self.distrust_folders_at(path);
        id
    }

    /// A folder that changed takes the trust of everything under it
    /// with it: those paths hang off the old place. Gives the count of
    /// dropped trusts with this one.
    fn distrust_folders_at(&self, path: &str) -> u64 {
        let below = format!("{path}/");
        let mut confirmed = self
            .folder_confirmed_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        confirmed.retain(|folder, _| folder != path && !folder.starts_with(&below));
        self.trust_changes.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// The count that a walk notes before its first request
    /// ([`Self::trust_changes`]).
    fn trust_changes_so_far(&self) -> u64 {
        self.trust_changes.load(Ordering::SeqCst)
    }

    /// Counts a change of an object that the cache did not know, with no
    /// trust to drop: a walk can be reading that object at the place
    /// that it left.
    fn count_a_change_of_an_unknown_object(&self) {
        let _confirmed = self
            .folder_confirmed_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.trust_changes.fetch_add(1, Ordering::SeqCst);
    }

    /// Where the cache last saw the object `id`. A place of an object is
    /// bound to that object or to no object. A look that found the object
    /// under another name leaves its place bound to no object, until an entry
    /// of the feed moves or ends it. Only a file that this device just made can
    /// have a place that another object holds ([`GdriveUploadSession::note_the_place`]):
    /// it has none then.
    fn place_of(&self, id: &str) -> Option<String> {
        let path = self
            .path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(id)
            .cloned()?;
        let another_has_it = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&path)
            .is_some_and(|bound| bound != id);
        (!another_has_it).then_some(path)
    }

    /// Ends the place of the object `id`, when it is `at` or, with no
    /// `at`, whatever it is. After this the cache holds no place for
    /// the object, and the path stands for no object unless another
    /// object holds it. One pass of the locks reads and ends the place,
    /// so a listing on another worker cannot slip in between.
    fn end_place(&self, id: &str, at: Option<&str>) -> EndedPlace {
        let mut path_by_id = self
            .path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut id_by_path = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(path) = path_by_id
            .get(id)
            .filter(|known| at.is_none_or(|at| at == known.as_str()))
            .cloned()
        else {
            return EndedPlace::Unknown;
        };
        path_by_id.remove(id);
        let taken = id_by_path.get(&path).is_some_and(|bound| bound != id);
        if !taken {
            // A look can have freed the path before.
            id_by_path.remove(&path);
        }
        drop(id_by_path);
        drop(path_by_id);
        self.engine_has
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(id);
        if taken {
            return EndedPlace::Taken;
        }
        self.distrust_folders_at(&path);
        EndedPlace::Left(path)
    }

    /// Sends the object `id` to the trash. The answer is the object as it went.
    fn send_to_the_trash(&self, id: &str) -> Result<GdFile, NotInTheTrash> {
        let can_land = |error| NotInTheTrash {
            error,
            lands_never: false,
        };
        let response = self
            .execute_authed(
                "PATCH",
                format!("{API_BASE}/files/{id}?fields={FILE_FIELDS}"),
                vec![("Content-Type".to_string(), "application/json".to_string())],
                br#"{"trashed":true}"#.to_vec(),
            )
            .map_err(can_land)?;
        if response.status >= 300 {
            let code = extract_api_reason(&String::from_utf8_lossy(&response.body));
            return Err(NotInTheTrash {
                error: classify_api_failure(&response),
                lands_never: response.status < 500 && code.is_some(),
            });
        }
        serde_json::from_slice(&response.body)
            .map_err(|error| can_land(unparsable("Drive API response", &error)))
    }

    /// The feed named the objects that `is_named` knows. A request whose answer was
    /// lost can have landed on one of them now, so a check that waits for that
    /// looks again. It looks before the engine hears of the change.
    fn the_feed_named(&self, is_named: impl Fn(&str) -> bool) {
        self.replaced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .change_waiting(|check| is_named(&check.file_id), WaitingCheck::is_named);
        if self.look_again_at_deletions(is_named) {
            self.settle_deletion_checks();
        }
    }

    /// The feed starts again, and the changes before that point are not read.
    /// Whatever waits for an entry of it ends, or looks again at the next poll.
    fn the_feed_lost_its_place(&self) {
        self.forget_what_the_trash_held();
        self.forget_the_places_no_path_names();
        self.look_again_at_deletions(|_| true);
        crate::deletion_checks::look_again_at(&self.moves, |_| true);
        self.look_again_at_late_creates();
        self.replaced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .change_waiting(|_| true, WaitingCheck::is_named);
        let mut noted =
            (self.sharing_a_name.lock()).unwrap_or_else(|poisoned| poisoned.into_inner());
        for is_told in noted.values_mut().flat_map(BTreeMap::values_mut) {
            *is_told = true;
        }
    }

    /// Drops each place that no path names. A look left it for an entry
    /// of the feed that moves or ends it, and the feed starts again
    /// after that entry.
    fn forget_the_places_no_path_names(&self) {
        let mut path_by_id = self
            .path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let id_by_path = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        path_by_id.retain(|id, path| id_by_path.get(path).is_some_and(|bound| bound == id));
        drop(id_by_path);
        self.engine_has
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|id, place| path_by_id.get(id) == Some(place));
    }

    /// Forgets every file and folder the cache holds under `path`. A
    /// folder that got another name or another place takes them along,
    /// and what the cache says about them names the old place: a lookup
    /// of an old path would find a file that is not there, and a file
    /// made later at that path would count as the second of its name.
    fn forget_under(&self, path: &str) {
        let below = format!("{path}/");
        self.id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|known, _| !known.starts_with(&below));
        for map in [&*self.path_by_id, &self.engine_has] {
            map.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|_, known| !known.starts_with(&below));
        }
    }

    /// Moves what the cache holds under the folder `from` to the same
    /// place under `to`: the folder got another name or another place,
    /// and everything in it went along with the id it had.
    fn reroot_under(&self, from: &str, to: &str) {
        let below = format!("{from}/");
        let moved = |known: &str| format!("{to}/{}", &known[below.len()..]);
        let mut id_by_path = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let old_paths: Vec<String> = id_by_path
            .range(below.clone()..)
            .take_while(|(known, _)| known.starts_with(&below))
            .map(|(known, _)| known.clone())
            .collect();
        for old_path in old_paths {
            if let Some(id) = id_by_path.remove(&old_path) {
                id_by_path.insert(moved(&old_path), id);
            }
        }
        drop(id_by_path);
        for map in [&*self.path_by_id, &self.engine_has] {
            for known in map
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .values_mut()
            {
                if known.starts_with(&below) {
                    *known = moved(known);
                }
            }
        }
    }

    /// The path a feed entry gives its file, when the cache knows the
    /// folder that holds it. No request.
    fn path_from_the_cache(&self, file: &GdFile) -> Option<String> {
        self.path_in_the_cache(file.parents.first()?, &file.name)
    }

    /// The path of `name` in the folder `parent`, when the cache knows that
    /// folder. No request.
    fn path_in_the_cache(&self, parent: &str, name: &str) -> Option<String> {
        let root_id = self
            .root_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()?;
        if parent == root_id {
            return Some(name.to_string());
        }
        let parent_path = self.place_of(parent)?;
        Some(format!("{parent_path}/{name}"))
    }

    /// Notes that requests confirmed `path` as the folder `id`, the
    /// oldest of them at `at`, for a walk that noted `seen` before its
    /// first request. Under the lock under which a trust is dropped, so
    /// a walk that a dropped trust passed confirms nothing. Gives
    /// whether it noted it.
    fn trust_folder(&self, seen: u64, path: &str, id: &str, at: std::time::Instant) -> bool {
        let mut confirmed = self
            .folder_confirmed_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if seen != self.trust_changes_so_far() {
            return false;
        }
        confirmed.insert(path.to_string(), (id.to_string(), at));
        true
    }

    /// The cached id of the folder at `path`, when a request confirmed
    /// it within [`FOLDER_ID_TRUST`].
    fn trusted_folder_id(&self, path: &str) -> Option<String> {
        self.confirmed_folder(path, FOLDER_ID_TRUST)
            .map(|(id, _)| id)
    }

    /// The cached id of the folder at `path`, when a request confirmed it
    /// within `within`, with the time of the confirmation.
    fn confirmed_folder(
        &self,
        path: &str,
        within: Duration,
    ) -> Option<(String, std::time::Instant)> {
        let (id, confirmed_at) = self
            .folder_confirmed_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(path)
            .cloned()?;
        if crate::time::since(confirmed_at) > self.trust_of_a_folder(path)?.min(within) {
            return None;
        }
        // A time that the path kept from a folder that left it confirms
        // no other folder that the cache binds there later.
        let bound = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(path)
            .is_some_and(|bound| *bound == id);
        bound.then_some((id, confirmed_at))
    }

    /// The id of the folder at `path`, with the time from which it
    /// stands: one confirmed within the time of `from`, or the one a
    /// lookup finds from where `from` says, which is then trusted. A
    /// removal takes no folder confirmed before it. `None` when there
    /// is no folder there, or only one that is not where the path says
    /// yet ([`Found::joined`]).
    fn resolve_folder_id(
        &self,
        path: &RemotePath,
        from: WalkFrom,
    ) -> Result<Option<(String, std::time::Instant)>, ProviderError> {
        if let WalkFrom::Confirmed(within) = from
            && let Some(confirmed) = self.confirmed_folder(path.as_str(), within)
        {
            return Ok(Some(confirmed));
        }
        let found = self.look_up(path, false, from)?;
        if found.joined {
            return Ok(None);
        }
        match found.file {
            Some(file) if file.mime_type == FOLDER_MIME => {
                let mut seen = found.seen;
                if self.bind_in(Some(&mut seen), path.as_str(), &file.id) {
                    self.trust_folder(seen, path.as_str(), &file.id, found.confirmed_at);
                }
                Ok(Some((file.id, found.confirmed_at)))
            }
            _ => Ok(None),
        }
    }

    /// The listing of `directory`, and whether it came to its end.
    /// `each_page` gets the entries of each page as it comes, and stops the
    /// listing with `false`. One that stopped before its end is empty, binds
    /// no name to an object, and reports no second file of a name: a page
    /// after it can hold the object that every lookup finds.
    fn children_of(
        &self,
        directory: &RemotePath,
        mut each_page: Option<&mut dyn FnMut(Vec<RemoteEntry>) -> bool>,
    ) -> Result<(crate::RemoteListing, bool), ProviderError> {
        let gives_pages = each_page.is_some();
        let mut goes_on = |page| each_page.as_mut().is_none_or(|each_page| each_page(page));
        let mut unsyncable = Vec::new();
        let found = self.look_up(directory, true, WalkFrom::Confirmed(FOLDER_ID_TRUST))?;
        let Some(folder) = found.file else {
            return Err(ProviderError::not_found(format!(
                "remote directory {directory} does not exist"
            )));
        };
        // The folders of this device whose children go into this one and
        // have not moved yet are read first: a child that moves in the
        // meantime is then in one of the two reads. Between two of them
        // one name stands for the object that every lookup finds.
        let mut joined: BTreeMap<String, (RemotePath, GdFile)> = BTreeMap::new();
        for own_id in &found.joining {
            let mut page_token: Option<String> = None;
            loop {
                let list = self
                    .page_of_children(own_id, page_token.as_deref())
                    .map_err(twins::a_joining_folder_went_away)?;
                let mut page = Vec::new();
                for file in list.files {
                    if is_google_native_non_folder(&file.mime_type) {
                        continue;
                    }
                    let Ok(child) = directory.join(&file.name) else {
                        continue;
                    };
                    if gives_pages {
                        page.push(Self::entry_from_file(&child, &file));
                    }
                    match joined.get(&file.name) {
                        Some((_, other)) if names_the_path_first(other, &file).is_le() => {}
                        _ => {
                            joined.insert(file.name.clone(), (child, file));
                        }
                    }
                }
                if !goes_on(page) {
                    return Ok(Default::default());
                }
                match list.next_page_token {
                    Some(token) => page_token = Some(token),
                    None => break,
                }
            }
        }
        // One entry for each name: the object that every lookup of that
        // path finds ([`names_the_path_first`]).
        let mut by_name: BTreeMap<String, (RemotePath, GdFile)> = BTreeMap::new();
        // The files that lost their name. Only the end of the listing says
        // which object has it.
        let mut left_out = Vec::new();
        let mut page_token: Option<String> = None;
        let now = crate::time::wall();
        loop {
            let list = self.page_of_children(&folder.id, page_token.as_deref())?;
            let mut page = Vec::new();
            for file in list.files {
                if is_google_native_non_folder(&file.mime_type) {
                    continue;
                }
                let Ok(child) = directory.join(&file.name) else {
                    // A Drive name may contain `/`, which the sync path
                    // model cannot represent; say so, or the file would
                    // simply never sync with no trace of why. One time
                    // for each file: a listing runs at every scan.
                    let first_report = self
                        .reported_duplicates
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .insert(file.id.clone());
                    if first_report {
                        logging::warning(
                            "A file in Google Drive has a name that cannot be a sync path; it stays in the cloud. Rename it in Google Drive",
                            &[
                                ("directory", directory.as_str().to_string()),
                                ("name", file.name.clone()),
                            ],
                        );
                    }
                    unsyncable.push(crate::UnsyncableRemoteName {
                        id: file.id.clone(),
                        name: file.name.clone(),
                        folder: file.mime_type == FOLDER_MIME,
                        reason: "its name cannot be a path on a device (a `/` or a `\\` in it, \
                             or a name that is `.` or `..`)"
                            .to_string(),
                    });
                    continue;
                };
                if gives_pages {
                    page.push(Self::entry_from_file(&child, &file));
                }
                match by_name.remove(&file.name) {
                    None => {
                        by_name.insert(file.name.clone(), (child, file));
                    }
                    Some((path, other)) => {
                        let (kept, left) = if names_the_path_first(&other, &file).is_le() {
                            (other, file)
                        } else {
                            (file, other)
                        };
                        // Two devices made the name at the same moment,
                        // and the device of the later object still
                        // takes it out: nothing to ask about yet.
                        let young = twins::is_a_young_pair(&kept, &left, now);
                        if !young {
                            left_out.push(left);
                        }
                        by_name.insert(kept.name.clone(), (path, kept));
                    }
                }
            }
            let goes_on = goes_on(page);
            match list.next_page_token {
                Some(_) if !goes_on => return Ok(Default::default()),
                Some(token) => page_token = Some(token),
                None => break,
            }
        }
        let sharing = left_out.iter().flat_map(|left| {
            let kept = by_name.get(&left.name).map(|(_, kept)| kept);
            (kept.into_iter().chain([left])).map(|file| (&*file.id, &*file.name))
        });
        let stands_for =
            |name: &str, id: &str| by_name.get(name).is_some_and(|(_, file)| file.id == id);
        self.note_the_shared_names(&folder.id, Some(&stands_for), sharing);
        // What a listing reads in a folder that joins is not where its
        // path says, and no cache holds it.
        // A listing that a drop of trust passed binds nothing, as a walk.
        if !found.joined {
            let mut seen = found.seen;
            for (path, file) in by_name.values() {
                if !self.bind_in(Some(&mut seen), path.as_str(), &file.id) {
                    break;
                }
            }
        }
        let mut entries: Vec<RemoteEntry> = by_name
            .values()
            .map(|(path, file)| Self::entry_from_file(path, file))
            .collect();
        // A name that the folder holds stands for its own object: the
        // merge keeps that one.
        entries.extend(
            joined
                .iter()
                .filter(|(name, _)| !by_name.contains_key(*name))
                .map(|(_, (path, file))| Self::entry_from_file(path, file)),
        );
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        unsyncable.sort_by(|a, b| a.name.cmp(&b.name));
        left_out.sort_by(names_the_path_first);
        let mut twins: BTreeMap<&str, Vec<crate::RemoteTwin>> = BTreeMap::new();
        for left in &left_out {
            if let Some((_, kept)) = by_name.get(&left.name) {
                twins
                    .entry(&left.name)
                    .or_insert_with(|| vec![twins::equal::twin(kept)])
                    .push(twins::equal::twin(left));
            }
        }
        let twins: Vec<_> = twins
            .into_iter()
            .map(|(name, objects)| crate::RemoteTwins {
                name: name.to_string(),
                objects,
            })
            .collect();
        // Equal files become one by themselves, so there is nothing to say of them.
        for different in twins.iter().filter(|twins| !twins.are_equal()) {
            if let Some((path, _)) = by_name.get(&different.name) {
                for left in left_out.iter().filter(|left| left.name == different.name) {
                    self.report_duplicate(path.as_str(), left);
                }
            }
        }
        let listing = crate::RemoteListing {
            entries,
            unsyncable,
            twins,
        };
        Ok((listing, true))
    }

    /// One page of the children of the folder `folder_id` that are not
    /// in the trash.
    fn page_of_children(
        &self,
        folder_id: &str,
        page_token: Option<&str>,
    ) -> Result<GdFileList, ProviderError> {
        let query = format!(
            "'{}' in parents and trashed = false",
            escape_query(folder_id)
        );
        let mut url = format!(
            "{API_BASE}/files?q={}&fields=nextPageToken,files({FILE_FIELDS})&pageSize=1000",
            oauth::url_encode(&query)
        );
        if let Some(token) = page_token {
            url.push_str(&format!("&pageToken={}", oauth::url_encode(token)));
        }
        self.api_json("GET", url, None)
    }

    /// Walks to the folder at `cloud_root` and has the provider work in
    /// it, when its id is `identity` or no identity is asked for. With
    /// `make`, a folder that is missing on the way is made; without,
    /// the walk ends with `NotFound` there. Returns the id of the
    /// folder, which is its identity.
    ///
    /// Another device can make the same folders in the same moment, so
    /// a walk that makes one leaves a record, and its folders carry the
    /// token of that record ([`twins`]).
    fn take_root(
        &self,
        cloud_root: &str,
        make: bool,
        identity: Option<&str>,
    ) -> Result<String, ProviderError> {
        let walk = self.start_root_walk();
        let segments = cloud_root_segments(cloud_root)?;
        let mut parent_id = MY_DRIVE.to_string();
        let mut chain = Vec::with_capacity(segments.len());
        let mut made: Option<twins::RootReport> = None;
        for (at, segment) in segments.iter().enumerate() {
            let folder = match self.find_child(&parent_id, segment)? {
                Some(existing) if existing.mime_type == FOLDER_MIME => existing,
                Some(_) => {
                    return Err(ProviderError::permanent(format!(
                        "cloudRoot component '{segment}' exists in Drive but is not a folder"
                    )));
                }
                None if make => {
                    let report = made.get_or_insert_with(|| {
                        twins::RootReport::begin(&self.twins, &parent_id, &segments[at..])
                    });
                    match self.create_folder(&parent_id, segment, report.token()) {
                        Ok(folder) => {
                            report.made(&folder.id);
                            folder
                        }
                        Err(error) => {
                            if let Some(report) = made.take() {
                                report.failed(&error);
                            }
                            return Err(error);
                        }
                    }
                }
                None => {
                    return Err(ProviderError::not_found(format!(
                        "the cloud root {cloud_root} has no folder '{segment}' in Google Drive"
                    )));
                }
            };
            chain.push(RootFolder::found(&folder, segment, &parent_id));
            parent_id = folder.id;
        }
        if let Some(report) = made {
            report.landed();
        }
        self.remember_root_chain(walk, chain);
        // Another folder at the path: the provider keeps the root and
        // the objects that it knows, and the engine asks about it.
        if identity.is_some_and(|identity| identity != parent_id) {
            return Ok(parent_id);
        }
        let was = {
            let mut root_id = self
                .root_id
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // The daemon checks its roots all day long. The line is
            // for the first answer and for a root that is another
            // folder now.
            if root_id.as_deref() == Some(parent_id.as_str()) {
                return Ok(parent_id);
            }
            logging::info(
                "Google Drive sync root is ready",
                &[("cloud_root", cloud_root.to_string())],
            );
            root_id.replace(parent_id.clone())
        };
        if was.is_some() {
            // Another folder is the cloud root now. Every path that
            // this provider holds for an id is a path of the folder
            // before it, and a feed entry for such an id is no change
            // of this root.
            self.forget_the_objects_it_knows();
        }
        Ok(parent_id)
    }

    /// Reads which account the sign-in is for, so that the providers of
    /// one account in this process share its rate limit. One
    /// request, the first time a check of the root reaches this point.
    /// When it fails the provider counts its own refusals, and the next
    /// check of the root reads again.
    fn learn_the_account(&self) {
        if self.tokens.account.knows_its_account() {
            return;
        }
        let url = format!("{API_BASE}/about?fields=user(permissionId)");
        match self.api_json::<GdAbout>("GET", url, None) {
            Ok(about) => {
                if let Some(account) = about
                    .user
                    .and_then(|user| user.permission_id)
                    .filter(|id| !id.is_empty())
                {
                    self.tokens.account.join(&account);
                }
            }
            Err(error) => logging::debug(
                "Could not read the account of the Google Drive sign-in; the profile counts its own rate-limit refusals until the next check of the cloud root",
                &[("error_kind", format!("{:?}", error.kind))],
            ),
        }
    }

    fn find_child(&self, parent_id: &str, name: &str) -> Result<Option<GdFile>, ProviderError> {
        let found = self.children_of_a_name(parent_id, name)?;
        Ok(the_one_the_name_stands_for(&found, name).cloned())
    }

    /// What Google Drive has in the folder `parent_id` for a lookup of `name`.
    fn children_of_a_name(
        &self,
        parent_id: &str,
        name: &str,
    ) -> Result<Vec<GdFile>, ProviderError> {
        let list: GdFileList = self.api_json("GET", named_children_url(parent_id, name), None)?;
        Ok(list.files)
    }

    /// The id of the folder that holds a cache-hit file at `path`, when
    /// the file still names `path`: identical leaf name and parent
    /// folder, with the time from which that folder stands (the root:
    /// now). `None` when it does not. An external rename or move
    /// leaves the cached id valid but pointing at a different
    /// name/parent, so a stale hit would otherwise upload local edits
    /// onto the wrong file (or one moved outside the sync root) and
    /// never recreate the original.
    fn folder_of_a_cached_hit(
        &self,
        path: &RemotePath,
        file: &GdFile,
        root_id: &str,
        from: WalkFrom,
    ) -> Result<Option<(String, std::time::Instant)>, ProviderError> {
        let leaf = path.as_str().rsplit('/').next().unwrap_or("");
        if file.name != leaf {
            return Ok(None);
        }
        let expected_parent = match path.parent() {
            Some(parent) if !parent.is_root() => match self.resolve_folder_id(&parent, from)? {
                Some(confirmed) => confirmed,
                None => return Ok(None),
            },
            _ => (root_id.to_string(), crate::time::instant()),
        };
        Ok(file
            .parents
            .contains(&expected_parent.0)
            .then_some(expected_parent))
    }

    /// Whether a look that found `file` away from `path`, where the
    /// cache had it, leaves the object its old place. The entry of the
    /// object, or the one of a folder above it, moves that place or
    /// ends it. A folder above whose path another object holds now gets
    /// an entry that ends no place under it, so a place there is gone.
    fn keeps_its_place(&self, path: &RemotePath, file: &GdFile) -> bool {
        let Some(parent_path) = path.parent().filter(|parent| !parent.is_root()) else {
            return true;
        };
        // The folders above that the cache had at the parent path. A
        // folder that the cache does not know is another one: the
        // object left the synced folder, or went into a folder that no
        // listing saw, and its own entry comes.
        let above: Vec<String> = {
            let path_by_id = self
                .path_by_id
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            file.parents
                .iter()
                .filter(|parent| {
                    path_by_id
                        .get(parent.as_str())
                        .is_some_and(|known| known == parent_path.as_str())
                })
                .cloned()
                .collect()
        };
        let id_by_path = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        !above.iter().any(|folder| {
            id_by_path
                .get(parent_path.as_str())
                .is_some_and(|bound| bound != folder)
        })
    }

    /// Resolves a remote path to a Drive file for a read, with a walk
    /// (that caches each segment) from a folder confirmed within
    /// [`FOLDER_ID_TRUST`].
    fn resolve(&self, path: &RemotePath) -> Result<Option<GdFile>, ProviderError> {
        Ok(self
            .look_up(path, false, WalkFrom::Confirmed(FOLDER_ID_TRUST))?
            .file)
    }

    /// [`Self::resolve`] for a write: one through an object that is
    /// not where its path says yet waits ([`Found::joined`]). A write
    /// walks from a folder confirmed within [`FOLDER_WRITE_TRUST`], and
    /// a removal from the root ([`WalkFrom::Root`]).
    fn resolve_to_write(
        &self,
        path: &RemotePath,
        from: WalkFrom,
    ) -> Result<Option<GdFile>, ProviderError> {
        let found = self.look_up(path, false, from)?;
        if found.joined {
            return Err(twins::a_write_waits_for_the_merge());
        }
        Ok(found.file)
    }

    /// Where the object `id` is now, for a look that found nothing at the path that it had.
    ///
    /// Drive can hold two objects of one name, and a path stands for one of them. The maps know
    /// the path of most folders, so one lookup shows an object that a path stands for. Without
    /// that, each name is asked for from the object up to the cloud root. Drive says nothing
    /// at an object whose folder is in the trash, or out of the cloud root.
    fn where_is(&self, id: &str) -> Result<Whereabouts, ProviderError> {
        let url = format!("{API_BASE}/files/{id}?fields={FILE_FIELDS},explicitlyTrashed");
        let file: GdFile = match self.api_json("GET", url, None) {
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                return Ok(Whereabouts::Away);
            }
            file => file?,
        };
        if file.explicitly_trashed {
            return Ok(Whereabouts::Removed);
        }
        let root_id = self.require_root_id()?;
        let now = crate::time::instant();
        let is_fresh =
            |since: &std::time::Instant| now.saturating_duration_since(*since) < FOLDER_ID_TRUST;
        let shadowed =
            || (self.shadowed_folders.lock()).unwrap_or_else(|poisoned| poisoned.into_inner());
        if !file.trashed
            && let Some(folder) = file.parents.first()
            && shadowed().get(folder).is_some_and(is_fresh)
        {
            return Ok(Whereabouts::Shadowed);
        }
        if !file.trashed
            && let Some(above) = file
                .parents
                .first()
                .and_then(|folder| self.place_of(folder))
            && let Ok(path) = RemotePath::new(format!("{above}/{}", file.name))
            && let Some(found) = self.resolve(&path)?
            && found.id == file.id
        {
            return Ok(Whereabouts::At(path, Box::new(found)));
        }
        let mut names = Vec::new();
        let (mut is_shadowed, mut by_a_folder, mut is_shown) = (false, false, true);
        let mut at = file.clone();
        for _ in 0..64 {
            if at.trashed {
                return Ok(Whereabouts::Away);
            }
            let Some(folder) = at.parents.first() else {
                return Ok(Whereabouts::Away);
            };
            let has_its_name = match is_a_path_segment(&at.name) {
                false => false,
                true => match self.find_child(folder, &at.name)? {
                    Some(found) => found.id == at.id,
                    None => {
                        is_shown = false;
                        true
                    }
                },
            };
            if !has_its_name {
                is_shadowed = true;
                by_a_folder |= !names.is_empty();
            }
            names.push(at.name);
            if *folder == root_id {
                names.reverse();
                if by_a_folder && let Some(folder) = file.parents.first() {
                    let mut shadowed = shadowed();
                    shadowed.retain(|_, since| is_fresh(since));
                    shadowed.insert(folder.clone(), now);
                }
                return match RemotePath::new(names.join("/")) {
                    _ if is_shadowed => Ok(Whereabouts::Shadowed),
                    Ok(path) if is_shown => Ok(Whereabouts::At(path, Box::new(file))),
                    Ok(_) => Err(ProviderError::transient(
                        "a listing of Google Drive does not show an object that is alive yet",
                    )),
                    Err(_) => Ok(Whereabouts::Shadowed),
                };
            }
            let Some(above) = self.read_object(folder)? else {
                return Ok(Whereabouts::Away);
            };
            at = above;
        }
        Ok(Whereabouts::Away)
    }

    /// The entry named `name` in the folder `folder_id` that is in the
    /// trash with no request of its own. Drive marks what a folder
    /// holds as in the trash a moment after the folder went there, and
    /// leaves the mark on an entry from time to time when the folder
    /// comes out, or when the entry moves out with a folder above it.
    /// The caller found the folder live, so no folder above the entry
    /// is in the trash. `None` when each entry of the name went by a
    /// request of its own, or none is there. A name above the last one
    /// of a path takes a folder only (`folder_only`). The query has no
    /// filter for the request, and the entries of the name are chosen
    /// as a live lookup chooses them, so every page is read.
    fn marked_child(
        &self,
        folder_id: &str,
        name: &str,
        folder_only: bool,
    ) -> Result<Option<GdFile>, ProviderError> {
        let key = (folder_id.to_string(), name.to_string());
        // A note answers only "in the trash by request", and saves only
        // the query for the trash: the look asked for a live entry of
        // the name before it came here, so an entry that came back is
        // found. No look reports Absent from a note alone.
        if self.a_trash_note_answers(&key, None) {
            return Ok(None);
        }
        let query = format!(
            "'{}' in parents and name = '{}' and trashed = true",
            escape_query(folder_id),
            escape_query(name)
        );
        let mut by_request = false;
        let mut marked = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let mut url = format!(
                "{API_BASE}/files?q={}&fields={}&pageSize=1000",
                oauth::url_encode(&query),
                concat!(
                    "nextPageToken,files(",
                    file_fields!(),
                    ",explicitlyTrashed)"
                ),
            );
            if let Some(token) = &page_token {
                url.push_str(&format!("&pageToken={}", oauth::url_encode(token)));
            }
            let list: GdFileList = self.api_json("GET", url, None)?;
            // The query matches other spellings of the name too.
            for file in list.files {
                if file.name != name || is_google_native_non_folder(&file.mime_type) {
                    continue;
                }
                if file.explicitly_trashed {
                    by_request = true;
                } else {
                    marked.push(file);
                }
            }
            match list.next_page_token {
                Some(token) => page_token = Some(token),
                None => break,
            }
        }
        if by_request && marked.is_empty() {
            self.note_trashed_by_request(key, TrashNote::Looked(crate::time::instant()));
        }
        Ok(marked
            .into_iter()
            .filter(|file| !folder_only || file.mime_type == FOLDER_MIME)
            .min_by(names_the_path_first))
    }

    /// Whether a note says that each entry of the name in the folder is
    /// in the trash by a request of its own. A note of the feed is used
    /// here and ends. For a caller that knows the id of its object (`known`), only a note of
    /// that object answers: the name can be the one of another object, in another folder of
    /// one name.
    fn a_trash_note_answers(&self, key: &(String, String), known: Option<&str>) -> bool {
        let mut notes = self
            .trashed_by_request
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match notes.get(key) {
            Some(TrashNote::Looked(at)) => {
                known.is_none() && crate::time::since(*at) <= TRASHED_BY_REQUEST_TRUST
            }
            Some(TrashNote::Reported(id)) if known.is_none_or(|known| known == id) => {
                notes.remove(key);
                true
            }
            _ => false,
        }
    }

    fn note_trashed_by_request(&self, key: (String, String), note: TrashNote) {
        let mut notes = self
            .trashed_by_request
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let TrashNote::Looked(_) = note {
            notes.retain(|_, kept| match kept {
                TrashNote::Looked(at) => crate::time::since(*at) <= TRASHED_BY_REQUEST_TRUST,
                TrashNote::Reported(_) => true,
            });
        }
        if notes.len() >= TRASH_NOTES_MAX {
            notes.clear();
        }
        notes.insert(key, note);
    }

    /// A change of an entry ends each note of its name in each folder
    /// that holds it.
    fn forget_trash_answers_of(&self, file: &GdFile) {
        let mut notes = self
            .trashed_by_request
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for parent in &file.parents {
            notes.remove(&(parent.clone(), file.name.clone()));
        }
    }

    /// Ends every note of the trash, and every hidden path. A note
    /// holds only while the feed would end it: a new start of the feed
    /// can skip the change that does, and another cloud root has
    /// other folders.
    fn forget_what_the_trash_held(&self) {
        self.trashed_by_request
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.hidden_paths
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn remember_hidden_path(&self, path: &RemotePath, found: HiddenPath) {
        let mut hidden = self
            .hidden_paths
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        hidden.retain(|_, found| crate::time::since(found.found_at) <= HIDDEN_PATH_TRUST);
        hidden.insert(path.as_str().to_string(), found);
    }

    fn take_hidden_path(&self, path: &RemotePath) -> Option<HiddenPath> {
        self.hidden_paths
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(path.as_str())
            .filter(|found| crate::time::since(found.found_at) <= HIDDEN_PATH_TRUST)
    }

    /// The lookup behind [`Self::resolve`]: [`Self::look_once`], and in two cases a
    /// second one.
    ///
    /// The object can leave a folder after the look found that folder: a merge of two
    /// folders moves it. The folder has lost its trust in that time, and that the
    /// object is not there says nothing.
    ///
    /// The object can carry the tag of a write that got no answer. That write
    /// counts as landed only when the folders above were still there after it: Drive
    /// writes into an object of a folder in the trash too, and marks the object some
    /// seconds later. The first look can trust a folder from before the write. It
    /// also shows that the write is in the object, so what the second one reads of
    /// each folder up to the root is from after the write. A single look from the root
    /// does not show that: it can read a folder, and the write lands after that. The
    /// path can name another object by then.
    fn look_up(
        &self,
        path: &RemotePath,
        for_a_listing: bool,
        from: WalkFrom,
    ) -> Result<Found, ProviderError> {
        let mut found = self.look_once(path, for_a_listing, from)?;
        if let Some(missing) = &found.missing
            && found.seen != self.trust_changes_so_far()
        {
            let above: Vec<&str> = path.as_str().split('/').take(missing.at).collect();
            if self.trusted_folder_id(&above.join("/")).as_ref() != Some(&missing.folder_id) {
                found = self.look_once(path, for_a_listing, WalkFrom::Root)?;
            }
        }
        let tag = found.file.as_ref().and_then(GdFile::tag);
        let Some(lost) = tag.filter(|tag| self.landings.got_no_answer(tag)) else {
            return Ok(found);
        };
        let again = self.look_once(path, for_a_listing, WalkFrom::Root)?;
        if again.file.as_ref().and_then(GdFile::tag) == Some(lost) {
            self.landings.note_outcome(lost);
        }
        Ok(again)
    }

    /// One lookup of a path. A listing asks for the folders that join the
    /// folder too, and those take the walk from the root: the folders above
    /// a folder say which ones join it.
    ///
    /// A path whose id the cache holds costs one read of the id, and
    /// the folder above it is confirmed as `from` says. A walk lists
    /// one name in each folder, from where `from` says, and confirms
    /// each folder on the way that it finds where its path says
    /// ([`Self::trust_folder`]), from the time of the folder where it
    /// started: a path stands no longer than the oldest request that it
    /// rests on.
    fn look_once(
        &self,
        path: &RemotePath,
        for_a_listing: bool,
        from: WalkFrom,
    ) -> Result<Found, ProviderError> {
        let root_id = self.require_root_id()?;
        self.take_in_what_landings_found();
        let seen = self.trust_changes_so_far();
        if path.is_root() {
            return Ok(Found {
                file: Some(GdFile {
                    id: root_id,
                    mime_type: FOLDER_MIME.to_string(),
                    ..GdFile::default()
                }),
                joined: false,
                joining: Vec::new(),
                missing: None,
                folders: Vec::new(),
                confirmed_at: crate::time::instant(),
                seen,
            });
        }
        let cached_id = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(path.as_str())
            .cloned()
            .filter(|_| !for_a_listing || !self.owes_a_folder_check());
        if let Some(id) = cached_id {
            let asked_at = crate::time::instant();
            let url = format!("{API_BASE}/files/{id}?fields={FILE_FIELDS}");
            match self.api_json::<GdFile>("GET", url, None) {
                Ok(file) if !file.trashed => {
                    if let Some((holder, holder_confirmed_at)) =
                        self.folder_of_a_cached_hit(path, &file, &root_id, from)?
                    {
                        let folders = path
                            .parent()
                            .filter(|parent| !parent.is_root())
                            .map(|parent| (parent.as_str().to_string(), holder))
                            .into_iter()
                            .collect();
                        return Ok(Found {
                            file: Some(file),
                            joined: false,
                            joining: Vec::new(),
                            missing: None,
                            folders,
                            confirmed_at: asked_at.min(holder_confirmed_at),
                            seen,
                        });
                    }
                    // Renamed or moved away, itself or with a folder
                    // above it: the path is no longer the object's, and
                    // the walk looks for it again. The object keeps its
                    // old place until an entry in the feed, which can
                    // come after this look, moves it or ends it. Under a
                    // folder whose path another object holds now, no
                    // entry moves or ends a place, so the look forgets
                    // it.
                    if self.keeps_its_place(path, &file) {
                        self.unbind_path(path.as_str());
                    } else {
                        self.evict_path(path.as_str());
                    }
                }
                // Trashed or 404: the cached mapping is stale. The path
                // stands for no object from here on, and the fresh
                // segment walk says what it names now.
                Ok(file) => {
                    let keeps = file.mime_type == FOLDER_MIME && self.keeps_its_place(path, &file);
                    self.unbind_what_left(path.as_str(), &id, keeps);
                }
                Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                    self.unbind_what_left(path.as_str(), &id, true);
                }
                Err(error) => return Err(error),
            }
        }

        let segments: Vec<&str> = path.as_str().split('/').collect();
        // After the read by id above: what that read dropped is no
        // change for the walk.
        let mut seen = self.trust_changes_so_far();
        let walk_began = crate::time::instant();
        let (start, mut parent_id, mut confirmed_at) = match from {
            WalkFrom::Confirmed(within) => self.confirmed_start(&segments, within),
            WalkFrom::Root => None,
        }
        .unwrap_or((0, root_id, walk_began));
        // The folders of this device that join the folder at `walked`.
        let mut joining = Vec::new();
        let mut joined = false;
        let mut walked = segments[..start].join("/");
        // A folder lost its trust while the walk ran: the walk binds
        // and confirms nothing more, and the next look walks again.
        let mut lost = false;
        // The folder that the walk starts in is resolved too: a
        // request confirmed it.
        let mut folders = Vec::new();
        if start > 0 {
            folders.push((walked.clone(), parent_id.clone()));
        }
        for (index, segment) in segments.iter().enumerate().skip(start) {
            if !walked.is_empty() {
                walked.push('/');
            }
            walked.push_str(segment);
            // Many looks of one burst start together. One of them reads a folder
            // that they share, and the others take what it confirmed.
            let within = match from {
                WalkFrom::Confirmed(within) => Some(within),
                WalkFrom::Root => None,
            };
            let is_shared =
                within.is_some() && index < segments.len() - 1 && !joined && joining.is_empty();
            let _reads = is_shared
                .then(|| self.folder_reads.read_or_wait(&walked))
                .flatten();
            if is_shared
                && let Some((id, at)) =
                    within.and_then(|within| self.confirmed_folder(&walked, within))
            {
                confirmed_at = confirmed_at.min(at);
                folders.push((walked.clone(), id.clone()));
                parent_id = id;
                continue;
            }
            let found = match self.find_child(&parent_id, segment)? {
                Some(file) => Some(file),
                None if joining.is_empty() => None,
                None => match self.find_child_in(&joining, segment)? {
                    Some(file) => {
                        joined = true;
                        Some(file)
                    }
                    // A merge can move the child into the folder
                    // between the two reads.
                    None => self.find_child(&parent_id, segment)?,
                },
            };
            self.the_join_has_to_end((&parent_id, &joining), segment, found.as_ref())?;
            let Some(file) = found else {
                return Ok(Found {
                    file: None,
                    joined,
                    joining: Vec::new(),
                    missing: Some(Missing {
                        folder_id: parent_id,
                        at: index,
                    }),
                    folders: Vec::new(),
                    confirmed_at,
                    seen,
                });
            };
            // What a read finds in a folder that joins is not where its
            // path says: no cache holds it, and nothing confirms it. The
            // check of a folder that another thread makes while the walk
            // runs can join one.
            let is_bound = !joined && !lost && self.bind_in(Some(&mut seen), &walked, &file.id);
            lost |= !joined && !is_bound;
            joining = self.own_folders_that_join(&file, &joining);
            // A walk that starts at a folder reads nothing of the ones that
            // join it.
            if is_bound
                && joining.is_empty()
                && index < segments.len() - 1
                && file.mime_type == FOLDER_MIME
            {
                lost = !self.trust_folder(seen, &walked, &file.id, confirmed_at);
            }
            if index == segments.len() - 1 {
                return Ok(Found {
                    file: Some(file),
                    joined,
                    joining,
                    missing: None,
                    folders,
                    confirmed_at,
                    seen,
                });
            }
            if !joined {
                folders.push((walked.clone(), file.id.clone()));
            }
            parent_id = file.id;
        }
        Ok(Found {
            file: None,
            joined,
            joining: Vec::new(),
            missing: None,
            folders: Vec::new(),
            confirmed_at,
            seen,
        })
    }

    /// Where a walk of `names` starts: the index of the first name that
    /// it lists, the folder that it lists in, the deepest one on the
    /// way that a request confirmed ([`Self::confirmed_folder`]), and the
    /// time of that confirmation. `None`, for a walk from the root, when
    /// no such folder is confirmed.
    fn confirmed_start(
        &self,
        names: &[&str],
        within: Duration,
    ) -> Option<(usize, String, std::time::Instant)> {
        (1..names.len()).rev().find_map(|depth| {
            self.confirmed_folder(&names[..depth].join("/"), within)
                .map(|(id, at)| (depth, id, at))
        })
    }

    /// Resolves the parent folder id for `path`, creating intermediate
    /// folders as needed (uploads into fresh directories).
    fn ensure_parent_id(
        &self,
        path: &RemotePath,
        folder_known: Option<&RemotePath>,
    ) -> Result<String, ProviderError> {
        Ok(self.ensure_parent_folders(path, folder_known)?.0)
    }

    /// [`Self::ensure_parent_id`], with the folders that it resolved,
    /// from the top down, each with its id: every folder on the way
    /// after a walk, and only the parent when an upload resolved it a
    /// moment ago. A walk that finds no `folder_known`, or no folder
    /// above it, makes none and refuses the write.
    fn ensure_parent_folders(
        &self,
        path: &RemotePath,
        folder_known: Option<&RemotePath>,
    ) -> Result<(String, Vec<(String, String)>), ProviderError> {
        match path.parent() {
            Some(parent) => self.ensure_folders(
                &parent,
                OnTheWay::TheNamedObject,
                folder_known.map(|known| (known, path)),
            ),
            None => Ok((self.require_root_id()?, Vec::new())),
        }
    }

    /// Resolves the id of the folder at `folder`, under the cloud root,
    /// and makes each folder on the way that is not there. A folder in
    /// the trash is not on the way. Gives the folders that it resolved
    /// too, as [`Self::ensure_parent_folders`] does. With `known`, the
    /// folder that the engine knows on the way and the object that it
    /// writes, the walk makes folders below the known one only.
    fn ensure_folders(
        &self,
        folder: &RemotePath,
        on_the_way: OnTheWay,
        known: Option<(&RemotePath, &RemotePath)>,
    ) -> Result<(String, Vec<(String, String)>), ProviderError> {
        let root_id = self.require_root_id()?;
        if folder.is_root() {
            return Ok((root_id, Vec::new()));
        }
        self.take_in_what_landings_found();
        let use_the_cache = on_the_way == OnTheWay::TheNamedObject;
        let only_the_folder = |id: String| (id.clone(), vec![(folder.as_str().to_string(), id)]);
        // The common case: another upload into this folder a moment ago.
        if use_the_cache
            && let Some((id, _)) = self.confirmed_folder(folder.as_str(), FOLDER_WRITE_TRUST)
        {
            return Ok(only_the_folder(id));
        }
        let mut seen = self.trust_changes_so_far();
        let mut parent_id = root_id;
        // A folder that the walk finds or makes stands from the time of
        // the folder that it is in.
        let mut confirmed_at = crate::time::instant();
        let mut walked = String::new();
        let mut folders = Vec::new();
        // Past a file that keeps the name of a folder on the way, the
        // path names no folder in a listing, and nothing goes into the
        // cache.
        let mut past_a_file = false;
        // As in a lookup: a folder lost its trust while the walk ran,
        // and nothing more goes into the cache.
        let mut lost = false;
        let mut is_new = false;
        for (index, segment) in folder.as_str().split('/').enumerate() {
            if !walked.is_empty() {
                walked.push('/');
            }
            walked.push_str(segment);
            let known_folder = || {
                let seen = self.trust_changes_so_far();
                let (id, at) = self.confirmed_folder(&walked, FOLDER_WRITE_TRUST)?;
                Some((id, at, seen))
            };
            let mut known_now = use_the_cache.then(known_folder).flatten();
            // One walk at a time makes the folder of a name: the next one finds
            // what this one made.
            let _turn = known_now.is_none().then(|| {
                let name = format!("{parent_id}/{segment}");
                let turn = self.folder_makes.read_or_wait(&name).unwrap_or_else(|| {
                    // Another walk was in the new folder: it can hold something now.
                    is_new = false;
                    self.folder_makes.turn(&name)
                });
                known_now = use_the_cache.then(known_folder).flatten();
                turn
            });
            if let Some((id, at, now)) = known_now {
                // The walk rests on this folder from here on, and on nothing that it
                // read before. The wait for a turn can be long.
                (seen, lost) = (now, false);
                parent_id = id;
                confirmed_at = at;
                is_new = false;
                folders.push((walked.clone(), parent_id.clone()));
                continue;
            }
            let bound_before = {
                let ids = self.id_by_path.lock();
                let ids = ids.unwrap_or_else(|poisoned| poisoned.into_inner());
                ids.get(&walked).cloned()
            };
            let existing = match on_the_way {
                // The request before made the folder that would hold it, so its answer
                // says that the folder is empty, as a look right now would.
                _ if is_new && !self.made_an_object_named(&parent_id, segment) => None,
                OnTheWay::TheNamedObject => self.find_child(&parent_id, segment)?,
                OnTheWay::FoldersOnly => {
                    let (folder, named) = self.find_child_folder(&parent_id, segment)?;
                    past_a_file |= !named;
                    folder
                }
            };
            is_new = existing.is_none();
            if is_new
                && let Some((known, object)) = known
                && index < known.depth()
            {
                return Err(ProviderError::folder_gone(known, object));
            }
            parent_id = match existing {
                Some(existing) if existing.mime_type != FOLDER_MIME => {
                    let folder = RemotePath::new(walked).unwrap_or_else(|_| folder.clone());
                    return Err(ProviderError::a_file_has_the_name_of(&folder));
                }
                Some(existing) => existing.id,
                None => self.create_folder_for_an_upload(&parent_id, segment)?,
            };
            // Somebody else can find another object of this name while the own folder is on
            // its way: most often the folder of another device, which Drive made first. The
            // path stays with that one, and the own folder joins it. Files of this device
            // can be in both by now.
            let may_replace = |bound: Option<&String>| {
                let is_known = |id| Some(id) == bound_before.as_ref() || *id == parent_id;
                !is_new || bound.is_none_or(is_known)
            };
            if !past_a_file && !lost {
                lost = !self.bind_over(Some(&mut seen), &walked, &parent_id, may_replace)
                    || !self.trust_folder(seen, &walked, &parent_id, confirmed_at);
                // The engine has the folders of an upload. A folder that
                // a put-back made has no row: the feed tells of it.
                if !lost && is_new && on_the_way == OnTheWay::TheNamedObject {
                    self.note_the_engine_has(&walked, &parent_id);
                }
            }
            folders.push((walked.clone(), parent_id.clone()));
        }
        Ok((parent_id, folders))
    }

    /// The folder of `name` in `parent_id` that a walk of
    /// [`OnTheWay::FoldersOnly`] takes, and whether the name stands for
    /// it. It does not when a file of the name was made first: that
    /// file keeps the path in a listing.
    fn find_child_folder(
        &self,
        parent_id: &str,
        name: &str,
    ) -> Result<(Option<GdFile>, bool), ProviderError> {
        let list: GdFileList = self.api_json("GET", named_children_url(parent_id, name), None)?;
        let folder = list
            .files
            .iter()
            .filter(|file| file.name == name && file.mime_type == FOLDER_MIME)
            .min_by(|left, right| names_the_path_first(left, right))
            .cloned();
        let named = match (the_one_the_name_stands_for(&list.files, name), &folder) {
            (None, _) => true,
            (Some(named), Some(folder)) => named.id == folder.id,
            (Some(_), None) => false,
        };
        Ok((folder, named))
    }

    /// Makes a folder on the way to a path that this device writes
    /// to. Another device can make the same folder in the same moment,
    /// so the create leaves a record, and the folder carries the token
    /// of that record ([`twins`]).
    fn create_folder_for_an_upload(
        &self,
        parent_id: &str,
        name: &str,
    ) -> Result<String, ProviderError> {
        let root_id = self.require_root_id()?;
        // A folder that is merged into another one takes no new child:
        // the call is tried again, and its lookup finds the folder
        // that stays. While this request runs, the folder above is not
        // taken out.
        let _open = twins::OpenUpload::begin(&self.twins, None, Some(parent_id))?;
        let token = twins::new_token();
        let report =
            twins::NewObjectReport::of_a_folder(&self.twins, &root_id, parent_id, name, &token);
        let created: Result<GdFile, ProviderError> = self.api_json(
            "POST",
            format!("{API_BASE}/files?fields=id"),
            Some(serde_json::json!({
                "name": name,
                "mimeType": FOLDER_MIME,
                "parents": [parent_id],
                "appProperties": { twins::MADE_PROPERTY: token },
            })),
        );
        match created {
            Ok(created) => {
                report.landed(Some(&created.id));
                Ok(created.id)
            }
            Err(error) => {
                // A request with no answer can have made the folder.
                if error.kind == vapor_shared::ProviderErrorKind::Transient {
                    report.landed(None);
                } else {
                    report.refused();
                }
                Err(error)
            }
        }
    }

    /// Makes a folder on the way to the cloud root, with the token of
    /// the walk that makes it.
    fn create_folder(
        &self,
        parent_id: &str,
        name: &str,
        token: &str,
    ) -> Result<GdFile, ProviderError> {
        self.api_json(
            "POST",
            format!("{API_BASE}/files?fields=id,parents"),
            Some(serde_json::json!({
                "name": name,
                "mimeType": FOLDER_MIME,
                "parents": [parent_id],
                "appProperties": { twins::MADE_PROPERTY: token },
            })),
        )
    }

    /// One page of what the folder query `query` answers, with what a
    /// deletion of the folder needs of each entry.
    fn page_of_a_folder(
        &self,
        query: &str,
        page_token: Option<&str>,
    ) -> Result<GdFileList, ProviderError> {
        let mut url = format!(
            "{API_BASE}/files?q={}&fields=nextPageToken,files(id,name,mimeType,size,explicitlyTrashed,modifiedTime)&pageSize=1000",
            oauth::url_encode(query)
        );
        if let Some(token) = page_token {
            url.push_str(&format!("&pageToken={}", oauth::url_encode(token)));
        }
        self.api_json("GET", url, None)
    }

    /// The entries of the folder `folder_id` that are not in the
    /// trash, every page of them.
    fn entries_not_in_the_trash(&self, folder_id: &str) -> Result<Vec<GdFile>, ProviderError> {
        let query = format!(
            "'{}' in parents and trashed = false",
            escape_query(folder_id)
        );
        let mut entries = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let list = self.page_of_a_folder(&query, page_token.as_deref())?;
            entries.extend(list.files);
            match list.next_page_token {
                Some(token) => page_token = Some(token),
                None => return Ok(entries),
            }
        }
    }

    /// The entries that the folder `folder_id` took into the trash
    /// with it. An entry that a deletion removed before has
    /// `explicitlyTrashed` set: it went by a request of its own. Any
    /// other entry was in the folder when the folder went. The listing
    /// has no filter for it, so every page is read.
    fn went_with_the_folder(&self, folder_id: &str) -> Result<Vec<GdFile>, ProviderError> {
        let query = format!("'{}' in parents", escape_query(folder_id));
        let mut went = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let list = self.page_of_a_folder(&query, page_token.as_deref())?;
            went.extend(
                list.files
                    .into_iter()
                    .filter(|entry| !entry.explicitly_trashed),
            );
            match list.next_page_token {
                Some(token) => page_token = Some(token),
                None => return Ok(went),
            }
        }
    }

    /// Moves the entries `went`, which the folder `gone_id` took into
    /// the trash with it, into a folder at `path` that is not in the
    /// trash, made when the path has none. The request that moves an
    /// entry takes it out of the trash too ([`out_of_the_trash`]).
    ///
    /// The folder that went stays in the trash. Drive brings a folder
    /// back with every entry in it, also with the ones that went by a
    /// request of their own before, so its way back would undo the
    /// deletions of those entries. The answer is each entry as Drive
    /// has it in its new folder.
    fn move_out_of_the_folder_in_the_trash(
        &self,
        path: &RemotePath,
        gone_id: &str,
        went: &[GdFile],
    ) -> Result<(), ProviderError> {
        let inside = path
            .join("entry")
            .map_err(|error| ProviderError::permanent(format!("{path} takes no entry: {error}")))?;
        let home = self.ensure_parent_id(&inside, None)?;
        for entry in went {
            // The entry and the folder it goes into are not taken out
            // while this request runs.
            let _open = twins::OpenUpload::begin(&self.twins, Some(&entry.id), Some(&home))?;
            let _: GdFile = self.api_json(
                "PATCH",
                format!(
                    "{API_BASE}/files/{}?fields=id&addParents={}&removeParents={}",
                    entry.id,
                    oauth::url_encode(&home),
                    oauth::url_encode(gone_id)
                ),
                Some(out_of_the_trash()),
            )?;
        }
        Ok(())
    }

    fn entry_from_file(path: &RemotePath, file: &GdFile) -> RemoteEntry {
        RemoteEntry {
            path: path.clone(),
            kind: if file.mime_type == FOLDER_MIME {
                RemoteEntryKind::Directory
            } else {
                RemoteEntryKind::File
            },
            size_bytes: file
                .size
                .as_deref()
                .and_then(|size| size.parse().ok())
                .unwrap_or(0),
            modified_at: file
                .modified_time
                .as_deref()
                .and_then(parse_rfc3339_millis)
                .unwrap_or(SystemTime::UNIX_EPOCH),
            content_hash: file.md5_checksum.clone(),
            op_id: file
                .app_properties
                .as_ref()
                .and_then(|properties| properties.get(OP_ID_PROPERTY))
                .cloned(),
            id: Some(file.id.clone()).filter(|id| !id.is_empty()),
            tag_is_of_a_move: file.tag_is_of_a_move(),
        }
    }

    /// Best-effort path for a changed file id: cache first, then a
    /// parent-chain walk toward the ensured root.
    fn path_for_changed_file(&self, file: &GdFile) -> ChangedPath {
        // An object that this device made can get another name or
        // another place before the feed gives it at all. Its first
        // entry is a move from the place that its create gave it.
        if let Some((parent_id, name)) = self.place_of_a_create_in_the_feed(&file.id) {
            self.keep_the_place_of_a_create(&file.id, &parent_id, &name);
        }
        // Zero-request reject for a file already resolved to be outside the
        // sync root, until its TTL lapses (in case it moved into scope).
        if self.is_known_out_of_scope(file) && !self.parent_is_known_inside(file) {
            return ChangedPath::OutOfScope;
        }
        // Any previously-cached path for this id is the OLD path: it must
        // NOT be trusted as the current one: a remote rename/move keeps the
        // id but changes the name/parent. Recompute the fresh path from the
        // change's own name + parents; the parent short-circuit against
        // cached parent paths is still fine (parents rarely move).
        let cached = self
            .path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&file.id)
            .cloned();
        let Some(root_id) = self
            .root_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return ChangedPath::OutOfScope;
        };
        // A Drive name can hold a `/`, and such a name is no part of a
        // sync path: joined into one, it would read as a file in a
        // folder that the cloud does not have. The entry has no place
        // under the root. A listing says so to the user; here an entry
        // that had a path leaves it, and nothing is remembered: the
        // next name of the object is judged again.
        if !is_a_path_segment(&file.name) {
            return ChangedPath::OutOfScope;
        }
        // Walk up through parents until the root (bounded depth).
        let mut segments = vec![file.name.clone()];
        let Some(mut current_parent) = file.parents.first().cloned() else {
            // A parentless file cannot be under the root.
            self.mark_out_of_scope(file);
            return ChangedPath::OutOfScope;
        };
        let mut new_path = None;
        for _ in 0..64 {
            if current_parent == root_id {
                segments.reverse();
                new_path = Some(segments.join("/"));
                break;
            }
            // Known parent path short-circuits the walk. A folder that
            // got another name and that the feed has not reported yet
            // is still at its old place here, so a file in it is no
            // move before the folder's own entry is.
            if let Some(parent_path) = self.place_of(&current_parent) {
                segments.reverse();
                new_path = Some(format!("{parent_path}/{}", segments.join("/")));
                break;
            }
            // A folder above the root: the walk up passed no root, so
            // the object is outside, with no request.
            if self.is_above_the_root(&current_parent, &root_id) {
                self.mark_out_of_scope(file);
                return ChangedPath::OutOfScope;
            }
            let url = format!("{API_BASE}/files/{current_parent}?fields={FILE_FIELDS}");
            let parent: GdFile = match self.api_json("GET", url, None) {
                Ok(parent) => parent,
                // The folder above is gone: nothing under it is in
                // the sync root.
                Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                    return ChangedPath::OutOfScope;
                }
                // The cloud did not answer. No verdict is remembered,
                // and the caller must not take the file for one that
                // is outside the root. A folder may be inside now, with
                // every file under it, so no verdict stands either.
                Err(_) => {
                    if file.mime_type == FOLDER_MIME {
                        self.out_of_scope
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .clear();
                    }
                    return ChangedPath::Unknown;
                }
            };
            if !is_a_path_segment(&parent.name) {
                // A folder above it has such a name: nothing under
                // that folder has a sync path.
                return ChangedPath::OutOfScope;
            }
            segments.push(parent.name.clone());
            let Some(next) = parent.parents.first().cloned() else {
                // Walked up to a top-level parent that is not our root.
                self.mark_out_of_scope(file);
                return ChangedPath::OutOfScope;
            };
            current_parent = next;
        }
        let Some(new_path) = new_path else {
            // Exhausted the depth bound without reaching the root.
            self.mark_out_of_scope(file);
            return ChangedPath::OutOfScope;
        };
        // Reconcile caches to the fresh path; a stale mapping at a
        // different path is a rename/move the caller must surface as a
        // Removed(old) + CreatedOrModified(new) pair so the local side
        // converges (the old file is removed, the new one downloaded).
        // A file left its old path only when that path was its place: a
        // path that another object holds names that one.
        let has_a_new_place = cached.as_deref() != Some(new_path.as_str());
        let old_path = cached
            .filter(|cached_path| cached_path != &new_path)
            .filter(|cached_path| {
                matches!(
                    self.end_place(&file.id, Some(cached_path.as_str())),
                    EndedPlace::Left(_)
                )
            });
        let binding = self.bind_changed_file(&new_path, file);
        // It resolved in scope, so no verdict on it stands. A folder
        // that came into the sync root brought everything under it
        // along: a file under it that was judged outside is inside now,
        // and its own entry would name the folder it was judged in. So
        // every verdict goes.
        let mut out_of_scope = self
            .out_of_scope
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if file.mime_type == FOLDER_MIME && has_a_new_place {
            out_of_scope.clear();
        } else {
            out_of_scope.remove(&file.id);
        }
        drop(out_of_scope);
        ChangedPath::InScope(ResolvedChangePath {
            new_path,
            old_path,
            names_the_path: matches!(binding, Binding::ThePath),
            binding_unknown: matches!(binding, Binding::Unknown),
        })
    }

    /// Whether `id` is a folder on the way to the cloud root, or the
    /// top of My Drive, as the last walk of the root path found them.
    fn is_above_the_root(&self, id: &str, root_id: &str) -> bool {
        id != root_id
            && self
                .root_chain
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .folders
                .iter()
                .any(|folder| folder.id == id || folder.parent == id)
    }

    /// Whether `file` is remembered as outside the sync root: the memory
    /// has not expired, and the file is in the folder it was judged in.
    /// A file that is in another folder now was moved, maybe into the
    /// sync root, and the feed says so one time only.
    fn is_known_out_of_scope(&self, file: &GdFile) -> bool {
        let cache = self
            .out_of_scope
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.get(&file.id).is_some_and(|verdict| {
            verdict.parent.as_ref() == file.parents.first()
                && crate::time::wall()
                    .duration_since(verdict.recorded)
                    .map(|age| age < OUT_OF_SCOPE_TTL)
                    .unwrap_or(false)
        })
    }

    /// Whether the folder that holds `file` is the sync root or a folder
    /// this provider knows inside it. A listing learns a folder that no
    /// feed entry reported, and a verdict on a file under it is then
    /// out of date.
    fn parent_is_known_inside(&self, file: &GdFile) -> bool {
        let Some(parent) = file.parents.first() else {
            return false;
        };
        let is_the_root = self
            .root_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_deref()
            == Some(parent.as_str());
        is_the_root
            || self
                .path_by_id
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains_key(parent)
    }

    /// Records `file` as outside the sync root, pruning expired entries
    /// (and, if still over the cap, the oldest) so the cache stays bounded.
    fn mark_out_of_scope(&self, file: &GdFile) {
        let now = crate::time::wall();
        let mut cache = self
            .out_of_scope
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.retain(|_, verdict| {
            crate::time::wall()
                .duration_since(verdict.recorded)
                .map(|age| age < OUT_OF_SCOPE_TTL)
                .unwrap_or(false)
        });
        if cache.len() >= OUT_OF_SCOPE_MAX_ENTRIES
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, verdict)| verdict.recorded)
                .map(|(id, _)| id.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(
            file.id.clone(),
            OutOfScope {
                parent: file.parents.first().cloned(),
                recorded: now,
            },
        );
    }
}

impl Provider for GoogleDriveProvider {
    fn name(&self) -> &'static str {
        vapor_shared::constants::provider::GDRIVE
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::GDRIVE_MVP
    }

    fn content_hash_algorithm(&self) -> HashAlgorithm {
        HashAlgorithm::Md5
    }

    fn ensure_cloud_root(&self, cloud_root: &str) -> Result<(), ProviderError> {
        self.take_root(cloud_root, true, None).map(|_| ())
    }

    fn take_cloud_root(
        &self,
        cloud_root: &str,
        identity: Option<&str>,
    ) -> Result<Option<String>, ProviderError> {
        self.take_root(cloud_root, false, identity).map(Some)
    }

    fn move_object(
        &self,
        from: &RemotePath,
        to: &RemotePath,
        op_id: &str,
        folder_known: Option<&RemotePath>,
        seen: Option<&RemoteEntry>,
    ) -> Result<(), ProviderError> {
        self.no_merge_is_under_way_at(from.as_str())?;
        self.no_merge_is_under_way_at(to.as_str())?;
        let file = self
            .resolve_to_write(from, WalkFrom::Confirmed(FOLDER_WRITE_TRUST))?
            .ok_or_else(|| {
                ProviderError::not_found(format!("move source {from} does not exist"))
            })?;
        // The request names the object by its id, so none that takes the name
        // from here on moves.
        if seen.is_some_and(|seen| seen.id.as_ref() != Some(&file.id)) {
            return Err(ProviderError::move_source_is_another(from));
        }
        if self
            .resolve_to_write(to, WalkFrom::Confirmed(FOLDER_WRITE_TRUST))?
            .is_some()
        {
            return Err(ProviderError::precondition_failed(format!(
                "move destination {to} already exists"
            )));
        }
        let new_parent = self.ensure_parent_id(to, folder_known)?;
        let place = self.landing_place(to, &new_parent, folder_known)?;
        // The object and the folder it goes into are not taken out
        // while this request runs.
        let _open = twins::OpenUpload::begin(&self.twins, Some(&file.id), Some(&new_parent))?;
        let old_parent = file.parents.first().cloned().unwrap_or_default();
        let check = self.open_move_check((from, &file), &new_parent, op_id)?;
        let name = to.file_name().unwrap_or_default();
        let check = self.send_the_move(&file, (&new_parent, name), op_id, check)?;
        let landed_at = crate::time::instant();
        self.evict_path(from.as_str());
        // With no answer to this, the record stays, and so it does when the object
        // cannot go back.
        if !self
            .landings
            .is_still_there(&self.handle(), &place, landed_at)?
        {
            if self.take_back_out(&file, &new_parent, &old_parent) {
                self.landings.note_outcome(op_id);
                if let Some(check) = check {
                    check.left_it_at_home();
                }
            }
            return Err(place.left());
        }
        self.landings.note_outcome(op_id);
        if let Some(check) = check {
            check.landed(to, &new_parent, None);
        }
        self.cache_mapping(to.as_str(), &file.id);
        if file.mime_type == FOLDER_MIME {
            self.reroot_under(from.as_str(), to.as_str());
            self.note_the_engine_has(to.as_str(), &file.id);
        }
        Ok(())
    }

    fn root_identity(&self, cloud_root: &str) -> Result<Option<String>, ProviderError> {
        // The folder id is the identity: a folder re-created at the
        // same path gets a new id, and a renamed folder keeps its own.
        let walk = self.start_root_walk();
        let mut parent_id = MY_DRIVE.to_string();
        let mut chain = Vec::new();
        for segment in cloud_root_segments(cloud_root)? {
            let folder = match self.find_child(&parent_id, segment)? {
                Some(existing) if existing.mime_type == FOLDER_MIME => existing,
                Some(_) => {
                    return Err(ProviderError::permanent(format!(
                        "cloudRoot component '{segment}' exists in Drive but is not a folder"
                    )));
                }
                None => {
                    return Err(ProviderError::not_found(format!(
                        "Google Drive folder {cloud_root} is missing"
                    )));
                }
            };
            chain.push(RootFolder::found(&folder, segment, &parent_id));
            parent_id = folder.id;
        }
        self.remember_root_chain(walk, chain);
        self.learn_the_account();
        Ok(Some(parent_id))
    }

    fn root_merge(
        &self,
        adopted: &str,
        found: &str,
        may_act: bool,
    ) -> Result<RootMerge, ProviderError> {
        self.root_merge_of(adopted, found, may_act)
    }

    fn request_counts(&self) -> Vec<RequestCount> {
        self.tokens.requests.counts()
    }

    fn a_job_begins(&self) {
        self.tokens.account.a_job_begins();
    }

    fn rate_limit_moments(&self) -> u64 {
        self.tokens.account.count()
    }

    fn sign_in_changed(&self) {
        self.tokens.sign_in_changes.fetch_add(1, Ordering::SeqCst);
    }

    fn root_ancestry(&self) -> Vec<String> {
        self.root_chain
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .folders
            .iter()
            .map(|folder| folder.id.clone())
            .collect()
    }

    fn enumerate(&self, directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
        Ok(self.enumerate_with_unsyncable(directory)?.entries)
    }

    fn enumerate_with_unsyncable(
        &self,
        directory: &RemotePath,
    ) -> Result<crate::RemoteListing, ProviderError> {
        self.children_of(directory, None)
            .map(|(listing, _)| listing)
    }

    fn enumerate_pages(
        &self,
        directory: &RemotePath,
        each_page: &mut dyn FnMut(Vec<RemoteEntry>) -> bool,
    ) -> Result<bool, ProviderError> {
        self.children_of(directory, Some(each_page))
            .map(|(_, ended)| ended)
    }

    fn make_folder(&self, path: &RemotePath) -> Result<(), ProviderError> {
        self.ensure_folders(path, OnTheWay::TheNamedObject, None)?;
        Ok(())
    }

    fn stat(&self, path: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
        Ok(self.resolve(path)?.and_then(|file| {
            // A Google-native object cannot sync as a file; report it as
            // absent so the engine never plans a transfer for it.
            if is_google_native_non_folder(&file.mime_type) {
                None
            } else {
                Some(Self::entry_from_file(path, &file))
            }
        }))
    }

    fn has_object(&self, id: &str) -> Result<bool, ProviderError> {
        let Some(file) = self.read_object(id)?.filter(|file| !file.trashed) else {
            return Ok(false);
        };
        let root_id = self.require_root_id()?;
        // Drive does not say of a file that its folder is in the trash.
        match file.parents.first() {
            Some(folder) if *folder == root_id => Ok(true),
            Some(folder) => Ok(self.path_of_folder(folder)?.is_some()),
            None => Ok(false),
        }
    }

    fn is_shadowed(&self, id: &str) -> Result<bool, ProviderError> {
        Ok(matches!(self.where_is(id)?, Whereabouts::Shadowed))
    }

    fn look_for_removal(
        &self,
        path: &RemotePath,
        known: Option<&str>,
    ) -> Result<RemovalLook, ProviderError> {
        // A restore uses the look of its own probe only.
        self.take_hidden_path(path);
        let found = self.look_up(path, false, WalkFrom::Root)?;
        if let Some(file) = &found.file {
            return Ok(if is_google_native_non_folder(&file.mime_type) {
                RemovalLook::Absent
            } else {
                RemovalLook::Present(Self::entry_from_file(path, file))
            });
        }
        // What a folder of this device that joins another holds is the
        // merge's to settle, and its trash is not where the path says.
        if found.joined {
            return Err(ProviderError::transient(format!(
                "{path}: a folder on the way joins the folder of its name, and the merge is not \
                 done; the look runs again"
            )));
        }
        let Some(missing) = found.missing else {
            return Ok(RemovalLook::Absent);
        };
        let names: Vec<&str> = path.as_str().split('/').collect();
        let gone = (missing.folder_id.clone(), names[missing.at].to_string());
        if self.a_trash_note_answers(&gone, known) {
            return Ok(RemovalLook::Absent);
        }
        match known.map(|id| self.where_is(id)).transpose()? {
            Some(Whereabouts::Shadowed) => return Ok(RemovalLook::Shadowed),
            Some(Whereabouts::Removed) => return Ok(RemovalLook::Absent),
            // A listing can be behind: it did not show the object yet.
            Some(Whereabouts::At(there, file)) if there == *path => {
                return Ok(RemovalLook::Present(Self::entry_from_file(path, &file)));
            }
            Some(Whereabouts::At(there, _)) => return Ok(RemovalLook::Moved(there)),
            Some(Whereabouts::Away) | None => {}
        }
        // From the first name with no live entry down: an entry in the
        // trash with no request of its own, under folders that are all
        // live, is a mark that Drive left, and the look goes on through
        // it. An entry that went by a request of its own ends the look.
        let mut folder_id = missing.folder_id;
        let mut marked = Vec::new();
        let mut marks_a_folder = false;
        for (index, name) in names.iter().enumerate().skip(missing.at) {
            let above_the_last = index + 1 < names.len();
            let live = if index == missing.at {
                None
            } else {
                self.find_child(&folder_id, name)?
            };
            let file = match live {
                Some(file) => file,
                None => match self.marked_child(&folder_id, name, above_the_last)? {
                    Some(file) => {
                        marked.push(file.id.clone());
                        marks_a_folder |= file.mime_type == FOLDER_MIME;
                        file
                    }
                    None => return Ok(RemovalLook::Absent),
                },
            };
            if above_the_last {
                if file.mime_type != FOLDER_MIME {
                    return Ok(RemovalLook::Absent);
                }
                folder_id = file.id;
                continue;
            }
            if is_google_native_non_folder(&file.mime_type) {
                return Ok(RemovalLook::Absent);
            }
            let entry = Self::entry_from_file(path, &file);
            self.remember_hidden_path(
                path,
                HiddenPath {
                    marked,
                    marks_a_folder,
                    entry: entry.clone(),
                    found_at: crate::time::instant(),
                },
            );
            return Ok(RemovalLook::Hidden(entry));
        }
        Ok(RemovalLook::Absent)
    }

    fn restore_hidden(&self, path: &RemotePath) -> Result<RemoteEntry, ProviderError> {
        self.no_merge_is_under_way_at(path.as_str())?;
        let hidden = match self.take_hidden_path(path) {
            Some(hidden) => hidden,
            // The caller acts on the answer of a look: none that this
            // one could give stands for the call.
            None => match self.look_for_removal(path, None)? {
                RemovalLook::Present(entry) => return Ok(entry),
                RemovalLook::Absent | RemovalLook::Shadowed | RemovalLook::Moved(_) => {
                    return Err(ProviderError::transient(format!(
                        "{path}: no hidden object to bring back; the next look says what is there"
                    )));
                }
                RemovalLook::Hidden(_) => self.take_hidden_path(path).ok_or_else(|| {
                    ProviderError::transient(format!("{path}: the look of the object ran out"))
                })?,
            },
        };
        // Drive brings a folder back with every entry in it, also with
        // the ones that a person put in the trash. A marked folder stays
        // until Drive takes the mark off (the next look finds the object
        // live) or empties its trash (the next look finds no object).
        if hidden.marks_a_folder {
            return Err(ProviderError::transient(format!(
                "{path}: a folder on the way is in the trash with no request of its own, and \
                 Vapor does not take a folder out of the trash; the look runs again"
            )));
        }
        for id in &hidden.marked {
            let url = format!("{API_BASE}/files/{id}?fields=id");
            match self.api_json::<GdFile>("PATCH", url, Some(out_of_the_trash())) {
                Ok(_) => {}
                // The entry left the trash for good after the look. The
                // next look says what the path holds now.
                Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                    return Err(ProviderError::transient(format!(
                        "{path}: a hidden entry is gone since the look"
                    )));
                }
                Err(error) => return Err(error),
            }
        }
        if let Some(id) = &hidden.entry.id {
            self.cache_mapping(path.as_str(), id);
        }
        Ok(hidden.entry)
    }

    fn content_hash(&self, path: &RemotePath) -> Result<String, ProviderError> {
        let entry = self.stat(path)?.ok_or_else(|| {
            ProviderError::not_found(format!("remote file {path} does not exist"))
        })?;
        entry.content_hash.ok_or_else(|| {
            ProviderError::permanent(format!(
                "Drive reports no md5 for {path} (Google-native document types cannot sync as files)"
            ))
        })
    }

    fn knows_the_folder_of(&self, path: &RemotePath) -> bool {
        self.take_in_what_landings_found();
        (path.parent()).is_none_or(|folder| {
            let confirmed = || self.confirmed_folder(folder.as_str(), FOLDER_WRITE_TRUST);
            folder.is_root() || confirmed().is_some()
        })
    }

    fn begin_upload(
        &self,
        request: UploadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        // This run knows the upload from here on: a create that it
        // sends leaves its own record.
        self.twins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .note_upload(&request.op_id);
        self.no_merge_is_under_way_at(request.remote_path.as_str())?;
        let began = crate::time::instant();
        let found = self.look_up(
            &request.remote_path,
            false,
            WalkFrom::Confirmed(FOLDER_WRITE_TRUST),
        )?;
        if found.joined {
            return Err(twins::a_write_waits_for_the_merge());
        }
        // Before the precondition: without its folder the object looks
        // gone, and that is no change of the object.
        if let (Some(known), Some(missing)) = (&request.folder_known, &found.missing)
            && missing.at < known.depth()
        {
            return Err(ProviderError::folder_gone(known, &request.remote_path));
        }
        let (existing, mut folders) = (found.file, found.folders);
        // The object can be one that this provider made a moment ago,
        // whose name is not checked yet: the name is settled first,
        // and the upload writes over the object that it stands for.
        let mut name_to_check = None;
        let existing = match existing {
            Some(file) if self.owes_the_check_of(&file.id) => {
                let named = self.settle_the_name_before_a_save(&request.remote_path, file)?;
                if self.owes_the_check_of(&named.id) {
                    // Still the own object, alone under the name as
                    // far as Drive shows. The session looks again
                    // before it commits.
                    name_to_check = named
                        .parents
                        .first()
                        .map(|parent_id| (parent_id.clone(), named.name.clone()));
                }
                Some(named)
            }
            other => other,
        };
        let precondition = match &request.precondition {
            // From here on the upload goes by the id of the object that it found.
            RemotePrecondition::SameObject { id, content_hash } => {
                if existing.as_ref().is_none_or(|file| file.id != *id) {
                    return Err(ProviderError::precondition_failed(format!(
                        "upload target {} is not the object that was looked at",
                        request.remote_path
                    )));
                }
                RemotePrecondition::HashEquals(content_hash.clone())
            }
            other => other.clone(),
        };
        match &precondition {
            RemotePrecondition::None | RemotePrecondition::SameObject { .. } => {}
            RemotePrecondition::Absent => {
                if existing.is_some() {
                    return Err(ProviderError::precondition_failed(format!(
                        "upload target {} already exists",
                        request.remote_path
                    )));
                }
            }
            RemotePrecondition::HashEquals(expected) => {
                let current = existing.as_ref().and_then(|file| file.md5_checksum.clone());
                if current.as_ref() != Some(expected) {
                    return Err(ProviderError::precondition_failed(format!(
                        "upload target {} changed since planning",
                        request.remote_path
                    )));
                }
            }
        }

        // The folder and the name of a file that this upload makes.
        // Before the folders: with no file there is nothing to make them for.
        let source = std::fs::File::open(&request.local_source)
            .map_err(|error| ProviderError::upload_source(&request.local_source, &error))?;
        let new_in = match &existing {
            Some(_) => None,
            None => {
                let (parent_id, on_the_way) = self
                    .ensure_parent_folders(&request.remote_path, request.folder_known.as_ref())?;
                folders = on_the_way;
                Some((
                    parent_id,
                    request
                        .remote_path
                        .file_name()
                        .unwrap_or_default()
                        .to_string(),
                ))
            }
        };
        let metadata = match &new_in {
            // Updating content keeps identity; only appProperties move.
            None => serde_json::json!({
                "appProperties": { OP_ID_PROPERTY: request.op_id },
            }),
            Some((parent_id, name)) => serde_json::json!({
                "name": name,
                "parents": [parent_id],
                "appProperties": { OP_ID_PROPERTY: request.op_id },
            }),
        };
        let began_with = source.metadata().map_err(|error| {
            ProviderError::transient(format!(
                "cannot read the size of the upload source: {error}"
            ))
        })?;
        let total_bytes = began_with.len();

        let overwritten = existing
            .as_ref()
            .and_then(|file| Some((file.parents.first()?.clone(), file.name.clone())));
        let tag_before = existing.as_ref().and_then(GdFile::tag).map(str::to_string);
        let open = twins::OpenUpload::begin(
            &self.twins,
            existing.as_ref().map(|file| file.id.as_str()),
            new_in.as_ref().map(|(parent_id, _)| parent_id.as_str()),
        )?;
        let place = (new_in.as_ref().or(overwritten.as_ref()))
            .map(|(folder_id, _)| {
                self.landing_place(
                    &request.remote_path,
                    folder_id,
                    request.folder_known.as_ref(),
                )
            })
            .transpose()?;
        Ok(Box::new(GdriveUploadSession {
            state: UploadState::NotStarted,
            began,
            simple_upload_max_bytes: self.simple_upload_max_bytes,
            tokens: self.tokens.clone(),
            twins: self.twins.clone(),
            new_in,
            made: None,
            name_to_check,
            folder_ids: folder_paths(folders),
            place,
            landings: self.landings.clone(),
            path_by_id: self.path_by_id.clone(),
            _open: open,
            overwritten,
            tag_before,
            file_id: existing.map(|file| file.id),
            metadata,
            source,
            total_bytes,
            sent_bytes: 0,
            chunk_hint: self.chunk_hint.clone(),
            precondition,
            hasher: Md5::new(),
            read_bytes: 0,
            unacknowledged: None,
            planned_hash: request.planned_hash.clone(),
            began_modified: began_with.modified().ok(),
            replaced: self.replaced.clone(),
            own_writes: self.own_writes.clone(),
            own_moves: self.own_moves.clone(),
            op_id: request.op_id.clone(),
            reverified_at: None,
            looked_at: None,
            base_revision_id: None,
            begun: None,
            root_id: self
                .root_id
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone(),
        }))
    }

    fn begin_download(
        &self,
        request: DownloadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        let found = self.look_up(
            &request.remote_path,
            false,
            WalkFrom::Confirmed(FOLDER_ID_TRUST),
        )?;
        let file = found.file.ok_or_else(|| {
            ProviderError::not_found(format!(
                "remote file {} does not exist",
                request.remote_path
            ))
        })?;
        let total_bytes: u64 = file
            .size
            .as_deref()
            .and_then(|size| size.parse().ok())
            .unwrap_or(0);
        let destination = std::fs::File::create(&request.destination).map_err(|error| {
            ProviderError::download_write("create", &request.destination, &error)
        })?;
        Ok(Box::new(GdriveDownloadSession {
            provider: self.handle(),
            expected_md5: file.md5_checksum.clone().filter(|md5| !md5.is_empty()),
            file_id: file.id,
            folder_ids: folder_paths(found.folders),
            remote_modified_at: file.modified_time.as_deref().and_then(parse_rfc3339_millis),
            destination: Some(destination),
            destination_path: request.destination,
            total_bytes,
            received_bytes: 0,
            hasher: Md5::new(),
            finished: false,
        }))
    }

    fn delete(
        &self,
        path: &RemotePath,
        op_id: &str,
        seen: Option<&RemoteEntry>,
    ) -> Result<DeleteOutcome, ProviderError> {
        self.no_merge_is_under_way_at(path.as_str())?;
        // A removal acts on what the path names at this moment.
        let file = self
            .resolve_to_write(path, WalkFrom::Root)?
            .ok_or_else(|| {
                ProviderError::not_found(format!("remote file {path} was already gone"))
            })?;
        if seen.is_some_and(|seen| !is_the_object_seen(&Self::entry_from_file(path, &file), seen)) {
            // The lookup found another object under the name, or other
            // content in it. Nothing is taken out.
            return Ok(DeleteOutcome::NotAsSeen);
        }
        if seen.is_some() && file.mime_type == FOLDER_MIME {
            let entries = self.entries_not_in_the_trash(&file.id)?;
            if entries.iter().any(a_listing_shows) {
                // The caller saw the folder empty, and it holds an
                // entry now. Nothing is taken out.
                return Ok(DeleteOutcome::NotAsSeen);
            }
            if !entries.is_empty() {
                // No listing showed these to the engine, so no deletion
                // compared them: only the user can say that they go.
                return Ok(DeleteOutcome::KeptFor(
                    entries.iter().map(unlisted_object).collect(),
                ));
            }
        }
        // A request whose answer does not come can have landed, so a
        // compared deletion leaves a record before it goes out. A
        // mirror compares nothing and leaves none.
        let check = seen
            .map(|seen| self.open_deletion_check(path, &file, op_id, seen))
            .transpose()?;
        // Trash, don't purge: recoverable removal fits the
        // data-preservation posture. The answer is the object as it
        // went, which is what the caller's look is compared with: a
        // look before the request can be out of date when the request
        // lands.
        let gone = match self.send_to_the_trash(&file.id) {
            Ok(gone) => gone,
            Err(failed) => {
                if let Some(check) = check {
                    failed.ends(check);
                }
                return Err(failed.error);
            }
        };
        self.evict_path(path.as_str());
        let (Some(seen), Some(check)) = (seen, check) else {
            // A mirror: the path goes with whatever it holds.
            return Ok(DeleteOutcome::Removed);
        };
        let folder_id = file.parents.first().map(String::as_str);
        let outcome = self.end_the_comparison(
            path,
            (seen, folder_id),
            &gone,
            deletions::When::InTheDeletion,
        )?;
        match outcome {
            DeleteOutcome::Removed => check.done(),
            DeleteOutcome::NotAsSeen | DeleteOutcome::KeptFor(_) => check.done_and_it_stays(),
        }
        Ok(outcome)
    }

    fn rename_objects(
        &self,
        folder: &RemotePath,
        names: &[crate::NewName],
        go_on: &dyn Fn() -> bool,
    ) -> Result<Vec<crate::Renamed>, ProviderError> {
        self.give_new_names(folder, names, go_on)
    }

    fn take_equal_twins_out(
        &self,
        folder: &RemotePath,
        twins: &[crate::RemoteTwins],
    ) -> Result<Vec<crate::EqualTwins>, ProviderError> {
        self.owe_the_removal_of_equal_files(folder, twins)
    }

    fn keep_one_twin(
        &self,
        folder: &RemotePath,
        twins: &crate::RemoteTwins,
        keep: &str,
    ) -> Result<crate::KeptOne, ProviderError> {
        self.keep_one_of(folder, twins, keep)
    }

    fn leave_twins_alone(&self, which: crate::TwinsLeftAlone) {
        self.leave_names_as_they_are(which);
    }

    fn remove_unlisted(
        &self,
        folder: &RemotePath,
        objects: &[crate::UnlistedObject],
        go_on: &dyn Fn() -> bool,
    ) -> Result<crate::UnlistedRemoval, ProviderError> {
        self.no_merge_is_under_way_at(folder.as_str())?;
        let mut removal = crate::UnlistedRemoval::default();
        // A removal acts on the folder that the path names at this
        // moment.
        let Some(home) = self.resolve_to_write(folder, WalkFrom::Root)? else {
            // With the folder gone, each object is gone from it too.
            removal.gone = objects.to_vec();
            return Ok(removal);
        };
        for (at, named) in objects.iter().enumerate() {
            if !go_on() {
                removal.not_reached = objects[at..].to_vec();
                break;
            }
            let now = match self.read_object(&named.id)? {
                // A listing shows it now: it syncs, and nothing here
                // removes it.
                Some(now)
                    if !now.trashed && now.parents.contains(&home.id) && !a_listing_shows(&now) =>
                {
                    now
                }
                // In the trash, gone, or in another folder now: it is
                // not in this folder, and nothing here removes it.
                _ => {
                    removal.gone.push(named.clone());
                    continue;
                }
            };
            if !is_the_named_object(&now, &home.id, named) {
                removal.changed.push(unlisted_object(&now));
                continue;
            }
            // The read is a request that can outlast the wait of a stop:
            // no removal starts after it unless the caller still goes
            // on.
            if !go_on() {
                removal.not_reached = objects[at..].to_vec();
                break;
            }
            // A request whose answer does not come can still have
            // landed: the record stays until the comparison ends, and a
            // poll ends it.
            let check = self.open_unlisted_check(folder, &home.id, named)?;
            // The answer is the object as it went: a look before the
            // request can be out of date when the request lands.
            let gone = match self.send_to_the_trash(&named.id) {
                Ok(gone) => gone,
                Err(failed) => {
                    failed.ends(check);
                    match failed.error.kind {
                        vapor_shared::ProviderErrorKind::NotFound => {
                            removal.gone.push(named.clone());
                        }
                        // Drive refuses this object, for good: the others go
                        // on.
                        vapor_shared::ProviderErrorKind::Permanent => {
                            removal.refused.push((named.clone(), failed.error.message));
                        }
                        _ => return Err(failed.error),
                    }
                    continue;
                }
            };
            if is_the_named_object(
                &GdFile {
                    trashed: false,
                    ..gone.clone()
                },
                &home.id,
                named,
            ) {
                check.done();
                removal.removed.push(named.clone());
                continue;
            }
            // It changed between the look and the request: the user
            // named another version of it, so it comes back.
            let back: Result<GdFile, ProviderError> = self.api_json(
                "PATCH",
                format!("{API_BASE}/files/{}?fields={FILE_FIELDS}", named.id),
                Some(serde_json::json!({ "trashed": false })),
            );
            match back {
                Ok(back) => {
                    check.done_and_it_stays();
                    logging::info(
                        "Took an object back out of the trash of Google Drive: it changed after the question that named it",
                        &[
                            ("folder", folder.as_str().to_string()),
                            ("name", back.name.clone()),
                        ],
                    );
                    removal.changed.push(unlisted_object(&back));
                }
                // The record stays, and a poll takes the object back
                // out of the trash.
                Err(error) => {
                    logging::info(
                        "Could not take an object back out of the trash of Google Drive at once; a later poll takes it out",
                        &[
                            ("folder", folder.as_str().to_string()),
                            ("name", gone.name.clone()),
                            ("error", error.message),
                        ],
                    );
                    removal.changed.push(unlisted_object(&gone));
                }
            }
        }
        Ok(removal)
    }

    fn take_trashed_twins(&self) -> Vec<crate::TrashedTwin> {
        self.take_trashed()
    }

    fn take_follow_up_changes(&self) -> Vec<FollowUpChange> {
        let mut changes = std::mem::take(
            &mut self
                .replaced
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .changes,
        );
        changes.append(
            &mut self
                .twins
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .changes,
        );
        changes.append(&mut crate::deletion_checks::lock(&self.deletions).take_changes());
        changes.append(&mut crate::deletion_checks::lock(&self.moves).take_changes());
        changes
    }

    fn resume_follow_ups(&self, records: Vec<String>) -> Vec<String> {
        let now = crate::time::wall();
        let mut not_taken = Vec::new();
        let mut resumed = Vec::new();
        for record in records {
            // The record of a create, of a deletion, of a move, and of an
            // overwrite are of four kinds, and none reads as another.
            let record = match crate::deletion_checks::lock(&self.deletions).resume(record) {
                Ok(()) => continue,
                Err(record) => record,
            };
            let record = match crate::deletion_checks::lock(&self.moves).resume(record) {
                Ok(()) => continue,
                Err(record) => record,
            };
            let record = match self.resume_twin_record(record) {
                Ok(()) => continue,
                Err(record) => record,
            };
            match ReplacedOrigin::from_record(record) {
                Ok(origin) if !origin.check.is_out_of_date(now) => resumed.push(origin),
                Ok(origin) => {
                    self.log_no_verdict(&origin.check, "Google Drive keeps no version that long");
                    not_taken.push(origin.record);
                }
                Err(record) => not_taken.push(record),
            }
        }
        // The checks of one file run in the order of their uploads, as
        // they did before the stop ([`ReplacedState::put_at_the_end`]).
        // The daemon hands the records back by the time it stored
        // them, and two of one tick have one time.
        resumed.sort_by_key(|origin| origin.check.since_ms());
        // The saves of this device are no writes of another one, also
        // for a check that runs after a stop.
        let mut own_writes = self
            .own_writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for origin in &resumed {
            // A check that knows its file by the path adds its own
            // when the poll has read the id.
            if let FollowUpRecord::ReplacedCheck(check) = &origin.check {
                own_writes.push_back(OwnWrite {
                    file_id: check.file_id.clone(),
                    md5: check.own_md5.clone(),
                    revision_id: check.own_revision_id.clone(),
                    found_for: None,
                });
            }
        }
        while own_writes.len() > OWN_WRITES_MAX {
            own_writes.pop_front();
        }
        drop(own_writes);
        if !resumed.is_empty() {
            logging::info(
                "Took back the checks for replaced versions that an earlier run left",
                &[("checks", resumed.len().to_string())],
            );
        }
        // A check that waited goes on to wait: a start asks nothing for it. The
        // feed goes on where it was, and names what changed since.
        let mut state = self
            .replaced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        resumed.retain(|origin| match &origin.check {
            FollowUpRecord::ReplacedCheck(check) if check.late.is_some() => {
                state.waiting.push(WaitingCheck {
                    check: check.clone(),
                    record: origin.record.clone(),
                    named_at: (check.late.as_ref())
                        .filter(|late| late.may_be_in)
                        .map(|_| crate::time::instant()),
                });
                false
            }
            _ => true,
        });
        // The check runs from its start: the versions of the file give
        // the same answer again, and a copy that an earlier run made is
        // found under its name and not made twice.
        state
            .queue
            .extend(resumed.into_iter().map(|origin| ReplacedEntry {
                origin: Arc::new(origin),
                work: ReplacedWork::Check,
                attempts: 0,
            }));
        not_taken
    }

    fn note_unrecorded_move(&self, id: &str, from: &RemotePath, to: &RemotePath, op_id: &str) {
        if let Err(error) = self.check_a_move_after_a_stop(id, (from, to), op_id) {
            logging::warning(
                "Could not start the look for an object that a move can have taken",
                &[
                    ("path", from.as_str().to_string()),
                    ("error", error.message),
                ],
            );
        }
    }

    fn note_unrecorded_deletion(&self, seen: &RemoteEntry, op_id: &str) {
        if let Err(error) = self.check_a_deletion_after_a_stop(seen, op_id) {
            crate::deletion_checks::log_left_in_the_trash(seen.path.as_str(), &error.message);
        }
    }

    fn note_unrecorded_write(
        &self,
        path: &RemotePath,
        object_id: Option<&str>,
        base_hash: &str,
        content_hash: &str,
        op_id: &str,
        sent_after: Option<SystemTime>,
    ) {
        let sent_after_ms = sent_after
            .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX));
        let Some(file_name) = path.file_name() else {
            return;
        };
        if base_hash.is_empty()
            || content_hash.is_empty()
            || base_hash == content_hash
            || op_id.is_empty()
        {
            return;
        }
        // With no cloud root there is no place for a copy, and no
        // lookup found the content that the daemon speaks of.
        let Some(root_id) = self
            .root_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return;
        };
        // The lookup that showed the daemon the content left the ids
        // here. When the feed took them out since, the poll reads them
        // by the path: this call makes no request.
        let (file_id, parent_id) = {
            let id_by_path = self
                .id_by_path
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let parent_id = match path.parent() {
                Some(parent) if !parent.is_root() => id_by_path.get(parent.as_str()).cloned(),
                _ => Some(root_id.clone()),
            };
            // The table can still have the object that was at the path before, and no
            // folder. The folder only says where a copy goes when the file has no place.
            match object_id {
                Some(id) => (Some(id.to_string()), parent_id.or(Some(root_id.clone()))),
                None => (id_by_path.get(path.as_str()).cloned(), parent_id),
            }
        };
        let check = match (file_id, parent_id) {
            (Some(file_id), Some(parent_id)) => {
                self.remember_own_write(&file_id, content_hash);
                FollowUpRecord::ReplacedCheck(ReplacedCheck {
                    root_id,
                    file_id,
                    parent_id,
                    file_name: file_name.to_string(),
                    base_md5: base_hash.to_string(),
                    own_md5: content_hash.to_string(),
                    commit_took_ms: unrecorded_commit_took_ms(),
                    op_id: op_id.to_string(),
                    landed_at_ms: epoch_millis_now(),
                    looked_at_ms: None,
                    sent_after_ms,
                    base_revision_id: None,
                    own_revision_id: None,
                    late: None,
                })
            }
            _ => FollowUpRecord::ReplacedCheckAtPath(ReplacedCheckAtPath {
                root_id,
                path: path.as_str().to_string(),
                base_md5: base_hash.to_string(),
                own_md5: content_hash.to_string(),
                op_id: op_id.to_string(),
                noted_at_ms: epoch_millis_now(),
                sent_after_ms,
            }),
        };
        let mut state = self
            .replaced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // The engine sees a write that a check waits for.
        if state.change_waiting(|check| check.op_id == op_id, WaitingCheck::is_named) {
            return;
        }
        // The upload itself left a check when the answer of its commit
        // did not come, and an earlier run can have left one: that
        // check is the one for this write.
        if state.owes_the_check_of(&check) {
            return;
        }
        let origin = Arc::new(ReplacedOrigin::new(check));
        state
            .changes
            .push(FollowUpChange::Started(origin.record.clone()));
        state.queue.push_back(ReplacedEntry {
            origin,
            work: ReplacedWork::Check,
            attempts: 0,
        });
    }

    fn take_owed_transfer(self: Arc<Self>) -> Option<Box<dyn TransferSession>> {
        let entry = self
            .replaced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .next_copy()?;
        Some(Box::new(RevisionCopySession {
            provider: self,
            entry: Some(entry),
        }))
    }

    fn note_unrecorded_create(&self, path: &RemotePath, content_hash: &str, op_id: &str) {
        // With no cloud root, no lookup found the path that the daemon
        // speaks of.
        let Some(root_id) = self
            .root_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            return;
        };
        // The lookup that showed the daemon the path confirmed the id
        // of its folder in most cases. The poll reads it when not: this
        // call makes no request.
        let parent_id = match path.parent() {
            Some(parent) if !parent.is_root() => self.trusted_folder_id(parent.as_str()),
            _ => Some(root_id.clone()),
        };
        self.owe_the_check_of_a_told_create(&root_id, parent_id, path, content_hash, op_id);
    }

    fn restore_uploads_with_no_answer(&self, op_ids: Vec<String>) {
        for op_id in op_ids {
            self.landings.note_no_answer(&op_id);
        }
    }

    fn restore_remote_ids(&self, known: Vec<RemoteIdentity>) {
        let restored = known.len();
        // What a request of this run found is newer than what the
        // engine stored, so a path or an id that is here stays.
        let mut id_by_path = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for identity in &known {
            if !identity.path.is_root() {
                id_by_path
                    .entry(identity.path.as_str().to_string())
                    .or_insert_with(|| identity.id.clone());
            }
        }
        drop(id_by_path);
        let mut path_by_id = self
            .path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut engine_has = self
            .engine_has
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for identity in known {
            if !identity.path.is_root() {
                let place = path_by_id
                    .entry(identity.id.clone())
                    .or_insert_with(|| identity.path.as_str().to_string());
                if identity.kind == RemoteEntryKind::Directory && place == identity.path.as_str() {
                    engine_has.insert(identity.id, place.clone());
                }
            }
        }
        drop(engine_has);
        drop(path_by_id);
        if restored > 0 {
            logging::info(
                "Took back the ids of the synced files and folders",
                &[("ids", restored.to_string())],
            );
        }
    }

    fn poll_changes(
        &self,
        cursor: Option<&str>,
        max_changes: usize,
    ) -> Result<ChangesPoll, ProviderError> {
        // Before the read of the feed, so that a copy made here is in
        // the answer of this poll or of the next.
        self.keep_replaced_versions();
        self.settle_twins();
        self.settle_deletion_checks();
        self.settle_move_checks();
        // A merge of a cloud root that two devices made at the same
        // moment waits for the engine, which hears of it as a change of
        // the root.
        let root_in_question = self.take_root_in_question();
        let Some(cursor) = cursor else {
            // The feed starts again here, and the changes before this
            // point are not read.
            self.the_feed_lost_its_place();
            let start: GdStartPageToken =
                self.api_json("GET", format!("{API_BASE}/changes/startPageToken"), None)?;
            return Ok(ChangesPoll::Page(RemoteChangesPage {
                changes: Vec::new(),
                next_cursor: start.start_page_token,
                root_changed: root_in_question,
                has_more: false,
            }));
        };

        let url = format!(
            "{API_BASE}/changes?pageToken={}&pageSize={}&fields=newStartPageToken,nextPageToken,changes(fileId,removed,file({FILE_FIELDS},explicitlyTrashed))",
            oauth::url_encode(cursor),
            max_changes.clamp(1, 1000),
        );
        let response = self.execute_authed("GET", url, Vec::new(), Vec::new())?;
        if response.status == 410 {
            // The page token expired server-side: the engine reconciles
            // and re-baselines. The changes since the token are lost.
            self.the_feed_lost_its_place();
            return Ok(ChangesPoll::CursorExpired);
        }
        if response.status >= 300 {
            return Err(classify_api_failure(&response));
        }
        let list: GdChangeList = serde_json::from_slice(&response.body)
            .map_err(|error| unparsable("changes response", &error))?;
        let put_right = self.look_at_moves_that_landed(&list.changes);
        self.the_feed_named(|id| list.changes.iter().any(|change| change.file_id == id));
        let owed_walks = self.forget_a_page_the_engine_did_not_take(cursor);
        // Remembered from its start, so that a read that ends anywhere
        // leaves its records and its walks to the next read.
        self.remember_the_read(Some(LastRead {
            from: cursor.to_string(),
            recorded: Vec::new(),
            twin_walks: owed_walks,
        }));

        let now = crate::time::wall();
        // Set when the place of a changed file or folder could not be
        // read. The feed does not report it again, so the engine is
        // told to compare everything.
        let mut place_unknown = false;
        // The names that two objects shared, and that one of them left. A
        // walk of the name finds what it stands for now. A later entry can
        // move the folder, so each path is made after the last one.
        let mut names_that_end: BTreeSet<SharedName> = BTreeSet::new();
        let mut root_changed = root_in_question;
        let mut changes: Vec<RemoteChange> = Vec::new();
        for change in &list.changes {
            // The entry tells where the object was before that, and the feed has a newer
            // one.
            if put_right.contains(&change.file_id) {
                continue;
            }
            (self.shadowed_folders.lock())
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&change.file_id);
            if let Some(file) = &change.file {
                self.forget_trash_answers_of(file);
                self.arm_root_checks_for(file);
            }
            let (on_the_root_path, moves_the_root) = self.root_path_change(change);
            root_changed |= moves_the_root;
            if on_the_root_path {
                // The root and the folders above it are no path under
                // the root.
                continue;
            }
            names_that_end.extend(self.shared_names_that_end(change));
            // No path stands for a name such as `plan 3/4.pdf`. A listing of the folder
            // tells the user of it, and that it is gone, and one answers for all of them.
            if let Some(file) = &change.file
                && !is_a_path_segment(&file.name)
                && !is_google_native_non_folder(&file.mime_type)
                && let Some(folder) = file.parents.first()
                && let Some(path) = self.path_in(folder, vapor_shared::new_name::NAME_OF_NOTHING)
                && let Ok(path) = RemotePath::new(path)
                && !changes.iter().any(|change| change.path == path)
            {
                changes.push(bare_change(path, RemoteChangeKind::FolderMoved, now, ""));
            }
            let removed = change.removed
                || change
                    .file
                    .as_ref()
                    .map(|file| file.trashed)
                    .unwrap_or(true);
            // A look can have found the object at its path before this entry.
            if let Some(file) = change.file.as_ref().filter(|_| !removed) {
                self.note_an_object_that_came_late(file);
            }
            if removed {
                // A device took this object out as the later one of
                // two under one name. The name stands for the other
                // object, so its path was not removed.
                if let Some(file) = &change.file
                    && twins::left_as_the_later_of_two(file)
                {
                    self.a_later_twin_left(file);
                    continue;
                }
                let path = match self.end_place(&change.file_id, None) {
                    EndedPlace::Left(path) => path,
                    EndedPlace::Unknown => {
                        // A deletion of a file we never mapped cannot be
                        // applied by path; reconcile owns that convergence.
                        self.count_a_change_of_an_unknown_object();
                        logging::debug("Skipping Drive deletion of an unmapped file id", &[]);
                        continue;
                    }
                    // Another file has this name now. The path still
                    // names that one.
                    EndedPlace::Taken => continue,
                };
                // Nothing that the cache held under a folder that left
                // is at that path now. A file holds nothing, so only an
                // entry that can be a folder pays for the scan.
                if change
                    .file
                    .as_ref()
                    .is_none_or(|file| file.mime_type == FOLDER_MIME)
                {
                    self.forget_under(&path);
                }
                // A person put the object that holds the path in the
                // trash: a look for the removal needs no query for the
                // trash of its name.
                if let Some(file) = &change.file
                    && file.trashed
                    && file.explicitly_trashed
                {
                    for parent in &file.parents {
                        self.note_trashed_by_request(
                            (parent.clone(), file.name.clone()),
                            TrashNote::Reported(file.id.clone()),
                        );
                    }
                }
                let Ok(remote_path) = RemotePath::new(path) else {
                    continue;
                };
                changes.push(bare_change(
                    remote_path,
                    RemoteChangeKind::Removed,
                    now,
                    &change.file_id,
                ));
                continue;
            }
            let Some(file) = &change.file else { continue };
            // An object that this device put in the trash as the later
            // one of two is out of the trash again: a person took it
            // back. Uploads go to it again.
            self.twins
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .forget_left(&file.id);
            if file.mime_type == FOLDER_MIME {
                let path_before = self
                    .path_by_id
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(&file.id)
                    .cloned();
                // The path stands for this folder while no other
                // object has it. Another folder can have that name now
                // (a listing of this run found it there): the path is
                // that folder's, and this one has no place that the
                // provider knows. A look that found this folder under
                // its new name left the path to no object.
                let path_before = match path_before {
                    Some(_) if self.place_of(&file.id).is_none() => {
                        self.forget_file(&file.id);
                        None
                    }
                    known => known,
                };
                let Some(path_before) = path_before else {
                    // A folder this provider did not know: made by
                    // another device, moved in from outside, or back
                    // from the trash. The feed may never name what it
                    // holds, so the engine walks it. Its place is bound
                    // here, so the entries of its files cost no request.
                    self.count_a_change_of_an_unknown_object();
                    match self.path_for_changed_file(file) {
                        ChangedPath::InScope(resolved) => {
                            if let Ok(path) = RemotePath::new(resolved.new_path.clone()) {
                                changes.push(bare_change(
                                    path,
                                    RemoteChangeKind::FolderMoved,
                                    now,
                                    &file.id,
                                ));
                                if resolved.names_the_path {
                                    self.note_in_this_read(&resolved.new_path, &file.id);
                                }
                            }
                        }
                        ChangedPath::OutOfScope => {}
                        ChangedPath::Unknown => place_unknown = true,
                    }
                    continue;
                };
                // The entry of a folder that is where it was says
                // nothing new, and costs no request, when the engine
                // has the folder there: the echo of a folder that this
                // device made or moved, a change of something else of
                // it. A place that the cache learned another way (a
                // lookup of a path under the folder) gets the walk:
                // the folder can hold files that no entry names.
                if self.path_from_the_cache(file).as_deref() == Some(path_before.as_str()) {
                    if self.the_engine_has(&file.id, &path_before) {
                        logging::debug(
                            "Skipping the Drive entry of a folder that the engine has at its place",
                            &[("path", path_before)],
                        );
                    } else if let Ok(path) = RemotePath::new(path_before.clone()) {
                        changes.push(bare_change(
                            path,
                            RemoteChangeKind::FolderMoved,
                            now,
                            &file.id,
                        ));
                        self.note_in_this_read(&path_before, &file.id);
                    }
                    continue;
                }
                // A look found the folder gone since, and what it held can
                // have left this device.
                let was_gone = !self.the_engine_has(&file.id, &path_before)
                    && !(self.id_by_path.lock())
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .contains_key(&path_before);
                // The folder got another name or another place. What
                // the cache holds for it names the old place.
                self.end_place(&file.id, Some(path_before.as_str()));
                let resolved = match self.path_for_changed_file(file) {
                    ChangedPath::InScope(resolved) => Some(resolved),
                    ChangedPath::OutOfScope => None,
                    ChangedPath::Unknown => {
                        place_unknown = true;
                        None
                    }
                };
                if let Some(resolved) = &resolved
                    && resolved.new_path == path_before
                {
                    continue;
                }
                // Drive reports such a folder with an entry of its own.
                // It can send entries for the files in it too, before
                // or after this one, and those read at the old place
                // until this one moves it. Both places are known here,
                // so the engine can rename the same folder: what is in
                // it went along, and keeps the ids the cache has.
                if let Some(resolved) = &resolved
                    && resolved.names_the_path
                    && let (Ok(from), Ok(to)) = (
                        RemotePath::new(path_before.clone()),
                        RemotePath::new(resolved.new_path.clone()),
                    )
                {
                    self.reroot_under(&path_before, &resolved.new_path);
                    self.note_in_this_read(&resolved.new_path, &file.id);
                    let walk = was_gone.then(|| {
                        bare_change(to.clone(), RemoteChangeKind::FolderMoved, now, &file.id)
                    });
                    changes.push(bare_change(
                        to,
                        RemoteChangeKind::Moved {
                            from,
                            entry_kind: RemoteEntryKind::Directory,
                        },
                        now,
                        &file.id,
                    ));
                    changes.extend(walk);
                    continue;
                }
                // The folder left the synced folder, its new place
                // could not be read, or another folder has the name it
                // got: no rename can stand for that. What the cache
                // holds under the old place is out of date, and the
                // engine walks the folder that held it and the one
                // that holds it now.
                self.forget_under(&path_before);
                let path_now = resolved.map(|resolved| resolved.new_path);
                for path in [Some(path_before), path_now].into_iter().flatten() {
                    let Ok(path) = RemotePath::new(path) else {
                        continue;
                    };
                    changes.push(bare_change(
                        path,
                        RemoteChangeKind::FolderMoved,
                        now,
                        &file.id,
                    ));
                }
                continue;
            }
            if is_google_native_non_folder(&file.mime_type) {
                continue;
            }
            let resolved = match self.path_for_changed_file(file) {
                ChangedPath::InScope(resolved) => resolved,
                ChangedPath::OutOfScope => {
                    // Not ours, or not ours any more: a file that was
                    // moved out of the sync root left its path, as one
                    // that went to the trash did.
                    if let EndedPlace::Left(path) = self.end_place(&file.id, None)
                        && let Ok(path) = RemotePath::new(path)
                    {
                        changes.push(bare_change(path, RemoteChangeKind::Removed, now, &file.id));
                    }
                    continue;
                }
                ChangedPath::Unknown => {
                    place_unknown = true;
                    continue;
                }
            };
            // A file that got another name or another place left its
            // old path. Reported at the cached path alone, the change
            // would never converge.
            let moved_from = resolved
                .old_path
                .and_then(|old_path| RemotePath::new(old_path).ok());
            // The walk of the folder that holds the file settles what a
            // failed request left open: its listing says which object
            // the path names.
            if resolved.binding_unknown {
                let folder = match resolved.new_path.rsplit_once('/') {
                    Some((folder, _)) => RemotePath::new(folder).ok(),
                    None => Some(RemotePath::root()),
                };
                if let Some(folder) = folder {
                    let folder_id = file.parents.first().map_or("", String::as_str);
                    changes.push(bare_change(
                        folder,
                        RemoteChangeKind::FolderMoved,
                        now,
                        folder_id,
                    ));
                }
            }
            let new_place = if resolved.names_the_path {
                RemotePath::new(resolved.new_path).ok()
            } else {
                // A second file under a name that another file has: it
                // stays in the cloud, and that path did not change.
                None
            };
            let Some(remote_path) = new_place else {
                if let Some(old_remote) = moved_from {
                    changes.push(bare_change(
                        old_remote,
                        RemoteChangeKind::Removed,
                        now,
                        &file.id,
                    ));
                }
                continue;
            };
            // Both places are known: one change says that the same
            // file is under another name, so the engine renames it and
            // transfers nothing.
            let kind = match moved_from {
                Some(from) => RemoteChangeKind::Moved {
                    from,
                    entry_kind: RemoteEntryKind::File,
                },
                None => RemoteChangeKind::CreatedOrModified,
            };
            changes.push(RemoteChange {
                path: remote_path,
                kind,
                observed_at: now,
                op_id: file
                    .app_properties
                    .as_ref()
                    .and_then(|properties| properties.get(OP_ID_PROPERTY))
                    .cloned(),
                content_hash: file.md5_checksum.clone(),
                size_bytes: file.size.as_deref().and_then(|size| size.parse().ok()),
                modified_at: file.modified_time.as_deref().and_then(parse_rfc3339_millis),
                id: Some(file.id.clone()),
                changed_at: None,
            });
        }

        let everything = place_unknown.then(RemotePath::root);
        changes.extend(
            names_that_end
                .into_iter()
                .filter_map(|ended| self.path_in_the_cache(&ended.folder_id, &ended.name))
                .filter_map(|path| RemotePath::new(path).ok())
                .chain(everything)
                .map(|path| RemoteChange {
                    path,
                    kind: RemoteChangeKind::FolderMoved,
                    observed_at: now,
                    op_id: None,
                    content_hash: None,
                    size_bytes: None,
                    modified_at: None,
                    id: None,
                    changed_at: None,
                }),
        );
        // Drive must return a cursor to advance on: `nextPageToken` for more
        // pages, else `newStartPageToken` for the next baseline. A parsable
        // response missing both is not progress: reusing the old cursor
        // would durably re-poll the identical page forever. Surface it as
        // transient so the poll retries instead of wedging.
        let has_more = list.next_page_token.is_some();
        let Some(next_cursor) = list.next_page_token.or(list.new_start_page_token) else {
            // The read stays remembered: the engine reads from this
            // cursor again.
            return Err(ProviderError::transient(
                "Drive changes response advanced no cursor (no nextPageToken/newStartPageToken)",
            ));
        };
        // A path whose object is another one now, because the later
        // one of two under its name left. A listing tells the engine
        // the id of the object that is there. Taken last, when the
        // page is sure to go out.
        let taken = self.take_twin_walks(now);
        let mut last_read = self
            .last_read
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let read = last_read.get_or_insert_with(|| LastRead {
            from: cursor.to_string(),
            recorded: Vec::new(),
            twin_walks: Vec::new(),
        });
        read.twin_walks.extend(taken);
        changes.extend(read.twin_walks.iter().cloned());
        // A page that does not move the cursor gives the engine nothing
        // to save, so a read from it again is no sign of a lost page.
        if next_cursor == cursor {
            *last_read = None;
        }
        drop(last_read);
        Ok(ChangesPoll::Page(RemoteChangesPage {
            changes,
            next_cursor,
            root_changed,
            has_more,
        }))
    }
}

/// A read of the feed that gave the engine a page
/// ([`GoogleDriveProvider::last_read`]).
struct LastRead {
    from: String,
    recorded: Vec<String>,
    twin_walks: Vec<RemoteChange>,
}

/// A change of the feed that carries no state of the object: a
/// removal, a folder that moved.
fn bare_change(
    path: RemotePath,
    kind: RemoteChangeKind,
    observed_at: SystemTime,
    file_id: &str,
) -> RemoteChange {
    RemoteChange {
        path,
        kind,
        observed_at,
        op_id: None,
        content_hash: None,
        size_bytes: None,
        modified_at: None,
        id: Some(file_id.to_string()).filter(|id| !id.is_empty()),
        changed_at: None,
    }
}

/// A cheap, cloneable handle over the provider's shared `TokenManager`
/// that upload/download sessions carry for their hot-path requests. It
/// clones an `Arc`, so it neither re-reads the SecretStore per request
/// nor loses the token cache (a fresh manager per chunk would do both).
struct ProviderHandle {
    tokens: Arc<TokenManager>,
}

impl ProviderHandle {
    fn execute_authed(
        &self,
        method: &'static str,
        url: String,
        headers: Vec<(String, String)>,
        body: impl Into<Arc<Vec<u8>>>,
    ) -> Result<HttpResponse, ProviderError> {
        execute_authed_with(&self.tokens, method, url, headers, body)
    }

    fn api_json<T: for<'de> Deserialize<'de>>(
        &self,
        method: &'static str,
        url: String,
        body: Option<serde_json::Value>,
    ) -> Result<T, ProviderError> {
        let (headers, body) = match body {
            Some(value) => (
                vec![("Content-Type".to_string(), "application/json".to_string())],
                serde_json::to_vec(&value).expect("json body serializes"),
            ),
            None => (Vec::new(), Vec::new()),
        };
        let response = self.execute_authed(method, url, headers, body)?;
        if response.status >= 300 {
            return Err(classify_api_failure(&response));
        }
        serde_json::from_slice(&response.body)
            .map_err(|error| unparsable("Drive API response", &error))
    }

    /// Whether the folder `folder_id` is under the cloud root now, with
    /// no folder on the way in the trash or under a name that no sync
    /// path can carry. Each folder on the way is read, because the
    /// read of a file does not say it: Drive reports a file in a
    /// trashed folder as not trashed, and it creates a new file in
    /// such a folder with no error.
    fn folder_is_under_the_root(
        &self,
        folder_id: &str,
        root_id: &str,
    ) -> Result<bool, ProviderError> {
        self.place_of_folder(folder_id, root_id)
            .map(|place| matches!(place, FolderPlace::UnderTheRoot(_)))
    }

    /// [`Self::folder_is_under_the_root`], with the sync path of the folder, and with
    /// what keeps it from having one.
    fn place_of_folder(
        &self,
        folder_id: &str,
        root_id: &str,
    ) -> Result<FolderPlace, ProviderError> {
        let mut current = folder_id.to_string();
        let mut names: Vec<String> = Vec::new();
        for _ in 0..64 {
            if current == root_id {
                names.reverse();
                return Ok(FolderPlace::UnderTheRoot(names.join("/")));
            }
            let url = format!("{API_BASE}/files/{current}?fields=id,name,parents,trashed");
            let folder: GdFile = match self.api_json("GET", url, None) {
                Ok(folder) => folder,
                Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                    return Ok(FolderPlace::Elsewhere);
                }
                Err(error) => return Err(error),
            };
            if folder.trashed {
                return Ok(FolderPlace::InTheTrash);
            }
            // Nothing under a folder whose name cannot be a part of a
            // sync path reaches a device.
            if !is_a_path_segment(&folder.name) {
                return Ok(FolderPlace::Elsewhere);
            }
            let Some(above) = folder.parents.first() else {
                return Ok(FolderPlace::Elsewhere);
            };
            current = above.clone();
            names.push(folder.name);
        }
        Ok(FolderPlace::Elsewhere)
    }
}

/// Where a folder is, read by the ids on its way up.
#[derive(Debug, PartialEq, Eq)]
enum FolderPlace {
    /// Under the cloud root, at this sync path. The root itself has the empty one.
    UnderTheRoot(String),
    /// It, or a folder above it, is in the trash.
    InTheTrash,
    /// Where no device sees it, and not in the trash: somewhere else in the account, or
    /// gone for good.
    Elsewhere,
}

/// The one authenticated-request path, shared by the provider and every
/// session handle: attach a bearer token from the shared cache and, on a
/// single `401`, force one refresh and resend. Without the retry a chunk
/// PUT whose token expired mid-upload would fail the whole intent
/// terminally instead of refreshing and resending that one chunk.
fn execute_authed_with(
    tokens: &TokenManager,
    method: &'static str,
    url: String,
    headers: Vec<(String, String)>,
    body: impl Into<Arc<Vec<u8>>>,
) -> Result<HttpResponse, ProviderError> {
    let mut attempt = 0;
    // Shared with the one retry after a 401 and with a caller that
    // keeps the bytes, never copied: a body is up to one upload chunk.
    let body: Arc<Vec<u8>> = body.into();
    loop {
        let token = tokens.access_token()?;
        logging::debug(
            REQUEST_LOG_LINE,
            &[
                ("method", method.to_string()),
                ("endpoint", endpoint_for_log(&url)),
            ],
        );
        let mut all_headers = headers.clone();
        all_headers.push(("Authorization".to_string(), format!("Bearer {token}")));
        // After the token: reading it can end the join to an account.
        let sent_by = tokens.account.sent_by();
        let result = tokens.transport.execute(HttpRequest {
            method,
            url: url.clone(),
            headers: all_headers,
            body: body.clone(),
        });
        let (kind, answer) = count_request(&tokens.requests, method, &url, &result);
        if let Some(outcome) = failed_attempt(&result) {
            logging::debug(
                FAILED_REQUEST_LOG_LINE,
                &[
                    ("method", method.to_string()),
                    ("endpoint", endpoint_for_log(&url)),
                    ("outcome", outcome),
                ],
            );
        }
        let response = result.map_err(|error| {
            logging::info(
                "Google Drive did not answer a request",
                &[
                    ("kind", kind.wire_name().to_string()),
                    ("method", method.to_string()),
                    ("class", error.class.clone()),
                ],
            );
            error.provider_error("Drive API unreachable")
        })?;
        match answer {
            // A request with no answer left above, as an error.
            RequestAnswer::Done | RequestAnswer::Unanswered => {}
            RequestAnswer::RateLimited => sent_by.was_refused(),
            // A rate limit is counted, and the lanes slow down for it:
            // a line for each one would fill the log in a burst.
            RequestAnswer::Failed => logging::info(
                "Google Drive answered a request with a failure",
                &[
                    ("kind", kind.wire_name().to_string()),
                    ("method", method.to_string()),
                    ("status", response.status.to_string()),
                ],
            ),
        }
        if response.status == 401 && attempt == 0 {
            attempt += 1;
            tokens.refresh_after_rejection(&token)?;
            continue;
        }
        return Ok(response);
    }
}

/// Counts one request to Drive in `requests`: what it did, from its
/// method and its address, and how Drive answered. Gives both. The
/// provider counts each of its requests here. A program that sends
/// requests to Drive of its own counts them the same way, so that its
/// counts and those of `vapor status` compare.
pub fn count_request(
    requests: &RequestCounter,
    method: &str,
    url: &str,
    result: &Result<HttpResponse, HttpTransportError>,
) -> (RequestKind, RequestAnswer) {
    let kind = request_kind(method, url);
    let answer = match result {
        Err(_) => RequestAnswer::Unanswered,
        Ok(response) => request_answer(method, response),
    };
    requests.record(kind, answer);
    (kind, answer)
}

/// What a request to Drive does, from its method and its address.
fn request_kind(method: &str, url: &str) -> RequestKind {
    if url.starts_with(UPLOAD_BASE) {
        return RequestKind::Upload;
    }
    let (address, query) = url.split_once('?').unwrap_or((url, ""));
    if query.split('&').any(|pair| pair == "alt=media") {
        return RequestKind::Download;
    }
    let Some(path) = address.strip_prefix(API_BASE) else {
        return RequestKind::Other;
    };
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    match (method, segments.as_slice()) {
        (_, ["changes", ..]) => RequestKind::Changes,
        ("GET", ["files"]) => RequestKind::List,
        ("GET", ["files", _]) => RequestKind::Get,
        ("POST", ["files"] | ["files", _, "copy"]) => RequestKind::Create,
        ("PATCH", ["files", _]) => RequestKind::Update,
        ("DELETE", ["files", _]) => RequestKind::Delete,
        _ => RequestKind::Other,
    }
}

/// How Drive answered a request, for its count.
fn request_answer(method: &str, response: &HttpResponse) -> RequestAnswer {
    // Drive answers the end of an upload session with 499.
    if response.status < 400 || (method == "DELETE" && response.status == 499) {
        return RequestAnswer::Done;
    }
    match classify_api_failure(response).kind {
        vapor_shared::ProviderErrorKind::RateLimited { .. } => RequestAnswer::RateLimited,
        _ => RequestAnswer::Failed,
    }
}

/// The DEBUG line of each request to Drive. The soak counts these lines
/// to measure the requests of the daemon, so the text is a contract.
pub const REQUEST_LOG_LINE: &str = "Sending a request to Google Drive";

/// The DEBUG line of each attempt that failed. The soak measures the rate
/// of failed attempts after a network outage from these lines.
pub const FAILED_REQUEST_LOG_LINE: &str = "A request to Google Drive failed";

/// The outcome of a failed attempt for the log (`unreachable`, or the
/// status of the answer), or `None` when Drive answered. A failed
/// attempt never reached Drive, met a rate limit, or met a server
/// error; a refusal that is an answer (a missing file, a changed
/// precondition) is no failed attempt.
fn failed_attempt(result: &Result<HttpResponse, HttpTransportError>) -> Option<String> {
    let response = match result {
        Err(_) => return Some("unreachable".to_string()),
        Ok(response) if response.status < 400 => return None,
        Ok(response) => response,
    };
    matches!(
        classify_api_failure(response).kind,
        vapor_shared::ProviderErrorKind::Transient
            | vapor_shared::ProviderErrorKind::RateLimited { .. }
    )
    .then(|| response.status.to_string())
}

/// The endpoint of a Drive request for the log: the path of the URL,
/// with `{id}` for each segment that is not a name of the API, and no
/// query. An id and a query (which holds file names) say what is in a
/// user's Drive.
fn endpoint_for_log(url: &str) -> String {
    const API_NAMES: [&str; 8] = [
        "upload",
        "drive",
        "v3",
        "files",
        "changes",
        "startPageToken",
        "revisions",
        "about",
    ];
    let address = url.split(['?', '#']).next().unwrap_or_default();
    let path = match address.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map_or("", |(_, path)| path),
        None => address,
    };
    path.split('/')
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            if API_NAMES.contains(&segment) {
                segment
            } else {
                "{id}"
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

// ---------------------------------------------------------------------
// Upload session
// ---------------------------------------------------------------------

enum UploadState {
    NotStarted,
    Resumable { session_url: String },
    Done,
}

struct GdriveUploadSession {
    state: UploadState,
    /// The upload began then, before its lookup of the name.
    began: Instant,
    /// A larger file goes in parts.
    simple_upload_max_bytes: u64,
    tokens: Arc<TokenManager>,
    /// The folders that the upload found or made on its way
    /// ([`TransferOutcome::folder_ids`]).
    folder_ids: Vec<(RemotePath, String)>,
    /// `Some` when updating an existing file.
    file_id: Option<String>,
    metadata: serde_json::Value,
    source: std::fs::File,
    total_bytes: u64,
    sent_bytes: u64,
    chunk_hint: Arc<Mutex<u64>>,
    /// The precondition, retained so it can be re-verified immediately
    /// before the committing request: begin_upload's one-time check is a
    /// check-then-act across the whole (possibly long) transfer.
    precondition: RemotePrecondition,
    /// MD5 of the bytes of a resumable upload, taken as the session
    /// reads them from the file: each byte one time, in order. Every
    /// byte that Drive gets is one of them, so the digest at the last
    /// chunk is the digest of what Drive will hold, and the commit
    /// goes out only when it is the planned hash. It is also the
    /// content hash when Drive's final answer carries none.
    hasher: Md5,
    /// How far into the file the session has read. The bytes before
    /// `sent_bytes` are with Drive, and the bytes from there to here
    /// are in `unacknowledged`.
    read_bytes: u64,
    /// The end of a chunk that Drive acknowledged in part. It goes out
    /// again from memory and is never read from the file a second
    /// time: a second read could give other bytes than the ones that
    /// were hashed. At most one chunk, between two steps.
    unacknowledged: Option<Vec<u8>>,
    /// What the file held when the engine planned the upload.
    planned_hash: PlannedHash,
    /// The modification time of the file as the upload began. Its size
    /// then is `total_bytes`.
    began_modified: Option<SystemTime>,
    /// Where a guarded overwrite that landed leaves the check for a
    /// version it replaced ([`ReplacedWork`]).
    replaced: Arc<Mutex<ReplacedState>>,
    /// The cloud root this upload writes into.
    root_id: Option<String>,
    /// Shared with the provider ([`GoogleDriveProvider::own_writes`]).
    own_writes: Arc<Mutex<std::collections::VecDeque<OwnWrite>>>,
    /// Shared with the provider ([`GoogleDriveProvider::own_moves`]).
    own_moves: Arc<Mutex<std::collections::VecDeque<String>>>,
    /// The tag this upload puts on the file.
    op_id: String,
    /// When the last re-verification before a commit began, on the
    /// clock that does not jump and on the one that counts a sleep of
    /// the device.
    reverified_at: Option<(std::time::Instant, SystemTime)>,
    /// When Drive answered that re-verification: the time in the
    /// answer, which is on the clock that dates the versions, or the
    /// time of this device when the answer carried none.
    looked_at: Option<LookTime>,
    /// The id of the version that held the name at that
    /// re-verification: the one that this upload means to replace.
    base_revision_id: Option<String>,
    /// The check that this upload reported before its commit went out
    /// ([`Self::report_the_check_before_the_commit`]), until the
    /// commit has an outcome.
    begun: Option<Arc<ReplacedOrigin>>,
    /// The folder and the name of the file that is overwritten, which
    /// a copy of a replaced version is placed and named by.
    overwritten: Option<(String, String)>,
    /// The tag of that file when the upload began.
    tag_before: Option<String>,
    /// Shared with the provider ([`GoogleDriveProvider::twins`]).
    twins: Arc<Mutex<twins::TwinState>>,
    /// The folder and the name of the file that this upload makes: its
    /// lookup found the name free.
    new_in: Option<(String, String)>,
    /// The record of that create, from before its request to its
    /// outcome ([`Self::report_the_new_file`]).
    made: Option<twins::NewObjectReport>,
    /// What this upload writes into, noted for as long as the session
    /// lives.
    _open: twins::OpenUpload,
    /// The folder and the name of the target, when the target is an
    /// object that this provider made and has not checked yet
    /// ([`Self::the_name_still_stands_for_the_target`]).
    name_to_check: Option<(String, String)>,
    /// The folder that the object is in, asked for when the commit has its
    /// answer ([`landing`]).
    place: Option<landing::LandingPlace>,
    /// Shared with the provider ([`GoogleDriveProvider::landings`]).
    landings: Arc<landing::Landings>,
    /// Shared with the provider ([`GoogleDriveProvider::path_by_id`]).
    path_by_id: Arc<Mutex<BTreeMap<String, String>>>,
}

/// What became of a commit that Drive answered with success.
enum Landed {
    /// The object is under the cloud root, or nobody could say.
    Stays(Result<(), ProviderError>),
    /// The object is in the trash, itself or with a folder above it: the
    /// upload counts as one that landed nothing.
    InTheTrash(ProviderError),
}

impl GdriveUploadSession {
    fn handle(&self) -> ProviderHandle {
        ProviderHandle {
            tokens: self.tokens.clone(),
        }
    }

    /// The id of the file that this upload wrote: the one Drive
    /// answered with, or the one of the file it wrote over.
    fn written_file_id(&self, answer: &GdFile) -> Option<String> {
        Some(answer.id.clone())
            .filter(|id| !id.is_empty())
            .or_else(|| self.file_id.clone())
    }

    /// Re-verifies a `HashEquals` precondition immediately before the
    /// committing request, shrinking the check-then-act window from the
    /// whole (possibly hours-long, throttle-paused) transfer to one
    /// round-trip. A divergence surfaces as PreconditionFailed, which the
    /// engine resolves as keep-both instead of a silent overwrite.
    fn reverify_precondition_before_commit(&mut self) -> Result<(), ProviderError> {
        let RemotePrecondition::HashEquals(expected) = &self.precondition else {
            return Ok(());
        };
        let Some(file_id) = &self.file_id else {
            return Ok(());
        };
        self.reverified_at = Some((crate::time::instant(), crate::time::wall()));
        let url = format!("{API_BASE}/files/{file_id}?fields={FILE_FIELDS_WITH_THE_VERSION}");
        let response = self
            .handle()
            .execute_authed("GET", url, Vec::new(), Vec::new())?;
        if response.status == 404 {
            // The file we meant to overwrite vanished mid-transfer. Surface a
            // conflict rather than resurrecting it with our bytes.
            return Err(ProviderError::precondition_failed(
                "upload target was deleted during the transfer; keeping both",
            ));
        }
        if response.status >= 300 {
            return Err(classify_api_failure(&response));
        }
        let current: GdFile = serde_json::from_slice(&response.body)
            .map_err(|error| unparsable("Drive API response", &error))?;
        if current.trashed || current.md5_checksum.as_ref() != Some(expected) {
            return Err(ProviderError::precondition_failed(
                "upload target changed during the transfer; keeping both",
            ));
        }
        if self.a_move_of_this_device_took(&current) {
            return Err(ProviderError::precondition_failed(
                "a move of this device gave the upload target another name; it is another file now",
            ));
        }
        self.looked_at = Some(
            match response.header("Date").and_then(parse_http_date_millis) {
                Some(at) => LookTime::Drive(at),
                None => LookTime::Device(epoch_millis_now()),
            },
        );
        self.base_revision_id = current.version_id().map(str::to_string);
        Ok(())
    }

    /// Whether the object that the upload found under its name has another name
    /// or folder by now, by a move of this device: the object is another file
    /// then. A rename by somebody else keeps the tag that the object had.
    fn a_move_of_this_device_took(&self, current: &GdFile) -> bool {
        if !self.is_elsewhere(current) {
            return false;
        }
        let new_tag = current
            .tag()
            .filter(|tag| Some(*tag) != self.tag_before.as_deref());
        let own_moves = self
            .own_moves
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        new_tag.is_some_and(|tag| own_moves.iter().any(|own| own == tag))
    }

    /// Whether `now`, the object that the upload goes over, has another name or folder than
    /// when the upload began.
    fn is_elsewhere(&self, now: &GdFile) -> bool {
        (self.overwritten.as_ref())
            .is_some_and(|(folder, name)| now.name != *name || !now.parents.contains(folder))
    }

    /// The re-verification before the commit and the commit are two
    /// requests, and another device can write between them. After a
    /// guarded overwrite landed, the versions of the file say whether
    /// one did; the changes poll reads them, so the upload does not
    /// wait for the answer.
    ///
    /// This is the check as a record, for an upload that wrote
    /// `own_md5` as the version `own_revision_id`, when an answer of
    /// its commit named the version. `None` for an upload that owes
    /// none: one that is no guarded overwrite of a file, or one that
    /// wrote what was there.
    fn replaced_check(
        &self,
        own_md5: &str,
        own_revision_id: Option<&str>,
        commit_took: Duration,
        looked_at: Option<LookTime>,
    ) -> Option<ReplacedCheck> {
        let (
            RemotePrecondition::HashEquals(base_md5),
            Some(file_id),
            Some((parent_id, file_name)),
            Some(root_id),
        ) = (
            &self.precondition,
            &self.file_id,
            &self.overwritten,
            &self.root_id,
        )
        else {
            return None;
        };
        if own_md5.is_empty() || own_md5 == base_md5 {
            return None;
        }
        Some(ReplacedCheck {
            root_id: root_id.clone(),
            file_id: file_id.clone(),
            parent_id: parent_id.clone(),
            file_name: file_name.clone(),
            base_md5: base_md5.clone(),
            own_md5: own_md5.to_string(),
            commit_took_ms: u64::try_from(commit_took.as_millis()).unwrap_or(u64::MAX),
            op_id: self.op_id.clone(),
            landed_at_ms: epoch_millis_now(),
            looked_at_ms: match looked_at {
                Some(LookTime::Drive(at)) => Some(at),
                _ => None,
            },
            sent_after_ms: match looked_at {
                Some(LookTime::Device(at)) => Some(at),
                _ => None,
            },
            base_revision_id: self.base_revision_id.clone(),
            own_revision_id: own_revision_id.map(str::to_string),
            late: None,
        })
    }

    /// Notes what this upload wrote as a write of this device
    /// ([`GoogleDriveProvider::own_writes`]).
    fn remember_own_write(&self, check: &ReplacedCheck) {
        let mut own_writes = self
            .own_writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        own_writes.push_back(OwnWrite {
            file_id: check.file_id.clone(),
            md5: check.own_md5.clone(),
            revision_id: check.own_revision_id.clone(),
            found_for: None,
        });
        while own_writes.len() > OWN_WRITES_MAX {
            own_writes.pop_front();
        }
    }

    /// Reports the check for this upload before its commit goes out,
    /// with the time of the re-verification that came just before. The
    /// daemon stores the record in the tick that ends next, while the
    /// commit is on its way. A daemon that stops before the commit has
    /// an answer then finds the record at its next start, and the
    /// check knows from when on another write could land unseen,
    /// however long the body took on the link.
    ///
    /// The record is for the daemon only. No poll works on it while
    /// the commit is on its way: the check that the outcome of the
    /// commit leaves takes its place
    /// ([`Self::check_for_a_replaced_version`]), or the record ends
    /// with a commit that Drive refused
    /// ([`Self::end_the_check_before_the_commit`]). A session that goes
    /// away with the record still open hands it to the line, as a
    /// check of this run. The commit does not wait for the daemon to
    /// store it.
    fn report_the_check_before_the_commit(&mut self, own_md5: &str) {
        let Some(looked_at) = self.looked_at else {
            return;
        };
        let Some(check) = self.replaced_check(own_md5, None, Duration::ZERO, Some(looked_at))
        else {
            return;
        };
        let origin = Arc::new(ReplacedOrigin::new(FollowUpRecord::ReplacedCheck(check)));
        self.replaced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .changes
            .push(FollowUpChange::Started(origin.record.clone()));
        self.begun = Some(origin);
    }

    /// Ends the record from before the commit: Drive did not commit
    /// the write, so no check is owed.
    fn end_the_check_before_the_commit(&mut self) {
        if let Some(begun) = self.begun.take() {
            self.replaced
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .changes
                .push(FollowUpChange::Finished(begun.record.clone()));
        }
    }

    /// Leaves the check for a commit that has an outcome: it landed,
    /// or its answer did not come. A commit whose answer did not come
    /// gets the check too: the write can have landed, and the retry
    /// then finds its own bytes in the cloud and sends nothing. A
    /// check for a write that did not land finds no version of it and
    /// ends.
    ///
    /// The check is in the line, and reported to the daemon as
    /// started, before the step of the upload returns: the daemon
    /// stores it with the outcome of the transfer. It holds the time
    /// that the commit took, and it takes the place of the record from
    /// before the commit. The daemon is told of the new record first
    /// and of the end of the old one after it: whenever it stops
    /// between the two, it holds a record of this write.
    ///
    /// `own_revision_id` is the id of the version that the answer of
    /// the commit named, and `None` for a commit with no answer.
    fn check_for_a_replaced_version(&mut self, own_md5: &str, own_revision_id: Option<&str>) {
        let commit_took = self
            .reverified_at
            .map(|(at, wall)| {
                let by_the_wall = crate::time::wall().duration_since(wall);
                crate::time::since(at).max(by_the_wall.unwrap_or_default())
            })
            .unwrap_or_default()
            .max(Duration::from_millis(1));
        // With no answer, the time of the look says from when on the write can be there.
        let looked_at = self
            .looked_at
            .filter(|at| own_revision_id.is_none() && matches!(at, LookTime::Drive(_)));
        let check = self.replaced_check(own_md5, own_revision_id, commit_took, looked_at);
        if let Some(check) = &check {
            self.remember_own_write(check);
        }
        let begun = self.begun.take();
        let mut state = self
            .replaced
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(check) = check {
            if let Some(id) = &check.own_revision_id {
                state.change_waiting(
                    |waits| waits.file_id == check.file_id,
                    |entry| {
                        let has_the_same_text = entry.check.own_md5 == check.own_md5;
                        let late = entry.check.late.get_or_insert_default();
                        late.note_an_own_version(id, has_the_same_text);
                    },
                );
            }
            let origin = Arc::new(ReplacedOrigin::new(FollowUpRecord::ReplacedCheck(check)));
            state
                .changes
                .push(FollowUpChange::Started(origin.record.clone()));
            state.queue.push_back(ReplacedEntry {
                origin,
                work: ReplacedWork::Check,
                attempts: 0,
            });
        }
        if let Some(begun) = begun {
            state
                .changes
                .push(FollowUpChange::Finished(begun.record.clone()));
        }
    }

    /// Looks at the name of the target one more time before the
    /// commit, for a target that this provider made a moment ago and
    /// has not checked yet. When Drive shows by now that another
    /// device made the name first, the upload ends here and is tried
    /// again: the next try takes the later object out and writes over
    /// the one that keeps the name. A save that went into the later
    /// object would be in an object that no device syncs.
    fn the_name_still_stands_for_the_target(&self) -> Result<(), ProviderError> {
        let (Some((parent_id, name)), Some(file_id)) = (&self.name_to_check, &self.file_id) else {
            return Ok(());
        };
        let response = self.handle().execute_authed(
            "GET",
            named_children_url(parent_id, name),
            Vec::new(),
            Vec::new(),
        )?;
        if response.status >= 300 {
            return Err(classify_api_failure(&response));
        }
        let list: GdFileList = serde_json::from_slice(&response.body)
            .map_err(|error| unparsable("Drive API response", &error))?;
        match the_one_the_name_stands_for(&list.files, name) {
            Some(named) if &named.id != file_id => Err(ProviderError::transient(
                "another device made the name of the upload target first; the upload is tried \
                 again and writes over that object",
            )),
            _ => Ok(()),
        }
    }

    /// Reports the create of a new file before its request goes out.
    /// The lookup of this upload found the name free, and another
    /// device can make the same name in the same moment: the check of
    /// the name is owed when the create has an outcome ([`twins`]).
    /// Nothing for an upload that writes over a file.
    fn report_the_new_file(&mut self, own_md5: &str) {
        if self.made.is_some() {
            return;
        }
        let (Some((parent_id, name)), Some(root_id)) = (&self.new_in, &self.root_id) else {
            return;
        };
        self.made = twins::NewObjectReport::of_a_file(
            &self.twins,
            root_id,
            parent_id,
            name,
            own_md5,
            &self.op_id,
            crate::time::instant().saturating_duration_since(self.began),
        );
    }

    /// The create has an outcome that can have made the file: the
    /// answer came, with the id of the file, or it did not come.
    fn the_new_file_landed(&mut self, id: Option<&str>, own_md5: &str) {
        self.report_the_new_file(own_md5);
        if let Some(made) = self.made.take() {
            made.landed(id);
        }
    }

    /// Drive made no file: the record from before the request ends.
    fn the_new_file_was_refused(&mut self) {
        if let Some(made) = self.made.take() {
            made.refused();
        }
    }

    /// Whether a failed commit can have landed all the same: the
    /// request went out, and no answer says that Drive refused it.
    fn commit_can_have_landed(error: &ProviderError) -> bool {
        matches!(error.kind, vapor_shared::ProviderErrorKind::Transient)
    }

    /// The check for the last chunk of a resumable upload whose answer
    /// did not come, with the hash of the bytes that went out.
    fn check_after_a_lost_answer(&mut self) {
        if let Some(sent) = self.hash_of_every_byte() {
            self.check_for_a_replaced_version(&sent, None);
        }
    }

    /// The hash of the bytes of a resumable upload, when the session
    /// has read every one of them.
    fn hash_of_every_byte(&self) -> Option<String> {
        (self.read_bytes == self.total_bytes).then(|| hex_encode(&self.hasher.clone().finalize()))
    }

    /// The failure of an upload whose file is not the file that the
    /// engine planned to send. Nothing was committed: the request that
    /// commits did not go out. It is routine, and the file is sent
    /// again when it stays the same.
    fn the_source_changed(&mut self, when: &str) -> ProviderError {
        self.give_the_session_back();
        self.state = UploadState::Done;
        self.unacknowledged = None;
        logging::info(
            "An upload landed nothing: its file changed after the upload was planned",
            &[("when", when.to_string())],
        );
        ProviderError::new(
            vapor_shared::ProviderErrorKind::SourceChanged,
            format!(
                "the file changed on this device {when}; it is sent again when it stays the same"
            ),
        )
    }

    /// Ends the upload session at Drive when this upload gives it up.
    /// Drive keeps an open session, with the bytes that it holds, for
    /// a week. One request, from the worker that runs the step. Its
    /// answer changes nothing: a session that Drive does not end now
    /// ends by itself. The address of a session lets its holder write
    /// the file, so it goes into no log.
    fn give_the_session_back(&self) {
        let UploadState::Resumable { session_url } = &self.state else {
            return;
        };
        let answer = match self.handle().execute_authed(
            "DELETE",
            session_url.clone(),
            Vec::new(),
            Vec::new(),
        ) {
            Ok(response) => response.status.to_string(),
            Err(error) => format!("none: {:?}", error.kind),
        };
        logging::info(
            "Gave an upload session back to Google Drive",
            &[("answer", answer)],
        );
    }

    /// An early way out, before more bytes go to Drive: the file has
    /// another size or another modification time than when the upload
    /// began, so what is still to send belongs to a version that the
    /// upload cannot land. This saves the rest of a transfer. It is
    /// not the check that decides: a save that keeps the size and the
    /// time passes here and is stopped by the hash before the commit.
    fn stop_if_the_file_is_another_version(&mut self) -> Result<(), ProviderError> {
        let now = self.source.metadata().map_err(|error| {
            ProviderError::transient(format!(
                "cannot read the size of the upload source: {error}"
            ))
        })?;
        if now.len() != self.total_bytes || now.modified().ok() != self.began_modified {
            return Err(self.the_source_changed("while it was sent"));
        }
        Ok(())
    }

    /// The next chunk of a resumable upload, which starts at
    /// `sent_bytes`: the end of a chunk that Drive took in part, from
    /// memory, or new bytes of the file. A byte of the file is read one
    /// time and hashed as it is read.
    fn next_chunk(&mut self, max_bytes: u64) -> Result<Arc<Vec<u8>>, ProviderError> {
        let most = self.chunk_size(max_bytes);
        let (mut chunk, wanted) = match self.unacknowledged.take() {
            // More than this step may move: the first part goes, which
            // is a multiple of the chunk granularity, and the rest
            // stays in memory.
            Some(mut held) if held.len() as u64 > most => {
                self.unacknowledged = Some(held.split_off(most as usize));
                (held, 0)
            }
            // Every chunk but the last is a multiple of the chunk
            // granularity, so an end that is not one takes new bytes of
            // the file up to the next multiple.
            Some(held) => {
                let over = held.len() as u64 % CHUNK_GRANULARITY;
                let wanted = (CHUNK_GRANULARITY - over) % CHUNK_GRANULARITY;
                (held, wanted)
            }
            None => (Vec::new(), most),
        };
        let new_len = wanted.min(self.total_bytes - self.read_bytes) as usize;
        if new_len > 0 {
            let held_len = chunk.len();
            chunk.resize(held_len + new_len, 0);
            if let Err(error) = self
                .source
                .seek(std::io::SeekFrom::Start(self.read_bytes))
                .and_then(|_| self.source.read_exact(&mut chunk[held_len..]))
            {
                if error.kind() == std::io::ErrorKind::UnexpectedEof {
                    // Shorter than when the upload began.
                    return Err(self.the_source_changed("while it was sent"));
                }
                return Err(ProviderError::transient(format!(
                    "cannot read upload chunk: {error}"
                )));
            }
            self.hasher.update(&chunk[held_len..]);
            self.read_bytes += new_len as u64;
        }
        Ok(Arc::new(chunk))
    }

    fn simple_multipart(&mut self) -> Result<TransferOutcome, ProviderError> {
        // One byte more than the file had when the upload began, at
        // most: a file that grew since is not read into memory whole.
        let mut content = Vec::with_capacity(self.total_bytes as usize);
        (&mut self.source)
            .take(self.total_bytes + 1)
            .read_to_end(&mut content)
            .map_err(|error| {
                ProviderError::transient(format!("cannot read upload source: {error}"))
            })?;
        // The bytes in memory are what the one request would commit.
        // They go out only when they are what the engine planned to
        // send, and no request of this step went out before.
        let content_md5 = md5_hex_of_bytes(&content);
        if !self.planned_hash.is(&content_md5) {
            return Err(self.the_source_changed("after its upload was planned"));
        }
        // A fixed boundary corrupts (or bounces with 400) any file whose
        // bytes contain the delimiter line. Generate a random per-request
        // boundary and, defensively, regenerate until it does not occur in
        // the payload, so no file content can ever collide with it.
        let boundary = multipart_boundary_absent_in(&content);
        let mut body = Vec::new();
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Type: application/json; charset=UTF-8\r\n\r\n");
        body.extend_from_slice(self.metadata.to_string().as_bytes());
        body.extend_from_slice(format!("\r\n--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
        body.extend_from_slice(&content);
        body.extend_from_slice(format!("\r\n--{boundary}--").as_bytes());
        // The body holds the bytes now; the file's own copy is not kept
        // for the length of the request.
        let sent_bytes = content.len() as u64;
        drop(content);

        let (method, url): (&'static str, String) = match &self.file_id {
            Some(id) => (
                "PATCH",
                format!(
                    "{UPLOAD_BASE}/files/{id}?uploadType=multipart&fields={FILE_FIELDS_WITH_THE_VERSION}"
                ),
            ),
            None => (
                "POST",
                format!("{UPLOAD_BASE}/files?uploadType=multipart&fields={FILE_FIELDS}"),
            ),
        };
        self.the_name_still_stands_for_the_target()?;
        self.reverify_precondition_before_commit()?;
        self.report_the_check_before_the_commit(&content_md5);
        self.report_the_new_file(&content_md5);
        self.landings.note_no_answer(&self.op_id);
        let committed = self
            .handle()
            .execute_authed(
                method,
                url,
                vec![(
                    "Content-Type".to_string(),
                    format!("multipart/related; boundary={boundary}"),
                )],
                body,
            )
            .and_then(|response| {
                if response.status >= 300 {
                    return Err(classify_api_failure(&response));
                }
                serde_json::from_slice::<GdFile>(&response.body)
                    .map_err(|error| unparsable("upload response", &error))
            });
        let file = match committed {
            Ok(file) => file,
            Err(error) => {
                if Self::commit_can_have_landed(&error) {
                    self.check_for_a_replaced_version(&content_md5, None);
                    self.the_new_file_landed(None, &content_md5);
                } else {
                    self.landings.note_outcome(&self.op_id);
                    self.the_new_file_was_refused();
                }
                self.end_the_check_before_the_commit();
                return Err(error);
            }
        };
        self.state = UploadState::Done;
        // The file can have another size by now than when the upload
        // began: what counts is what the object holds.
        self.the_commit_landed(file, Some(content_md5), sent_bytes)
    }

    /// The end of a commit that Drive answered with `file`. `sent` is the
    /// hash of the bytes that went out, and `sent_bytes` their number: they
    /// stand in where the answer has none.
    ///
    /// The hash that Drive reports for the object is what the transfer
    /// reports, also when it is not the hash of the bytes that were sent: the
    /// object is there, and the engine must know what it holds.
    fn the_commit_landed(
        &mut self,
        file: GdFile,
        sent: Option<String>,
        sent_bytes: u64,
    ) -> Result<TransferOutcome, ProviderError> {
        let content_hash = (file.md5_checksum.clone())
            .filter(|md5| !md5.is_empty())
            .or(sent)
            .unwrap_or_default();
        // Owed wherever the object is by now. The write can be on top of a
        // version of another device, and in the trash nobody sees that one.
        self.check_for_a_replaced_version(&content_hash, file.version_id());
        let counted = match self.what_became_of(&file) {
            Landed::Stays(counted) => counted,
            Landed::InTheTrash(error) => {
                // No device sees the new file, so its name needs no check.
                self.the_new_file_was_refused();
                return Err(error);
            }
        };
        let remote_id = self.written_file_id(&file);
        let stored_bytes = stored_size(&file).unwrap_or(sent_bytes);
        self.the_new_file_landed(remote_id.as_deref(), &content_hash);
        // With no answer about its folder, the write is one whose outcome
        // nobody knows: the next try finds the object, or sends it again.
        counted?;
        self.landings.note_outcome(&self.op_id);
        self.note_the_place(&file);
        Ok(TransferOutcome {
            bytes_total: stored_bytes,
            remote_modified_at: file.modified_time.as_deref().and_then(parse_rfc3339_millis),
            content_hash,
            remote_id,
            folder_ids: self.folder_ids.clone(),
            // An answer without them says nothing of the place.
            left_its_name: !file.name.is_empty()
                && !file.parents.is_empty()
                && self.is_elsewhere(&file),
        })
    }

    /// Notes the path of a file that this upload made. The feed names an object one
    /// time in a page, with its last state: a file that another device removes before
    /// the next poll is in it as removed only, and the path has to be known by then.
    /// The folder can have another path by now than when the upload began. The name can
    /// stand for the file of another device, so the path stays bound to what it is.
    fn note_the_place(&self, file: &GdFile) {
        let (Some(above), None) = (file.parents.first(), &self.file_id) else {
            return;
        };
        let mut path_by_id = self
            .path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = match path_by_id.get(above) {
            Some(folder) => format!("{folder}/{}", file.name),
            None if self.root_id.as_ref() == Some(above) => file.name.clone(),
            None => return,
        };
        path_by_id.entry(file.id.clone()).or_insert(path);
    }

    /// Asks whether the object of a commit is still under the cloud root. Drive
    /// takes a commit also for an object in the trash ([`landing`]).
    fn what_became_of(&self, answer: &GdFile) -> Landed {
        let landed_at = crate::time::instant();
        let went_to_the_trash = || match (&self.file_id, &self.precondition) {
            (Some(_), RemotePrecondition::HashEquals(_)) => ProviderError::precondition_failed(
                "upload target went to the trash during the transfer; keeping both",
            ),
            _ => ProviderError::transient(
                "the file went to the trash of Google Drive during the transfer; it is sent again",
            ),
        };
        if let Some(place) = &self.place {
            // Another device can have moved the file since the upload began.
            let moved_to =
                (answer.parents.first()).filter(|_| !answer.parents.contains(&place.folder_id));
            let is_there = match moved_to {
                Some(folder_id) => self.landings.has(&self.handle(), place, folder_id),
                None => self
                    .landings
                    .is_still_there(&self.handle(), place, landed_at),
            };
            match is_there {
                Ok(true) => {}
                Ok(false) if moved_to.is_some() => return Landed::InTheTrash(went_to_the_trash()),
                Ok(false) => return Landed::InTheTrash(place.left()),
                Err(error) => return Landed::Stays(Err(error)),
            }
        }
        match answer.trashed {
            true => Landed::InTheTrash(went_to_the_trash()),
            false => Landed::Stays(Ok(())),
        }
    }

    fn initiate_resumable(&mut self) -> Result<String, ProviderError> {
        // `fields` on the request that opens the session decides what
        // the final answer holds. Without it Drive returns its default
        // set for the method, which has no checksum and no modified
        // time.
        let (method, url): (&'static str, String) = match &self.file_id {
            Some(id) => (
                "PATCH",
                format!(
                    "{UPLOAD_BASE}/files/{id}?uploadType=resumable&fields={FILE_FIELDS_WITH_THE_VERSION}"
                ),
            ),
            None => (
                "POST",
                format!("{UPLOAD_BASE}/files?uploadType=resumable&fields={FILE_FIELDS}"),
            ),
        };
        let response = self.handle().execute_authed(
            method,
            url,
            vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                (
                    "X-Upload-Content-Length".to_string(),
                    self.total_bytes.to_string(),
                ),
            ],
            self.metadata.to_string().into_bytes(),
        )?;
        if response.status >= 300 {
            return Err(classify_api_failure(&response));
        }
        response
            .header("Location")
            .map(ToOwned::to_owned)
            .ok_or_else(|| ProviderError::transient("resumable initiation returned no session URI"))
    }

    fn chunk_size(&self, max_bytes: u64) -> u64 {
        let hint = *self
            .chunk_hint
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let budget = hint.min(max_bytes.max(CHUNK_GRANULARITY));
        // All chunks except the final one must be 256 KiB multiples.
        let aligned = (budget / CHUNK_GRANULARITY).max(1) * CHUNK_GRANULARITY;
        aligned.min(CHUNK_MAX)
    }

    fn grow_chunk_hint(&self) {
        let mut hint = self
            .chunk_hint
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *hint = (*hint * 2).min(CHUNK_MAX);
    }

    fn shrink_chunk_hint(&self) {
        let mut hint = self
            .chunk_hint
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *hint = (*hint / 2).max(CHUNK_MIN);
    }
}

impl TransferSession for GdriveUploadSession {
    /// The resumable chunk size this provider tunes for itself: it
    /// grows while chunks land and halves when one fails.
    fn step_bytes(&self) -> u64 {
        *self
            .chunk_hint
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn remaining_bytes(&self) -> Option<u64> {
        Some(self.total_bytes.saturating_sub(self.sent_bytes).max(1))
    }

    fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
        match &self.state {
            UploadState::Done => unreachable!("step called after completion"),
            UploadState::NotStarted => {
                if self.total_bytes <= self.simple_upload_max_bytes {
                    return Ok(TransferStep::Completed(self.simple_multipart()?));
                }
                self.stop_if_the_file_is_another_version()?;
                let session_url = self.initiate_resumable()?;
                self.state = UploadState::Resumable { session_url };
                Ok(TransferStep::Progressed {
                    bytes_transferred: 0,
                })
            }
            UploadState::Resumable { session_url } => {
                let session_url = session_url.clone();
                self.stop_if_the_file_is_another_version()?;
                let chunk = self.next_chunk(max_bytes)?;
                let chunk_len = chunk.len() as u64;
                let chunk_end = self.sent_bytes + chunk_len;
                // Drive makes the object when the last byte arrives.
                let commits = chunk_end == self.total_bytes;
                if commits {
                    // Every byte was read and hashed one time, and every
                    // byte that Drive holds is one of them. The request
                    // that commits goes out only when they are the bytes
                    // that the engine planned to send.
                    let sent = match self.hash_of_every_byte() {
                        Some(sent) if self.planned_hash.is(&sent) => sent,
                        // The same words as for one request: the
                        // hash stopped it, not the look at the size
                        // and the time.
                        _ => {
                            return Err(self.the_source_changed("after its upload was planned"));
                        }
                    };
                    // The resumable update only materializes when the final chunk
                    // commits, so re-verify the precondition immediately before it:
                    // begin_upload's check could be arbitrarily stale by now.
                    self.the_name_still_stands_for_the_target()?;
                    self.reverify_precondition_before_commit()?;
                    self.report_the_check_before_the_commit(&sent);
                    self.report_the_new_file(&sent);
                    self.landings.note_no_answer(&self.op_id);
                }
                let response = match self.handle().execute_authed(
                    "PUT",
                    session_url,
                    vec![(
                        "Content-Range".to_string(),
                        format!(
                            "bytes {}-{}/{}",
                            self.sent_bytes,
                            chunk_end - 1,
                            self.total_bytes
                        ),
                    )],
                    Arc::clone(&chunk),
                ) {
                    Ok(response) => response,
                    Err(error) => {
                        if commits && Self::commit_can_have_landed(&error) {
                            self.check_after_a_lost_answer();
                            self.the_new_file_landed(None, "");
                        } else {
                            self.landings.note_outcome(&self.op_id);
                            self.the_new_file_was_refused();
                        }
                        self.end_the_check_before_the_commit();
                        return Err(error);
                    }
                };
                match response.status {
                    // 308: Drive has a part of the upload and made no
                    // object. Its `Range: bytes=0-N` header says how far
                    // it holds the bytes, and that offset is the truth,
                    // not the local counter.
                    308 => {
                        // Drive took a part of the last chunk and
                        // committed nothing: the chunk that ends the
                        // upload reports its check again.
                        self.end_the_check_before_the_commit();
                        self.the_new_file_was_refused();
                        let acknowledged = response
                            .header("Range")
                            .and_then(parse_resumable_range_end)
                            .map(|last| last + 1)
                            .unwrap_or(chunk_end)
                            .min(chunk_end);
                        if acknowledged < self.sent_bytes {
                            // Drive holds less than it acknowledged
                            // before. Those bytes are no longer in
                            // memory, and a second read of the file can
                            // give other bytes than the ones that were
                            // hashed, so the session ends here.
                            self.give_the_session_back();
                            self.state = UploadState::Done;
                            return Err(ProviderError::transient(
                                "Google Drive holds fewer bytes of the upload than it acknowledged \
                                 before; the upload starts again",
                            ));
                        }
                        if commits && acknowledged == chunk_end {
                            // Drive made no object, and its answer
                            // names no byte that it lacks: it has no
                            // range, or one that ends with the last
                            // byte. Nothing is left to send, and Drive
                            // refuses a chunk of no bytes for good.
                            self.give_the_session_back();
                            self.state = UploadState::Done;
                            return Err(ProviderError::transient(
                                "Google Drive took the last chunk of the upload and made no file; \
                                 the upload starts again",
                            ));
                        }
                        // Drive lacks bytes, so it can make no file of them.
                        self.landings.note_outcome(&self.op_id);
                        let taken = acknowledged - self.sent_bytes;
                        if taken < chunk_len {
                            // The part that Drive did not take goes
                            // again, before a rest that this step left
                            // in memory.
                            let mut again = chunk[taken as usize..].to_vec();
                            if let Some(rest) = self.unacknowledged.take() {
                                again.extend_from_slice(&rest);
                            }
                            self.unacknowledged = Some(again);
                        }
                        self.sent_bytes = acknowledged;
                        self.grow_chunk_hint();
                        Ok(TransferStep::Progressed {
                            bytes_transferred: taken,
                        })
                    }
                    200 | 201 => {
                        self.sent_bytes = chunk_end;
                        let file: GdFile = match serde_json::from_slice(&response.body) {
                            Ok(file) => file,
                            Err(error) => {
                                // Drive made the object, and nothing
                                // says what it holds: the same as an
                                // answer that did not come.
                                self.check_after_a_lost_answer();
                                self.the_new_file_landed(None, "");
                                self.end_the_check_before_the_commit();
                                return Err(unparsable("upload response", &error));
                            }
                        };
                        self.state = UploadState::Done;
                        let sent = self.hash_of_every_byte();
                        self.the_commit_landed(file, sent, self.total_bytes)
                            .map(TransferStep::Completed)
                    }
                    _ => {
                        let error = classify_api_failure(&response);
                        if commits && Self::commit_can_have_landed(&error) {
                            self.check_after_a_lost_answer();
                            self.the_new_file_landed(None, "");
                        } else {
                            self.landings.note_outcome(&self.op_id);
                            self.the_new_file_was_refused();
                        }
                        self.end_the_check_before_the_commit();
                        if matches!(
                            error.kind,
                            vapor_shared::ProviderErrorKind::Transient
                                | vapor_shared::ProviderErrorKind::RateLimited { .. }
                        ) {
                            // Adaptive sizing: back off the
                            // learned chunk before the retry re-plans.
                            self.shrink_chunk_hint();
                        }
                        Err(error)
                    }
                }
            }
        }
    }

    fn abort(&mut self) {
        self.state = UploadState::Done;
    }
}

impl Drop for GdriveUploadSession {
    /// A step that reported its check and never came to an outcome
    /// (a panic in the request) leaves a record with the daemon and
    /// nothing in the line. The commit can have landed, so the record
    /// becomes a check of this run. Every other way out of a step has
    /// closed the record by now. The record of a new file sees to
    /// itself in the same way when it goes with no outcome.
    fn drop(&mut self) {
        if let Some(begun) = self.begun.take() {
            self.replaced
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .queue
                .push_back(ReplacedEntry {
                    origin: begun,
                    work: ReplacedWork::Check,
                    attempts: 0,
                });
        }
    }
}

// ---------------------------------------------------------------------
// Download session
// ---------------------------------------------------------------------

struct GdriveDownloadSession {
    provider: ProviderHandle,
    file_id: String,
    /// The folders that the lookup of the file resolved
    /// ([`TransferOutcome::folder_ids`]).
    folder_ids: Vec<(RemotePath, String)>,
    /// Drive's checksum of the file when the download began. The
    /// download reads the file in ranges, and nothing pins a range to a
    /// revision: a file that is replaced while it comes down gives the
    /// head of one version and the tail of another.
    expected_md5: Option<String>,
    remote_modified_at: Option<SystemTime>,
    destination: Option<std::fs::File>,
    destination_path: std::path::PathBuf,
    total_bytes: u64,
    received_bytes: u64,
    hasher: Md5,
    finished: bool,
}

impl TransferSession for GdriveDownloadSession {
    fn remaining_bytes(&self) -> Option<u64> {
        Some(self.total_bytes.saturating_sub(self.received_bytes).max(1))
    }

    fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
        debug_assert!(!self.finished, "step called after completion");
        if self.received_bytes >= self.total_bytes {
            return self.finish();
        }
        let end = (self.received_bytes + max_bytes.max(1) - 1).min(self.total_bytes - 1);
        let response = self.provider.execute_authed(
            "GET",
            format!("{API_BASE}/files/{}?alt=media", self.file_id),
            vec![(
                "Range".to_string(),
                format!("bytes={}-{}", self.received_bytes, end),
            )],
            Vec::new(),
        )?;
        if response.status >= 300 {
            return Err(classify_api_failure(&response));
        }
        if response.body.is_empty() {
            // The range asked for at least one byte; an empty success
            // body would report zero progress forever instead of failing
            // the transfer into retry backoff.
            return Err(ProviderError::transient(format!(
                "download range {}-{end} returned an empty body",
                self.received_bytes
            )));
        }
        use std::io::Write;
        let destination = self
            .destination
            .as_mut()
            .expect("destination lives until completion");
        destination.write_all(&response.body).map_err(|error| {
            ProviderError::download_write("write", &self.destination_path, &error)
        })?;
        self.hasher.update(&response.body);
        self.received_bytes += response.body.len() as u64;
        // A 200 means the server ignored the Range and returned the full
        // body. Verify it actually delivered the whole file before
        // finishing, otherwise a truncated/transcoded body (or the
        // transport's size cap) would complete as a self-consistent but
        // corrupt local file.
        if response.status == 200 {
            if self.received_bytes != self.total_bytes {
                return Err(ProviderError::transient(format!(
                    "download returned {} bytes for a {}-byte file (Range ignored or truncated)",
                    self.received_bytes, self.total_bytes
                )));
            }
            return self.finish();
        }
        if self.received_bytes >= self.total_bytes {
            return self.finish();
        }
        Ok(TransferStep::Progressed {
            bytes_transferred: response.body.len() as u64,
        })
    }

    fn abort(&mut self) {
        self.destination.take();
        if !self.finished {
            let _ = std::fs::remove_file(&self.destination_path);
            self.finished = true;
        }
    }
}

impl GdriveDownloadSession {
    fn finish(&mut self) -> Result<TransferStep, ProviderError> {
        if let Some(destination) = self.destination.take() {
            vapor_platform::fs_ops::make_durable(&destination).map_err(|error| {
                ProviderError::download_write("sync", &self.destination_path, &error)
            })?;
        }
        let digest = std::mem::replace(&mut self.hasher, Md5::new()).finalize();
        let content_hash = hex_encode(&digest);
        if let Some(expected) = &self.expected_md5
            && *expected != content_hash
        {
            // What came down is not the file Drive described: it changed
            // while it was read. The payload goes, and the retry reads
            // the file as it is then.
            self.abort();
            return Err(ProviderError::transient(
                "the file changed in Google Drive while it was downloaded; it is read again",
            ));
        }
        self.finished = true;
        Ok(TransferStep::Completed(TransferOutcome {
            bytes_total: self.received_bytes,
            content_hash,
            remote_modified_at: self.remote_modified_at,
            remote_id: Some(self.file_id.clone()).filter(|id| !id.is_empty()),
            folder_ids: self.folder_ids.clone(),
            left_its_name: false,
        }))
    }
}

/// The folders that a lookup or a walk resolved, as paths under the
/// root.
fn folder_paths(folders: Vec<(String, String)>) -> Vec<(RemotePath, String)> {
    folders
        .into_iter()
        .filter_map(|(path, id)| Some((RemotePath::new(path).ok()?, id)))
        .collect()
}

/// The path components of the configured Drive root.
fn cloud_root_segments(cloud_root: &str) -> Result<Vec<&str>, ProviderError> {
    let segments: Vec<&str> = cloud_root
        .trim()
        .trim_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        return Err(ProviderError::permanent(
            "cloudRoot must name a folder inside Google Drive (for example \"/Vapor\")",
        ));
    }
    Ok(segments)
}

// ---------------------------------------------------------------------
// Failure classification + small helpers
// ---------------------------------------------------------------------

/// A request to put an object into the trash that has no answer to compare.
struct NotInTheTrash {
    error: ProviderError,
    /// Drive refused the request and gave its reason. A status with no reason of Drive
    /// can come from a proxy that sent the request on and took the answer away.
    lands_never: bool,
}

impl NotInTheTrash {
    /// Ends `check` when the request lands at no time. With the object gone for good,
    /// no earlier request can land either.
    fn ends(&self, check: crate::deletion_checks::OpenCheck<deletions::DriveDeletion>) {
        match self.error.kind {
            _ if !self.lands_never => check.has_no_answer(),
            vapor_shared::ProviderErrorKind::NotFound => check.done(),
            _ => check.done_and_it_stays(),
        }
    }
}

/// Maps a Drive API failure response onto the provider taxonomy
/// (rate-limit-aware). A message names the status and the reason code
/// of Drive, never the text of the body: that names the file, and the
/// message reaches the log and the status of a profile.
fn classify_api_failure(response: &HttpResponse) -> ProviderError {
    let body_text = String::from_utf8_lossy(&response.body);
    let reason = extract_api_reason(&body_text);
    let retry_after = response
        .header("Retry-After")
        .and_then(|value| value.parse::<u64>().ok())
        .map(Duration::from_secs);
    match response.status {
        401 => ProviderError::authentication(
            "Google Drive rejected the credentials; run `vapor auth login`",
        ),
        403 => match reason.as_deref() {
            // Rate/quota limits are transient: back off, do not drop the
            // intent. `dailyLimitExceeded` and `storageQuotaExceeded` (note
            // the capital Q) belong here too.
            Some(
                "rateLimitExceeded"
                | "userRateLimitExceeded"
                | "sharingRateLimitExceeded"
                | "dailyLimitExceeded"
                | "quotaExceeded",
            ) => ProviderError::rate_limited(retry_after, "Drive rate/quota limit exceeded"),
            Some("storageQuotaExceeded") => ProviderError::storage_full(
                "Google Drive storage is full; free space or upgrade the account, then uploads resume",
            ),
            // Fall back to substring sniffing for bodies that don't parse
            // to a structured reason.
            _ if body_text.contains("ateLimitExceeded")
                || (body_text.contains("quotaExceeded")
                    && !body_text.contains("storageQuotaExceeded")) =>
            {
                ProviderError::rate_limited(retry_after, "Drive rate limit exceeded")
            }
            _ => ProviderError::permanent(with_reason(
                "Drive denied the operation (403)",
                reason.as_deref(),
            )),
        },
        404 => ProviderError::not_found("Drive object not found"),
        410 => ProviderError::precondition_failed("Drive resource is gone (410)"),
        412 => ProviderError::precondition_failed("Drive precondition failed (412)"),
        429 => ProviderError::rate_limited(retry_after, "Drive rate limit exceeded (429)"),
        status if status >= 500 => {
            ProviderError::transient(format!("Drive server error ({status})"))
        }
        status => ProviderError::permanent(with_reason(
            &format!("unexpected Drive response ({status})"),
            reason.as_deref(),
        )),
    }
}

/// An answer of Drive that could not be read, in words that hold no
/// part of it: the class of the error and its place. The text of a
/// `serde_json` error quotes the value that did not fit, and a value
/// can be a name.
fn unparsable(what: &str, error: &serde_json::Error) -> ProviderError {
    let class = match error.classify() {
        serde_json::error::Category::Io => "read error",
        serde_json::error::Category::Syntax => "syntax error",
        serde_json::error::Category::Data => "data error",
        serde_json::error::Category::Eof => "early end",
    };
    ProviderError::transient(format!(
        "unparsable {what} ({class} at line {} column {})",
        error.line(),
        error.column()
    ))
}

/// `head`, and the reason code of Drive after it when it is one: a word
/// of 64 letters at most, as `insufficientFilePermissions` is.
fn with_reason(head: &str, reason: Option<&str>) -> String {
    match reason {
        Some(code)
            if (1..=64).contains(&code.len()) && code.chars().all(|c| c.is_ascii_alphabetic()) =>
        {
            format!("{head}: {code}")
        }
        _ => head.to_string(),
    }
}

/// A random multipart boundary guaranteed not to appear in `payload`.
fn multipart_boundary_absent_in(payload: &[u8]) -> String {
    loop {
        let mut octets = [0_u8; 16];
        getrandom::fill(&mut octets).expect("OS CSPRNG unavailable");
        let boundary = format!("vapor-{}", hex_encode(&octets));
        // The delimiter that could collide is "--<boundary>".
        if !contains_subslice(payload, format!("--{boundary}").as_bytes()) {
            return boundary;
        }
    }
}

/// Parses the last committed byte from a resumable-upload `Range` header
/// of the form `bytes=0-N`. Returns `None` when absent/unparsable.
fn parse_resumable_range_end(range: &str) -> Option<u64> {
    range
        .trim()
        .strip_prefix("bytes=")
        .and_then(|value| value.rsplit('-').next())
        .and_then(|end| end.trim().parse::<u64>().ok())
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Extracts `error.errors[0].reason` from a Drive JSON error body.
fn extract_api_reason(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    value
        .get("error")?
        .get("errors")?
        .get(0)?
        .get("reason")?
        .as_str()
        .map(ToString::to_string)
}

fn escape_query(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('\'', "\\'")
}

fn hex_encode(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub fn md5_hex_of_bytes(bytes: &[u8]) -> String {
    hex_encode(&Md5::digest(bytes))
}

/// The size that Drive reports for the bytes of `file`, when the answer
/// holds one.
fn stored_size(file: &GdFile) -> Option<u64> {
    file.size.as_deref().and_then(|size| size.parse().ok())
}

/// Minimal RFC 3339 UTC parser (`YYYY-MM-DDTHH:MM:SS(.mmm)Z`): Drive
/// always emits this shape; anything else reads as `None`.
fn parse_rfc3339_millis(raw: &str) -> Option<SystemTime> {
    let bytes = raw.as_bytes();
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    let year: i64 = raw.get(0..4)?.parse().ok()?;
    let month: i64 = raw.get(5..7)?.parse().ok()?;
    let day: i64 = raw.get(8..10)?.parse().ok()?;
    let hour: i64 = raw.get(11..13)?.parse().ok()?;
    let minute: i64 = raw.get(14..16)?.parse().ok()?;
    let second: i64 = raw.get(17..19)?.parse().ok()?;
    let millis: i64 = match raw.get(19..20) {
        Some(".") => {
            let fraction: String = raw[20..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            let padded = format!("{fraction:0<3}");
            padded[..3].parse().ok()?
        }
        _ => 0,
    };
    let total_millis = utc_millis(year, month, day, hour, minute, second)? + millis;
    Some(SystemTime::UNIX_EPOCH + Duration::from_millis(total_millis as u64))
}

/// The time of the `Date` header of an answer, in milliseconds since
/// the Unix epoch (`Sun, 06 Nov 1994 08:49:37 GMT`, the one form that
/// HTTP writes today). Anything else reads as `None`.
fn parse_http_date_millis(raw: &str) -> Option<u64> {
    let mut parts = raw.split_whitespace();
    let (_weekday, day, month, year, clock, zone) = (
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
    );
    if zone != "GMT" || parts.next().is_some() {
        return None;
    }
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS.iter().position(|name| *name == month)? as i64 + 1;
    let mut clock = clock.split(':');
    let (hour, minute, second) = (
        clock.next()?.parse().ok()?,
        clock.next()?.parse().ok()?,
        clock.next()?.parse().ok()?,
    );
    if clock.next().is_some() {
        return None;
    }
    utc_millis(
        year.parse().ok()?,
        month,
        day.parse().ok()?,
        hour,
        minute,
        second,
    )
    .and_then(|millis| u64::try_from(millis).ok())
}

/// A UTC date and time in milliseconds since the Unix epoch, or `None`
/// for one before it, one after the year 9999, or one that is no
/// date.
fn utc_millis(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> Option<i64> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=days_in_month).contains(&day)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    // Days since the UNIX epoch (civil-days algorithm).
    let years = if month <= 2 { year - 1 } else { year };
    let era = if years >= 0 { years } else { years - 399 } / 400;
    let year_of_era = years - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;

    let total_millis = ((days * 24 + hour) * 60 + minute) * 60_000 + second * 1_000;
    (total_millis >= 0).then_some(total_millis)
}

#[cfg(test)]
mod tests;
