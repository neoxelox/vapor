//! Google Drive mode of a run: the sign-in of the dedicated test
//! account, the one cloud folder a run works in, and what a run that
//! was stopped hard leaves in the account.
//!
//! A run works in `/VaporE2E-<run id>` and nowhere else. The harness
//! makes that folder, gives each scenario a folder of its own in it,
//! and takes it out of the account when the run ends: for good after a
//! green run, else to the trash. Other people and other runs use the
//! same account at the same time, so the harness never looks for folders
//! by a pattern: it removes a folder only by the id that a run got when
//! it made it.
//!
//! The sign-in is read from the environment or from the gitignored
//! `.env` of the checkout, and stays in the memory of the harness. It
//! reaches a sandbox on the standard input of `vapor auth login`.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use vapor_platform::{InMemorySecretStore, SecretStore};
use vapor_providers::gdrive::{GdriveConfig, GoogleDriveProvider, oauth};
use vapor_providers::http::{
    HttpRequest, HttpResponse, HttpTransport, HttpTransportError, NativeHttpTransport,
};
use vapor_providers::{Provider, ProviderError, RemoteEntry, RequestCount, RequestCounter};
use vapor_shared::ProviderErrorKind;

use crate::Failure;
use crate::cloud::{BUSY_PAUSE, BUSY_TRIES, CloudSide, GiveUps};
use crate::process::InTurn;
use crate::secrets::SecretGuard;

/// The variable that holds the sign-in of the test account: the JSON
/// document that `vapor auth login --token -` reads. Only this harness
/// and the workloads of a manual guest read it; the product never does.
pub const SIGN_IN_VARIABLE: &str = "VAPOR_E2E_GDRIVE_TOKEN";
/// The variable that holds the day of that sign-in, as `2026-11-29`
/// (UTC). `--drive-sign-in` writes it next to the sign-in, so a run can
/// say when the sign-in is about to end.
pub const SIGNED_IN_VARIABLE: &str = "VAPOR_E2E_GDRIVE_SIGNED_IN";
/// Google ends the sign-in of a client in testing after this many days.
const SIGN_IN_DAYS: i64 = 7;
/// A run says that the end is near from this many days on.
const SIGN_IN_NOTICE_FROM_DAY: i64 = 5;
/// What the name of every run folder starts with.
pub const RUN_FOLDER_PREFIX: &str = "VaporE2E-";
/// The same for a run of Tier VM, whose app and daemon are in a guest.
pub const GUEST_RUN_FOLDER_PREFIX: &str = "VaporVM-";
/// The profile id of the harness's own providers. It names their
/// tokens in the store that only the harness holds.
const HARNESS_PROFILE: &str = "e2e-harness";
/// What a run writes down about its folder, in its run directory, for
/// the next run to read if this one is stopped hard.
pub const RECORD_FILE: &str = "drive-run.json";
/// The folder under the repo-local `.vapor/` with the records of the
/// folders that outlive their run (a soak that froze keeps its folder
/// as long as its sandbox). `./scripts/clean.sh` keeps it, so the first
/// Drive run after a sandbox is gone moves its folder to the trash.
const KEPT_RECORDS: &str = "drive-runs";

/// Where the harness sends its own requests to Google Drive.
const DRIVE_API: &str = "https://www.googleapis.com/drive/v3";
/// Where a request of the harness sends the content of a file: a path that
/// begins with [`UPLOAD`] goes there.
const DRIVE_UPLOAD_API: &str = "https://www.googleapis.com/upload/drive/v3";
const UPLOAD: &str = "/upload";

/// What a finding of the leak search calls the address of the account.
pub const ADDRESS: &str = "the address of the test account";

/// How long before its end the harness gets a new access token for a
/// request of its own: more than a run of such requests lasts.
const OWN_REFRESH_MARGIN_MS: u64 = 5 * 60 * 1000;

const FOLDER_MIME_TYPE: &str = "application/vnd.google-apps.folder";

/// The property that the product puts on each folder that it makes.
const MADE_BY_VAPOR: &str = "vaporMade";

const ACCESS_TOKEN: &str = "accessToken";
const REFRESH_TOKEN: &str = "refreshToken";
const EXPIRES_AT_MS: &str = "expiresAtMs";

/// A sign-in: what the product stores for a profile.
#[derive(Clone, Eq, PartialEq)]
pub struct SignIn {
    access_token: String,
    refresh_token: String,
    expires_at_ms: u64,
}

impl fmt::Debug for SignIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignIn")
            .field("access_token", &"[removed]")
            .field("refresh_token", &"[removed]")
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

impl SignIn {
    /// Reads the JSON document. A failure never quotes the text.
    pub fn parse(document: &str) -> Result<Self, Failure> {
        let value: serde_json::Value = serde_json::from_str(document.trim()).map_err(|_| {
            Failure::new(format!(
                "{SIGN_IN_VARIABLE} is not the JSON document that `vapor auth login --token -` reads"
            ))
        })?;
        let text = |key: &str| value[key].as_str().unwrap_or_default().to_string();
        let refresh_token = text(REFRESH_TOKEN);
        if refresh_token.is_empty() {
            return Err(Failure::new(format!(
                "{SIGN_IN_VARIABLE} has no {REFRESH_TOKEN}: a run needs one to get an access token"
            )));
        }
        Ok(Self {
            access_token: text(ACCESS_TOKEN),
            refresh_token,
            expires_at_ms: value[EXPIRES_AT_MS].as_u64().unwrap_or(0),
        })
    }

    fn render(access_token: &str, refresh_token: &str, expires_at_ms: u64) -> String {
        serde_json::json!({
            ACCESS_TOKEN: access_token,
            REFRESH_TOKEN: refresh_token,
            EXPIRES_AT_MS: expires_at_ms,
        })
        .to_string()
    }

    /// The document, on one line, for the standard input of
    /// `vapor auth login --token -`.
    pub fn document(&self) -> String {
        Self::render(&self.access_token, &self.refresh_token, self.expires_at_ms)
    }

    /// The same sign-in with an access token whose time is over. The
    /// access token is made up, so a daemon that syncs with this
    /// document got a new one from a refresh.
    pub fn with_an_expired_access_token(&self) -> String {
        Self::render("made-up-and-expired", &self.refresh_token, 1)
    }

    /// The same sign-in with an access token that looks valid for an
    /// hour more and that the cloud refuses, because it is made up.
    pub fn with_an_access_token_the_cloud_refuses(&self) -> String {
        Self::render(
            "made-up-and-not-expired",
            &self.refresh_token,
            epoch_millis() + 3_600_000,
        )
    }

    /// A sign-in that the cloud refuses for good: its refresh token is
    /// made up.
    pub fn that_the_cloud_refuses() -> String {
        Self::render("made-up-and-expired", "made-up-refresh-token", 1)
    }

    fn watch(&self, guard: &SecretGuard) {
        guard.watch("the access token of the test account", &self.access_token);
        guard.watch("the refresh token of the test account", &self.refresh_token);
    }
}

fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// The value of `key` in the text of a `.env` file: the last line that
/// sets it. A value in quotes loses them; a line may start with
/// `export`. The same reading as `tools/vm/workloads/sign_in.py`.
fn dotenv_value(text: &str, key: &str) -> Option<String> {
    let mut found = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name.strip_prefix("export ").unwrap_or(name).trim() != key {
            continue;
        }
        let value = value.trim();
        let quoted = value.len() >= 2
            && (value.starts_with('\'') && value.ends_with('\'')
                || value.starts_with('"') && value.ends_with('"'));
        found = Some(if quoted {
            value[1..value.len() - 1].to_string()
        } else {
            value.to_string()
        });
    }
    found.filter(|value| !value.is_empty())
}

/// The value of `key` for this run: the variable when it is exported
/// and not empty, else the `.env` of the checkout.
fn setting(repo_root: &Path, key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            fs::read_to_string(repo_root.join(".env"))
                .ok()
                .and_then(|text| dotenv_value(&text, key))
        })
}

/// Days from 1970-01-01 to a day of the civil calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The day of the civil calendar that is `days` after 1970-01-01, as
/// `2026-11-29`.
fn civil_from_days(days: i64) -> String {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn today_in_days() -> i64 {
    (epoch_millis() / 86_400_000) as i64
}

/// What a run says about the age of the sign-in, when the day of the
/// sign-in is known and its end is near. Google ends it after
/// [`SIGN_IN_DAYS`] days, and a gate that stops on day 7 with no word
/// on day 6 surprises the person who runs it.
fn sign_in_notice(signed_in: Option<&str>, today: i64) -> Option<String> {
    let mut parts = signed_in?.trim().splitn(3, '-').map(str::parse::<i64>);
    let (Some(Ok(year)), Some(Ok(month)), Some(Ok(day))) =
        (parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let from = days_from_civil(year, month, day);
    let age = today - from;
    if age < SIGN_IN_NOTICE_FROM_DAY {
        return None;
    }
    Some(format!(
        "the sign-in of the test account is from {}, and Google ends it on {} ({}). Renew it \
         with ./scripts/e2e.sh --drive-sign-in",
        civil_from_days(from),
        civil_from_days(from + SIGN_IN_DAYS),
        match SIGN_IN_DAYS - age {
            left if left > 1 => format!("in {left} days"),
            1 => "tomorrow".to_string(),
            0 => "today".to_string(),
            _ => "it is over".to_string(),
        }
    ))
}

/// The sign-in of the test account: the variable when it is exported,
/// else the `.env` of the checkout.
pub fn load_sign_in(repo_root: &Path) -> Result<SignIn, Failure> {
    let document = setting(repo_root, SIGN_IN_VARIABLE).ok_or_else(|| {
        Failure::new(format!(
            "Google Drive mode needs the sign-in of the dedicated test account, which ends after \
             {SIGN_IN_DAYS} days. Make one with ./scripts/e2e.sh --drive-sign-in, which writes it \
             into the .env of this checkout as {SIGN_IN_VARIABLE}. See \
             docs/development/e2e-verification.md"
        ))
    })?;
    SignIn::parse(&document)
}

/// The transport of the harness's own providers: the production one,
/// with a count of the requests. The account is shared, so a run says
/// what it cost.
struct CountedTransport {
    inner: NativeHttpTransport,
    requests: Arc<AtomicU64>,
    /// The requests to Drive by kind and answer, counted as a provider
    /// counts its own.
    counts: Arc<RequestCounter>,
}

impl HttpTransport for CountedTransport {
    fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        let (method, url) = (request.method, request.url.clone());
        let result = self.inner.execute(request);
        // A refresh of the sign-in goes to Google's sign-in, not to
        // Drive, as in the count of a provider.
        if url != oauth::TOKEN_URL {
            vapor_providers::gdrive::count_request(&self.counts, method, &url, &result);
        }
        result
    }
}

#[derive(Serialize, Deserialize)]
struct RunRecord {
    pid: u32,
    folder: String,
    #[serde(rename = "folderId")]
    folder_id: String,
    /// The sandbox that keeps the folder: the folder stays while the
    /// sandbox is there. With none, the folder goes when its run stops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sandbox: Option<PathBuf>,
}

/// The folder of the kept records of a checkout.
fn kept_records(repo_root: &Path) -> PathBuf {
    repo_root.join(".vapor").join(KEPT_RECORDS)
}

/// Whether the folder of the record at `record_path` belongs to a run
/// that ended, so that it may go to the trash: the record names its
/// folder as a run names it, the harness that wrote it is not alive,
/// and a kept run's sandbox is gone.
fn run_has_ended(record_path: &Path, record: &RunRecord, alive: impl Fn(u32) -> bool) -> bool {
    let named_as_a_run_names_it = match &record.sandbox {
        None => [RUN_FOLDER_PREFIX, GUEST_RUN_FOLDER_PREFIX]
            .iter()
            .any(|prefix| record.folder.starts_with(prefix)),
        // A kept run names its record after its run id, and its folder
        // ends with that id.
        Some(_) => record_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|run_id| record.folder.ends_with(run_id) && !record.folder.contains('/')),
    };
    named_as_a_run_names_it
        && !alive(record.pid)
        && !record
            .sandbox
            .as_ref()
            .is_some_and(|sandbox| sandbox.exists())
}

/// Where a run works and writes down its folder.
struct Place {
    folder: String,
    record: PathBuf,
    sandbox: Option<PathBuf>,
    device_id: String,
}

/// What Google Drive says about one object.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObjectState {
    /// In the trash, by a request of its own or with a folder above it.
    pub trashed: bool,
    /// The folders that hold it, by id.
    pub parents: Vec<String>,
    /// When Drive made it, as the API writes the time (RFC 3339).
    pub created_time: String,
}

/// The Drive side of one run.
pub struct DriveRun {
    /// `VaporE2E-<run id>`.
    folder: String,
    client: oauth::ClientCredentials,
    /// The tokens of every provider of the harness. In memory only: a
    /// refresh lands here and nowhere else.
    store: Arc<InMemorySecretStore>,
    /// The device id of the cloud side, new for each run.
    device_id: String,
    /// The requests that the harness itself sent to Google.
    requests: Arc<AtomicU64>,
    /// Of those, the requests to Drive by kind and answer.
    counts: Arc<RequestCounter>,
    /// The calls of its own that the harness gave up while Google was
    /// busy, and those of them that may have landed.
    gave_up_busy: AtomicU64,
    gave_up_maybe_landed: AtomicU64,
    pub guard: Arc<SecretGuard>,
    /// The id that Google Drive gave the run folder when this run made it,
    /// until the run ended in the account.
    folder_id: Mutex<Option<String>>,
    record: PathBuf,
}

/// One live object of a folder, as the Drive API lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DriveChild {
    pub id: String,
    pub name: String,
    pub folder: bool,
    /// None for a document of Google, which has no bytes of its own.
    pub md5: Option<String>,
    pub size: u64,
}

/// Waits until a look by the name finds the folder `folder_id` at `path`, as a
/// device looks for it: right after it was made it can be missing there.
/// Another folder with the name is the one of another run, and an error.
fn wait_until_found(
    provider: &GoogleDriveProvider,
    path: &str,
    folder_id: &str,
) -> Result<(), Failure> {
    for _ in 0..NEW_FOLDER_LOOKS {
        match provider.root_identity(path) {
            Ok(Some(id)) if id == folder_id => return Ok(()),
            Ok(Some(_)) => {
                return Err(Failure::new(format!(
                    "another folder in the test account has the name of this run: {path}"
                )));
            }
            Ok(None) => {}
            Err(error) if error.kind == ProviderErrorKind::NotFound => {}
            Err(error) => return Err(sign_in_refused(&error)),
        }
        std::thread::sleep(BUSY_PAUSE);
    }
    Err(Failure::new(format!(
        "Google Drive does not find the folder that this run made: {path}"
    )))
}

/// The change that moves an object to the trash.
fn in_the_trash() -> serde_json::Value {
    serde_json::json!({ "trashed": true })
}

/// How often a run looks for the folder that it made, [`BUSY_PAUSE`] apart.
const NEW_FOLDER_LOOKS: usize = 10;

/// How many folders one question about their content names. The length of
/// a question has a limit, and an id has 33 characters.
const FOLDERS_IN_ONE_QUESTION: usize = 20;

/// The part of a query that finds what is in a folder.
fn is_in(folder_id: &str) -> String {
    let id = folder_id.replace('\\', "\\\\").replace('\'', "\\'");
    format!("'{id}' in parents")
}

/// The objects of one page of a `files.list` answer.
fn drive_children(page: &serde_json::Value) -> Result<Vec<DriveChild>, Failure> {
    let files = page["files"]
        .as_array()
        .ok_or_else(|| Failure::new("a listing of Google Drive has no files"))?;
    files
        .iter()
        .map(|file| {
            let text = |key: &str| file[key].as_str().map(str::to_string);
            Ok(DriveChild {
                id: text("id")
                    .ok_or_else(|| Failure::new("Google Drive listed an object with no id"))?,
                name: text("name").unwrap_or_default(),
                folder: file["mimeType"] == FOLDER_MIME_TYPE,
                md5: text("md5Checksum").filter(|md5| !md5.is_empty()),
                size: text("size").and_then(|size| size.parse().ok()).unwrap_or(0),
            })
        })
        .collect()
}

/// Whether a Google Drive answer says that Google is busy: a request to
/// send again later.
fn drive_is_busy(status: u16, body: &[u8]) -> bool {
    status == 429
        || status >= 500
        || status == 403 && String::from_utf8_lossy(body).contains("ateLimitExceeded")
}

impl fmt::Debug for DriveRun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DriveRun")
            .field("folder", &self.folder)
            .finish_non_exhaustive()
    }
}

/// Why a Google Drive run must not start in this environment, when it
/// must not. `ci` is the `CI` variable, which GitHub Actions sets for
/// every job. `own_directory` is the runtime directory of the harness
/// process: the provider crate writes its log lines under it, so it has
/// to be a directory of the harness under `.vapor/e2e/`, never the one
/// of a real install.
fn why_a_drive_run_cannot_start(
    ci: Option<&str>,
    own_directory: &Path,
    e2e_root: &Path,
) -> Option<String> {
    if ci.is_some_and(|value| !value.trim().is_empty()) {
        return Some(
            "Google Drive mode never runs in CI: it needs the dedicated test account, and CI \
             has no sign-in for it"
                .to_string(),
        );
    }
    if !own_directory.starts_with(e2e_root) {
        return Some(format!(
            "Google Drive mode runs through ./scripts/e2e.sh, which gives the harness a runtime \
             directory under {}; this process has {}",
            e2e_root.display(),
            own_directory.display()
        ));
    }
    None
}

fn sign_in_refused(error: &ProviderError) -> Failure {
    if error.kind == ProviderErrorKind::Authentication {
        Failure::new(format!(
            "Google refused the sign-in of the test account ({}). The sign-in of a client in \
             testing ends after 7 days. Renew it with ./scripts/e2e.sh --drive-sign-in: a \
             browser opens the Google page, and the new sign-in goes into .env as \
             {SIGN_IN_VARIABLE}",
            error.message
        ))
    } else {
        Failure::new(format!("Google Drive did not answer as expected: {error}"))
    }
}

/// A request as a message may name it: with no id of a file, and with no query.
fn request_for_a_message(method: &str, path_and_query: &str) -> String {
    let path = path_and_query.split('?').next().unwrap_or_default();
    let mut after_files = false;
    let segments = path.split('/').map(|segment| {
        let is_an_id = std::mem::replace(&mut after_files, segment == "files");
        if is_an_id { "{id}" } else { segment }
    });
    format!("{method} {}", segments.collect::<Vec<_>>().join("/"))
}

/// What a request of the harness itself carries.
struct Body {
    kind: Option<&'static str>,
    bytes: Arc<Vec<u8>>,
}

impl Body {
    fn json(value: Option<serde_json::Value>) -> Result<Self, Failure> {
        Ok(Self {
            kind: value.as_ref().map(|_| "application/json"),
            bytes: Arc::new(match value {
                Some(value) => serde_json::to_vec(&value)?,
                None => Vec::new(),
            }),
        })
    }
}

impl DriveRun {
    /// Checks that a Drive run can start here, then makes the run
    /// folder. `run_root` is the directory of the run under
    /// `.vapor/e2e/`, and `run_id` names the folder.
    pub fn start(repo_root: &Path, run_root: &Path, run_id: &str) -> Result<Arc<Self>, Failure> {
        Self::start_with(repo_root, run_root, run_id, None)
    }

    /// [`Self::start`] for a run whose folder may outlive it: a soak
    /// that freezes keeps its folder in the account for as long as its
    /// sandbox is there. The folder is `/<prefix><run id>`. Its record
    /// goes under `.vapor/drive-runs/`, which `./scripts/clean.sh`
    /// keeps, and the first Google Drive run after the sandbox is gone
    /// moves the folder to the trash.
    pub fn start_kept(
        repo_root: &Path,
        sandbox: &Path,
        run_id: &str,
        prefix: &str,
    ) -> Result<Arc<Self>, Failure> {
        crate::ensure!(
            !prefix.is_empty()
                && prefix
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "a folder prefix has letters, digits, `-`, and `_` only: {prefix:?}"
        );
        Self::open(
            repo_root,
            Place {
                folder: format!("{prefix}{run_id}"),
                record: kept_records(repo_root).join(format!("{run_id}.json")),
                sandbox: Some(sandbox.to_path_buf()),
                device_id: format!("soak-{run_id}"),
            },
            None,
        )
    }

    /// [`Self::start`] for a run of Tier VM. Its evidence is not under
    /// `.vapor/e2e/`, so the record of its folder goes under
    /// `.vapor/drive-runs/`, and the first Google Drive run after a run
    /// that was killed moves the folder to the trash.
    pub fn start_for_a_guest(repo_root: &Path, run_id: &str) -> Result<Arc<Self>, Failure> {
        Self::open(
            repo_root,
            Place {
                folder: format!("{GUEST_RUN_FOLDER_PREFIX}{run_id}"),
                record: kept_records(repo_root).join(format!("vm-{run_id}.json")),
                sandbox: None,
                device_id: format!("vm-{run_id}"),
            },
            None,
        )
    }

    /// [`Self::start`] with a sign-in in hand, when the caller has one
    /// that is newer than what the environment holds.
    fn start_with(
        repo_root: &Path,
        run_root: &Path,
        run_id: &str,
        sign_in: Option<SignIn>,
    ) -> Result<Arc<Self>, Failure> {
        Self::open(
            repo_root,
            Place {
                folder: format!("{RUN_FOLDER_PREFIX}{run_id}"),
                record: run_root.join(RECORD_FILE),
                sandbox: None,
                device_id: format!("e2e-{run_id}"),
            },
            sign_in,
        )
    }

    fn open(repo_root: &Path, place: Place, sign_in: Option<SignIn>) -> Result<Arc<Self>, Failure> {
        let e2e_root = crate::runner::e2e_root(repo_root);
        if let Some(reason) = why_a_drive_run_cannot_start(
            std::env::var("CI").ok().as_deref(),
            &vapor_shared::runtime_paths::vapor_directory(),
            &vapor_shared::paths::canonicalize_ahead(&e2e_root),
        ) {
            return Err(Failure::new(reason));
        }
        let client = oauth::client_credentials().ok_or_else(|| {
            Failure::new(format!(
                "Google Drive mode needs the OAuth client of the build: set {} and {} in the \
                 .env of this checkout (or export them)",
                vapor_shared::constants::env::VAPOR_GDRIVE_CLIENT_ID,
                vapor_shared::constants::env::VAPOR_GDRIVE_CLIENT_SECRET
            ))
        })?;
        let sign_in = match sign_in {
            Some(sign_in) => sign_in,
            None => load_sign_in(repo_root)?,
        };
        if let Some(notice) = sign_in_notice(
            setting(repo_root, SIGNED_IN_VARIABLE).as_deref(),
            today_in_days(),
        ) {
            println!("[e2e] note: {notice}");
        }
        let guard = Arc::new(SecretGuard::new());
        sign_in.watch(&guard);
        if let Some(secret) = &client.client_secret {
            guard.watch("the secret of the OAuth client", secret);
        }
        let run = Self {
            folder: place.folder,
            client,
            store: Arc::new(InMemorySecretStore::new()),
            device_id: place.device_id,
            requests: Arc::default(),
            counts: Arc::default(),
            gave_up_busy: AtomicU64::new(0),
            gave_up_maybe_landed: AtomicU64::new(0),
            guard,
            folder_id: Mutex::new(None),
            record: place.record,
        };
        run.store
            .set(&run.config().token_secret_name(), &sign_in.document())
            .map_err(|error| Failure::new(format!("cannot hold the sign-in in memory: {error}")))?;

        run.remove_what_stopped_runs_left(repo_root);

        let provider = run.provider();
        let path = format!("/{}", run.folder);
        match provider.root_identity(&path) {
            Err(error) if error.kind == ProviderErrorKind::NotFound => {}
            Err(error) => return Err(sign_in_refused(&error)),
            Ok(_) => {
                return Err(Failure::new(format!(
                    "the test account already has a folder named {}; a run makes its own",
                    run.folder
                )));
            }
        }
        // The run makes the folder itself and keeps the id of that answer. A
        // look by the name can find the folder of another run.
        let folder_id = run
            .create_folder(&serde_json::json!({
                "name": run.folder,
                "mimeType": FOLDER_MIME_TYPE,
                "parents": ["root"],
            }))
            .map_err(|error| {
                Failure::new(format!(
                    "{error}. {path} can be in the test account all the same"
                ))
            })?;
        // From here a step that fails drops the run, and the drop moves the
        // folder to the trash.
        *run.folder_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(folder_id.clone());
        if let Some(parent) = run.record.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(
            &run.record,
            serde_json::to_string(&RunRecord {
                pid: std::process::id(),
                folder: run.folder.clone(),
                folder_id: folder_id.clone(),
                sandbox: place.sandbox,
            })?,
        )?;
        wait_until_found(&provider, &path, &folder_id)?;
        println!("[e2e] Google Drive folder of this run: /{}", run.folder);
        Ok(Arc::new(run))
    }

    fn config(&self) -> GdriveConfig {
        GdriveConfig {
            client_id: self.client.client_id.clone(),
            client_secret: self.client.client_secret.clone(),
            profile_id: HARNESS_PROFILE.to_string(),
        }
    }

    /// A provider of the harness. Every one shares the tokens in
    /// memory, so the run asks Google for an access token one time.
    fn provider(&self) -> GoogleDriveProvider {
        GoogleDriveProvider::new(
            self.config(),
            self.store.clone(),
            Arc::new(CountedTransport {
                inner: NativeHttpTransport::default(),
                requests: self.requests.clone(),
                counts: self.counts.clone(),
            }),
        )
    }

    pub fn folder(&self) -> &str {
        &self.folder
    }

    /// The OAuth client of the run, for a guest whose build has none.
    pub fn client(&self) -> &oauth::ClientCredentials {
        &self.client
    }

    /// The address of the test account, as Google gives it. It is
    /// private: the leak search looks for it from now on, so a caller
    /// compares it and never writes it down.
    pub fn account_address(&self) -> Result<String, Failure> {
        let address = self
            .provider()
            .account_email()
            .map_err(|error| sign_in_refused(&error))?
            .ok_or_else(|| Failure::new("Google gives no address for the test account"))?;
        self.guard.watch(ADDRESS, &address);
        Ok(address)
    }

    /// The cloud folder of one scenario, as the `cloudRoot` of its
    /// profile: a folder of its own in the run folder.
    pub fn scenario_root(&self, name: &str) -> String {
        format!("/{}/{name}", self.folder)
    }

    /// The other device for the cloud folder `cloud_root`. Makes the
    /// folder, so the daemon of the scenario finds it and two of them
    /// never make it twice.
    pub fn cloud_side(&self, cloud_root: &str, scratch: &Path) -> Result<CloudSide, Failure> {
        let provider = self.provider();
        provider.ensure_cloud_root(cloud_root).map_err(|error| {
            Failure::new(format!(
                "cannot make the cloud folder {cloud_root}: {error}"
            ))
        })?;
        Ok(CloudSide::new(Box::new(provider), &self.device_id, scratch))
    }

    /// The sign-in as the harness holds it now: after the first call
    /// to Google its access token is a fresh one, so a daemon that
    /// gets this document needs no refresh of its own.
    pub fn sign_in(&self) -> Result<SignIn, Failure> {
        let document = self
            .store
            .get(&self.config().token_secret_name())
            .map_err(|error| Failure::new(format!("the sign-in left the memory: {error}")))?;
        let sign_in = SignIn::parse(&document)?;
        sign_in.watch(&self.guard);
        Ok(sign_in)
    }

    /// Adds the tokens of `document`, a sign-in that a sandbox holds, to
    /// what the leak search looks for.
    pub fn watch_sign_in(&self, document: &str) -> Result<(), Failure> {
        SignIn::parse(document)?.watch(&self.guard);
        Ok(())
    }

    /// One request of the harness itself to the Drive API, for what no
    /// call of a provider does: a folder that goes to the trash with
    /// what it holds, and an entry that another client puts into a
    /// folder that is in the trash. `path_and_query` comes after
    /// `/drive/v3`. The request carries the access token of the run,
    /// so a failure names the status and the path, and never the
    /// request.
    fn ask_drive(
        &self,
        method: &'static str,
        path_and_query: &str,
        body: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, Failure> {
        let what = request_for_a_message(method, path_and_query);
        let (status, body) = self.send_to_drive(method, path_and_query, &Body::json(body)?)?;
        if !(200..300).contains(&status) {
            return Err(Failure::new(format!(
                "Google Drive answered {status} ({what})"
            )));
        }
        serde_json::from_slice(&body)
            .map_err(|_| Failure::new(format!("Google Drive answered no JSON ({what})")))
    }

    /// [`Self::send_to_drive`] for a request that may go twice, sent
    /// again while Google is busy, as a device does. The status and the
    /// body of the last answer.
    fn send_to_drive_patiently(
        &self,
        method: &'static str,
        path_and_query: &str,
        body: Option<serde_json::Value>,
    ) -> Result<(u16, Vec<u8>), Failure> {
        self.send_patiently(method, path_and_query, &Body::json(body)?)
    }

    fn send_patiently(
        &self,
        method: &'static str,
        path_and_query: &str,
        body: &Body,
    ) -> Result<(u16, Vec<u8>), Failure> {
        let mut tries = 0;
        loop {
            tries += 1;
            match self.send_to_drive(method, path_and_query, body) {
                Ok((status, answer)) if !drive_is_busy(status, &answer) => {
                    return Ok((status, answer));
                }
                Ok(_) | Err(_) if tries < BUSY_TRIES => std::thread::sleep(BUSY_PAUSE),
                other => {
                    self.gave_up_busy.fetch_add(1, Ordering::Relaxed);
                    return other;
                }
            }
        }
    }

    /// The access token for a request of the harness itself. A token
    /// near its end, or one that Google refused (`refused`), is
    /// replaced by a refresh, as a provider does, and the new one goes
    /// into the memory that every provider of the run reads.
    fn access_token(&self, refused: bool) -> Result<String, Failure> {
        let sign_in = self.sign_in()?;
        let now = epoch_millis();
        if !refused && sign_in.expires_at_ms > now + OWN_REFRESH_MARGIN_MS {
            return Ok(sign_in.access_token);
        }
        let transport = CountedTransport {
            inner: NativeHttpTransport::default(),
            requests: self.requests.clone(),
            counts: self.counts.clone(),
        };
        let tokens = oauth::refresh_tokens(
            &transport,
            &self.client.client_id,
            self.client.client_secret.as_deref(),
            &sign_in.refresh_token,
            now,
        )
        .map_err(|error| sign_in_refused(&error))?;
        let refresh_token = tokens
            .refresh_token
            .unwrap_or_else(|| sign_in.refresh_token.clone());
        self.store
            .set(
                &self.config().token_secret_name(),
                &SignIn::render(&tokens.access_token, &refresh_token, tokens.expires_at_ms),
            )
            .map_err(|error| Failure::new(format!("cannot hold the sign-in in memory: {error}")))?;
        Ok(self.sign_in()?.access_token)
    }

    /// One request to the Drive API: the status and the body of the
    /// answer. A failure names the method and the path, and never the
    /// request, which carries the access token.
    fn send_to_drive(
        &self,
        method: &'static str,
        path_and_query: &str,
        body: &Body,
    ) -> Result<(u16, Vec<u8>), Failure> {
        let what = request_for_a_message(method, path_and_query);
        let transport = CountedTransport {
            inner: NativeHttpTransport::default(),
            requests: self.requests.clone(),
            counts: self.counts.clone(),
        };
        let mut refused = false;
        loop {
            let mut headers = vec![(
                "Authorization".to_string(),
                format!("Bearer {}", self.access_token(refused)?),
            )];
            if let Some(kind) = body.kind {
                headers.push(("Content-Type".to_string(), kind.to_string()));
            }
            let response = transport
                .execute(HttpRequest {
                    method,
                    url: match path_and_query.strip_prefix(UPLOAD) {
                        Some(path_and_query) => format!("{DRIVE_UPLOAD_API}{path_and_query}"),
                        None => format!("{DRIVE_API}{path_and_query}"),
                    },
                    headers,
                    body: body.bytes.clone(),
                })
                .map_err(|error| {
                    Failure::new(format!(
                        "Google Drive did not answer ({what}): {}",
                        error.message
                    ))
                })?;
            // A token that Google refused gets one refresh, as a
            // provider gives it.
            if response.status == 401 && !refused {
                refused = true;
                continue;
            }
            return Ok((response.status, response.body));
        }
    }

    /// Every live object that the folder `folder_id` holds, as the API
    /// lists it: with no rule of the provider, so two objects with one
    /// name both show, and so does a document of Google that no device
    /// can hold.
    pub fn children(&self, folder_id: &str) -> Result<Vec<DriveChild>, Failure> {
        let mut children = Vec::new();
        self.each_page(
            &format!("{} and trashed = false", is_in(folder_id)),
            "id,name,mimeType,md5Checksum,size",
            |page| {
                children.extend(drive_children(page)?);
                Ok(())
            },
        )?;
        Ok(children)
    }

    /// Gives every page of a listing to `take`: the objects that `query`
    /// finds, with these `fields` of each.
    fn each_page(
        &self,
        query: &str,
        fields: &str,
        mut take: impl FnMut(&serde_json::Value) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let query = oauth::url_encode(query);
        let mut page_token: Option<String> = None;
        loop {
            let mut path =
                format!("/files?q={query}&fields=nextPageToken,files({fields})&pageSize=1000");
            if let Some(token) = &page_token {
                path.push_str(&format!("&pageToken={}", oauth::url_encode(token)));
            }
            let (status, body) = self.send_to_drive_patiently("GET", &path, None)?;
            crate::ensure!(
                (200..300).contains(&status),
                "Google Drive answered {status} to a listing of a folder"
            );
            let value: serde_json::Value = serde_json::from_slice(&body)
                .map_err(|_| Failure::new("Google Drive answered no JSON to a listing"))?;
            take(&value)?;
            match value["nextPageToken"].as_str() {
                Some(token) => page_token = Some(token.to_string()),
                None => return Ok(()),
            }
        }
    }

    /// How many objects are in the folder `folder_id` and in the folders
    /// under it. Those in the trash count too: they leave with the folder.
    fn objects_in(&self, folder_id: &str) -> Result<usize, Failure> {
        let mut folders = vec![folder_id.to_string()];
        let mut found = BTreeSet::new();
        while !folders.is_empty() {
            let mut under = Vec::new();
            for some in folders.chunks(FOLDERS_IN_ONE_QUESTION) {
                let any_of_them: Vec<String> = some.iter().map(|id| is_in(id)).collect();
                self.each_page(&any_of_them.join(" or "), "id,mimeType", |page| {
                    let objects = page["files"].as_array();
                    let objects = objects
                        .ok_or_else(|| Failure::new("a listing of Google Drive has no files"))?;
                    for object in objects {
                        let id = object["id"].as_str().unwrap_or_default().to_string();
                        // Two pages can name one object while Drive settles.
                        if found.insert(id.clone()) && object["mimeType"] == FOLDER_MIME_TYPE {
                            under.push(id);
                        }
                    }
                    Ok(())
                })?;
            }
            folders = under;
        }
        Ok(found.len())
    }

    /// Removes the run folder for good, and gives the number of objects
    /// that went with it. `id` is the one that this run got when it made the
    /// folder, and the folder must still have the name of the run. After a
    /// failure the folder can still be there.
    fn remove_for_good(&self, id: &str) -> Result<usize, Failure> {
        let objects = self.objects_in(id)?;
        crate::ensure!(
            self.name_of(id)?.as_ref() == Some(&self.folder),
            "no folder with the id of this run has its name now"
        );
        self.take_out("DELETE", id, None)?;
        Ok(objects)
    }

    /// The name of the folder `id`. `None` when the account does not have it any
    /// more, or has it in the trash.
    fn name_of(&self, id: &str) -> Result<Option<String>, Failure> {
        let look = format!("/files/{}?fields=name,trashed", oauth::url_encode(id));
        let (status, body) = self.send_to_drive_patiently("GET", &look, None)?;
        if status == 404 {
            return Ok(None);
        }
        crate::ensure!(
            status == 200,
            "Google Drive answered {status} to a look at the folder"
        );
        let folder: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|_| Failure::new("Google Drive answered no JSON to a look at the folder"))?;
        Ok(folder["name"]
            .as_str()
            .filter(|_| folder["trashed"] == false)
            .map(str::to_string))
    }

    /// Sends the removal of the run folder `id`. A folder that is not there is
    /// an end too: an earlier try can have removed it with its answer lost.
    fn take_out(
        &self,
        method: &'static str,
        id: &str,
        body: Option<serde_json::Value>,
    ) -> Result<(), Failure> {
        let path = format!("/files/{}", oauth::url_encode(id));
        let (status, _) = self.send_to_drive_patiently(method, &path, body)?;
        crate::ensure!(
            matches!(status, 200..=299 | 404),
            "Google Drive answered {status} to the removal"
        );
        Ok(())
    }

    /// Whether the object `id` is in the trash, and the folders that
    /// hold it; `None` when Google Drive has no object of that id, not
    /// even in its trash: it is gone for good.
    pub fn object_state(&self, id: &str) -> Result<Option<ObjectState>, Failure> {
        let (status, body) = self.send_to_drive_patiently(
            "GET",
            &format!(
                "/files/{}?fields=trashed,parents,createdTime",
                oauth::url_encode(id)
            ),
            None,
        )?;
        if status == 404 {
            return Ok(None);
        }
        crate::ensure!(
            (200..300).contains(&status),
            "Google Drive answered {status} to a look at an object"
        );
        let value: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|_| Failure::new("Google Drive answered no JSON to a look at an object"))?;
        Ok(Some(ObjectState {
            trashed: value["trashed"] == true,
            parents: value["parents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|parent| parent.as_str().map(str::to_string))
                .collect(),
            created_time: value["createdTime"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        }))
    }

    /// The MD5 of each version that Google Drive keeps of the file `id`, the
    /// oldest first.
    pub fn versions(&self, id: &str) -> Result<Vec<String>, Failure> {
        let mut versions = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let page = page_token.as_deref().map_or(String::new(), |token| {
                format!("&pageToken={}", oauth::url_encode(token))
            });
            let (status, body) = self.send_to_drive_patiently(
                "GET",
                &format!(
                    "/files/{}/revisions?pageSize=1000&fields=nextPageToken,revisions(md5Checksum){page}",
                    oauth::url_encode(id)
                ),
                None,
            )?;
            crate::ensure!(
                (200..300).contains(&status),
                "Google Drive answered {status} to a look at the versions of a file"
            );
            let value: serde_json::Value = serde_json::from_slice(&body).map_err(|_| {
                Failure::new("Google Drive answered no JSON to a look at the versions of a file")
            })?;
            let listed = value["revisions"].as_array().into_iter().flatten();
            versions.extend(
                listed.map(|version| version["md5Checksum"].as_str().unwrap_or_default().into()),
            );
            match value["nextPageToken"].as_str() {
                Some(token) => page_token = Some(token.to_string()),
                None => return Ok(versions),
            }
        }
    }

    /// Gives the file `id` new content, as the app of Google does it: the same
    /// object, where it is by now, and nothing says which device it was. `false`
    /// when the file is in the trash by now.
    pub fn save_over(&self, id: &str, bytes: &[u8]) -> Result<bool, Failure> {
        let (status, body) = self.send_patiently(
            "PATCH",
            &format!(
                "{UPLOAD}/files/{}?uploadType=media&fields=trashed",
                oauth::url_encode(id)
            ),
            &Body {
                kind: Some("application/octet-stream"),
                bytes: Arc::new(bytes.to_vec()),
            },
        )?;
        if status == 404 {
            return Ok(false);
        }
        crate::ensure!(
            (200..300).contains(&status),
            "Google Drive answered {status} to a save over a file"
        );
        let value: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|_| Failure::new("Google Drive answered no JSON to a save over a file"))?;
        Ok(value["trashed"] != true)
    }

    /// Takes the object `id` out of the trash, as a person does in the
    /// Drive page: the same object, back in its folder.
    pub fn untrash(&self, id: &str) -> Result<(), Failure> {
        self.set_trashed(id, false)
    }

    /// Moves the object `id` to the trash, as a person does in the Drive
    /// page.
    pub fn trash(&self, id: &str) -> Result<(), Failure> {
        self.set_trashed(id, true)
    }

    fn set_trashed(&self, id: &str, trashed: bool) -> Result<(), Failure> {
        self.change(id, "", &serde_json::json!({ "trashed": trashed }))
    }

    /// Gives the object `id` another name, as a person does in the Drive
    /// page: Drive also takes a name that is in use in that folder.
    pub fn give_name(&self, id: &str, name: &str) -> Result<(), Failure> {
        self.change(id, "", &serde_json::json!({ "name": name }))
    }

    /// Moves the object `id` from one folder to another, as a person does
    /// in the Drive page: also next to an object of the same name.
    pub fn move_between(&self, id: &str, from: &str, to: &str) -> Result<(), Failure> {
        let folders = format!(
            "&removeParents={}&addParents={}",
            oauth::url_encode(from),
            oauth::url_encode(to)
        );
        self.change(id, &folders, &serde_json::json!({}))
    }

    fn change(&self, id: &str, query: &str, what: &serde_json::Value) -> Result<(), Failure> {
        let (status, _) = self.send_to_drive_patiently(
            "PATCH",
            &format!("/files/{}?fields=id{query}", oauth::url_encode(id)),
            Some(what.clone()),
        )?;
        crate::ensure!(
            (200..300).contains(&status),
            "Google Drive answered {status} to a change of an object to {what}"
        );
        Ok(())
    }

    /// Makes a file in the folder `folder_id`, as the Drive page does: also
    /// next to an object of the same name. The create is not sent again, as
    /// for a document. The id of the new file.
    pub fn make_file(&self, folder_id: &str, name: &str, bytes: &[u8]) -> Result<String, Failure> {
        self.make_a_file(
            serde_json::json!({ "name": name, "parents": [folder_id] }),
            bytes,
        )
    }

    /// The same for a file that Drive made at `created_time` (RFC 3339). Of
    /// two files with one name, the older one has it.
    pub fn make_file_from(
        &self,
        created_time: &str,
        folder_id: &str,
        name: &str,
        bytes: &[u8],
    ) -> Result<String, Failure> {
        let what = serde_json::json!({
            "name": name,
            "parents": [folder_id],
            "createdTime": created_time,
        });
        self.make_a_file(what, bytes)
    }

    fn make_a_file(&self, what: serde_json::Value, bytes: &[u8]) -> Result<String, Failure> {
        let made = self.ask_drive("POST", "/files?fields=id", Some(what))?;
        let id = made["id"]
            .as_str()
            .ok_or_else(|| Failure::new("Google Drive made a file with no id"))?;
        self.save_over(id, bytes)?;
        Ok(id.to_string())
    }

    /// Makes a copy of the file `id` next to it, named `name`. With a
    /// `created_time` (RFC 3339) it is a file from that time with the same
    /// content. One request; it is not sent again, since a create that went
    /// twice makes two files. The id of the copy.
    pub fn copy(
        &self,
        id: &str,
        name: &str,
        created_time: Option<&str>,
    ) -> Result<String, Failure> {
        let mut copy = serde_json::json!({ "name": name });
        if let Some(created_time) = created_time {
            copy["createdTime"] = created_time.into();
        }
        let made = self.ask_drive(
            "POST",
            &format!("/files/{}/copy?fields=id", oauth::url_encode(id)),
            Some(copy),
        )?;
        made["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Failure::new("Google Drive made a copy with no id"))
    }

    /// Makes an empty Google Docs file named `name` in the folder
    /// `folder_id`, as the Drive page does: a file that no device can
    /// hold and no listing of a provider shows. One request with no
    /// content; it is not sent again, since a create that went twice
    /// makes two files. The id of the new file.
    pub fn make_google_doc(&self, folder_id: &str, name: &str) -> Result<String, Failure> {
        let made = self.ask_drive(
            "POST",
            "/files?fields=id",
            Some(serde_json::json!({
                "name": name,
                "mimeType": "application/vnd.google-apps.document",
                "parents": [folder_id],
            })),
        )?;
        made["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Failure::new("Google Drive made a document with no id"))
    }

    /// Makes an empty folder named `name` in the folder `folder_id`, as
    /// Vapor on another device made it at `created_time` (RFC 3339):
    /// with the mark that Vapor puts on each folder that it makes, and
    /// with that time, which Drive takes as the time of the create. One
    /// request; it is not sent again, since a create that went twice
    /// makes two folders. The id of the new folder.
    pub fn make_folder_of_another_device(
        &self,
        folder_id: &str,
        name: &str,
        created_time: &str,
    ) -> Result<String, Failure> {
        self.create_folder(&serde_json::json!({
            "name": name,
            "mimeType": FOLDER_MIME_TYPE,
            "parents": [folder_id],
            "createdTime": created_time,
            "appProperties": { MADE_BY_VAPOR: "another-device" },
        }))
    }

    /// One request that makes a folder. It is not sent again, since a create
    /// that went twice makes two folders. The id of the new folder.
    fn create_folder(&self, what: &serde_json::Value) -> Result<String, Failure> {
        let made = self.ask_drive("POST", "/files?fields=id", Some(what.clone()))?;
        made["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Failure::new("Google Drive made a folder with no id"))
    }

    /// The id of the folder at `path` (a path from the top of the
    /// account), or `None` when no folder is there.
    pub fn folder_id(&self, path: &str) -> Result<Option<String>, Failure> {
        match self.provider().root_identity(path) {
            Ok(id) => Ok(id),
            Err(error) if error.kind == ProviderErrorKind::NotFound => Ok(None),
            Err(error) => Err(Failure::new(format!("cannot look at {path}: {error}"))),
        }
    }

    /// Makes the folder at `path` (a path from the top of the account)
    /// and every folder above it that is missing.
    /// Tries again while Google is busy, as a device does; a try again
    /// finds a folder that an earlier try made.
    pub fn make_folder(&self, path: &str) -> Result<(), Failure> {
        let mut tries = 0;
        let mut answer_lost = false;
        loop {
            tries += 1;
            let error = match self.provider().ensure_cloud_root(path) {
                Ok(()) => return Ok(()),
                Err(error) => error,
            };
            let busy = matches!(
                error.kind,
                ProviderErrorKind::Transient | ProviderErrorKind::RateLimited { .. }
            );
            answer_lost |= error.kind == ProviderErrorKind::Transient;
            if busy && tries < BUSY_TRIES {
                std::thread::sleep(BUSY_PAUSE);
                continue;
            }
            if busy {
                self.gave_up_busy.fetch_add(1, Ordering::Relaxed);
            }
            if answer_lost {
                self.gave_up_maybe_landed.fetch_add(1, Ordering::Relaxed);
            }
            return Err(Failure::new(format!(
                "cannot make the folder {path}: {error}"
            )));
        }
    }

    /// The calls of the harness itself that it gave up while Google was
    /// busy: [`Self::make_folder`], and the requests that it sends with
    /// no provider.
    pub fn give_ups(&self) -> GiveUps {
        GiveUps {
            busy: self.gave_up_busy.load(Ordering::Relaxed),
            maybe_landed: self.gave_up_maybe_landed.load(Ordering::Relaxed),
        }
    }

    /// The requests that the harness itself sent to Google so far.
    pub fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }

    /// Of those, the requests to Drive so far, by kind and answer.
    pub fn request_counts(&self) -> Vec<RequestCount> {
        self.counts.counts()
    }

    /// Leaves the run folder in the account, with its record, for a
    /// person to look at: the first Google Drive run after its sandbox
    /// is gone moves it to the trash. Only for a run started with
    /// [`Self::start_kept`].
    pub fn keep(&self) {
        let kept = self
            .folder_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if kept.is_some() {
            println!(
                "[e2e] kept /{} in the test account; the first Google Drive run after its \
                 sandbox is gone moves it to the trash",
                self.folder
            );
        }
    }

    /// Ends the run in the account. The folder of a green run leaves it for
    /// good: what is in the trash of Google Drive counts as storage for 30
    /// days, and the runs of a month fill the account. The folder of any
    /// other run goes to the trash, and so does one that could not be
    /// removed. Safe to call twice. Each request names the folder by the id
    /// that it got when this run made it.
    pub fn finish(&self, green: bool) -> Result<(), Failure> {
        // The access token of the last refresh joins the search before
        // the last scan of the run.
        let _ = self.sign_in();
        let Some(folder_id) = self
            .folder_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        else {
            return Ok(());
        };
        let removed = if green {
            self.remove_for_good(&folder_id)
                .map_err(|error| {
                    println!(
                        "[e2e] /{} could not be removed for good, so it goes to the trash: {error}",
                        self.folder
                    );
                })
                .ok()
        } else {
            None
        };
        if removed.is_none() {
            self.take_out("PATCH", &folder_id, Some(in_the_trash()))
                .map_err(|error| {
                    Failure::new(format!(
                        "could not move /{} to the trash of the test account: {error}. Its \
                     record stays in {}, and the next Google Drive run removes the folder",
                        self.folder,
                        self.record.display()
                    ))
                })?;
        }
        let _ = fs::remove_file(&self.record);
        let ended = match removed {
            Some(objects) => format!(
                "removed /{} from the test account for good, with {objects} objects in it",
                self.folder
            ),
            None => format!("moved /{} to the trash of the test account", self.folder),
        };
        println!(
            "[e2e] {ended}; the harness sent {} requests to Google (the daemons under test sent \
             their own)",
            self.requests.load(Ordering::Relaxed)
        );
        Ok(())
    }

    /// Moves to the trash the folder of every run of this checkout
    /// that ended with no cleanup (a kill, a crash of the host), and of
    /// every kept run whose sandbox is gone. Only a folder that such a
    /// run wrote down, and only when the folder of that name still has
    /// the id it wrote down.
    fn remove_what_stopped_runs_left(&self, repo_root: &Path) {
        let e2e_root = crate::runner::e2e_root(repo_root);
        let ended_runs = fs::read_dir(&e2e_root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path().join(RECORD_FILE));
        let kept_runs = fs::read_dir(kept_records(repo_root))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path());
        for record_path in ended_runs.chain(kept_runs) {
            if record_path == self.record || !record_path.is_file() {
                continue;
            }
            let Some(record) = fs::read_to_string(&record_path)
                .ok()
                .and_then(|text| serde_json::from_str::<RunRecord>(&text).ok())
            else {
                continue;
            };
            if !run_has_ended(&record_path, &record, harness_is_alive) {
                continue;
            }
            let outcome = match self.name_of(&record.folder_id) {
                Ok(Some(name)) if name == record.folder => self
                    .take_out("PATCH", &record.folder_id, Some(in_the_trash()))
                    .map(|()| "moved to the trash of the test account"),
                Ok(Some(_)) => Ok("left alone: the folder has another name now"),
                Ok(None) => Ok("already gone"),
                Err(error) => Err(error),
            };
            match outcome {
                Ok(said) => {
                    println!(
                        "[e2e] /{} of a run that {}: {said}",
                        record.folder,
                        if record.sandbox.is_some() {
                            "kept it until its sandbox went"
                        } else {
                            "was stopped"
                        }
                    );
                    let _ = fs::remove_file(&record_path);
                }
                Err(error) => println!(
                    "[e2e] /{} of an earlier run is still there: {error}",
                    record.folder
                ),
            }
        }
    }
}

impl Drop for DriveRun {
    fn drop(&mut self) {
        // A panic on the way must not leave the folder in the account.
        if let Err(error) = self.finish(false) {
            println!("[e2e] {error}");
        }
    }
}

/// Checks that a Google Drive run can work on this machine with this
/// sign-in, without a daemon and without a sandbox: Google accepts the
/// sign-in, the harness makes a folder of its own, and the other device
/// makes, edits, renames, moves, and removes a file and a folder in it.
/// The folder leaves the account at the end ([`DriveRun::finish`]). Each
/// step prints how long it took.
pub fn check(repo_root: &Path) -> Result<(), Failure> {
    check_with(repo_root, None)
}

fn check_with(repo_root: &Path, sign_in: Option<SignIn>) -> Result<(), Failure> {
    let run_id = crate::runner::new_run_id("check");
    let run_root = crate::runner::e2e_root(repo_root).join(&run_id);
    crate::runner::stop_on_a_signal();
    let run = DriveRun::start_with(repo_root, &run_root, &run_id, sign_in)?;
    let exercised = exercise_the_cloud_side(&run, &run_root);
    let ended = run.finish(exercised.is_ok() && !crate::wait::stop_requested());
    let mut leaks = run.guard.scan_tree(&run_root);
    leaks.extend(
        run.guard
            .scan_tree(&vapor_shared::runtime_paths::vapor_directory()),
    );
    for leak in &leaks {
        let _ = fs::remove_file(&leak.path);
    }
    // A folder that is still in the account keeps its record, so the
    // next run removes it.
    if ended.is_ok() {
        crate::sandbox::remove_tree(&run_root)?;
    }
    if let (Err(_), Err(error)) = (&exercised, &ended) {
        println!("[e2e] {error}");
    }
    exercised?;
    ended?;
    if let Some(leak) = leaks.first() {
        return Err(Failure::new(format!(
            "{} held {}; the file was removed",
            leak.path.display(),
            leak.what
        )));
    }
    println!("[e2e] OK: Google Drive mode can run here");
    Ok(())
}

fn exercise_the_cloud_side(run: &DriveRun, run_root: &Path) -> Result<(), Failure> {
    let step = |what: &str, started: std::time::Instant| -> Result<(), Failure> {
        println!(
            "[e2e] drive: {what} ({:.1}s)",
            started.elapsed().as_secs_f64()
        );
        if crate::wait::stop_requested() {
            return Err(Failure::new("the check was stopped"));
        }
        Ok(())
    };
    let clock = std::time::Instant::now;

    let started = clock();
    let cloud = run.cloud_side(&run.scenario_root("check"), &run_root.join("other-device"))?;
    step("made the folder of the check", started)?;

    let started = clock();
    cloud.write("notes/a.txt", b"first version\n")?;
    step("made a file in a new folder", started)?;

    let started = clock();
    let read = cloud.read("notes/a.txt")?;
    crate::ensure!(
        read.as_deref() == Some(&b"first version\n"[..]),
        "the file that was just made reads back as something else"
    );
    step("read the file back", started)?;

    let started = clock();
    cloud.write("notes/a.txt", b"second version, longer\n")?;
    let file_id = cloud.id_of("notes/a.txt")?;
    step("gave the file new content", started)?;

    let started = clock();
    cloud.rename("notes/a.txt", "notes/b.txt")?;
    step("gave the file another name", started)?;

    let started = clock();
    cloud.rename("notes/b.txt", "archive/b.txt")?;
    step("moved the file into another folder", started)?;

    let started = clock();
    let folder_id = cloud.id_of("archive")?;
    cloud.rename("archive", "old")?;
    crate::ensure!(
        folder_id.is_some() && cloud.id_of("old")? == folder_id,
        "a folder that got another name is another object now"
    );
    crate::ensure!(
        file_id.is_some() && cloud.id_of("old/b.txt")? == file_id,
        "a file that got another name and place is another object now"
    );
    step("gave the folder another name; both ids stayed", started)?;

    let started = clock();
    let listing = cloud.listing()?;
    crate::ensure!(
        listing.files.keys().map(String::as_str).collect::<Vec<_>>() == ["old/b.txt"]
            && listing.files["old/b.txt"].size == 23
            && listing.unsyncable.is_empty(),
        "the folder of the check does not hold the one file it should: {:?}",
        listing.files.keys().collect::<Vec<_>>()
    );
    step("listed the folder", started)?;

    // The engine removes in the cloud only what it compared. Each case
    // below is a look, a change by another device, and then the
    // deletion with that look.
    let seen = |path: &str| -> Result<RemoteEntry, Failure> {
        cloud
            .entry(path)?
            .ok_or_else(|| Failure::new(format!("the cloud has nothing at {path}")))
    };
    // A list of Google Drive can show an object that came back from
    // the trash a moment late.
    let reads_as = |path: &str, expected: &[u8]| -> Result<bool, Failure> {
        for _ in 0..10 {
            if cloud.read(path)?.as_deref() == Some(expected) {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Ok(false)
    };

    let started = clock();
    cloud.write("old/c.txt", b"what the deletion compared\n")?;
    let compared = seen("old/c.txt")?;
    cloud.write("old/c.txt", b"what another device wrote after the look\n")?;
    crate::ensure!(
        !cloud.remove_what_was_seen("old/c.txt", &compared)?,
        "a deletion removed a file that is not the file it compared"
    );
    crate::ensure!(
        reads_as("old/c.txt", b"what another device wrote after the look\n")?,
        "the file that a deletion did not compare is not at its path"
    );
    step(
        "kept a file that changed after the look of its deletion",
        started,
    )?;

    let started = clock();
    cloud.write("empty/first.txt", b"leaves before the look\n")?;
    cloud.remove("empty/first.txt")?;
    let compared = seen("empty")?;
    cloud.write("empty/late.txt", b"came in after the look\n")?;
    crate::ensure!(
        !cloud.remove_what_was_seen("empty", &compared)?,
        "a deletion removed a folder that got a file after it was seen empty"
    );
    crate::ensure!(
        reads_as("empty/late.txt", b"came in after the look\n")?,
        "the file that came into the folder is not in it: it went with the folder"
    );
    step(
        "kept a folder that got a file after the look of its deletion",
        started,
    )?;

    let started = clock();
    let compared = seen("old/c.txt")?;
    crate::ensure!(
        cloud.remove_what_was_seen("old/c.txt", &compared)?,
        "a deletion kept the file that it compared"
    );
    // The folder holds nothing now but the two files that went to the
    // trash by a request of their own. Google Drive brings a folder
    // back from its trash with every file in it, so the deletion above
    // must not have taken the folder out and put it back.
    cloud.remove("empty/late.txt")?;
    crate::ensure!(
        cloud.entry("empty/first.txt")?.is_none(),
        "a file that was removed before is back in the folder: the deletion that kept the folder undid its removal"
    );
    let compared = seen("empty")?;
    crate::ensure!(
        cloud.remove_what_was_seen("empty", &compared)?,
        "a deletion kept the empty folder that it compared"
    );
    step(
        "removed the file and the empty folder that a deletion compared",
        started,
    )?;

    // What the provider builds on when it leaves a folder in the trash
    // of Google Drive: the deletion of a folder that was seen empty,
    // and the merge of two folders that two devices made under one
    // name. Both move out what came into the folder as it went, and
    // neither takes the folder back out, because Drive brings a folder
    // back with every entry in it. No call of a provider makes this
    // order of events, so the harness sends the requests.
    let started = clock();
    let id = |path: &str| -> Result<String, Failure> {
        cloud
            .id_of(path)?
            .ok_or_else(|| Failure::new(format!("the cloud has no id for {path}")))
    };
    cloud.write("goes/removed-before.txt", b"went by a request of its own\n")?;
    cloud.write("stays/there.txt", b"in the folder that stays\n")?;
    let removed_before = id("goes/removed-before.txt")?;
    cloud.remove("goes/removed-before.txt")?;
    let goes = id("goes")?;
    let stays = id("stays")?;
    run.ask_drive(
        "PATCH",
        &format!("/files/{goes}?fields=id"),
        Some(serde_json::json!({ "trashed": true })),
    )?;
    // Another client still names the folder by its id.
    let late = run.ask_drive(
        "POST",
        "/files?fields=id",
        Some(serde_json::json!({ "name": "late.txt", "parents": [goes] })),
    )?;
    let late = late["id"]
        .as_str()
        .ok_or_else(|| Failure::new("Google Drive gave the late file no id"))?
        .to_string();
    let held = run.ask_drive(
        "GET",
        &format!(
            "/files?q={}&fields=files(id,explicitlyTrashed)",
            oauth::url_encode(&format!("'{goes}' in parents"))
        ),
        None,
    )?;
    let went_by_its_own_request = |id: &str| {
        held["files"].as_array().and_then(|files| {
            files
                .iter()
                .find(|file| file["id"] == id)
                .map(|file| file["explicitlyTrashed"] == true)
        })
    };
    crate::ensure!(
        went_by_its_own_request(&late) == Some(false)
            && went_by_its_own_request(&removed_before) == Some(true),
        "a listing of a folder in the trash does not tell the file that came in from the file \
         that was removed before: {held}"
    );
    let trashed = |id: &str| -> Result<serde_json::Value, Failure> {
        run.ask_drive(
            "GET",
            &format!("/files/{id}?fields=trashed,explicitlyTrashed"),
            None,
        )
    };
    // Google Drive marks what is in a folder in the trash a moment
    // after the folder went. A file that it marked stays in the trash
    // when it moves out, unless the request that moves it takes it
    // out. The check waits for the mark, so that each run moves a file
    // that has it.
    let mut looks = 0;
    while trashed(&late)?["trashed"] != true {
        looks += 1;
        crate::ensure!(
            looks < 180,
            "Google Drive did not mark a file as in the trash {looks} seconds after it came \
             into a folder there"
        );
        std::thread::sleep(Duration::from_secs(1));
    }
    let moved = run.ask_drive(
        "PATCH",
        &format!("/files/{late}?fields=parents&addParents={stays}&removeParents={goes}"),
        Some(serde_json::json!({ "trashed": false })),
    )?;
    crate::ensure!(
        moved["parents"] == serde_json::json!([stays.as_str()]),
        "a file that moved out of a folder in the trash is not in its new folder: {moved}"
    );
    let now = trashed(&late)?;
    crate::ensure!(
        now["trashed"] == false && now["explicitlyTrashed"] == false,
        "a file that moved out of a folder in the trash is still in the trash: {now}"
    );
    crate::ensure!(
        cloud.entry("stays/late.txt")?.is_some(),
        "a file that moved out of a folder in the trash is not at its new path"
    );
    crate::ensure!(
        trashed(&goes)?["trashed"] == true && cloud.entry("goes")?.is_none(),
        "a folder in the trash came back when a file moved out of it"
    );
    crate::ensure!(
        trashed(&removed_before)?["explicitlyTrashed"] == true,
        "a file that was removed before came back when another file moved out of its folder"
    );
    cloud.remove("stays/late.txt")?;
    cloud.remove("stays/there.txt")?;
    cloud.remove("stays")?;
    step(
        "moved a late file out of a folder in the trash; the folder stayed there",
        started,
    )?;

    // A move of this device whose old folder another device puts in
    // the trash between the look that found the entry and the move.
    // The harness sends the request of the provider's move (the new
    // name, and out of the trash) with no look before it, at the worst
    // moment: Google Drive marked what the old folder holds already.
    let started = clock();
    cloud.write("leaves/moved.txt", b"moved by this device\n")?;
    cloud.write(
        "leaves/removed-before.txt",
        b"went by a request of its own\n",
    )?;
    cloud.write("leaves/sub/kept.txt", b"in the folder that moves\n")?;
    cloud.write("leaves/sub/removed.txt", b"went by a request of its own\n")?;
    cloud.write("home/there.txt", b"in the new folder\n")?;
    let removed_before = id("leaves/removed-before.txt")?;
    let removed_inside = id("leaves/sub/removed.txt")?;
    cloud.remove("leaves/removed-before.txt")?;
    cloud.remove("leaves/sub/removed.txt")?;
    let leaves = id("leaves")?;
    let home = id("home")?;
    let moved = id("leaves/moved.txt")?;
    let sub = id("leaves/sub")?;
    let kept = id("leaves/sub/kept.txt")?;
    run.ask_drive(
        "PATCH",
        &format!("/files/{leaves}?fields=id"),
        Some(serde_json::json!({ "trashed": true })),
    )?;
    for entry in [&moved, &sub, &kept] {
        let mut looks = 0;
        while trashed(entry)?["trashed"] != true {
            looks += 1;
            crate::ensure!(
                looks < 180,
                "Google Drive did not mark an entry as in the trash {looks} seconds after its \
                 folder went there"
            );
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    for (entry, name) in [(&moved, "moved.txt"), (&sub, "sub")] {
        run.ask_drive(
            "PATCH",
            &format!("/files/{entry}?fields=id&addParents={home}&removeParents={leaves}"),
            Some(serde_json::json!({ "name": name, "trashed": false })),
        )?;
    }
    // Drive takes what a moved folder holds out of the trash a moment
    // after the folder came out, and once in a while leaves the mark
    // there. No one removed that file: the look that the engine makes
    // before a removal brings it back. It comes at once, while the mark
    // is most likely still there, so the check runs the restore.
    let brought_back = cloud.bring_back_if_hidden("home/sub/kept.txt")?;
    // The request of the move answers for the moved entries.
    let mut looks = 0;
    loop {
        let mut late = None;
        for (entry, path) in [(&moved, "home/moved.txt"), (&sub, "home/sub")] {
            let now = trashed(entry)?;
            if now["trashed"] != false || cloud.entry(path)?.is_none() {
                late = Some(format!("{path}: {now}"));
                break;
            }
        }
        let Some(late) = late else { break };
        looks += 1;
        crate::ensure!(
            looks < 10,
            "an entry is not live {looks} seconds after a move out of a folder in the trash: \
             {late}"
        );
        std::thread::sleep(Duration::from_secs(1));
    }
    let mut looks = 0;
    loop {
        let now = trashed(&kept)?;
        if now["trashed"] == false && cloud.entry("home/sub/kept.txt")?.is_some() {
            break;
        }
        looks += 1;
        crate::ensure!(
            looks < 60,
            "the file in the moved folder is not live {looks} seconds after the look of a \
             removal: {now}"
        );
        std::thread::sleep(Duration::from_secs(1));
    }
    crate::ensure!(
        trashed(&leaves)?["trashed"] == true && cloud.entry("leaves")?.is_none(),
        "a folder in the trash came back when a move took entries out of it"
    );
    crate::ensure!(
        trashed(&removed_before)?["explicitlyTrashed"] == true,
        "a file that was removed before came back when other entries moved out of its folder"
    );
    // Drive brings this file back with its folder a moment later, or
    // leaves it in the trash: either keeps the rules of a deletion.
    let mut inside = serde_json::Value::Null;
    let mut came_back = false;
    for _ in 0..10 {
        inside = trashed(&removed_inside)?;
        if inside["trashed"] == false && cloud.entry("home/sub/removed.txt")?.is_some() {
            came_back = true;
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    crate::ensure!(
        came_back || inside["trashed"] == true,
        "a file that left the trash with its folder is not at its new path: {inside}"
    );
    if came_back {
        cloud.remove("home/sub/removed.txt")?;
    }
    cloud.remove("home/moved.txt")?;
    cloud.remove("home/sub/kept.txt")?;
    cloud.remove("home/sub")?;
    cloud.remove("home/there.txt")?;
    cloud.remove("home")?;
    step(
        &format!(
            "moved a file and a folder out of a folder that went to the trash; the folder \
             stayed there, the file in the moved folder {}, and a file that the moved folder \
             held in the trash {}",
            if brought_back {
                "still had the mark of the trash at the look of a removal, which brought it back"
            } else {
                "is live"
            },
            if came_back {
                "came back with it"
            } else {
                "stayed there"
            },
        ),
        started,
    )?;

    // Every move of the provider sends `trashed: false`, so a folder
    // that is not in the trash gets it too when it gets another name.
    // A folder that comes out of the trash brings back what it held
    // there, so a file that the user removed from this folder must
    // stay removed.
    let started = clock();
    cloud.write("named/there.txt", b"in a folder that gets another name\n")?;
    cloud.write("named/gone.txt", b"went by a request of its own\n")?;
    let gone = id("named/gone.txt")?;
    cloud.remove("named/gone.txt")?;
    let named = id("named")?;
    run.ask_drive(
        "PATCH",
        &format!("/files/{named}?fields=id"),
        Some(serde_json::json!({ "name": "renamed", "trashed": false })),
    )?;
    for _ in 0..10 {
        let now = trashed(&gone)?;
        crate::ensure!(
            now["explicitlyTrashed"] == true && cloud.entry("renamed/gone.txt")?.is_none(),
            "a file in the trash came back when its live folder got another name with the \
             request of a move: {now}"
        );
        std::thread::sleep(Duration::from_secs(1));
    }
    // The look that the engine makes before a removal asks Drive for an
    // entry of the name in the trash, and leaves one that a request put
    // there.
    crate::ensure!(
        !cloud.bring_back_if_hidden("renamed/gone.txt")?
            && trashed(&gone)?["explicitlyTrashed"] == true
            && cloud.entry("renamed/gone.txt")?.is_none(),
        "the look of a removal brought back a file that a request put in the trash"
    );
    crate::ensure!(
        cloud.entry("renamed/there.txt")?.is_some() && cloud.entry("named")?.is_none(),
        "a folder did not get its new name with the request of a move"
    );
    cloud.remove("renamed/there.txt")?;
    cloud.remove("renamed")?;
    step(
        "gave a live folder another name with the request of a move; a file that it held in \
         the trash stayed there, and the look of a removal left it there",
        started,
    )?;

    // Another device puts a folder in the trash between the last look of
    // a write of this device and the write. Google Drive takes the write
    // and answers with success. The harness sends the requests of the
    // provider with no look before them: a new file, new content for a
    // file, and a move into the folder.
    let started = clock();
    cloud.write("above/inside/edited.txt", b"synced\n")?;
    cloud.write("next/moves.txt", b"goes into the folder\n")?;
    cloud.write("next/alone.txt", b"goes to the trash by itself\n")?;
    let above = id("above")?;
    let inside = id("above/inside")?;
    let edited = id("above/inside/edited.txt")?;
    let next = id("next")?;
    let moves = id("next/moves.txt")?;
    let alone = id("next/alone.txt")?;
    // The one request with which the provider asks for all folders above a
    // write.
    let root = run.ask_drive("GET", &format!("/files/{above}?fields=parents"), None)?;
    let root = root["parents"][0].as_str().unwrap_or_default().to_string();
    let folders_there = || -> Result<usize, Failure> {
        let query = format!(
            "trashed = false and mimeType = 'application/vnd.google-apps.folder' and \
             (('{root}' in parents and name = 'above') or \
             ('{above}' in parents and name = 'inside'))"
        );
        let query = oauth::url_encode(&query);
        let shown = run.ask_drive(
            "GET",
            &format!("/files?q={query}&fields=files(id,name,parents)&pageSize=1000"),
            None,
        )?;
        Ok(shown["files"].as_array().map_or(0, Vec::len))
    };
    let shown_before = folders_there()?;
    run.ask_drive(
        "PATCH",
        &format!("/files/{above}?fields=id"),
        Some(serde_json::json!({ "trashed": true })),
    )?;
    let fields = "fields=id,trashed,explicitlyTrashed,parents";
    let shown_after = folders_there()?;
    let made = run.ask_drive(
        "POST",
        &format!("/files?{fields}"),
        Some(serde_json::json!({ "name": "new.txt", "parents": [inside] })),
    )?;
    let written = run.ask_drive(
        "PATCH",
        &format!("{UPLOAD}/files/{edited}?uploadType=media&{fields}"),
        Some(serde_json::json!({ "content": "of the edit" })),
    )?;
    let moved = run.ask_drive(
        "PATCH",
        &format!("/files/{moves}?{fields}&addParents={inside}&removeParents={next}"),
        Some(serde_json::json!({ "name": "moves.txt", "trashed": false })),
    )?;
    // A file that went by a request of its own says so in the answer.
    run.ask_drive(
        "PATCH",
        &format!("/files/{alone}?fields=id"),
        Some(serde_json::json!({ "trashed": true })),
    )?;
    let alone = run.ask_drive(
        "PATCH",
        &format!("{UPLOAD}/files/{alone}?uploadType=media&{fields}"),
        Some(serde_json::json!({ "content": "of the edit" })),
    )?;
    crate::ensure!(
        alone["trashed"] == true,
        "the answer of an edit of a file in the trash does not say so: {alone}"
    );
    let answers: Vec<String> = [("new file", &made), ("edit", &written), ("move", &moved)]
        .into_iter()
        .map(|(what, answer)| format!("{what}: trashed {}", answer["trashed"]))
        .collect();
    let made = made["id"].as_str().unwrap_or_default().to_string();
    crate::ensure!(
        !made.is_empty(),
        "Google Drive named no id for a new file in a folder in the trash"
    );
    for entry in [&made, &edited, &moves] {
        let mut looks = 0;
        while trashed(entry)?["trashed"] != true {
            looks += 1;
            crate::ensure!(
                looks < 180,
                "Google Drive did not mark an entry as in the trash {looks} seconds after it was \
                 written into a folder in the trash"
            );
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    crate::ensure!(
        (shown_before, shown_after) == (2, 1),
        "one list of all folders above a write showed {shown_before} of 2 before the top one \
         went to the trash, and {shown_after} right after it, where 1 is right"
    );
    cloud.remove("next")?;
    step(
        &format!(
            "wrote into a folder that just went to the trash; the answers said {}; the list of \
             the folders no longer showed the top one; the answer of an edit of a file that went \
             by itself said trashed true",
            answers.join(", ")
        ),
        started,
    )?;

    let started = clock();
    cloud.remove("old/b.txt")?;
    cloud.remove("old")?;
    cloud.remove("notes")?;
    crate::ensure!(
        cloud.listing()?.files.is_empty() && cloud.entry("old")?.is_none(),
        "what was removed is still in the folder of the check"
    );
    step("removed the file and the folders", started)
}

/// Renews the sign-in of the test account: one step for a person.
///
/// The consent screen of the OAuth client is in testing, so Google
/// ends a sign-in after 7 days. This runs the browser sign-in of the
/// build (`vapor auth login --browser`) in a sandbox whose secret store
/// is in the memory of this process, takes the new sign-in from that
/// memory, and writes it as the one `VAPOR_E2E_GDRIVE_TOKEN` line of the
/// `.env` of the checkout. Then it runs [`check`]. The person accepts
/// on the Google page and does nothing else. No keychain and no
/// `~/.vapor` are involved, and no part of the sign-in is printed.
pub fn sign_in(repo_root: &Path, skip_build: bool) -> Result<(), Failure> {
    use crate::daemon::DaemonKind;
    let e2e_root = crate::runner::e2e_root(repo_root);
    if let Some(reason) = why_a_drive_run_cannot_start(
        std::env::var("CI").ok().as_deref(),
        &vapor_shared::runtime_paths::vapor_directory(),
        &vapor_shared::paths::canonicalize_ahead(&e2e_root),
    ) {
        return Err(Failure::new(reason));
    }
    if oauth::client_credentials().is_none() {
        return Err(Failure::new(format!(
            "the sign-in needs the OAuth client of the build: set {} and {} in the .env of this \
             checkout (or export them)",
            vapor_shared::constants::env::VAPOR_GDRIVE_CLIENT_ID,
            vapor_shared::constants::env::VAPOR_GDRIVE_CLIENT_SECRET
        )));
    }
    if std::env::var_os(SIGN_IN_VARIABLE).is_some_and(|value| !value.is_empty()) {
        println!(
            "[e2e] {SIGN_IN_VARIABLE} is exported in this shell. A run takes an exported value \
             before the one of .env, so unset it after this command"
        );
    }
    if !skip_build {
        crate::runner::build_product(repo_root)?;
    }
    // A stop ends the browser step, and the sandbox and its store go.
    crate::runner::stop_on_a_signal();
    let paths = crate::runner::product_paths(repo_root, DaemonKind::CliRun)?;
    let root = e2e_root.join(crate::runner::new_run_id("sign-in"));
    let outcome = browser_sign_in(&paths.cli_bin, &root);
    crate::sandbox::remove_tree(&root)?;
    let sign_in = outcome?;
    let dotenv = repo_root.join(".env");
    write_dotenv_line(&dotenv, SIGN_IN_VARIABLE, &sign_in.document())?;
    let today = today_in_days();
    write_dotenv_line(&dotenv, SIGNED_IN_VARIABLE, &civil_from_days(today))?;
    println!(
        "[e2e] wrote the new sign-in to the .env of this checkout as {SIGN_IN_VARIABLE} (the \
         value is not shown). Google ends it on {}",
        civil_from_days(today + SIGN_IN_DAYS)
    );
    check_with(repo_root, Some(sign_in))
}

/// Runs `vapor auth login --browser` in a sandbox at `root` and gives
/// back the sign-in that it stored.
fn browser_sign_in(cli_bin: &Path, root: &Path) -> Result<SignIn, Failure> {
    use crate::cli::Cli;
    use crate::sandbox::Sandbox;
    let sandbox = Sandbox::create(root)?;
    let mut home = sandbox.home("primary")?;
    let secrets = crate::secret_agent::SandboxSecrets::start()?;
    home.extra_env.insert(
        vapor_shared::constants::env::VAPOR_SECRETS_COMMAND.to_string(),
        secrets.command()?,
    );
    crate::secret_agent::ensure_in_use(&Cli::new(cli_bin, &home))?;

    println!(
        "[e2e] Sign in with the dedicated test account, never your own. A browser opens the \
         Google page; accept there. Nothing else is asked."
    );
    let mut command = std::process::Command::new(cli_bin);
    command
        .args([
            "auth",
            "login",
            "--provider",
            vapor_shared::constants::provider::GDRIVE,
            "--browser",
        ])
        .stdin(std::process::Stdio::null());
    home.apply_env(&mut command);
    // The command prints the address of the page and waits for the
    // answer of Google, for as long as the product waits. The limit
    // here is a little longer, so the product ends by itself first.
    let limit = std::time::Duration::from_secs(
        vapor_shared::constants::provider::BROWSER_SIGN_IN_TIMEOUT_SECONDS + 120,
    );
    let mut child = command
        .spawn_in_turn()
        .map_err(|error| Failure::new(format!("could not run vapor auth login: {error}")))?;
    let deadline = std::time::Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if std::time::Instant::now() >= deadline || crate::wait::stop_requested() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Failure::new(
                "vapor auth login --browser was stopped before it ended: no sign-in was made, \
                 and .env is as it was",
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    if !status.success() {
        return Err(Failure::new(format!(
            "vapor auth login --browser ended with {status}: no sign-in was made, and .env is \
             as it was"
        )));
    }
    let document = secrets.the_one_value().ok_or_else(|| {
        Failure::new(
            "vapor auth login --browser ended well and stored no sign-in in the store of the \
             sandbox; .env is as it was",
        )
    })?;
    SignIn::parse(&document)
}

/// Whether `line` sets `key`, with a value or with none, also behind
/// `export`.
fn sets_key(line: &str, key: &str) -> bool {
    line.trim().split_once('=').is_some_and(|(name, _)| {
        let name = name.trim();
        name.strip_prefix("export ").unwrap_or(name).trim() == key
    })
}

/// The text of a `.env` file with `key='value'` as the one line that
/// sets `key`. Every other line stays as it is, byte for byte. The new
/// line takes the place of the first line that set the key, or the end
/// of the file. A commented line that gives the key a value goes too:
/// it can hold an old secret.
fn with_dotenv_line(text: &str, key: &str, value: &str) -> Result<String, Failure> {
    if value.contains('\'') || value.contains('\n') || value.contains('\r') {
        return Err(Failure::new(format!(
            "the value of {key} cannot be one line in single quotes"
        )));
    }
    let new_line = format!("{key}='{value}'");
    let holds_an_old_value = |line: &str| {
        let line = line.trim();
        match line.strip_prefix('#') {
            Some(comment) => {
                sets_key(comment, key)
                    && comment
                        .split_once('=')
                        .is_some_and(|(_, old)| !old.trim().is_empty())
            }
            None => sets_key(line, key),
        }
    };
    let mut out: Vec<&str> = Vec::new();
    let mut placed = false;
    for line in text.split_inclusive('\n') {
        if holds_an_old_value(line) {
            if !placed && !line.trim().starts_with('#') {
                out.push(&new_line);
                out.push("\n");
                placed = true;
            }
            continue;
        }
        out.push(line);
    }
    let mut result: String = out.concat();
    if !placed {
        if !result.is_empty() && !result.ends_with('\n') {
            result.push('\n');
        }
        result.push_str(&new_line);
        result.push('\n');
    }
    Ok(result)
}

/// Writes `key='value'` into the `.env` file at `path` in one step: the
/// new text goes to a file next to it, which then takes its place. The
/// file keeps its mode; a new file is open to its owner alone. No copy
/// of the old text stays.
fn write_dotenv_line(path: &Path, key: &str, value: &str) -> Result<(), Failure> {
    // A `.env` that is a link (a worktree that shares the one of its
    // main checkout) stays a link: the file that it names is written.
    let path = &if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        vapor_shared::paths::canonicalize(path)
            .map_err(|error| Failure::new(format!("cannot follow {}: {error}", path.display())))?
    } else {
        path.to_path_buf()
    };
    let old = match fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(Failure::new(format!(
                "cannot read {}: {error}",
                path.display()
            )));
        }
    };
    let text = with_dotenv_line(old.as_deref().unwrap_or_default(), key, value)?;
    // `*.tmp` is in `.gitignore`, as `.env` is.
    let staged = path.with_extension("env.tmp");
    let _ = fs::remove_file(&staged);
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&staged)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        if old.is_some() {
            fs::set_permissions(&staged, fs::metadata(path)?.permissions())?;
        }
        fs::rename(&staged, path)
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&staged);
        return Err(Failure::new(format!(
            "cannot write {}: {error}",
            path.display()
        )));
    }
    Ok(())
}

/// Whether the harness process `pid` (an e2e run or a soak) still
/// runs. A number that the OS gave to another program is no harness.
fn harness_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        match std::process::Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "comm="])
            .output_in_turn()
        {
            Ok(output) => {
                let name = String::from_utf8_lossy(&output.stdout);
                ["vapor-e2e", "vapor-soak", "vapor-vm"]
                    .iter()
                    .any(|harness| name.contains(harness))
            }
            // A host where `ps` does not run cannot tell, and then
            // nothing is removed.
            Err(_) => true,
        }
    }
    // Where the harness cannot ask, it removes nothing.
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_folder_of_a_run_that_ended_goes_to_the_trash() {
        let temp = tempfile::TempDir::new().unwrap();
        let dead = |_| false;
        let e2e = |folder: &str| RunRecord {
            pid: 7,
            folder: folder.to_string(),
            folder_id: "id".to_string(),
            sandbox: None,
        };
        let e2e_record = Path::new("/checkout/.vapor/e2e/run-1/drive-run.json");
        assert!(run_has_ended(
            e2e_record,
            &e2e(&format!("{RUN_FOLDER_PREFIX}run-1")),
            dead
        ));
        assert!(
            !run_has_ended(e2e_record, &e2e("Photos"), dead),
            "a folder that no run names stays"
        );
        let guest_record = Path::new("/checkout/.vapor/drive-runs/vm-1-2.json");
        let guest_run = e2e(&format!("{GUEST_RUN_FOLDER_PREFIX}1-2"));
        assert!(run_has_ended(guest_record, &guest_run, dead));
        assert!(!run_has_ended(guest_record, &guest_run, |_| true));
        assert!(
            !run_has_ended(
                e2e_record,
                &e2e(&format!("{RUN_FOLDER_PREFIX}run-1")),
                |_| true
            ),
            "the folder of a harness that is alive stays"
        );

        let sandbox = temp.path().join("soak-1");
        let kept = |folder: &str| RunRecord {
            sandbox: Some(sandbox.clone()),
            ..e2e(folder)
        };
        let kept_record = Path::new("/checkout/.vapor/drive-runs/soak-1.json");
        fs::create_dir(&sandbox).unwrap();
        assert!(
            !run_has_ended(kept_record, &kept("VaporSoak-soak-1"), dead),
            "a kept folder stays while its sandbox is there"
        );
        vapor_platform::fs_ops::remove_empty_folder(&sandbox).unwrap();
        assert!(run_has_ended(kept_record, &kept("VaporSoak-soak-1"), dead));
        assert!(
            !run_has_ended(kept_record, &kept("VaporSoak-soak-2"), dead),
            "a record names the folder of its own run only"
        );
        assert!(
            !run_has_ended(kept_record, &kept("Work/soak-1"), dead),
            "a kept folder is at the top of the account"
        );
    }

    #[test]
    fn a_dotenv_line_is_read_as_the_scripts_read_it() {
        let text = "# the test account\n\
                    VAPOR_GDRIVE_CLIENT_ID=123.apps.example\n\
                    export VAPOR_E2E_GDRIVE_TOKEN='{\"accessToken\":\"a\",\"refreshToken\":\"r=1\"}'\n\
                    OTHER_VAPOR_E2E_GDRIVE_TOKEN=no\n";
        assert_eq!(
            dotenv_value(text, SIGN_IN_VARIABLE).as_deref(),
            Some(r#"{"accessToken":"a","refreshToken":"r=1"}"#)
        );
        assert_eq!(
            dotenv_value(text, "VAPOR_GDRIVE_CLIENT_ID").as_deref(),
            Some("123.apps.example")
        );
        assert_eq!(dotenv_value(text, "MISSING"), None);
        assert_eq!(
            dotenv_value("VAPOR_E2E_GDRIVE_TOKEN=\n", SIGN_IN_VARIABLE),
            None
        );
        // The last line that sets the key is the one that counts.
        assert_eq!(
            dotenv_value("K=\"first\"\nK=second\n", "K").as_deref(),
            Some("second")
        );
    }

    #[test]
    fn a_drive_run_refuses_ci_and_a_runtime_directory_that_is_not_its_own() {
        let e2e_root = Path::new("/checkout/.vapor/e2e");
        let own = e2e_root.join("harness");
        assert_eq!(why_a_drive_run_cannot_start(None, &own, e2e_root), None);
        assert_eq!(why_a_drive_run_cannot_start(Some(""), &own, e2e_root), None);
        let in_ci = why_a_drive_run_cannot_start(Some("true"), &own, e2e_root).expect("refused");
        assert!(in_ci.contains("never runs in CI"), "{in_ci}");
        // Started by hand with no wrapper: the log of the provider
        // crate would land in the directory of a real install.
        let by_hand = why_a_drive_run_cannot_start(None, Path::new("/Users/sam/.vapor"), e2e_root)
            .expect("refused");
        assert!(by_hand.contains("./scripts/e2e.sh"), "{by_hand}");
    }

    /// The harness refuses Google Drive mode when `CI` is set, and CI
    /// holds no sign-in. This is the third barrier: a workflow that
    /// asks for the mode, for its check, or for the release gate that
    /// runs it, fails here before it merges.
    #[test]
    fn no_workflow_asks_for_google_drive_mode() {
        let github = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github");
        let mut pending = vec![github];
        let mut read = 0;
        while let Some(path) = pending.pop() {
            if path.is_dir() {
                pending.extend(
                    fs::read_dir(&path)
                        .expect("a folder of .github")
                        .flatten()
                        .map(|entry| entry.path()),
                );
                continue;
            }
            let text = fs::read_to_string(&path).expect("a file of .github");
            read += 1;
            for asked in [
                "drive-check",
                "drive-sign-in",
                SIGN_IN_VARIABLE,
                SIGNED_IN_VARIABLE,
                "scripts/release.sh",
            ] {
                assert!(
                    !text.contains(asked),
                    "{} mentions {asked}: Google Drive mode never runs in CI",
                    path.display()
                );
            }
            // `--provider gdrive` in any spelling: quoted, after `=`,
            // or as a value of a matrix.
            for line in text.lines() {
                assert!(
                    !(line.contains("provider") && line.contains("gdrive")),
                    "{} asks for a provider that is Google Drive: {line}",
                    path.display()
                );
            }
        }
        assert!(read > 0, "no workflow was read");
    }

    const NEW: &str =
        r#"{"accessToken":"fixture-new","refreshToken":"fixture-new-r","expiresAtMs":7}"#;

    #[test]
    fn the_sign_in_line_of_a_dotenv_file_is_replaced_and_every_other_line_stays() {
        // Other keys, a comment, and the key in the middle.
        let text = "# local build\nVAPOR_GDRIVE_CLIENT_ID=123.apps.example\n\
                    VAPOR_E2E_GDRIVE_TOKEN='{\"accessToken\":\"fixture-old\"}'\n\
                    VAPOR_GDRIVE_CLIENT_SECRET=\"fixture-secret\"   # kept\n";
        let written = with_dotenv_line(text, SIGN_IN_VARIABLE, NEW).expect("a new text");
        assert_eq!(
            written,
            format!(
                "# local build\nVAPOR_GDRIVE_CLIENT_ID=123.apps.example\n\
                 VAPOR_E2E_GDRIVE_TOKEN='{NEW}'\n\
                 VAPOR_GDRIVE_CLIENT_SECRET=\"fixture-secret\"   # kept\n"
            )
        );
        assert!(!written.contains("fixture-old"));
        // What the harness reads back is the new document, quotes and all.
        assert_eq!(
            dotenv_value(&written, SIGN_IN_VARIABLE).as_deref(),
            Some(NEW)
        );
        assert_eq!(
            dotenv_value(&written, "VAPOR_GDRIVE_CLIENT_ID").as_deref(),
            Some("123.apps.example")
        );
    }

    #[test]
    fn a_dotenv_file_with_no_sign_in_line_gets_one_at_its_end() {
        for (text, expected_start) in [
            ("", ""),
            ("OTHER=1\n", "OTHER=1\n"),
            // No newline at the end of the file.
            ("OTHER=1", "OTHER=1\n"),
            // The line of the example file names the key and gives no value.
            ("# VAPOR_E2E_GDRIVE_TOKEN=\n", "# VAPOR_E2E_GDRIVE_TOKEN=\n"),
        ] {
            let written = with_dotenv_line(text, SIGN_IN_VARIABLE, NEW).expect("a new text");
            assert_eq!(
                written,
                format!("{expected_start}VAPOR_E2E_GDRIVE_TOKEN='{NEW}'\n"),
                "from {text:?}"
            );
        }
    }

    #[test]
    fn no_line_of_an_old_sign_in_stays_in_a_dotenv_file() {
        let text = "export VAPOR_E2E_GDRIVE_TOKEN=\"fixture-old-1\"\nKEEP=yes\n\
                    # VAPOR_E2E_GDRIVE_TOKEN='fixture-old-2'\n\
                    VAPOR_E2E_GDRIVE_TOKEN=fixture-old-3\n\
                      VAPOR_E2E_GDRIVE_TOKEN = fixture-old-4\n";
        let written = with_dotenv_line(text, SIGN_IN_VARIABLE, NEW).expect("a new text");
        assert_eq!(
            written,
            format!("VAPOR_E2E_GDRIVE_TOKEN='{NEW}'\nKEEP=yes\n")
        );
        // A value that one line in single quotes cannot hold is refused.
        assert!(with_dotenv_line("", SIGN_IN_VARIABLE, "it's").is_err());
        assert!(with_dotenv_line("", SIGN_IN_VARIABLE, "two\nlines").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_dotenv_file_keeps_its_mode_and_a_new_one_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::TempDir::new().expect("temp");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let fresh = temp.path().join("fresh").join(".env");
        fs::create_dir_all(fresh.parent().unwrap()).unwrap();
        write_dotenv_line(&fresh, SIGN_IN_VARIABLE, NEW).expect("a new file");
        assert_eq!(mode(&fresh), 0o600);
        assert_eq!(
            fs::read_to_string(&fresh).unwrap(),
            format!("VAPOR_E2E_GDRIVE_TOKEN='{NEW}'\n")
        );

        let existing = temp.path().join(".env");
        fs::write(
            &existing,
            "KEEP=yes\nVAPOR_E2E_GDRIVE_TOKEN='fixture-old'\n",
        )
        .unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o640)).unwrap();
        write_dotenv_line(&existing, SIGN_IN_VARIABLE, NEW).expect("replaced");
        assert_eq!(mode(&existing), 0o640);
        assert_eq!(
            fs::read_to_string(&existing).unwrap(),
            format!("KEEP=yes\nVAPOR_E2E_GDRIVE_TOKEN='{NEW}'\n")
        );
        // No second file holds the old or the new text.
        let left: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(left.contains(&".env".to_string()) && left.contains(&"fresh".to_string()));
    }

    /// A worktree whose `.env` is a link to the one of its main
    /// checkout: the main one gets the new line, so no checkout keeps
    /// the old sign-in, and the link stays.
    #[cfg(unix)]
    #[test]
    fn a_dotenv_file_that_is_a_link_stays_a_link() {
        let temp = tempfile::TempDir::new().expect("temp");
        let main = temp.path().join("main");
        let worktree = temp.path().join("worktree");
        fs::create_dir_all(&main).unwrap();
        fs::create_dir_all(&worktree).unwrap();
        fs::write(main.join(".env"), "VAPOR_E2E_GDRIVE_TOKEN='fixture-old'\n").unwrap();
        std::os::unix::fs::symlink(main.join(".env"), worktree.join(".env")).unwrap();

        write_dotenv_line(&worktree.join(".env"), SIGN_IN_VARIABLE, NEW).expect("replaced");
        assert!(
            fs::symlink_metadata(worktree.join(".env"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_to_string(main.join(".env")).unwrap(),
            format!("VAPOR_E2E_GDRIVE_TOKEN='{NEW}'\n")
        );
    }

    #[test]
    fn a_run_says_when_the_end_of_the_sign_in_is_near_and_only_then() {
        let day = |text: &str| {
            let mut parts = text.split('-').map(|part| part.parse::<i64>().unwrap());
            days_from_civil(
                parts.next().unwrap(),
                parts.next().unwrap(),
                parts.next().unwrap(),
            )
        };
        // The calendar: days after 1970-01-01, both ways, over a leap day
        // and the end of a year.
        assert_eq!(day("1970-01-01"), 0);
        assert_eq!(day("2024-03-01") - day("2024-02-28"), 2);
        assert_eq!(day("2027-01-01") - day("2026-12-31"), 1);
        for text in [
            "1970-01-01",
            "2024-02-29",
            "2026-11-29",
            "2026-12-31",
            "2027-01-01",
        ] {
            assert_eq!(civil_from_days(day(text)), text);
        }

        let signed_in = Some("2026-11-29");
        // The first four days say nothing.
        assert_eq!(sign_in_notice(signed_in, day("2026-11-29")), None);
        assert_eq!(sign_in_notice(signed_in, day("2026-12-03")), None);
        let near = sign_in_notice(signed_in, day("2026-12-04")).expect("day 5");
        assert!(
            near.contains("from 2026-11-29") && near.contains("on 2026-12-06 (in 2 days)"),
            "{near}"
        );
        assert!(near.contains("./scripts/e2e.sh --drive-sign-in"), "{near}");
        let said = |today: &str| sign_in_notice(signed_in, day(today)).expect("a notice");
        assert!(said("2026-12-05").contains("(tomorrow)"));
        assert!(said("2026-12-06").contains("(today)"));
        assert!(said("2026-12-09").contains("(it is over)"));
        // A day that is not known, or no day, gives no notice.
        assert_eq!(sign_in_notice(None, day("2026-12-06")), None);
        assert_eq!(sign_in_notice(Some("last week"), day("2026-12-06")), None);
        assert_eq!(sign_in_notice(Some("2026-13-40"), day("2026-12-06")), None);
    }

    #[test]
    fn a_sign_in_keeps_its_tokens_out_of_every_text_but_the_document() {
        let document =
            r#"{"accessToken":"fixture-access","refreshToken":"fixture-refresh","expiresAtMs":42}"#;
        let sign_in = SignIn::parse(document).expect("a sign-in");
        let shown = format!("{sign_in:?}");
        assert!(!shown.contains("fixture-access") && !shown.contains("fixture-refresh"));
        assert_eq!(
            SignIn::parse(&sign_in.document()).expect("round trip"),
            sign_in
        );
        assert!(!sign_in.document().contains('\n'));

        // What a scenario feeds a daemon to make it refresh: the real
        // refresh token, and an access token that is no token.
        let expired = SignIn::parse(&sign_in.with_an_expired_access_token()).unwrap();
        assert_eq!(expired.refresh_token, "fixture-refresh");
        assert_ne!(expired.access_token, "fixture-access");
        assert!(expired.expires_at_ms < epoch_millis());
        let refused = SignIn::parse(&sign_in.with_an_access_token_the_cloud_refuses()).unwrap();
        assert_eq!(refused.refresh_token, "fixture-refresh");
        assert!(refused.expires_at_ms > epoch_millis());
        let lost = SignIn::parse(&SignIn::that_the_cloud_refuses()).unwrap();
        assert_ne!(lost.refresh_token, "fixture-refresh");

        // A failure names the variable and never the text.
        let error = SignIn::parse("{\"accessToken\":\"fixture-access\"}").expect_err("refused");
        assert!(error.message.contains(SIGN_IN_VARIABLE));
        assert!(!error.message.contains("fixture-access"));
        let error = SignIn::parse("fixture-access not json").expect_err("refused");
        assert!(!error.message.contains("fixture-access"));
    }
}
