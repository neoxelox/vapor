//! The echo in the changes feed of a file that this device made. The
//! check of the create reads the name in its folder and binds the
//! path, so the echo needs no lookup of its own. The tests run against
//! a stand-in of Drive that answers each request from the objects that
//! it holds, so one order of events gives one end, whatever requests
//! the provider sends: the objects in the cloud, the object that the
//! path names, and the changes for the engine. A lookup at the echo
//! gives the same end with more lists.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Mutex;

use super::*;
use crate::http::{HttpRequest, HttpResponse, HttpTransportError};

const FOLDER: &str = "application/vnd.google-apps.folder";
const ROOT: &str = "root-folder";
const OWN_BYTES: &[u8] = b"made on this device";
const OWN_OP: &str = "dev-x-op1";

#[derive(Clone)]
struct Object {
    id: String,
    name: String,
    parent: String,
    folder: bool,
    bytes: Vec<u8>,
    made: String,
    trashed: bool,
    by_request: bool,
    properties: BTreeMap<String, String>,
    versions: Vec<String>,
}

impl Object {
    fn json(&self) -> serde_json::Value {
        let mut value = serde_json::json!({
            "id": self.id,
            "name": self.name,
            "mimeType": if self.folder { FOLDER } else { "text/plain" },
            "parents": [self.parent],
            "trashed": self.trashed,
            "explicitlyTrashed": self.by_request,
            "appProperties": self.properties,
            "createdTime": self.made,
            "modifiedTime": self.made,
        });
        if !self.folder {
            value["size"] = self.bytes.len().to_string().into();
            value["md5Checksum"] = md5_hex_of_bytes(&self.bytes).into();
            value["headRevisionId"] = self.versions.last().cloned().into();
        }
        value
    }
}

type Hook = Box<dyn FnOnce(&mut Book) + Send>;

#[derive(Default)]
struct Book {
    objects: Vec<Object>,
    /// The objects whose change the feed has not given yet, in the
    /// order of their last change.
    feed: Vec<String>,
    /// Objects whose entries the feed keeps for a later page.
    held: BTreeSet<String>,
    /// The ids of the next objects that a request makes.
    ids: VecDeque<String>,
    /// Runs when the next upload that makes a file arrives, before
    /// Drive makes it.
    before_a_create: Option<Hook>,
    lists: usize,
    /// The pages that the feed gave, for a new cursor at each one.
    pages: usize,
}

impl Book {
    fn add(&mut self, id: &str, name: &str, parent: &str, folder: bool, bytes: &[u8], op_id: &str) {
        // One second apart, the first one five minutes ago: a pair
        // that two devices made at about one time.
        let made = super::twins::made_ago(300 - self.objects.len() as u64);
        let mut properties = BTreeMap::new();
        if !op_id.is_empty() {
            properties.insert("vaporOpId".to_string(), op_id.to_string());
        }
        self.objects.push(Object {
            id: id.to_string(),
            name: name.to_string(),
            parent: parent.to_string(),
            folder,
            bytes: bytes.to_vec(),
            made,
            trashed: false,
            by_request: false,
            properties,
            versions: vec![format!("{id}-v1")],
        });
        self.changed(id);
    }

    fn changed(&mut self, id: &str) {
        self.feed.retain(|known| known != id);
        self.feed.push(id.to_string());
    }

    fn object(&mut self, id: &str) -> Option<&mut Object> {
        self.objects.iter_mut().find(|object| object.id == id)
    }

    fn next_id(&mut self) -> String {
        let made = self.objects.len();
        self.ids
            .pop_front()
            .unwrap_or_else(|| format!("made-{made}"))
    }

    fn api(
        &mut self,
        method: &str,
        path: &str,
        params: &BTreeMap<String, String>,
        body: &[u8],
    ) -> (u16, serde_json::Value) {
        let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        match (method, segments.as_slice()) {
            ("GET", ["files"]) => {
                self.lists += 1;
                (200, self.list(&params["q"]))
            }
            ("GET", ["files", id]) => match self.object(id) {
                Some(object) => (200, object.json()),
                None => not_found(),
            },
            ("GET", ["files", id, "revisions"]) => match self.object(id) {
                Some(object) => {
                    let md5 = md5_hex_of_bytes(&object.bytes);
                    let revisions: Vec<serde_json::Value> = object
                        .versions
                        .iter()
                        .map(|version| {
                            serde_json::json!({"id": version, "md5Checksum": md5,
                                "modifiedTime": object.made, "size": object.bytes.len().to_string()})
                        })
                        .collect();
                    (200, serde_json::json!({ "revisions": revisions }))
                }
                None => not_found(),
            },
            ("PATCH", ["files", id]) => {
                let changes: serde_json::Value = serde_json::from_slice(body).expect("a JSON body");
                let Some(object) = self.object(id) else {
                    return not_found();
                };
                if let Some(trashed) = changes["trashed"].as_bool() {
                    object.trashed = trashed;
                    object.by_request = trashed;
                }
                if let Some(name) = changes["name"].as_str() {
                    object.name = name.to_string();
                }
                if let Some(parent) = params.get("addParents") {
                    object.parent = parent.clone();
                }
                merge_properties(object, &changes["appProperties"]);
                let answer = object.json();
                self.changed(id);
                (200, answer)
            }
            ("POST", ["files"]) => {
                let made: serde_json::Value = serde_json::from_slice(body).expect("a JSON body");
                let id = self.next_id();
                let parent = made["parents"][0].as_str().expect("a folder").to_string();
                self.add(
                    &id,
                    made["name"].as_str().expect("a name"),
                    &parent,
                    true,
                    b"",
                    "",
                );
                let object = self.object(&id).expect("made");
                merge_properties(object, &made["appProperties"]);
                (200, object.json())
            }
            ("GET", ["changes", "startPageToken"]) => {
                (200, serde_json::json!({"startPageToken": "start"}))
            }
            ("GET", ["changes"]) => {
                let held = self.held.clone();
                let (later, now): (Vec<String>, Vec<String>) = std::mem::take(&mut self.feed)
                    .into_iter()
                    .partition(|id| held.contains(id));
                self.feed = later;
                let changes: Vec<serde_json::Value> = now
                    .iter()
                    .map(|id| {
                        let file = self.object(id).expect("a changed object").json();
                        serde_json::json!({"fileId": id, "removed": false, "file": file})
                    })
                    .collect();
                self.pages += 1;
                (
                    200,
                    serde_json::json!({
                        "newStartPageToken": format!("page-{}", self.pages),
                        "changes": changes,
                    }),
                )
            }
            _ => panic!("the stand-in has no answer for {method} {path}"),
        }
    }

    fn list(&self, query: &str) -> serde_json::Value {
        let (mut parent, mut name, mut trashed) = (None, None, None);
        for condition in query.split(" and ") {
            if let Some(folder) = condition.strip_suffix(" in parents") {
                parent = Some(unquote(folder));
            } else if let Some(named) = condition.strip_prefix("name = ") {
                name = Some(unquote(named));
            } else if let Some(state) = condition.strip_prefix("trashed = ") {
                trashed = Some(state == "true");
            } else {
                panic!("a query that the stand-in does not read: {query}");
            }
        }
        let parent = parent.expect("a query of the children of a folder");
        let files: Vec<serde_json::Value> = self
            .objects
            .iter()
            .filter(|object| object.parent == parent)
            .filter(|object| name.as_ref().is_none_or(|name| &object.name == name))
            .filter(|object| trashed.is_none_or(|trashed| object.trashed == trashed))
            .map(Object::json)
            .collect();
        serde_json::json!({ "files": files })
    }

    fn upload(&mut self, request: &HttpRequest, path: &str) -> (u16, serde_json::Value) {
        let (metadata, content) = multipart(request);
        let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        match (request.method, segments.as_slice()) {
            ("POST", ["files"]) => {
                if let Some(hook) = self.before_a_create.take() {
                    hook(self);
                }
                let id = self.next_id();
                let parent = metadata["parents"][0]
                    .as_str()
                    .expect("a folder")
                    .to_string();
                let name = metadata["name"].as_str().expect("a name").to_string();
                self.add(&id, &name, &parent, false, &content, "");
                let object = self.object(&id).expect("made");
                merge_properties(object, &metadata["appProperties"]);
                (200, object.json())
            }
            ("PATCH", ["files", id]) => {
                let Some(object) = self.object(id) else {
                    return not_found();
                };
                object.bytes = content;
                let version = format!("{id}-v{}", object.versions.len() + 1);
                object.versions.push(version);
                merge_properties(object, &metadata["appProperties"]);
                let answer = object.json();
                self.changed(id);
                (200, answer)
            }
            _ => panic!(
                "the stand-in has no upload answer for {} {path}",
                request.method
            ),
        }
    }
}

fn merge_properties(object: &mut Object, properties: &serde_json::Value) {
    let Some(properties) = properties.as_object() else {
        return;
    };
    for (key, value) in properties {
        match value.as_str() {
            Some(value) => {
                object.properties.insert(key.clone(), value.to_string());
            }
            None => {
                object.properties.remove(key);
            }
        }
    }
}

fn not_found() -> (u16, serde_json::Value) {
    (
        404,
        serde_json::json!({"error": {"code": 404, "message": "File not found",
            "errors": [{"reason": "notFound"}]}}),
    )
}

fn unquote(quoted: &str) -> String {
    quoted
        .trim_matches('\'')
        .replace("\\'", "'")
        .replace("\\\\", "\\")
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = raw
            .get(at + 1..at + 3)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match (bytes[at], hex) {
            (b'%', Some(byte)) => {
                decoded.push(byte);
                at += 3;
            }
            (b'+', _) => {
                decoded.push(b' ');
                at += 1;
            }
            (byte, _) => {
                decoded.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8(decoded).expect("UTF-8")
}

/// The metadata and the bytes of a multipart upload.
fn multipart(request: &HttpRequest) -> (serde_json::Value, Vec<u8>) {
    let boundary = request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .and_then(|(_, value)| value.split_once("boundary="))
        .map(|(_, boundary)| boundary.to_string())
        .expect("a multipart upload");
    let body = request.body.as_slice();
    let delimiter = format!("\r\n--{boundary}");
    let parts: Vec<&[u8]> = split_on(body, delimiter.as_bytes());
    let content_of = |part: &[u8]| -> Vec<u8> {
        let start = find(part, b"\r\n\r\n").expect("the headers of a part") + 4;
        part[start..].to_vec()
    };
    let metadata = serde_json::from_slice(&content_of(parts[0])).expect("JSON metadata");
    (metadata, content_of(parts[1]))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn split_on<'a>(mut body: &'a [u8], delimiter: &[u8]) -> Vec<&'a [u8]> {
    let mut parts = Vec::new();
    while let Some(at) = find(body, delimiter) {
        parts.push(&body[..at]);
        body = &body[at + delimiter.len()..];
    }
    parts.push(body);
    parts
}

struct StandIn {
    book: Mutex<Book>,
}

impl StandIn {
    /// A Drive with the cloud root `/Vapor`.
    fn new() -> Arc<Self> {
        let mut book = Book::default();
        book.add(ROOT, "Vapor", "root", true, b"", "");
        book.feed.clear();
        Arc::new(Self {
            book: Mutex::new(book),
        })
    }

    fn book(&self) -> std::sync::MutexGuard<'_, Book> {
        self.book.lock().expect("the stand-in")
    }

    fn lists(&self) -> usize {
        self.book().lists
    }

    /// What the cloud holds under the root, by id: the name, the
    /// folder, whether it is in the trash, and the bytes.
    fn cloud(&self) -> Vec<(String, String, String, bool, Vec<u8>)> {
        self.book()
            .objects
            .iter()
            .filter(|object| object.id != ROOT)
            .map(|object| {
                (
                    object.id.clone(),
                    object.name.clone(),
                    object.parent.clone(),
                    object.trashed,
                    object.bytes.clone(),
                )
            })
            .collect()
    }
}

impl HttpTransport for StandIn {
    fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
        let (address, query) = request
            .url
            .split_once('?')
            .unwrap_or((request.url.as_str(), ""));
        let params: BTreeMap<String, String> = query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(key, value)| (key.to_string(), percent_decode(value)))
            .collect();
        let mut book = self.book();
        let (status, body) = if let Some(path) = address.strip_prefix(UPLOAD_BASE) {
            book.upload(&request, path)
        } else if let Some(path) = address.strip_prefix(API_BASE) {
            book.api(request.method, path, &params, &request.body)
        } else {
            panic!("the stand-in has no answer for {}", request.url);
        };
        Ok(HttpResponse {
            status,
            headers: Vec::new(),
            body: body.to_string().into_bytes(),
        })
    }
}

/// A provider on `drive` whose checks run at the first poll after a
/// create, as they do outside a test.
fn provider_on(drive: &Arc<StandIn>) -> GoogleDriveProvider {
    let provider = provider_with(drive.clone());
    provider.twins.lock().expect("lock").wait = Some(Duration::ZERO);
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    provider
}

/// This device makes the folder `d` and the file `d/n.txt` in it, as
/// the first file of a new folder: the check of the file waits for the
/// check of its folder. `meanwhile` runs when the upload of the file
/// arrives at Drive, after every look of this device and before Drive
/// makes the file.
fn make_own_file(provider: &GoogleDriveProvider, drive: &Arc<StandIn>, meanwhile: Option<Hook>) {
    {
        let mut book = drive.book();
        book.ids.extend(["id-d".to_string(), "own".to_string()]);
        book.before_a_create = meanwhile;
    }
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("source");
    std::fs::write(&source, OWN_BYTES).expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("d/n.txt").expect("path"),
            op_id: OWN_OP.to_string(),
            precondition: RemotePrecondition::Absent,
        })
        .expect("session");
    match session.step(u64::MAX).expect("step") {
        TransferStep::Completed(outcome) => assert_eq!(outcome.remote_id.as_deref(), Some("own")),
        other => panic!("a small upload ends in one step, got {other:?}"),
    }
}

/// Where the feed gives the entry of the file of another device that
/// came first: before the echo of the own file, after it in its page,
/// or in a page after the check of the own file.
#[derive(Clone, Copy, Debug)]
enum Entry {
    BeforeTheEcho,
    AfterTheEcho,
    AfterTheCheck,
}

/// The file of another device under the name `n.txt` in `d`.
#[derive(Clone, Copy, Debug)]
enum Twin {
    None,
    /// Drive made it first, with these bytes.
    First(&'static [u8], Entry),
    /// Drive made it after the own file.
    Later,
}

type Change = (String, RemoteChangeKind, Option<String>);
type Cloud = (String, String, String, bool, Vec<u8>);

/// How an order of events ends.
#[derive(Debug, PartialEq)]
struct End {
    /// The changes for the engine of each of three polls, less the
    /// echoes of this device's own writes, which the engine drops by
    /// their tag and their content.
    polls: Vec<Vec<Change>>,
    /// The object that the maps bind `d/n.txt` to.
    bound: Option<String>,
    /// Every object under the root.
    cloud: Vec<Cloud>,
}

/// This device makes `d/n.txt` with `twin`. A poll reads the echo; then
/// `act` runs, before the check of the create; then two polls more,
/// the first one with the check. The answer holds how it ended and the
/// lists that were sent from the first poll on.
fn run(twin: Twin, act: impl FnOnce(&GoogleDriveProvider)) -> (End, usize) {
    run_with(twin, act, false)
}

/// [`run`], and with `stop` the daemon stops after the act and starts
/// again: what it stored comes back, the records of the checks and
/// the ids of the paths that its uploads made.
fn run_with(twin: Twin, act: impl FnOnce(&GoogleDriveProvider), stop: bool) -> (End, usize) {
    let drive = StandIn::new();
    let mut provider = provider_on(&drive);
    let meanwhile: Option<Hook> = match twin {
        Twin::First(bytes, entry) => Some(Box::new(move |book: &mut Book| {
            book.add("theirs", "n.txt", "id-d", false, bytes, "dev-y-op7");
            if let Entry::AfterTheCheck = entry {
                book.held.insert("theirs".to_string());
            }
        })),
        Twin::None | Twin::Later => None,
    };
    make_own_file(&provider, &drive, meanwhile);
    match twin {
        // The other device writes its file again.
        Twin::First(_, Entry::AfterTheEcho) => drive.book().changed("theirs"),
        Twin::Later => drive
            .book()
            .add("theirs", "n.txt", "id-d", false, OWN_BYTES, "dev-y-op7"),
        _ => {}
    }

    let lists = drive.lists();
    let mut cursor = "token".to_string();
    let mut polls = vec![poll(&provider, &mut cursor)];
    act(&provider);
    if stop {
        let mut stored = Vec::new();
        for change in provider.take_follow_up_changes() {
            match change {
                FollowUpChange::Started(record) => stored.push(record),
                FollowUpChange::Finished(record) => stored.retain(|held| held != &record),
            }
        }
        assert!(!stored.is_empty(), "the check of the file is owed");
        drop(provider);
        provider = provider_with(drive.clone());
        provider.twins.lock().expect("lock").wait = Some(Duration::ZERO);
        assert_eq!(provider.resume_follow_ups(stored), Vec::<String>::new());
        provider.restore_remote_ids(vec![
            RemoteIdentity {
                path: RemotePath::new("d").expect("path"),
                kind: RemoteEntryKind::Directory,
                id: "id-d".to_string(),
            },
            RemoteIdentity {
                path: RemotePath::new("d/n.txt").expect("path"),
                kind: RemoteEntryKind::File,
                id: "own".to_string(),
            },
        ]);
        provider.ensure_cloud_root("/Vapor").expect("ensure");
    }
    drive.book().held.clear();
    polls.push(poll(&provider, &mut cursor));
    polls.push(poll(&provider, &mut cursor));
    let end = End {
        polls,
        bound: provider
            .id_by_path
            .lock()
            .expect("lock")
            .get("d/n.txt")
            .cloned(),
        cloud: drive.cloud(),
    };
    (end, drive.lists() - lists)
}

/// One poll of the feed from `cursor`: the changes for the engine,
/// less the echoes of this device's own writes. The engine takes each
/// page, so the next poll reads from the cursor that the page gave.
fn poll(provider: &GoogleDriveProvider, cursor: &mut String) -> Vec<Change> {
    read_page(provider, cursor)
        .into_iter()
        .filter(|change| {
            !(change
                .op_id
                .as_deref()
                .is_some_and(|op| op.starts_with("dev-x-"))
                && change.id.as_deref() == Some("own"))
        })
        .map(|change| (change.path.as_str().to_string(), change.kind, change.id))
        .collect()
}

/// One poll of the feed from `cursor`, with every change in its page.
fn read_page(provider: &GoogleDriveProvider, cursor: &mut String) -> Vec<RemoteChange> {
    match provider.poll_changes(Some(cursor), 100).expect("poll") {
        ChangesPoll::Page(page) => {
            *cursor = page.next_cursor.clone();
            page.changes
        }
        other => panic!("expected a page, got {other:?}"),
    }
}

fn walk_of_d() -> Change {
    // A listing of the folder gives the engine the id at the path.
    ("d".to_string(), RemoteChangeKind::FolderMoved, None)
}

fn changed(id: &str) -> Change {
    (
        "d/n.txt".to_string(),
        RemoteChangeKind::CreatedOrModified,
        Some(id.to_string()),
    )
}

fn folder_d() -> Cloud {
    (
        "id-d".to_string(),
        "d".to_string(),
        ROOT.to_string(),
        false,
        Vec::new(),
    )
}

fn live(id: &str, bytes: &[u8]) -> Cloud {
    (
        id.to_string(),
        "n.txt".to_string(),
        "id-d".to_string(),
        false,
        bytes.to_vec(),
    )
}

fn in_the_trash(id: &str, bytes: &[u8]) -> Cloud {
    (
        id.to_string(),
        "n.txt".to_string(),
        "id-d".to_string(),
        true,
        bytes.to_vec(),
    )
}

fn nothing(_: &GoogleDriveProvider) {}

#[test]
fn the_echo_of_a_new_file_costs_no_list() {
    let (end, lists) = run(Twin::None, nothing);
    assert_eq!(
        end,
        End {
            polls: vec![vec![], vec![], vec![]],
            bound: Some("own".to_string()),
            cloud: vec![folder_d(), live("own", OWN_BYTES)],
        }
    );
    assert_eq!(
        lists, 2,
        "the name of the folder and the name of the file, one time each"
    );
}

#[test]
fn a_file_of_another_device_that_came_first_keeps_the_name() {
    for (entry, polls, lists) in [
        (
            Entry::BeforeTheEcho,
            vec![vec![changed("theirs")], vec![walk_of_d()], vec![]],
            5,
        ),
        (
            Entry::AfterTheEcho,
            vec![vec![changed("theirs")], vec![walk_of_d()], vec![]],
            4,
        ),
        (
            Entry::AfterTheCheck,
            vec![vec![], vec![changed("theirs"), walk_of_d()], vec![]],
            3,
        ),
    ] {
        let (end, sent) = run(Twin::First(OWN_BYTES, entry), nothing);
        assert_eq!(
            end,
            End {
                polls,
                bound: Some("theirs".to_string()),
                cloud: vec![
                    folder_d(),
                    live("theirs", OWN_BYTES),
                    in_the_trash("own", OWN_BYTES)
                ],
            },
            "{entry:?}"
        );
        assert_eq!(sent, lists, "{entry:?}");
    }
}

#[test]
fn a_file_of_another_device_that_came_later_leaves_the_name_to_this_one() {
    let (end, lists) = run(Twin::Later, nothing);
    assert_eq!(
        end,
        End {
            polls: vec![vec![], vec![], vec![]],
            bound: Some("own".to_string()),
            cloud: vec![
                folder_d(),
                live("own", OWN_BYTES),
                live("theirs", OWN_BYTES)
            ],
        }
    );
    assert_eq!(lists, 3);
}

const OTHER_BYTES: &[u8] = b"made on another device";
const EDITED: &[u8] = b"edited on this device";

/// The next save of the file on this device, over the content that it
/// synced: the id of the object that it wrote, or how it failed.
fn save(provider: &GoogleDriveProvider) -> Result<Option<String>, ProviderErrorKind> {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("source");
    std::fs::write(&source, EDITED).expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("d/n.txt").expect("path"),
            op_id: "dev-x-op2".to_string(),
            precondition: RemotePrecondition::HashEquals(md5_hex_of_bytes(OWN_BYTES)),
        })
        .map_err(|error| error.kind)?;
    match session.step(u64::MAX).map_err(|error| error.kind)? {
        TransferStep::Completed(outcome) => Ok(outcome.remote_id),
        other => panic!("a small upload ends in one step, got {other:?}"),
    }
}

/// The removal on this device of the file as it synced.
fn remove(provider: &GoogleDriveProvider) -> Result<DeleteOutcome, ProviderErrorKind> {
    let seen = RemoteEntry {
        path: RemotePath::new("d/n.txt").expect("path"),
        kind: RemoteEntryKind::File,
        size_bytes: OWN_BYTES.len() as u64,
        modified_at: SystemTime::UNIX_EPOCH,
        content_hash: Some(md5_hex_of_bytes(OWN_BYTES)),
        op_id: Some(OWN_OP.to_string()),
        id: Some("own".to_string()),
        tag_is_of_a_move: false,
    };
    provider
        .delete(&seen.path, "dev-x-op3", Some(&seen))
        .map_err(|error| error.kind)
}

#[test]
fn an_edit_here_before_the_check_writes_into_the_object_that_a_lookup_finds() {
    for (twin, written, polls, cloud, lists) in [
        (
            Twin::None,
            Ok(Some("own".to_string())),
            vec![vec![], vec![], vec![]],
            vec![folder_d(), live("own", EDITED)],
            6,
        ),
        (
            Twin::First(OWN_BYTES, Entry::AfterTheCheck),
            Ok(Some("theirs".to_string())),
            vec![vec![], vec![changed("theirs")], vec![]],
            vec![folder_d(), live("theirs", EDITED), live("own", OWN_BYTES)],
            3,
        ),
        (
            Twin::First(OTHER_BYTES, Entry::AfterTheCheck),
            Err(ProviderErrorKind::PreconditionFailed),
            vec![vec![], vec![changed("theirs")], vec![]],
            vec![
                folder_d(),
                live("theirs", OTHER_BYTES),
                live("own", OWN_BYTES),
            ],
            3,
        ),
    ] {
        let saved = Mutex::new(None);
        let (end, sent) = run(twin, |provider| {
            *saved.lock().expect("lock") = Some(save(provider));
        });
        assert_eq!(saved.into_inner().expect("lock"), Some(written), "{twin:?}");
        let bound = match twin {
            Twin::None => "own",
            _ => "theirs",
        };
        assert_eq!(
            end,
            End {
                polls,
                bound: Some(bound.to_string()),
                cloud,
            },
            "{twin:?}"
        );
        assert_eq!(sent, lists, "{twin:?}");
    }
}

#[test]
fn a_removal_here_before_the_check_takes_out_only_the_object_that_was_seen() {
    for (twin, outcome, polls, bound, cloud, lists) in [
        (
            Twin::None,
            DeleteOutcome::Removed,
            vec![vec![], vec![], vec![]],
            None,
            vec![folder_d(), in_the_trash("own", OWN_BYTES)],
            4,
        ),
        (
            Twin::First(OWN_BYTES, Entry::AfterTheCheck),
            DeleteOutcome::NotAsSeen,
            vec![vec![], vec![changed("theirs"), walk_of_d()], vec![]],
            Some("theirs".to_string()),
            vec![
                folder_d(),
                live("theirs", OWN_BYTES),
                in_the_trash("own", OWN_BYTES),
            ],
            5,
        ),
        (
            Twin::First(OTHER_BYTES, Entry::AfterTheCheck),
            DeleteOutcome::NotAsSeen,
            vec![vec![], vec![changed("theirs")], vec![]],
            Some("theirs".to_string()),
            vec![
                folder_d(),
                live("theirs", OTHER_BYTES),
                live("own", OWN_BYTES),
            ],
            4,
        ),
    ] {
        let removed = Mutex::new(None);
        let (end, sent) = run(twin, |provider| {
            *removed.lock().expect("lock") = Some(remove(provider));
        });
        assert_eq!(
            removed.into_inner().expect("lock"),
            Some(Ok(outcome)),
            "{twin:?}"
        );
        assert_eq!(
            end,
            End {
                polls,
                bound,
                cloud
            },
            "{twin:?}"
        );
        assert_eq!(sent, lists, "{twin:?}");
    }
}

#[test]
fn a_stop_between_the_echo_and_the_check_ends_as_with_no_stop() {
    // The binding of a path lives in memory and goes with the stop. The
    // record of the check and the id of the path are stored with the
    // outcome of the upload, and come back at the start.
    for twin in [Twin::None, Twin::First(OWN_BYTES, Entry::AfterTheCheck)] {
        let (without, _) = run(twin, nothing);
        let (with, _) = run_with(twin, nothing, true);
        assert_eq!(with, without, "{twin:?}");
    }
}

/// This device makes `d/n.txt`, and `moved` gives the object another
/// name or another place in the cloud before the feed gives it. The
/// feed gives the entry of the object before the check of its create,
/// or with `held` after it. The answer holds every change of three
/// polls, the lists that were sent from the first poll on, and the
/// provider.
fn moved_before_its_first_entry(
    moved: impl FnOnce(&mut Object),
    held: bool,
) -> (Vec<Vec<Change>>, usize, GoogleDriveProvider) {
    let drive = StandIn::new();
    let provider = provider_on(&drive);
    make_own_file(&provider, &drive, None);
    {
        let mut book = drive.book();
        moved(book.object("own").expect("the own file"));
        book.changed("own");
        if held {
            book.held.insert("own".to_string());
        }
    }
    let lists = drive.lists();
    let mut cursor = "token".to_string();
    let mut polls = Vec::new();
    for _ in 0..3 {
        let changes = read_page(&provider, &mut cursor)
            .into_iter()
            .map(|change| (change.path.as_str().to_string(), change.kind, change.id))
            .collect();
        polls.push(changes);
        drive.book().held.clear();
    }
    (polls, drive.lists() - lists, provider)
}

/// The changes of three polls, with `change` in the first one, or in
/// the second one when the feed `held` the entry until the check.
fn in_its_poll(change: Change, held: bool) -> Vec<Vec<Change>> {
    let mut polls = vec![Vec::new(), Vec::new(), Vec::new()];
    polls[usize::from(held)].push(change);
    polls
}

#[test]
fn a_rename_in_the_cloud_before_the_first_entry_of_a_new_file_is_a_move() {
    for held in [false, true] {
        let (polls, lists, provider) =
            moved_before_its_first_entry(|object| object.name = "m.txt".to_string(), held);
        let moved = (
            "d/m.txt".to_string(),
            RemoteChangeKind::Moved {
                from: RemotePath::new("d/n.txt").expect("path"),
                entry_kind: RemoteEntryKind::File,
            },
            Some("own".to_string()),
        );
        assert_eq!(polls, in_its_poll(moved, held), "held: {held}");
        assert_eq!(
            lists, 3,
            "the name of the folder, the name of the file, and the new name, one time each; held: {held}"
        );
        assert_eq!(
            provider.id_by_path.lock().expect("lock").get("d/m.txt"),
            Some(&"own".to_string()),
            "held: {held}"
        );
    }
}

#[test]
fn a_new_file_moved_out_of_the_root_before_its_first_entry_is_removed_here() {
    for held in [false, true] {
        let (polls, lists, provider) =
            moved_before_its_first_entry(|object| object.parent = "root".to_string(), held);
        let removed = (
            "d/n.txt".to_string(),
            RemoteChangeKind::Removed,
            Some("own".to_string()),
        );
        assert_eq!(polls, in_its_poll(removed, held), "held: {held}");
        assert_eq!(
            lists, 2,
            "the name of the folder and the name of the file; held: {held}"
        );
        // A check after the entry keeps no place for the object: the
        // feed gave it already.
        assert_eq!(
            provider.path_by_id.lock().expect("lock").get("own"),
            None,
            "held: {held}"
        );
    }
}

#[test]
fn an_object_of_another_device_that_left_the_name_is_no_move() {
    // The other device made `d/n.txt` first and gave its object
    // another name before the feed gave it. Only the object of the
    // create of this device had the place of the create.
    let drive = StandIn::new();
    let provider = provider_on(&drive);
    make_own_file(
        &provider,
        &drive,
        Some(Box::new(|book: &mut Book| {
            book.add("theirs", "n.txt", "id-d", false, OTHER_BYTES, "dev-y-op7");
        })),
    );
    {
        let mut book = drive.book();
        book.object("theirs").expect("their file").name = "m.txt".to_string();
        book.changed("theirs");
    }
    let mut cursor = "token".to_string();
    let polls: Vec<Vec<Change>> = (0..3).map(|_| poll(&provider, &mut cursor)).collect();
    let created = (
        "d/m.txt".to_string(),
        RemoteChangeKind::CreatedOrModified,
        Some("theirs".to_string()),
    );
    assert_eq!(polls, vec![vec![created], vec![], vec![]]);
    let id_by_path = provider.id_by_path.lock().expect("lock");
    assert_eq!(id_by_path.get("d/n.txt"), Some(&"own".to_string()));
    assert_eq!(id_by_path.get("d/m.txt"), Some(&"theirs".to_string()));
}
