//! The check of the cloud root on Google Drive, whose changes feed
//! reports each change that can move the root. The provider talks to a
//! stand-in of the Drive API that answers each request by its address
//! and counts the lookups of a name: a check of the root sends one for
//! each folder of the path.

use super::*;
use crate::clock::Clock;
use crate::sync_directories::SyncScope;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use tempfile::TempDir;
use vapor_providers::http::{HttpRequest, HttpResponse, HttpTransport, HttpTransportError};
use vapor_shared::ThrottleState;

const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
const MY_DRIVE: &str = "my-drive";
const ROOT_ID: &str = "id-vapor";

#[derive(Clone)]
struct Folder {
    name: String,
    parent: String,
    trashed: bool,
}

#[derive(Default)]
struct DriveBook {
    folders: BTreeMap<String, Folder>,
    /// The entries that the next page of the feed holds.
    feed: Vec<String>,
    /// The status of each next poll of the feed that has a cursor; an
    /// empty list answers with a page.
    feed_statuses: VecDeque<u16>,
    /// How many of the next pages of the feed other pages follow.
    more_pages: usize,
    /// The files, as `(id, name, parent)`.
    files: Vec<(String, String, String)>,
    pages: u64,
    lookups: usize,
    polls: usize,
    /// The requests that the stand-in has no answer for.
    unknown: Vec<String>,
}

#[derive(Default)]
struct DriveStandIn {
    book: Mutex<DriveBook>,
    /// Closed, a lookup of the name of the root waits until it opens.
    gate_closed: Mutex<bool>,
    gate_opened: Condvar,
    waited_at_the_gate: AtomicBool,
}

impl DriveStandIn {
    fn book(&self) -> std::sync::MutexGuard<'_, DriveBook> {
        self.book.lock().expect("the stand-in's book")
    }

    fn lookups(&self) -> usize {
        self.book().lookups
    }

    fn polls(&self) -> usize {
        self.book().polls
    }

    /// Makes the file `id` in the folder `parent`, and puts its entry
    /// in the feed.
    fn add_file(&self, id: &str, name: &str, parent: &str) {
        let mut book = self.book();
        book.files
            .push((id.to_string(), name.to_string(), parent.to_string()));
        book.feed.push(format!(
            r#"{{"fileId":"{id}","file":{}}}"#,
            file_listed(id, name, parent)
        ));
    }

    fn close_the_gate(&self) {
        *self.gate_closed.lock().expect("the gate") = true;
    }

    fn open_the_gate(&self) {
        *self.gate_closed.lock().expect("the gate") = false;
        self.gate_opened.notify_all();
    }

    fn wait_at_the_gate(&self) {
        let mut closed = self.gate_closed.lock().expect("the gate");
        while *closed {
            self.waited_at_the_gate.store(true, Ordering::SeqCst);
            closed = self.gate_opened.wait(closed).expect("the gate");
        }
    }

    /// Changes the folder `id`, and puts its entry in the feed.
    fn change_folder(&self, id: &str, change: impl FnOnce(&mut Folder)) {
        let mut book = self.book();
        let folder = book.folders.get_mut(id).expect("a folder of the stand-in");
        change(folder);
        let entry = folder_entry(id, folder);
        book.feed.push(entry);
    }
}

fn folder_entry(id: &str, folder: &Folder) -> String {
    format!(
        r#"{{"fileId":"{id}","file":{{"id":"{id}","name":"{}","mimeType":"{FOLDER_MIME}","parents":["{}"],"trashed":{}}}}}"#,
        folder.name, folder.parent, folder.trashed
    )
}

fn file_listed(id: &str, name: &str, parent: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","mimeType":"text/plain","size":"1","md5Checksum":"h1","parents":["{parent}"]}}"#
    )
}

fn answer(status: u16, body: String) -> HttpResponse {
    HttpResponse {
        status,
        headers: Vec::new(),
        body: body.into_bytes(),
    }
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%'
            && let Some(byte) = raw
                .get(at + 1..at + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            decoded.push(byte);
            at += 3;
        } else {
            decoded.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(decoded).expect("a query in UTF-8")
}

/// The folder and the name of a query of Drive: `'P' in parents and
/// name = 'N' and trashed = false`, or a listing with no name.
fn read_query(query: &str) -> (String, Option<String>) {
    let parent = query
        .strip_prefix('\'')
        .and_then(|rest| rest.split_once("' in parents"))
        .map(|(parent, _)| parent.to_string())
        .expect("a query of the children of a folder");
    let name = query
        .split_once("name = '")
        .and_then(|(_, rest)| rest.split_once('\''))
        .map(|(name, _)| name.to_string());
    (parent, name)
}

/// The folder and the name of a request for the children of a folder.
fn read_lookup(query: &str) -> (String, Option<String>) {
    let q = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("q="))
        .map(percent_decode)
        .expect("a query");
    let (parent, name) = read_query(&q);
    let parent = if parent == "root" {
        MY_DRIVE.to_string()
    } else {
        parent
    };
    (parent, name)
}

impl HttpTransport for DriveStandIn {
    fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
        let (address, query) = request.url.split_once('?').unwrap_or((&request.url, ""));
        let endpoint = address.trim_start_matches("https://www.googleapis.com/drive/v3/");
        if endpoint == "files" && read_lookup(query).1.as_deref() == Some("Vapor") {
            self.wait_at_the_gate();
        }
        let mut book = self.book();
        let body = match (request.method, endpoint) {
            ("GET", "changes/startPageToken") => r#"{"startPageToken":"page-0"}"#.to_string(),
            ("GET", "changes") => {
                book.polls += 1;
                if let Some(status) = book.feed_statuses.pop_front() {
                    return Ok(answer(status, "{}".to_string()));
                }
                book.pages += 1;
                let entries = std::mem::take(&mut book.feed).join(",");
                let token = if book.more_pages > 0 {
                    book.more_pages -= 1;
                    "nextPageToken"
                } else {
                    "newStartPageToken"
                };
                format!(
                    r#"{{"{token}":"page-{}","changes":[{entries}]}}"#,
                    book.pages
                )
            }
            ("GET", "files") => {
                let (parent, name) = read_lookup(query);
                let Some(name) = name else {
                    // A listing of a folder: the root holds nothing.
                    return Ok(answer(200, r#"{"files":[]}"#.to_string()));
                };
                book.lookups += 1;
                let found: Vec<String> = book
                    .folders
                    .iter()
                    .filter(|(_, folder)| {
                        !folder.trashed && folder.parent == parent && folder.name == name
                    })
                    .map(|(id, folder)| {
                        format!(
                            r#"{{"id":"{id}","name":"{}","mimeType":"{FOLDER_MIME}","parents":["{}"]}}"#,
                            folder.name, folder.parent
                        )
                    })
                    .chain(
                        book.files
                            .iter()
                            .filter(|(_, file, folder)| *folder == parent && *file == name)
                            .map(|(id, file, folder)| file_listed(id, file, folder)),
                    )
                    .collect();
                format!(r#"{{"files":[{}]}}"#, found.join(","))
            }
            (method, endpoint) => {
                book.unknown.push(format!("{method} {endpoint}"));
                return Ok(answer(404, "{}".to_string()));
            }
        };
        Ok(answer(200, body))
    }
}

/// A profile on Google Drive with the cloud root `/Vapor`.
struct DriveProfile {
    _temp: TempDir,
    drive: Arc<DriveStandIn>,
    runtime: DaemonRuntime,
    clock: Arc<crate::clock::ManualClock>,
    /// The time of the last tick. It starts at the time of the host,
    /// as the times that the provider gives the changes of the feed.
    now: SystemTime,
    inputs: ThrottleInputs,
}

impl DriveProfile {
    /// An idle profile that has made its first contact with its roots
    /// and polls the feed.
    fn started() -> Self {
        let temp = TempDir::new().expect("temp dir");
        let local_root = temp.path().join("local");
        std::fs::create_dir_all(&local_root).expect("local root");
        let drive = Arc::new(DriveStandIn::default());
        drive.book().folders.extend([
            (
                ROOT_ID.to_string(),
                Folder {
                    name: "Vapor".to_string(),
                    parent: MY_DRIVE.to_string(),
                    trashed: false,
                },
            ),
            (
                "id-elsewhere".to_string(),
                Folder {
                    name: "Elsewhere".to_string(),
                    parent: MY_DRIVE.to_string(),
                    trashed: false,
                },
            ),
        ]);
        let config = vapor_providers::gdrive::GdriveConfig {
            client_id: "client".to_string(),
            client_secret: None,
            profile_id: "default".to_string(),
        };
        let secrets = vapor_platform::InMemorySecretStore::new();
        vapor_platform::SecretStore::set(
            &secrets,
            &config.token_secret_name(),
            &format!(
                r#"{{"accessToken":"ya29.test","refreshToken":"1//rt","expiresAtMs":{}}}"#,
                u64::MAX / 2
            ),
        )
        .expect("the tokens");
        let provider =
            vapor_providers::GoogleDriveProvider::new(config, Arc::new(secrets), drive.clone());
        let state_db = DurableStateDb::open(temp.path().join("state/vapor.sqlite"))
            .expect("open durable state db");
        let clock = Arc::new(crate::clock::ManualClock::at_now());
        let runtime = DaemonRuntime::build(
            SyncScope {
                local_root: Some(local_root),
                cloud_root: "/Vapor".to_string(),
                sync_mode: vapor_shared::SyncMode::TwoWay,
            },
            EventPathFilterOptions::default(),
            state_db,
            Box::new(provider),
            Arc::new(StaticMetricsSampler::default()),
            clock.clone(),
            false,
        )
        .expect("runtime");
        let mut profile = Self {
            _temp: temp,
            drive,
            runtime,
            clock,
            now: SystemTime::now(),
            inputs: ThrottleInputs::default(),
        };
        // The first contact, the scan of the start, the first page of
        // the feed, and a check of the root after it.
        profile.run_for(180);
        assert!(profile.runtime.cloud_root_ready, "the cloud root is ready");
        assert!(profile.drive.polls() > 0, "the feed is polled");
        assert_eq!(profile.drive.book().unknown, Vec::<String>::new());
        assert_eq!(
            profile.runtime.app.snapshot().throttle_state,
            ThrottleState::Idle
        );
        profile
    }

    /// One tick, `seconds` after the one before.
    fn tick(&mut self, seconds: u64) {
        self.clock.advance(Duration::from_secs(seconds));
        self.now += Duration::from_secs(seconds);
        self.runtime
            .tick_with_inputs(self.now, self.inputs)
            .expect("runtime tick");
    }

    /// Ticks each second for `seconds`.
    fn run_for(&mut self, seconds: u64) {
        for _ in 0..seconds {
            self.tick(1);
        }
    }

    /// How long ago the last check of the cloud root started.
    fn since_the_last_check(&self) -> Duration {
        let last = self
            .runtime
            .last_cloud_root_attempt_inst
            .expect("a check of the cloud root");
        self.clock.now().saturating_duration_since(last)
    }

    /// Runs until the long timer of the check is `margin` from its
    /// end. Gives the lookups and the polls of that time, and how long
    /// it was.
    fn run_until_the_fallback_is_near(&mut self, margin: u64) -> (usize, usize, u64) {
        let (lookups, polls) = (self.drive.lookups(), self.drive.polls());
        let left = constants::engine::CLOUD_ROOT_CHECK_FALLBACK_SECONDS
            .checked_sub(self.since_the_last_check().as_secs() + margin)
            .expect("the long timer has not run out");
        self.run_for(left);
        (
            self.drive.lookups() - lookups,
            self.drive.polls() - polls,
            left,
        )
    }

    /// Ticks each second up to the next poll of the feed.
    fn run_to_the_next_poll(&mut self) {
        let polls = self.drive.polls();
        for _ in 0..2 * constants::engine::REMOTE_POLL_THROTTLED_SECONDS {
            self.tick(1);
            if self.drive.polls() > polls {
                return;
            }
        }
        panic!("no poll of the feed in two of its slowest cadences");
    }

    /// Ticks under `inputs` until the throttle state is `state`.
    fn switch_to(&mut self, inputs: ThrottleInputs, state: ThrottleState) {
        self.inputs = inputs;
        for _ in 0..120 {
            if self.runtime.app.snapshot().throttle_state == state {
                return;
            }
            self.tick(1);
        }
        panic!("the throttle state is not {state:?}");
    }

    fn holds_the_cloud_root(&self) -> bool {
        self.runtime
            .root_holds
            .of(crate::root_identity::RootSide::Cloud)
            .is_some()
    }
}

#[test]
fn an_idle_profile_sends_google_drive_no_root_request_between_two_polls() {
    let mut profile = DriveProfile::started();

    let (lookups, polls, seconds) = profile.run_until_the_fallback_is_near(2);
    assert_eq!(lookups, 0, "the feed checks the root between two polls");
    let cadence = constants::engine::REMOTE_POLL_IDLE_SECONDS;
    assert!(
        polls as u64 + 1 >= seconds / cadence,
        "the feed polls each {cadence} s: {polls} polls in {seconds} s"
    );

    // The long timer is for a report that never came.
    let lookups = profile.drive.lookups();
    profile.run_for(4);
    assert_eq!(
        profile.drive.lookups() - lookups,
        1,
        "one folder, one lookup"
    );
}

#[test]
fn a_root_that_the_feed_reports_moved_holds_the_profile_at_that_poll() {
    type Change = fn(&mut Folder);
    let changes: [(&str, Change); 3] = [
        ("renamed", |folder| folder.name = "Vapor old".to_string()),
        ("moved", |folder| folder.parent = "id-elsewhere".to_string()),
        ("in the trash", |folder| folder.trashed = true),
    ];
    for (what, change) in changes {
        let mut profile = DriveProfile::started();
        profile.drive.change_folder(ROOT_ID, change);
        profile.run_to_the_next_poll();
        assert!(
            profile.holds_the_cloud_root(),
            "{what}: the profile holds at the poll that reported the root"
        );
    }
}

#[test]
fn a_user_at_the_device_slows_the_check_of_the_root_with_the_feed() {
    let mut profile = DriveProfile::started();
    profile.switch_to(
        ThrottleInputs {
            user_active: true,
            ..ThrottleInputs::default()
        },
        ThrottleState::Throttled,
    );

    let (lookups, polls, seconds) = profile.run_until_the_fallback_is_near(2);
    assert_eq!(lookups, 0, "the feed checks the root between two polls");
    let cadence = constants::engine::REMOTE_POLL_THROTTLED_SECONDS;
    assert!(
        polls as u64 + 1 >= seconds / cadence,
        "the feed polls each {cadence} s: {polls} polls in {seconds} s"
    );

    // The long timer is for a report that never came, and the feed
    // goes on to vouch for the root after it.
    let lookups = profile.drive.lookups();
    profile.run_for(4 + cadence);
    assert_eq!(profile.drive.lookups() - lookups, 1, "the long timer alone");

    // A change of the root holds the profile at the next poll.
    profile
        .drive
        .change_folder(ROOT_ID, |folder| folder.trashed = true);
    profile.run_to_the_next_poll();
    assert!(profile.holds_the_cloud_root());
}

#[test]
fn a_feed_that_cannot_vouch_for_the_root_leaves_the_check_on_its_short_timer() {
    let interval = constants::engine::ROOT_CHECK_INTERVAL_SECONDS;

    // Critical thermal pressure suspends the poll of the feed.
    let mut suspended = DriveProfile::started();
    suspended.switch_to(
        ThrottleInputs {
            thermal_pressure: crate::throttle::ThermalPressure::Critical,
            ..ThrottleInputs::default()
        },
        ThrottleState::Suspended,
    );
    suspended.run_for(interval);
    let lookups = suspended.drive.lookups();
    suspended.run_for(4 * interval);
    assert_eq!(suspended.drive.lookups() - lookups, 4, "suspended");

    // A feed whose polls fail.
    let mut failing = DriveProfile::started();
    failing.drive.book().feed_statuses.extend([500; 100]);
    failing.run_for(2 * interval);
    let lookups = failing.drive.lookups();
    failing.run_for(4 * interval);
    assert_eq!(failing.drive.lookups() - lookups, 4, "a feed that fails");
}

#[test]
fn after_the_feed_lost_its_place_one_check_of_the_root_comes_before_the_feed_vouches_again() {
    let mut profile = DriveProfile::started();
    profile.drive.book().feed_statuses.push_back(410);
    profile.run_to_the_next_poll();

    // The new cursor is newer than the last check: a change between
    // the two would be in neither.
    let lookups = profile.drive.lookups();
    profile.run_for(constants::engine::ROOT_CHECK_INTERVAL_SECONDS + 10);
    assert_eq!(profile.drive.lookups() - lookups, 1, "one check");

    let (lookups, _, _) = profile.run_until_the_fallback_is_near(2);
    assert_eq!(lookups, 0, "the feed vouches for the root again");
}

#[test]
fn while_pages_of_the_feed_wait_the_check_of_the_root_keeps_its_short_timer() {
    let interval = constants::engine::ROOT_CHECK_INTERVAL_SECONDS;
    let mut profile = DriveProfile::started();

    // The pages hold no change of this root, and more pages follow
    // each one: the change of the root can be in one of them.
    profile.drive.book().more_pages = 2 * interval as usize;
    profile.run_to_the_next_poll();
    let (lookups, polls) = (profile.drive.lookups(), profile.drive.polls());
    profile.run_for(interval);
    assert_eq!(
        profile.drive.polls() - polls,
        interval as usize,
        "each next page is read at once"
    );
    assert_eq!(
        profile.drive.lookups() - lookups,
        1,
        "the feed does not vouch for the root while pages wait"
    );
}

#[test]
fn a_refused_sign_in_ends_the_vouch_of_the_feed() {
    let mut profile = DriveProfile::started();
    profile.switch_to(
        ThrottleInputs {
            user_active: true,
            ..ThrottleInputs::default()
        },
        ThrottleState::Throttled,
    );
    profile.run_to_the_next_poll();

    // A transfer meets a refused sign-in, and the user signs in again
    // at once. The hold stops the feed, so the check that ends it comes
    // on the short timer and not after the feed goes stale.
    let now = profile.now;
    profile
        .runtime
        .mark_sign_in_required("the token was refused", now);
    profile.run_for(constants::engine::ROOT_CHECK_INTERVAL_SECONDS);
    assert!(
        !profile.runtime.sign_in_hold,
        "the next check ends the hold"
    );
}

#[test]
fn no_work_is_leased_while_the_probe_that_a_report_started_is_on_its_way() {
    let mut profile = DriveProfile::started();
    // As in the daemon: each call of the provider runs on a worker, and
    // a later tick takes its answer.
    profile.runtime.provider_call_mode =
        crate::provider_jobs::ProviderCallMode::Threaded { waker: None };
    // One page holds a new file in the root, and the rename of the root.
    profile.drive.add_file("f1", "a.txt", ROOT_ID);
    profile
        .drive
        .change_folder(ROOT_ID, |folder| folder.name = "Vapor old".to_string());
    profile.drive.close_the_gate();

    let polls = profile.drive.polls();
    for _ in 0..2 * constants::engine::REMOTE_POLL_THROTTLED_SECONDS {
        if profile.drive.polls() > polls {
            break;
        }
        profile.tick(1);
    }
    // Bounded by the count: the loop ends when the probe waits.
    for _ in 0..1_000_000 {
        if profile.drive.waited_at_the_gate.load(Ordering::SeqCst) {
            break;
        }
        profile.tick(0);
        std::thread::yield_now();
    }
    assert!(
        profile.drive.waited_at_the_gate.load(Ordering::SeqCst),
        "the report of the page started a probe"
    );

    // The download of the new file would go to the moved folder.
    profile.run_for(30);
    assert_eq!(
        profile.drive.book().unknown,
        Vec::<String>::new(),
        "no work is leased while the root is in question"
    );

    profile.drive.open_the_gate();
    for _ in 0..1_000_000 {
        if profile.holds_the_cloud_root() {
            break;
        }
        profile.tick(0);
        std::thread::yield_now();
    }
    assert!(profile.holds_the_cloud_root(), "the probe holds the root");
    assert_eq!(profile.drive.book().unknown, Vec::<String>::new());
}
