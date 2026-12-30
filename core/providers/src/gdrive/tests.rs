//! Offline Google Drive provider tests over the scripted transport.

use std::sync::{Arc, Mutex};

use super::*;
use crate::http::{HttpTransportError, ScriptedHttpTransport};
use vapor_platform::{InMemorySecretStore, SecretStore};
use vapor_shared::ProviderErrorKind;

mod deletions;
mod echoes;
mod folders;
mod landing;
mod late_writes;
mod moves;
mod root_twins;
mod twins;

fn provider_with(transport: Arc<dyn HttpTransport>) -> GoogleDriveProvider {
    let secrets = InMemorySecretStore::new();
    secrets
        .set(
            "auth.default.gdrive.token",
            &format!(
                r#"{{"accessToken":"ya29.test","refreshToken":"1//rt","expiresAtMs":{}}}"#,
                // Far future so no refresh fires unless a test wants it.
                u64::MAX / 2
            ),
        )
        .expect("seed tokens");
    let provider = GoogleDriveProvider::new(
        GdriveConfig {
            client_id: "client".to_string(),
            client_secret: None,
            profile_id: "default".to_string(),
        },
        Arc::new(secrets),
        transport,
    );
    // The check of a new name runs at the first poll after its create,
    // and it sends requests. A test that makes a file and polls for
    // another reason must not script them: the check runs only where a
    // test sets this wait to nothing.
    provider.twins.lock().expect("lock").wait = Some(Duration::from_secs(3_600));
    // The same for the folders of a write that landed ([`landing`]).
    provider.landings.ask(false);
    provider
}

/// The hash that the engine plans for an upload to Drive: the MD5 of
/// the file as it is now. A source that is not there has the hash of
/// no bytes, for the tests that never come to read it.
fn planned_hash(source: &std::path::Path) -> PlannedHash {
    PlannedHash::new(md5_hex_of_bytes(&std::fs::read(source).unwrap_or_default()))
        .expect("an MD5 in hex")
}

fn ensured_provider(transport: Arc<ScriptedHttpTransport>) -> GoogleDriveProvider {
    // ensure: find "Vapor" under root (exists).
    transport.push_response(
        200,
        r#"{"files":[{"id":"root-folder","name":"Vapor","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    let provider = provider_with(transport);
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    provider
}

#[test]
fn the_root_ancestry_holds_the_id_of_each_folder_on_the_way_to_the_root() {
    let folder = |id: &str, name: &str| {
        format!(
            r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder"}}]}}"#
        )
    };
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with(transport.clone());
    assert!(provider.root_ancestry().is_empty(), "no walk was made yet");

    // The first contact makes the folder that is missing.
    transport.push_response(200, folder("id-vapor", "Vapor"));
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"id":"id-docs"}"#);
    provider.ensure_cloud_root("/Vapor/Docs").expect("ensure");
    assert_eq!(provider.root_ancestry(), ["id-vapor", "id-docs"]);

    // A later check of the root reads the chain again. The root is
    // another folder now: the chain follows it.
    transport.push_response(200, folder("id-vapor", "Vapor"));
    transport.push_response(200, folder("id-docs-2", "Docs"));
    assert_eq!(
        provider.root_identity("/Vapor/Docs").expect("identity"),
        Some("id-docs-2".to_string())
    );
    assert_eq!(provider.root_ancestry(), ["id-vapor", "id-docs-2"]);
    let requests = transport.recorded_requests().len();
    let _ = provider.root_ancestry();
    assert_eq!(
        transport.recorded_requests().len(),
        requests,
        "the ancestry is read from memory"
    );
}

#[test]
fn a_take_of_the_cloud_root_walks_to_it_and_never_makes_a_folder() {
    let folder = |id: &str, name: &str| {
        format!(
            r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder"}}]}}"#
        )
    };
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with(transport.clone());

    // `Docs` is not in `Vapor`: the walk ends there, with no create.
    transport.push_response(200, folder("id-vapor", "Vapor"));
    transport.push_response(200, r#"{"files":[]}"#);
    let error = provider
        .take_cloud_root("/Vapor/Docs", None)
        .expect_err("no folder to take");
    assert_eq!(error.kind, ProviderErrorKind::NotFound);
    let requests = transport.recorded_requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests.iter().all(|request| request.method == "GET"),
        "a take sends no create: {requests:?}"
    );
    assert!(provider.root_id.lock().expect("lock").is_none());

    // The folders are there: the provider works in the last one.
    transport.push_response(200, folder("id-vapor", "Vapor"));
    transport.push_response(200, folder("id-docs", "Docs"));
    assert_eq!(
        provider
            .take_cloud_root("/Vapor/Docs", Some("id-docs"))
            .expect("take"),
        Some("id-docs".to_string()),
        "the identity of the folder taken is its id"
    );
    assert_eq!(
        provider.root_id.lock().expect("lock").as_deref(),
        Some("id-docs")
    );
    assert_eq!(provider.root_ancestry(), ["id-vapor", "id-docs"]);

    // Another folder has the path now: the take answers with its id,
    // and the provider keeps the root that it works in.
    transport.push_response(200, folder("id-vapor", "Vapor"));
    transport.push_response(200, folder("id-other", "Docs"));
    assert_eq!(
        provider
            .take_cloud_root("/Vapor/Docs", Some("id-docs"))
            .expect("take"),
        Some("id-other".to_string())
    );
    assert_eq!(
        provider.root_id.lock().expect("lock").as_deref(),
        Some("id-docs"),
        "a folder with another id is not taken"
    );
}

/// A provider whose cloud root is `/Work/Vapor`: the folder `Work`
/// (`id-work`) at the top of My Drive (`my-drive`), and `Vapor`
/// (`id-vapor`) in it.
fn provider_with_a_root_two_folders_deep(
    transport: &Arc<ScriptedHttpTransport>,
) -> GoogleDriveProvider {
    transport.push_response(200, folder_listed("id-work", "Work", "my-drive"));
    transport.push_response(200, folder_listed("id-vapor", "Vapor", "id-work"));
    let provider = provider_with(transport.clone());
    provider.ensure_cloud_root("/Work/Vapor").expect("ensure");
    provider
}

/// Whether one poll whose answer holds `changes` reports that the
/// root may have moved, and how many requests the poll sent.
fn root_report(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    changes: &str,
) -> (bool, usize) {
    let before = transport.recorded_requests().len();
    transport.push_response(
        200,
        format!(r#"{{"newStartPageToken":"next","changes":[{changes}]}}"#),
    );
    let ChangesPoll::Page(page) = provider.poll_changes(Some("token"), 100).expect("poll") else {
        panic!("expected a page");
    };
    (
        page.root_changed,
        transport.recorded_requests().len() - before,
    )
}

#[test]
fn the_feed_reports_each_change_that_can_move_the_cloud_root() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_root_two_folders_deep(&transport);
    let trashed = |id: &str, name: &str, parent: &str| {
        format!(
            r#"{{"fileId":"{id}","file":{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["{parent}"],"trashed":true}}}}"#
        )
    };

    // An entry of the root or of a folder above it that is where the
    // walk found it (a change of its time) is no report, and it costs
    // no lookup.
    assert_eq!(
        root_report(
            &provider,
            &transport,
            &format!(
                "{},{}",
                folder_entry("id-vapor", "Vapor", "id-work"),
                folder_entry("id-work", "Work", "my-drive")
            )
        ),
        (false, 1)
    );
    // A file that changed in the root is no report either.
    let file_in_the_root = r#"{"fileId":"f1","file":{"id":"f1","name":"a.txt","mimeType":"text/plain","size":"1","md5Checksum":"h1","parents":["id-vapor"]}}"#;
    transport.push_response(
        200,
        r#"{"newStartPageToken":"next","changes":[FILE]}"#.replace("FILE", file_in_the_root),
    );
    // The lookup of its name.
    transport.push_response(
        200,
        r#"{"files":[{"id":"f1","name":"a.txt","mimeType":"text/plain","parents":["id-vapor"]}]}"#,
    );
    let ChangesPoll::Page(page) = provider.poll_changes(Some("token"), 100).expect("poll") else {
        panic!("expected a page");
    };
    assert!(!page.root_changed);
    assert_eq!(page.changes.len(), 1, "the change of the file");

    for (what, entry) in [
        (
            "the root renamed",
            folder_entry("id-vapor", "Vapor old", "id-work"),
        ),
        (
            "the root moved",
            folder_entry("id-vapor", "Vapor", "id-elsewhere"),
        ),
        (
            "the root in the trash",
            trashed("id-vapor", "Vapor", "id-work"),
        ),
        (
            "the root removed",
            r#"{"fileId":"id-vapor","removed":true}"#.to_string(),
        ),
        (
            "the folder above renamed",
            folder_entry("id-work", "Work old", "my-drive"),
        ),
        (
            "the folder above in the trash",
            trashed("id-work", "Work", "my-drive"),
        ),
    ] {
        assert_eq!(
            root_report(&provider, &transport, &entry),
            (true, 1),
            "{what}"
        );
    }
}

#[test]
fn the_feed_reports_an_object_that_takes_the_name_and_place_of_a_folder_of_the_root_path() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_root_two_folders_deep(&transport);
    let now = SystemTime::now();

    // A lookup of the path could find either one of two objects under
    // one name. The change names the top of My Drive by its own id.
    for (what, entry) in [
        (
            "a folder Vapor next to the root",
            folder_entry_made("id-twin", "Vapor", "id-work", now),
        ),
        (
            "a folder Work next to the folder above",
            folder_entry_made("id-twin-2", "Work", "my-drive", now),
        ),
    ] {
        assert_eq!(
            root_report(&provider, &transport, &entry),
            (true, 1),
            "{what}"
        );
    }
    // What a lookup of the path never finds is no report.
    for (what, entry) in [
        (
            "a folder Vapor in the trash",
            r#"{"fileId":"id-gone","file":{"id":"id-gone","name":"Vapor","mimeType":"application/vnd.google-apps.folder","parents":["id-work"],"trashed":true}}"#.to_string(),
        ),
        (
            "a Google document named Vapor",
            r#"{"fileId":"id-doc","file":{"id":"id-doc","name":"Vapor","mimeType":"application/vnd.google-apps.document","parents":["id-work"]}}"#.to_string(),
        ),
    ] {
        assert_eq!(
            root_report(&provider, &transport, &entry),
            (false, 1),
            "{what}"
        );
    }
    // Nor is a new folder Vapor in the root. It is a folder for the
    // engine to walk, and its name gets the one look of a new name.
    assert_eq!(
        root_report(
            &provider,
            &transport,
            &folder_entry_made("id-inside", "Vapor", "id-vapor", now)
        ),
        (false, 2),
        "a folder Vapor in the root"
    );
}

#[test]
fn an_object_in_a_folder_above_the_root_is_outside_with_no_request() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_root_two_folders_deep(&transport);
    let file = |id: &str, parent: &str| {
        format!(
            r#"{{"fileId":"{id}","file":{{"id":"{id}","name":"notes.txt","mimeType":"text/plain","size":"3","md5Checksum":"h","parents":["{parent}"]}}}}"#
        )
    };
    // A file and a folder at the top of My Drive, and a file in the
    // folder that holds the root: the walk up meets a folder on the
    // way to the root, and no root.
    for (what, entry) in [
        ("a file at the top of My Drive", file("f1", "my-drive")),
        ("a file next to the root", file("f2", "id-work")),
        (
            "a folder at the top of My Drive",
            folder_entry_made("d1", "Photos", "my-drive", SystemTime::now()),
        ),
    ] {
        assert_eq!(
            poll_the_feed(&provider, &transport, &entry, &[]),
            vec![],
            "{what}"
        );
        assert_eq!(
            transport
                .recorded_requests()
                .iter()
                .filter(|request| request.url.contains("/files/"))
                .count(),
            0,
            "{what}: no folder is read"
        );
    }
}

#[test]
fn a_root_that_the_first_contact_made_knows_the_id_of_the_top_of_my_drive() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"id":"made-vapor","parents":["my-drive"]}"#);
    let provider = provider_with(transport.clone());
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    // Drive gives the parents of a folder that it makes only when the
    // request asks for them.
    let made = &transport.recorded_requests()[1].url;
    assert!(made.contains("fields=id,parents"), "{made}");

    let twin = folder_entry_made("id-twin", "Vapor", "my-drive", SystemTime::now());
    assert_eq!(root_report(&provider, &transport, &twin), (true, 1));
}

#[test]
fn a_page_of_the_feed_says_that_more_follow_when_drive_gives_a_next_page_token() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_root_two_folders_deep(&transport);
    let page = |cursor: &str, answer: &str| {
        transport.push_response(200, answer.to_string());
        match provider.poll_changes(Some(cursor), 100).expect("poll") {
            ChangesPoll::Page(page) => page,
            ChangesPoll::CursorExpired => panic!("expected a page"),
        }
    };

    // The changes of a page that are outside the root do not reach the
    // engine, so the length of the page cannot say that more follow.
    let first = page("page-1", r#"{"nextPageToken":"page-2","changes":[]}"#);
    assert!(first.has_more);
    assert_eq!(first.next_cursor, "page-2");
    let last = page("page-2", r#"{"newStartPageToken":"page-3","changes":[]}"#);
    assert!(!last.has_more);
}

/// A transport that runs `hook` before it answers the first request
/// after the hook is set.
struct HookedTransport {
    inner: Arc<ScriptedHttpTransport>,
    hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl HttpTransport for HookedTransport {
    fn execute(
        &self,
        request: crate::http::HttpRequest,
    ) -> Result<crate::http::HttpResponse, crate::http::HttpTransportError> {
        let hook = self.hook.lock().expect("the hook").take();
        if let Some(hook) = hook {
            hook();
        }
        self.inner.execute(request)
    }
}

#[test]
fn a_walk_of_the_root_path_that_ends_after_a_later_one_keeps_what_the_later_one_found() {
    let inner = Arc::new(ScriptedHttpTransport::new());
    let transport = Arc::new(HookedTransport {
        inner: inner.clone(),
        hook: Mutex::new(None),
    });
    inner.push_response(200, folder_listed("id-work", "Work", "my-drive"));
    inner.push_response(200, folder_listed("id-vapor", "Vapor", "id-work"));
    let provider = Arc::new(provider_with(transport.clone()));
    provider.ensure_cloud_root("/Work/Vapor").expect("ensure");

    // A walk reads the path before the folder above the root is
    // replaced, and ends after a walk that started later. The engine
    // gave up on the first one, and only the later one is right.
    let later = Arc::downgrade(&provider);
    *transport.hook.lock().expect("the hook") = Some(Box::new(move || {
        let provider = later.upgrade().expect("the provider");
        provider
            .root_identity("/Work/Vapor")
            .expect("the later walk");
    }));
    inner.push_response(200, folder_listed("id-work-2", "Work", "my-drive"));
    inner.push_response(200, folder_listed("id-vapor", "Vapor", "id-work-2"));
    // The later walk reads the account of the sign-in, and the first
    // one has no need to.
    inner.push_response(200, r#"{"user":{"permissionId":"account-of-two-walks"}}"#);
    inner.push_response(200, folder_listed("id-work", "Work", "my-drive"));
    inner.push_response(200, folder_listed("id-vapor", "Vapor", "id-work"));
    provider
        .root_identity("/Work/Vapor")
        .expect("the first walk");

    assert_eq!(provider.root_ancestry(), ["id-work-2", "id-vapor"]);
}

#[test]
fn the_endpoint_of_a_request_in_the_log_has_no_id_and_no_query() {
    for (url, endpoint) in [
        (
            format!(
                "{API_BASE}/files?q=%27root%27%20in%20parents%20and%20name%20%3D%20%27Taxes%27"
            ),
            "drive/v3/files",
        ),
        (
            format!("{API_BASE}/files/1AbC-secret_id?fields=id"),
            "drive/v3/files/{id}",
        ),
        (
            format!("{API_BASE}/files/1AbC/revisions/0Xy?alt=media"),
            "drive/v3/files/{id}/revisions/{id}",
        ),
        (
            format!("{API_BASE}/changes?pageToken=123&pageSize=100"),
            "drive/v3/changes",
        ),
        (
            format!("{API_BASE}/changes/startPageToken"),
            "drive/v3/changes/startPageToken",
        ),
        (
            format!("{UPLOAD_BASE}/files?uploadType=resumable&upload_id=session-secret"),
            "upload/drive/v3/files",
        ),
    ] {
        assert_eq!(endpoint_for_log(&url), endpoint, "{url}");
    }
}

#[test]
fn ensure_creates_missing_folder_chain() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    // "Vapor" missing under root → create; "Docs" missing → create.
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"id":"created-vapor"}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"id":"created-docs"}"#);

    let provider = provider_with(transport.clone());
    provider
        .ensure_cloud_root("/Vapor/Docs")
        .expect("ensure creates the chain");

    let requests = transport.recorded_requests();
    assert_eq!(requests.len(), 4);
    assert!(requests[1].url.contains("/files?fields=id"));
    let create_body: serde_json::Value =
        serde_json::from_slice(&requests[1].body).expect("json body");
    assert_eq!(create_body["name"], "Vapor");
    assert_eq!(
        create_body["mimeType"],
        "application/vnd.google-apps.folder"
    );
    // Auth header present, token never in the URL.
    assert!(
        requests[0]
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value.starts_with("Bearer ")),
    );
}

#[test]
fn enumerate_maps_files_with_op_ids_and_hashes() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        r#"{"files":[
            {"id":"f1","name":"report.md","mimeType":"text/markdown","size":"42",
             "md5Checksum":"abc123","appProperties":{"vaporOpId":"dev-op7"},
             "modifiedTime":"2026-07-06T12:30:00.000Z"},
            {"id":"d1","name":"sub","mimeType":"application/vnd.google-apps.folder"}
        ]}"#,
    );

    let entries = provider.enumerate(&RemotePath::root()).expect("enumerate");
    assert_eq!(entries.len(), 2);
    let file = entries
        .iter()
        .find(|e| e.path.as_str() == "report.md")
        .expect("file");
    assert_eq!(file.kind, RemoteEntryKind::File);
    assert_eq!(file.size_bytes, 42);
    assert_eq!(file.content_hash.as_deref(), Some("abc123"));
    assert_eq!(file.op_id.as_deref(), Some("dev-op7"));
    assert!(file.modified_at > SystemTime::UNIX_EPOCH);
    let folder = entries
        .iter()
        .find(|e| e.path.as_str() == "sub")
        .expect("folder");
    assert_eq!(folder.kind, RemoteEntryKind::Directory);
    // Each entry carries the id that stays with its object.
    assert_eq!(file.id.as_deref(), Some("f1"));
    assert_eq!(folder.id.as_deref(), Some("d1"));
}

/// Drive says `NotFound` about its own objects. A local file that is gone has
/// another answer, and no request makes a folder for it or sends anything.
#[test]
fn an_upload_whose_file_is_gone_says_that_the_file_changed() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let before = transport.recorded_requests().len();
    transport.push_response(200, r#"{"files":[]}"#);
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("gone.txt");
    std::fs::write(&source, b"planned").expect("the file");
    let planned_hash = planned_hash(&source);
    std::fs::remove_file(&source).expect("the file leaves");

    let refused = provider.begin_upload(UploadRequest {
        folder_known: None,
        planned_hash,
        local_source: source,
        remote_path: RemotePath::new("new/gone.txt").expect("path"),
        op_id: "dev-op1".to_string(),
        precondition: RemotePrecondition::Absent,
    });
    let error = refused.err().expect("nothing to send");
    assert_eq!(error.kind, vapor_shared::ProviderErrorKind::SourceChanged);
    let after = transport.recorded_requests().split_off(before);
    assert!(after.iter().all(|request| request.method == "GET"));
}

#[test]
fn small_upload_goes_multipart_and_reports_the_drive_md5() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    // resolve target (absent) → parent is root → multipart create.
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"id":"new-file","md5Checksum":"served-md5"}"#);

    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("small.txt");
    std::fs::write(&source, b"small payload").expect("seed");

    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("small.txt").expect("path"),
            op_id: "dev-op1".to_string(),
            precondition: RemotePrecondition::Absent,
        })
        .expect("session");
    let outcome = match session.step(u64::MAX).expect("step") {
        TransferStep::Completed(outcome) => outcome,
        other => panic!("small upload completes in one step, got {other:?}"),
    };
    assert_eq!(outcome.content_hash, "served-md5");
    assert_eq!(
        outcome.remote_id.as_deref(),
        Some("new-file"),
        "the engine stores the id of the object it wrote"
    );

    let requests = transport.recorded_requests();
    let upload = requests.last().expect("upload request");
    assert!(upload.url.contains("uploadType=multipart"));
    let body = String::from_utf8_lossy(&upload.body);
    assert!(
        body.contains("vaporOpId"),
        "op-id must ride in appProperties"
    );
    assert!(body.contains("small payload"));
}

#[test]
fn multipart_upload_reverifies_hash_precondition_and_aborts_on_drift() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    // resolve the target: it exists with the hash we planned against.
    transport.push_response(
        200,
        r#"{"files":[{"id":"victim","name":"doc.txt","mimeType":"text/plain","md5Checksum":"orig-md5","size":"5"}]}"#,
    );
    // The pre-commit re-stat sees a different hash: the remote moved under us
    // between planning and the (possibly long-deferred) commit.
    transport.push_response(
        200,
        r#"{"id":"victim","name":"doc.txt","mimeType":"text/plain","md5Checksum":"raced-md5","size":"7"}"#,
    );

    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("doc.txt");
    std::fs::write(&source, b"local").expect("seed");

    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("doc.txt").expect("path"),
            op_id: "dev-op-race".to_string(),
            precondition: RemotePrecondition::HashEquals("orig-md5".to_string()),
        })
        .expect("session opens: planning-time hash still matched");

    let error = session.step(u64::MAX).expect_err("commit must be refused");
    assert_eq!(error.kind, ProviderErrorKind::PreconditionFailed);

    // The committing multipart request must never have gone out: the last
    // wire call is the read-only re-stat, not a PATCH.
    let requests = transport.recorded_requests();
    let last = requests.last().expect("at least the re-stat ran");
    assert!(
        last.url.contains("files/victim") && !last.url.contains("uploadType=multipart"),
        "expected the re-stat GET to be the final call, got {}",
        last.url
    );
    assert!(
        !requests
            .iter()
            .any(|r| r.url.contains("uploadType=multipart")),
        "no multipart commit may be issued once the precondition drifts"
    );
}

/// The answer of a move was lost, and Drive made it. An upload that found the
/// object under the old name does not write into it: another file has it now.
/// When somebody else renamed the file, the save goes along with it, also when
/// this device moved the file before.
#[test]
fn an_upload_does_not_write_into_an_object_that_a_move_of_this_device_took() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let path = |name: &str| RemotePath::new(name).expect("path");
    for (tag_before, moved_by, refused) in [
        ("dev-op1", "dev-op-move", true),
        ("dev-op1", "another-op7", false),
        ("dev-op-move", "dev-op-move", false),
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let named = r#"{"files":[{"id":"x","name":"doc.txt","mimeType":"text/plain","md5Checksum":"m-old","size":"5","parents":["root-folder"]}]}"#;
        transport.push_response(200, named);
        transport.push_response(200, r#"{"files":[]}"#);
        transport.push_transport_error("the connection broke");
        provider
            .move_object(
                &path("doc.txt"),
                &path("doc.copy"),
                "dev-op-move",
                None,
                None,
            )
            .expect_err("no answer");

        // The provider knows the id by now, and asks for the object. When that has the
        // tag of the move with no answer, it asks one more time.
        let at_the_old_name = format!(
            r#"{{"id":"x","name":"doc.txt","mimeType":"text/plain","md5Checksum":"m-old","size":"5","parents":["root-folder"],"appProperties":{{"vaporOpId":"{tag_before}"}}}}"#
        );
        if tag_before == "dev-op-move" {
            transport.push_response(200, at_the_old_name.clone());
        }
        transport.push_response(200, at_the_old_name);
        transport.push_response(
            200,
            format!(
                r#"{{"id":"x","name":"doc.copy","mimeType":"text/plain","md5Checksum":"m-old","size":"5","parents":["root-folder"],"appProperties":{{"vaporOpId":"{moved_by}"}}}}"#
            ),
        );
        transport.push_response(200, r#"{"id":"x","md5Checksum":"m-new"}"#);
        let mut session = provider
            .begin_upload(an_upload_into(
                &scratch,
                "doc.txt",
                None,
                RemotePrecondition::HashEquals("m-old".to_string()),
            ))
            .expect("the look still shows the old name");
        let step = session.step(u64::MAX);
        let sent = transport
            .recorded_requests()
            .iter()
            .any(|request| request.url.contains("uploadType=multipart"));
        assert_eq!(sent, !refused, "{tag_before}, then {moved_by}");
        assert_eq!(
            step.err().map(|error| error.kind),
            refused.then_some(ProviderErrorKind::PreconditionFailed),
            "{tag_before}, then {moved_by}"
        );
    }
}

#[test]
fn resumable_upload_reverifies_hash_precondition_before_the_final_chunk() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    // resolve the target: exists with the planned hash.
    transport.push_response(
        200,
        r#"{"files":[{"id":"big-victim","name":"big.bin","mimeType":"application/octet-stream","md5Checksum":"orig-md5","size":"5"}]}"#,
    );
    // initiate resumable session.
    transport.push_response_with_headers(
        200,
        "",
        vec![(
            "Location".to_string(),
            "https://upload.example/session-race".to_string(),
        )],
    );
    transport.push_response(308, ""); // first chunk accepted
    // Re-stat right before the final chunk observes a drifted hash.
    transport.push_response(
        200,
        r#"{"id":"big-victim","name":"big.bin","mimeType":"application/octet-stream","md5Checksum":"raced-md5","size":"9"}"#,
    );

    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("big.bin");
    std::fs::write(
        &source,
        vec![7_u8; (SIMPLE_UPLOAD_MAX_BYTES + CHUNK_GRANULARITY) as usize],
    )
    .expect("seed");

    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("big.bin").expect("path"),
            op_id: "dev-op-race2".to_string(),
            precondition: RemotePrecondition::HashEquals("orig-md5".to_string()),
        })
        .expect("session opens");

    // Initiation + first chunk proceed; only the final chunk trips the guard.
    assert!(matches!(
        session.step(SIMPLE_UPLOAD_MAX_BYTES).expect("initiate"),
        TransferStep::Progressed { .. }
    ));
    assert!(matches!(
        session.step(SIMPLE_UPLOAD_MAX_BYTES).expect("chunk 1"),
        TransferStep::Progressed { .. }
    ));
    let error = session
        .step(u64::MAX)
        .expect_err("final chunk must be refused");
    assert_eq!(error.kind, ProviderErrorKind::PreconditionFailed);

    // The terminating chunk (whose Content-Range ends at total-1) must never
    // have gone out: the last wire call is the read-only re-stat GET.
    let requests = transport.recorded_requests();
    let terminating_range = format!("-{}/", SIMPLE_UPLOAD_MAX_BYTES + CHUNK_GRANULARITY - 1);
    assert!(
        !requests.iter().any(|r| r
            .headers
            .iter()
            .any(|(name, value)| name == "Content-Range" && value.contains(&terminating_range))),
        "the final committing chunk must not be sent after the precondition drifts"
    );
    let last = requests.last().expect("at least the re-stat ran");
    assert!(
        last.url.contains("files/big-victim"),
        "expected the re-stat GET to be the final call, got {}",
        last.url
    );
}

#[test]
fn a_resumable_upload_whose_final_answer_has_no_checksum_reports_the_hash_of_its_bytes() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, r#"{"files":[]}"#); // resolve absent
    transport.push_response_with_headers(
        200,
        "",
        vec![(
            "Location".to_string(),
            "https://upload.example/session-2".to_string(),
        )],
    );
    // Drive acknowledges only half of the first chunk, so the session
    // sends the rest of it again: those bytes are hashed one time.
    let half = SIMPLE_UPLOAD_MAX_BYTES / 2;
    transport.push_response_with_headers(
        308,
        "",
        vec![("Range".to_string(), format!("bytes=0-{}", half - 1))],
    );
    transport.push_response(308, ""); // the rest of the first chunk
    // What Drive answers when the session was opened without `fields`:
    // the default set, with no checksum and no modified time.
    transport.push_response(
        200,
        r#"{"kind":"drive#file","id":"big","name":"big.bin","mimeType":"application/octet-stream"}"#,
    );

    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("big.bin");
    let content: Vec<u8> = (0..(SIMPLE_UPLOAD_MAX_BYTES + CHUNK_GRANULARITY))
        .map(|index| (index % 251) as u8)
        .collect();
    std::fs::write(&source, &content).expect("seed");

    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("big.bin").expect("path"),
            op_id: "dev-op3".to_string(),
            precondition: RemotePrecondition::None,
        })
        .expect("session");
    let outcome = loop {
        match session.step(SIMPLE_UPLOAD_MAX_BYTES).expect("step") {
            TransferStep::Completed(outcome) => break outcome,
            TransferStep::Progressed { .. } => {}
        }
    };
    assert_eq!(
        outcome.content_hash,
        md5_hex_of_bytes(&content),
        "an empty hash in the sync index makes the next edit of the file impossible to upload"
    );
}

/// Writes other bytes into a file and leaves its size and its
/// modification time as they were: a save that no look at the size
/// and the time can see.
fn rewrite_unseen(path: &std::path::Path, offset: u64, bytes: &[u8]) {
    use std::io::Write;
    let time = std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .expect("the time of the file");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open");
    file.seek(std::io::SeekFrom::Start(offset)).expect("seek");
    file.write_all(bytes).expect("write");
    file.set_modified(time).expect("the time as it was");
}

/// The size of the chunks that the tests of the upload gate ask for.
const GATE_CHUNK: u64 = 4 * CHUNK_GRANULARITY;

/// A file of more than the largest upload of one request, where each
/// part of it has other bytes.
fn a_file_of_many_chunks(scratch: &tempfile::TempDir) -> (std::path::PathBuf, Vec<u8>) {
    let content: Vec<u8> = (0..(SIMPLE_UPLOAD_MAX_BYTES + CHUNK_GRANULARITY))
        .map(|index| (index % 251) as u8)
        .collect();
    let source = scratch.path().join("big.bin");
    std::fs::write(&source, &content).expect("seed");
    (source, content)
}

/// Opens the session of a new file of many chunks, planned as the file
/// is now.
fn an_open_chunked_upload(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    source: &std::path::Path,
) -> Box<dyn TransferSession> {
    transport.push_response(200, r#"{"files":[]}"#); // the name is free
    transport.push_response_with_headers(
        200,
        "",
        vec![(
            "Location".to_string(),
            "https://upload.example/session-gate".to_string(),
        )],
    );
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(source),
            local_source: source.to_path_buf(),
            remote_path: RemotePath::new("big.bin").expect("path"),
            op_id: "dev-op-gate".to_string(),
            precondition: RemotePrecondition::None,
        })
        .expect("session");
    assert!(matches!(
        session.step(GATE_CHUNK).expect("the session opens"),
        TransferStep::Progressed {
            bytes_transferred: 0
        }
    ));
    session
}

/// The chunks that went to an upload session: the range and the bytes
/// of each one.
fn chunks_sent(transport: &ScriptedHttpTransport) -> Vec<(String, Arc<Vec<u8>>)> {
    transport
        .recorded_requests()
        .into_iter()
        .filter(|request| request.method == "PUT")
        .map(|request| {
            let range = request
                .headers
                .iter()
                .find(|(name, _)| name == "Content-Range")
                .map(|(_, value)| value.clone())
                .unwrap_or_default();
            (range, request.body)
        })
        .collect()
}

/// What Drive holds after the chunks of a session: each chunk goes at
/// the offset of its range, over what was there.
fn what_drive_holds(sent: &[(String, Arc<Vec<u8>>)]) -> Vec<u8> {
    let mut held = Vec::new();
    for (range, bytes) in sent {
        let start: usize = range
            .trim_start_matches("bytes ")
            .split('-')
            .next()
            .and_then(|start| start.parse().ok())
            .expect("the start of a range");
        assert!(start <= held.len(), "a chunk left a gap: {range}");
        held.truncate(start);
        held.extend_from_slice(bytes);
    }
    held
}

fn acknowledged_up_to(transport: &ScriptedHttpTransport, bytes: u64) {
    transport.push_response_with_headers(
        308,
        "",
        vec![("Range".to_string(), format!("bytes=0-{}", bytes - 1))],
    );
}

fn moved(step: TransferStep) -> u64 {
    match step {
        TransferStep::Progressed { bytes_transferred } => bytes_transferred,
        TransferStep::Completed(_) => panic!("the upload ended early"),
    }
}

/// Sends the chunks that are left, each one acknowledged whole, and
/// gives the outcome of the upload.
fn send_the_rest(
    session: &mut Box<dyn TransferSession>,
    transport: &ScriptedHttpTransport,
    content: &[u8],
) -> TransferOutcome {
    loop {
        let left = session
            .remaining_bytes()
            .expect("an upload knows what is left");
        if left <= GATE_CHUNK {
            transport.push_response(
                200,
                format!(
                    r#"{{"id":"big","md5Checksum":"{}"}}"#,
                    md5_hex_of_bytes(content)
                ),
            );
        } else {
            transport.push_response(308, "");
        }
        if let TransferStep::Completed(outcome) = session.step(GATE_CHUNK).expect("a chunk") {
            return outcome;
        }
    }
}

#[test]
fn a_small_upload_whose_file_is_not_the_planned_one_sends_nothing() {
    // A new file, and an overwrite: neither one sends a request after
    // the file was read, and neither one leaves work for later.
    for existing in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let scratch = tempfile::TempDir::new().expect("scratch");
        let source = scratch.path().join("note.txt");
        std::fs::write(&source, b"the planned bytes").expect("seed");
        let planned = planned_hash(&source);
        // Saved again after the engine read it, with the same size and
        // the same time.
        rewrite_unseen(&source, 0, b"another save here");
        let precondition = if existing {
            transport.push_response(
                200,
                r#"{"files":[{"id":"note-id","name":"note.txt","mimeType":"text/plain","size":"4","md5Checksum":"base-md5"}]}"#,
            );
            RemotePrecondition::HashEquals("base-md5".to_string())
        } else {
            transport.push_response(200, r#"{"files":[]}"#);
            RemotePrecondition::Absent
        };
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned,
                local_source: source,
                remote_path: RemotePath::new("note.txt").expect("path"),
                op_id: "dev-op-small".to_string(),
                precondition,
            })
            .expect("session");
        let before = transport.recorded_requests().len();
        let error = session.step(u64::MAX).expect_err("not the planned bytes");
        assert_eq!(error.kind, ProviderErrorKind::SourceChanged, "{error:?}");
        assert_eq!(
            transport.recorded_requests().len(),
            before,
            "no request goes out for bytes that were not planned"
        );
        drop(session);
        assert!(
            started_records(&provider).is_empty(),
            "no check of an overwrite and no check of a new name is owed"
        );
    }
}

#[test]
fn a_chunked_upload_whose_file_changed_unseen_sends_no_last_chunk() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let scratch = tempfile::TempDir::new().expect("scratch");
    let (source, content) = a_file_of_many_chunks(&scratch);
    let mut session = an_open_chunked_upload(&provider, &transport, &source);
    transport.push_response(308, "");
    assert_eq!(
        moved(session.step(GATE_CHUNK).expect("chunk 1")),
        GATE_CHUNK
    );
    // A save of a part that the session did not read yet, which the
    // look at the size and the time cannot see.
    rewrite_unseen(&source, 2 * GATE_CHUNK, &[0xEE; 64]);
    let total = content.len() as u64;
    let error = loop {
        if session.remaining_bytes().expect("left") > GATE_CHUNK {
            transport.push_response(308, "");
        }
        match session.step(GATE_CHUNK) {
            Ok(step) => assert_eq!(moved(step), GATE_CHUNK),
            Err(error) => break error,
        }
    };
    assert_eq!(error.kind, ProviderErrorKind::SourceChanged, "{error:?}");
    let sent = chunks_sent(&transport);
    assert!(
        !sent
            .iter()
            .any(|(range, _)| range.contains(&format!("-{}/", total - 1))),
        "the chunk that makes the object must not go out: {:?}",
        sent.iter().map(|(range, _)| range).collect::<Vec<_>>()
    );
    assert_eq!(
        what_drive_holds(&sent).len() as u64,
        total - CHUNK_GRANULARITY
    );
    drop(session);
    assert!(
        started_records(&provider).is_empty(),
        "no check of a new name is owed"
    );
}

#[test]
fn a_chunked_upload_stops_at_the_next_step_when_its_file_has_another_size_or_time() {
    for grows in [true, false] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let scratch = tempfile::TempDir::new().expect("scratch");
        let (source, _) = a_file_of_many_chunks(&scratch);
        let mut session = an_open_chunked_upload(&provider, &transport, &source);
        transport.push_response(308, "");
        assert_eq!(
            moved(session.step(GATE_CHUNK).expect("chunk 1")),
            GATE_CHUNK
        );
        let file = std::fs::OpenOptions::new()
            .append(true)
            .open(&source)
            .expect("open");
        if grows {
            use std::io::Write;
            (&file).write_all(b"more").expect("append");
        } else {
            // The same bytes with a later time: the file was saved.
            let time = file.metadata().expect("meta").modified().expect("time");
            file.set_modified(time + Duration::from_secs(5))
                .expect("a later time");
        }
        let error = session.step(GATE_CHUNK).expect_err("another version");
        assert_eq!(error.kind, ProviderErrorKind::SourceChanged, "{error:?}");
        assert_eq!(
            chunks_sent(&transport).len(),
            1,
            "no more bytes of a version that cannot land"
        );
    }
}

#[test]
fn a_chunk_that_drive_acknowledged_whole_is_not_read_from_the_file_again() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let scratch = tempfile::TempDir::new().expect("scratch");
    let (source, content) = a_file_of_many_chunks(&scratch);
    let mut session = an_open_chunked_upload(&provider, &transport, &source);
    acknowledged_up_to(&transport, GATE_CHUNK);
    assert_eq!(
        moved(session.step(GATE_CHUNK).expect("chunk 1")),
        GATE_CHUNK
    );
    // A second read of the part that Drive has would hash these bytes
    // and refuse the commit.
    rewrite_unseen(&source, 0, &vec![0xEE; GATE_CHUNK as usize]);

    let outcome = send_the_rest(&mut session, &transport, &content);

    assert_eq!(outcome.content_hash, md5_hex_of_bytes(&content));
    let sent = chunks_sent(&transport);
    assert_eq!(
        sent[1].0,
        format!(
            "bytes {}-{}/{}",
            GATE_CHUNK,
            2 * GATE_CHUNK - 1,
            content.len()
        )
    );
    assert!(
        what_drive_holds(&sent) == content,
        "Drive holds the bytes that the engine planned to send"
    );
}

#[test]
fn the_end_of_a_chunk_that_drive_took_in_part_goes_again_from_memory() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let scratch = tempfile::TempDir::new().expect("scratch");
    let (source, content) = a_file_of_many_chunks(&scratch);
    let mut session = an_open_chunked_upload(&provider, &transport, &source);
    let taken = GATE_CHUNK / 2;
    acknowledged_up_to(&transport, taken);
    assert_eq!(moved(session.step(GATE_CHUNK).expect("chunk 1")), taken);
    // The part of the chunk that Drive did not take is saved again. A
    // session that read it a second time would send these bytes.
    rewrite_unseen(&source, taken, &vec![0xEE; (GATE_CHUNK - taken) as usize]);
    transport.push_response(308, "");
    assert_eq!(
        moved(session.step(GATE_CHUNK).expect("the end of chunk 1")),
        GATE_CHUNK - taken
    );

    let outcome = send_the_rest(&mut session, &transport, &content);

    assert_eq!(outcome.content_hash, md5_hex_of_bytes(&content));
    let sent = chunks_sent(&transport);
    assert_eq!(
        sent[1].0,
        format!("bytes {}-{}/{}", taken, GATE_CHUNK - 1, content.len())
    );
    assert!(
        sent[1].1.as_slice() == &content[taken as usize..GATE_CHUNK as usize],
        "the bytes that go again are the bytes that were hashed"
    );
    assert!(
        what_drive_holds(&sent) == content,
        "Drive holds the bytes that the engine planned to send"
    );
}

#[test]
fn a_chunk_end_of_an_odd_size_takes_new_bytes_up_to_a_whole_unit() {
    // Drive wants each chunk but the last as a multiple of its unit.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let scratch = tempfile::TempDir::new().expect("scratch");
    let (source, content) = a_file_of_many_chunks(&scratch);
    let mut session = an_open_chunked_upload(&provider, &transport, &source);
    let taken = 1_000;
    acknowledged_up_to(&transport, taken);
    assert_eq!(moved(session.step(GATE_CHUNK).expect("chunk 1")), taken);
    rewrite_unseen(&source, taken, &vec![0xEE; (GATE_CHUNK - taken) as usize]);
    transport.push_response(308, "");
    assert_eq!(
        moved(session.step(GATE_CHUNK).expect("the end of chunk 1")),
        GATE_CHUNK
    );

    let outcome = send_the_rest(&mut session, &transport, &content);

    assert_eq!(outcome.content_hash, md5_hex_of_bytes(&content));
    let sent = chunks_sent(&transport);
    assert_eq!(
        sent[1].0,
        format!(
            "bytes {}-{}/{}",
            taken,
            taken + GATE_CHUNK - 1,
            content.len()
        )
    );
    assert!(
        what_drive_holds(&sent) == content,
        "Drive holds the bytes that the engine planned to send"
    );
}

#[test]
fn a_session_in_which_drive_holds_less_than_it_acknowledged_ends_there() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let scratch = tempfile::TempDir::new().expect("scratch");
    let (source, content) = a_file_of_many_chunks(&scratch);
    let mut session = an_open_chunked_upload(&provider, &transport, &source);
    acknowledged_up_to(&transport, GATE_CHUNK);
    assert_eq!(
        moved(session.step(GATE_CHUNK).expect("chunk 1")),
        GATE_CHUNK
    );
    // The answer to the second chunk says that Drive holds less than
    // the first chunk. Those bytes are not in memory any more, and the
    // file is not read a second time.
    rewrite_unseen(&source, 0, &vec![0xEE; GATE_CHUNK as usize]);
    acknowledged_up_to(&transport, CHUNK_GRANULARITY);
    let error = session.step(GATE_CHUNK).expect_err("the session ends");
    assert_eq!(error.kind, ProviderErrorKind::Transient, "{error:?}");
    let sent = chunks_sent(&transport);
    assert_eq!(sent.len(), 2, "no chunk after the answer");
    assert!(
        what_drive_holds(&sent) == content[..2 * GATE_CHUNK as usize],
        "no byte of the second save went out"
    );
}

/// The addresses of the sessions that the provider gave back to Drive.
fn sessions_given_back(transport: &ScriptedHttpTransport) -> Vec<String> {
    transport
        .recorded_requests()
        .into_iter()
        .filter(|request| request.method == "DELETE")
        .map(|request| request.url)
        .collect()
}

#[test]
fn an_upload_that_gives_its_session_up_ends_the_session_at_drive() {
    // Drive keeps an open session, with its bytes, for a week. Each way
    // in which an upload gives its session up sends one DELETE of the
    // address. The answer decides nothing: Drive answers 499, and with
    // no answer at all the upload fails as it does with one.
    for (way, drive_answers) in [
        ("another time", true),
        ("other bytes", true),
        ("fewer bytes at Drive", true),
        ("another time", false),
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let scratch = tempfile::TempDir::new().expect("scratch");
        let (source, _) = a_file_of_many_chunks(&scratch);
        let mut session = an_open_chunked_upload(&provider, &transport, &source);
        transport.push_response(308, "");
        assert_eq!(
            moved(session.step(GATE_CHUNK).expect("chunk 1")),
            GATE_CHUNK
        );
        assert!(
            sessions_given_back(&transport).is_empty(),
            "{way}: a session that goes on stays open"
        );
        let answer_the_delete = || {
            if drive_answers {
                transport.push_response(499, r#"{"error":{"code":499}}"#);
            }
        };
        let (error, expected) = match way {
            "another time" => {
                let file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&source)
                    .expect("open");
                let time = file.metadata().expect("meta").modified().expect("time");
                file.set_modified(time + Duration::from_secs(5))
                    .expect("a later time");
                answer_the_delete();
                (
                    session.step(GATE_CHUNK).expect_err("another version"),
                    ProviderErrorKind::SourceChanged,
                )
            }
            "other bytes" => {
                rewrite_unseen(&source, 2 * GATE_CHUNK, &[0xEE; 64]);
                let error = loop {
                    if session.remaining_bytes().expect("left") > GATE_CHUNK {
                        transport.push_response(308, "");
                    } else {
                        answer_the_delete();
                    }
                    match session.step(GATE_CHUNK) {
                        Ok(step) => assert_eq!(moved(step), GATE_CHUNK),
                        Err(error) => break error,
                    }
                };
                (error, ProviderErrorKind::SourceChanged)
            }
            _ => {
                acknowledged_up_to(&transport, CHUNK_GRANULARITY);
                answer_the_delete();
                (
                    session.step(GATE_CHUNK).expect_err("the session ends"),
                    ProviderErrorKind::Transient,
                )
            }
        };
        assert_eq!(error.kind, expected, "{way}: {error:?}");
        assert_eq!(
            sessions_given_back(&transport),
            vec!["https://upload.example/session-gate".to_string()],
            "{way}: one DELETE of the address of the session"
        );
        let last = transport
            .recorded_requests()
            .pop()
            .expect("the last request");
        assert_eq!(last.method, "DELETE", "{way}: nothing goes out after it");
        assert!(last.body.is_empty(), "{way}");
        assert!(
            last.headers
                .iter()
                .any(|(name, value)| name == "Authorization" && value.starts_with("Bearer ")),
            "{way}: the DELETE is signed as the chunks are"
        );
        let failed: u64 = provider
            .request_counts()
            .iter()
            .map(|count| count.failed)
            .sum();
        assert_eq!(
            failed,
            u64::from(!drive_answers),
            "{way}: the 499 that ends a session is no failure"
        );
    }
}

/// Sends every chunk of `a_file_of_many_chunks` but the last, each one
/// acknowledged whole.
fn send_all_but_the_last_chunk(
    session: &mut Box<dyn TransferSession>,
    transport: &ScriptedHttpTransport,
) {
    while session.remaining_bytes().expect("left") > GATE_CHUNK {
        transport.push_response(308, "");
        assert_eq!(
            moved(session.step(GATE_CHUNK).expect("a chunk")),
            GATE_CHUNK
        );
    }
}

#[test]
fn a_last_chunk_that_drive_takes_whole_with_no_file_made_ends_the_session() {
    // Drive answers 308 to the chunk that ends the upload and names no
    // byte that it lacks: no range at all, or the range of the whole
    // file. Nothing is left to send, and a chunk of no bytes is a
    // request that Drive refuses for good.
    for names_the_whole_file in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let scratch = tempfile::TempDir::new().expect("scratch");
        let (source, content) = a_file_of_many_chunks(&scratch);
        let mut session = an_open_chunked_upload(&provider, &transport, &source);
        send_all_but_the_last_chunk(&mut session, &transport);
        let chunks = chunks_sent(&transport).len();
        if names_the_whole_file {
            acknowledged_up_to(&transport, content.len() as u64);
        } else {
            transport.push_response(308, "");
        }
        transport.push_response(499, r#"{"error":{"code":499}}"#); // the DELETE
        let error = session
            .step(GATE_CHUNK)
            .expect_err("no file was made, and nothing is left to send");
        assert_eq!(error.kind, ProviderErrorKind::Transient, "{error:?}");
        let sent = chunks_sent(&transport);
        assert_eq!(sent.len(), chunks + 1, "no chunk after the answer");
        assert!(
            sent.iter().all(|(_, bytes)| !bytes.is_empty()),
            "no chunk of no bytes goes out"
        );
        assert_eq!(
            sessions_given_back(&transport),
            vec!["https://upload.example/session-gate".to_string()]
        );
        drop(session);
        assert!(
            started_records(&provider).is_empty(),
            "no file was made, so no check of a new name is owed"
        );
    }
}

#[test]
fn a_last_answer_that_cannot_be_read_is_an_answer_that_did_not_come() {
    // Drive answers 200 to the chunk that ends the upload, so the
    // object is there. The body is no JSON (it was cut, or it is the
    // page of a proxy): nothing says what the object holds, and the
    // hash of what was sent must not stand in as the outcome.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let scratch = tempfile::TempDir::new().expect("scratch");
    let (source, content) = a_file_of_many_chunks(&scratch);
    let mut session = an_open_chunked_upload(&provider, &transport, &source);
    send_all_but_the_last_chunk(&mut session, &transport);
    transport.push_response(200, r#"{"id":"big","md5Check"#);
    let error = session
        .step(GATE_CHUNK)
        .expect_err("an answer that says nothing is no outcome");
    assert_eq!(error.kind, ProviderErrorKind::Transient, "{error:?}");
    assert!(
        sessions_given_back(&transport).is_empty(),
        "the session ended at Drive with the file"
    );
    drop(session);
    let owed = started_records(&provider);
    assert_eq!(
        owed.len(),
        1,
        "the check of the new name is owed, as after an answer that did not come: {owed:?}"
    );
    assert!(owed[0].contains(&md5_hex_of_bytes(&content)), "{owed:?}");
}

#[test]
fn the_part_of_a_chunk_that_goes_again_keeps_to_the_bytes_of_its_step() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let scratch = tempfile::TempDir::new().expect("scratch");
    let (source, content) = a_file_of_many_chunks(&scratch);
    let mut session = an_open_chunked_upload(&provider, &transport, &source);
    // Drive takes one unit of a chunk of four. Three units stay in
    // memory.
    acknowledged_up_to(&transport, CHUNK_GRANULARITY);
    assert_eq!(
        moved(session.step(GATE_CHUNK).expect("chunk 1")),
        CHUNK_GRANULARITY
    );
    rewrite_unseen(
        &source,
        CHUNK_GRANULARITY,
        &vec![0xEE; (GATE_CHUNK - CHUNK_GRANULARITY) as usize],
    );
    // The next step may move one unit: one unit goes, and Drive takes a
    // part of it.
    let part = 1_000;
    acknowledged_up_to(&transport, CHUNK_GRANULARITY + part);
    assert_eq!(
        moved(session.step(CHUNK_GRANULARITY).expect("one unit")),
        part
    );
    let sent = chunks_sent(&transport);
    assert_eq!(
        sent[1].1.len() as u64,
        CHUNK_GRANULARITY,
        "a step moves no more than its bytes, also from memory"
    );
    // Then the rest of what is in memory, in one step that may move
    // all of it.
    transport.push_response(308, "");
    assert_eq!(
        moved(session.step(GATE_CHUNK).expect("the rest of chunk 1")),
        GATE_CHUNK - CHUNK_GRANULARITY
    );

    let outcome = send_the_rest(&mut session, &transport, &content);

    assert_eq!(outcome.content_hash, md5_hex_of_bytes(&content));
    let sent = chunks_sent(&transport);
    assert_eq!(
        sent[2].0,
        format!(
            "bytes {}-{}/{}",
            CHUNK_GRANULARITY + part,
            GATE_CHUNK + part - 1,
            content.len()
        ),
        "what Drive did not take of the unit, the rest in memory, and new bytes up to a whole unit"
    );
    assert!(
        what_drive_holds(&sent) == content,
        "Drive holds the bytes that the engine planned to send"
    );
}

#[test]
fn an_upload_in_one_request_has_no_session_to_give_back() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("small.txt");
    std::fs::write(&source, b"the bytes that were planned").expect("seed");
    let planned = planned_hash(&source);
    std::fs::write(&source, b"the bytes of a later save!!").expect("save again");
    transport.push_response(200, r#"{"files":[]}"#); // the name is free
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned,
            local_source: source,
            remote_path: RemotePath::new("small.txt").expect("path"),
            op_id: "dev-op-small".to_string(),
            precondition: RemotePrecondition::None,
        })
        .expect("session");
    let error = session.step(GATE_CHUNK).expect_err("not the planned bytes");
    assert_eq!(error.kind, ProviderErrorKind::SourceChanged, "{error:?}");
    assert!(sessions_given_back(&transport).is_empty());
}

#[test]
fn a_lookup_binds_a_path_only_to_a_file_the_listing_shows_under_that_name() {
    // The query can answer for another spelling of the name, and for a
    // Google Doc, which the listing skips. Neither one is the file at
    // this path, whatever its id.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        r#"{"files":[
            {"id":"a-other-case","name":"README.md","mimeType":"text/plain","size":"1","md5Checksum":"upper"},
            {"id":"b-the-file","name":"readme.md","mimeType":"text/plain","size":"2","md5Checksum":"lower"}
        ]}"#,
    );
    let stat = provider
        .stat(&RemotePath::new("readme.md").expect("path"))
        .expect("stat")
        .expect("present");
    assert_eq!(stat.content_hash.as_deref(), Some("lower"));

    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        r#"{"files":[
            {"id":"a-sheet","name":"Budget","mimeType":"application/vnd.google-apps.spreadsheet"},
            {"id":"b-file","name":"Budget","mimeType":"text/plain","size":"3","md5Checksum":"file"}
        ]}"#,
    );
    let stat = provider
        .stat(&RemotePath::new("Budget").expect("path"))
        .expect("stat")
        .expect("present");
    assert_eq!(stat.content_hash.as_deref(), Some("file"));

    // Only a Google Doc under the name: nothing is at the path.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        r#"{"files":[
            {"id":"a-sheet","name":"Budget","mimeType":"application/vnd.google-apps.spreadsheet"}
        ]}"#,
    );
    assert!(
        provider
            .stat(&RemotePath::new("Budget").expect("path"))
            .expect("stat")
            .is_none()
    );
}

#[test]
fn two_files_with_one_name_give_one_entry_and_the_choice_never_depends_on_the_order() {
    let listing = |first: &str, second: &str, third: &str| {
        format!(
            r#"{{"files":[
                {{"id":"{first}","name":"report.txt","mimeType":"text/plain","size":"1","md5Checksum":"m-{first}"}},
                {{"id":"{second}","name":"report.txt","mimeType":"text/plain","size":"2","md5Checksum":"m-{second}"}},
                {{"id":"{third}","name":"report.txt","mimeType":"text/plain","size":"3","md5Checksum":"m-{third}"}},
                {{"id":"other","name":"notes.txt","mimeType":"text/plain","size":"4","md5Checksum":"m-other"}}
            ]}}"#
        )
    };
    for order in [["id-b", "id-c", "id-a"], ["id-c", "id-a", "id-b"]] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        transport.push_response(200, listing(order[0], order[1], order[2]));
        let entries = provider.enumerate(&RemotePath::root()).expect("enumerate");
        let names: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(
            names,
            vec!["notes.txt", "report.txt"],
            "one entry for each name"
        );
        let report = entries
            .iter()
            .find(|entry| entry.path.as_str() == "report.txt")
            .expect("report");
        assert_eq!(
            report.content_hash.as_deref(),
            Some("m-id-a"),
            "with no time to go by, the file with the lower id, whatever order Drive answers in"
        );
        // The files that lost the name are no entries, and the listing
        // says so: one name with all of its files, the one that syncs first.
        transport.push_response(200, listing(order[0], order[1], order[2]));
        let listed = provider
            .enumerate_with_unsyncable(&RemotePath::root())
            .expect("listing");
        assert_eq!(listed.entries.len(), 2);
        assert_eq!(listed.unsyncable, []);
        let [twins] = listed.twins.as_slice() else {
            panic!("one name: {:?}", listed.twins);
        };
        assert_eq!(twins.name, "report.txt");
        let ids: Vec<&str> = twins.objects.iter().map(|one| one.id.as_str()).collect();
        assert_eq!(ids, ["id-a", "id-b", "id-c"]);
        assert!(!twins.are_equal());

        // A lookup of the path, on a provider that has listed nothing,
        // finds the same file.
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        transport.push_response(200, listing(order[0], order[1], order[2]));
        let stat = provider
            .stat(&RemotePath::new("report.txt").expect("path"))
            .expect("stat")
            .expect("present");
        assert_eq!(stat.content_hash.as_deref(), Some("m-id-a"));
        let lookup = transport.recorded_requests().pop().expect("the lookup");
        assert!(
            lookup.url.contains("pageSize=100"),
            "the lookup reads every file of that name: {}",
            lookup.url
        );
    }
}

#[test]
fn a_folder_that_a_request_confirmed_is_not_looked_up_again_until_the_feed_reports_it() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let folder = |id: &str, name: &str| {
        format!(
            r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder"}}]}}"#
        )
    };
    transport.push_response(200, folder("id-a", "a"));
    transport.push_response(200, folder("id-b", "b"));
    let target = RemotePath::new("a/b/one.txt").expect("path");
    let before = transport.recorded_requests().len();
    assert_eq!(
        provider.ensure_parent_id(&target, None).expect("first"),
        "id-b"
    );
    assert_eq!(
        transport.recorded_requests().len() - before,
        2,
        "one lookup for each folder"
    );

    // The next upload into the same folder asks nothing: the scripted
    // transport has no answer left, so any request would fail.
    let sibling = RemotePath::new("a/b/two.txt").expect("path");
    assert_eq!(
        provider.ensure_parent_id(&sibling, None).expect("second"),
        "id-b"
    );
    assert_eq!(
        transport.recorded_requests().len() - before,
        2,
        "no request"
    );

    // The feed reports that folder `a` changed: it and everything under
    // it are looked up again.
    provider.evict_path("a");
    transport.push_response(200, folder("id-a2", "a"));
    transport.push_response(200, folder("id-b2", "b"));
    assert_eq!(
        provider.ensure_parent_id(&sibling, None).expect("third"),
        "id-b2"
    );
}

/// The folders that a transfer names, as `path=id`.
fn folders_of(outcome: &TransferOutcome) -> Vec<String> {
    outcome
        .folder_ids
        .iter()
        .map(|(path, id)| format!("{path}={id}"))
        .collect()
}

#[test]
fn an_upload_names_the_folders_that_it_found_or_made_on_its_way() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let scratch = tempfile::TempDir::new().expect("scratch");
    let upload = |name: &str| {
        let source = scratch.path().join("payload");
        std::fs::write(&source, name.as_bytes()).expect("seed");
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: RemotePath::new(name).expect("path"),
                op_id: "dev-op1".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .expect("session");
        match session.step(u64::MAX).expect("step") {
            TransferStep::Completed(outcome) => outcome,
            other => panic!("a small upload completes in one step, got {other:?}"),
        }
    };
    let none = r#"{"files":[]}"#;
    let folder = |id: &str, name: &str| {
        format!(
            r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder"}}]}}"#
        )
    };

    // The lookup of the file finds no folder `a`, and the upload makes
    // both folders.
    transport.push_response(200, none);
    transport.push_response(200, none);
    transport.push_response(200, r#"{"id":"id-a"}"#);
    transport.push_response(200, r#"{"id":"id-b"}"#);
    transport.push_response(200, r#"{"id":"one","md5Checksum":"m1"}"#);
    assert_eq!(folders_of(&upload("a/b/one.txt")), ["a=id-a", "a/b=id-b"]);

    // The next upload goes into the folder that the first one resolved
    // a moment ago, and names that folder only.
    transport.push_response(200, folder("id-a", "a"));
    transport.push_response(200, folder("id-b", "b"));
    transport.push_response(200, none);
    transport.push_response(200, r#"{"id":"two","md5Checksum":"m2"}"#);
    assert_eq!(folders_of(&upload("a/b/two.txt")), ["a/b=id-b"]);

    // A file in the root has no folder to name.
    transport.push_response(200, none);
    transport.push_response(200, r#"{"id":"three","md5Checksum":"m3"}"#);
    assert!(upload("three.txt").folder_ids.is_empty());
}

#[test]
fn a_download_names_the_folders_that_its_lookup_resolved() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let scratch = tempfile::TempDir::new().expect("scratch");
    let download = || {
        let mut session = provider
            .begin_download(DownloadRequest {
                remote_path: RemotePath::new("a/b/one.txt").expect("path"),
                destination: scratch.path().join("one.txt"),
            })
            .expect("session");
        match session.step(u64::MAX).expect("step") {
            TransferStep::Completed(outcome) => outcome,
            other => panic!("a small download completes in one step, got {other:?}"),
        }
    };
    let folder = |id: &str, name: &str, parent: &str| {
        format!(
            r#"{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["{parent}"]}}"#
        )
    };
    let file = format!(
        r#"{{"id":"one","name":"one.txt","mimeType":"text/plain","size":"3","md5Checksum":"{}","parents":["id-b"]}}"#,
        md5_hex_of_bytes(b"abc")
    );

    // A walk from the root names every folder on the way.
    transport.push_response(
        200,
        format!(r#"{{"files":[{}]}}"#, folder("id-a", "a", "root-folder")),
    );
    transport.push_response(
        200,
        format!(r#"{{"files":[{}]}}"#, folder("id-b", "b", "id-a")),
    );
    transport.push_response(200, format!(r#"{{"files":[{file}]}}"#));
    transport.push_response(206, "abc");
    assert_eq!(folders_of(&download()), ["a=id-a", "a/b=id-b"]);

    // A hit of the cache names the folder that holds the file only.
    // The walk confirmed that folder a moment ago, so the hit reads the
    // file and nothing above it.
    let before = transport.recorded_requests().len();
    transport.push_response(200, file.clone());
    transport.push_response(206, "abc");
    assert_eq!(folders_of(&download()), ["a/b=id-b"]);
    assert_eq!(transport.recorded_requests().len() - before, 2);
}

/// The requests of each kind that `provider` sent since the counts
/// `before`.
fn sent_since(provider: &GoogleDriveProvider, before: &[RequestCount]) -> Vec<(RequestKind, u64)> {
    provider
        .request_counts()
        .into_iter()
        .filter_map(|count| {
            let earlier = before
                .iter()
                .find(|earlier| earlier.kind == count.kind)
                .map_or(0, |earlier| earlier.sent);
            (count.sent > earlier).then_some((count.kind, count.sent - earlier))
        })
        .collect()
}

/// A provider whose folder `t/p` a request confirmed a moment ago, as
/// the upload of a file into it does.
fn provider_with_a_confirmed_folder(transport: &Arc<ScriptedHttpTransport>) -> GoogleDriveProvider {
    let provider = ensured_provider(transport.clone());
    let folder = |id: &str, name: &str| {
        format!(
            r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder"}}]}}"#
        )
    };
    transport.push_response(200, folder("id-t", "t"));
    transport.push_response(200, folder("id-p", "p"));
    let first = RemotePath::new("t/p/first.txt").expect("path");
    assert_eq!(
        provider.ensure_parent_id(&first, None).expect("walk"),
        "id-p"
    );
    provider
}

#[test]
fn the_look_at_a_new_file_in_a_confirmed_folder_costs_one_list() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_confirmed_folder(&transport);
    let before = provider.request_counts();
    transport.push_response(200, r#"{"files":[]}"#);
    assert_eq!(
        provider
            .stat(&RemotePath::new("t/p/new.txt").expect("path"))
            .expect("stat"),
        None
    );
    assert_eq!(
        sent_since(&provider, &before),
        [(RequestKind::List, 1)],
        "the name in the folder, and not each folder from the root"
    );
    let asked = transport.recorded_requests().pop().expect("the list").url;
    assert!(asked.contains("id-p"), "{asked}");

    // A folder under it that nobody confirmed: the look starts at the
    // confirmed one.
    let before = provider.request_counts();
    transport.push_response(200, r#"{"files":[]}"#);
    assert_eq!(
        provider
            .stat(&RemotePath::new("t/p/q/new.txt").expect("path"))
            .expect("stat"),
        None
    );
    assert_eq!(sent_since(&provider, &before), [(RequestKind::List, 1)]);
}

/// The answer of a lookup that finds the folder `name`.
fn a_folder_named(id: &str, name: &str) -> String {
    format!(
        r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder"}}]}}"#
    )
}

/// An upload of `path` by an engine that knows the folder `known`.
fn an_upload_into(
    scratch: &tempfile::TempDir,
    path: &str,
    known: Option<&str>,
    precondition: RemotePrecondition,
) -> UploadRequest {
    let source = scratch.path().join("payload");
    std::fs::write(&source, b"payload").expect("seed");
    UploadRequest {
        folder_known: known.map(|known| RemotePath::new(known).expect("path")),
        planned_hash: planned_hash(&source),
        local_source: source,
        remote_path: RemotePath::new(path).expect("path"),
        op_id: "dev-op1".to_string(),
        precondition,
    }
}

#[test]
fn a_write_under_a_known_folder_that_left_reads_the_way_to_it_and_makes_nothing() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let none = r#"{"files":[]}"#;
    for precondition in [
        RemotePrecondition::Absent,
        RemotePrecondition::HashEquals("m-old".to_string()),
    ] {
        // The folder itself is gone, or the one above it.
        for found in [vec![a_folder_named("id-t", "t")], Vec::new()] {
            let transport = Arc::new(ScriptedHttpTransport::new());
            let provider = ensured_provider(transport.clone());
            let before = provider.request_counts();
            let reads = found.len() as u64 + 1;
            for answer in found {
                transport.push_response(200, answer);
            }
            transport.push_response(200, none);
            let refused = provider
                .begin_upload(an_upload_into(
                    &scratch,
                    "t/p/q/new.txt",
                    Some("t/p"),
                    precondition.clone(),
                ))
                .err()
                .expect("no folder, no upload");
            assert_eq!(refused.kind, ProviderErrorKind::FolderGone, "{refused}");
            assert_eq!(
                sent_since(&provider, &before),
                [(RequestKind::List, reads)],
                "the refusal rests on the lookup that every upload makes"
            );
        }
    }

    // A move into it: the source is there.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let before = provider.request_counts();
    transport.push_response(
        200,
        r#"{"files":[{"id":"x","name":"x.txt","mimeType":"text/plain","md5Checksum":"m","parents":["root-folder"]}]}"#,
    );
    transport.push_response(200, none);
    transport.push_response(200, none);
    let known = RemotePath::new("t").expect("path");
    let refused = provider
        .move_object(
            &RemotePath::new("x.txt").expect("path"),
            &RemotePath::new("t/x.txt").expect("path"),
            "dev-op2",
            Some(&known),
            None,
        )
        .expect_err("no folder, no move");
    assert_eq!(refused.kind, ProviderErrorKind::FolderGone, "{refused}");
    assert_eq!(
        sent_since(&provider, &before),
        [(RequestKind::List, 3)],
        "the source, its place, and the folder: no create and no move"
    );
}

#[test]
fn a_known_folder_costs_an_upload_no_request() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let none = r#"{"files":[]}"#;
    // The requests of two new files: the first one walks, and the
    // second one finds its folder confirmed.
    let requests = |known: Option<&str>| {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let before = provider.request_counts();
        // The lookup of the file, then the walk that makes `q`.
        transport.push_response(200, a_folder_named("id-t", "t"));
        transport.push_response(200, a_folder_named("id-p", "p"));
        transport.push_response(200, none);
        transport.push_response(200, none);
        transport.push_response(200, r#"{"id":"id-q"}"#);
        transport.push_response(200, r#"{"id":"one","md5Checksum":"m1"}"#);
        transport.push_response(200, none);
        transport.push_response(200, r#"{"id":"two","md5Checksum":"m2"}"#);
        for path in ["t/p/q/one.txt", "t/p/q/two.txt"] {
            let mut session = provider
                .begin_upload(an_upload_into(
                    &scratch,
                    path,
                    known,
                    RemotePrecondition::Absent,
                ))
                .unwrap_or_else(|error| panic!("{path} with {known:?}: {error}"));
            assert!(matches!(
                session.step(u64::MAX).expect("step"),
                TransferStep::Completed(_)
            ));
        }
        sent_since(&provider, &before)
    };
    assert_eq!(requests(Some("t/p")), requests(None));
}

#[test]
fn a_walk_confirms_the_folders_it_lists_and_the_next_look_in_them_costs_one_list() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let folder = |id: &str, name: &str| {
        format!(
            r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder"}}]}}"#
        )
    };
    let before = provider.request_counts();
    transport.push_response(200, folder("id-a", "a"));
    transport.push_response(200, folder("id-b", "b"));
    transport.push_response(200, r#"{"files":[]}"#);
    let first = RemotePath::new("a/b/first.txt").expect("path");
    assert_eq!(provider.stat(&first).expect("stat"), None);
    assert_eq!(
        sent_since(&provider, &before),
        [(RequestKind::List, 3)],
        "nobody confirmed a folder yet: a list in each one from the root"
    );

    let before = provider.request_counts();
    transport.push_response(200, r#"{"files":[]}"#);
    let second = RemotePath::new("a/b/second.txt").expect("path");
    assert_eq!(provider.stat(&second).expect("stat"), None);
    assert_eq!(sent_since(&provider, &before), [(RequestKind::List, 1)]);
    let asked = transport.recorded_requests().pop().expect("the list").url;
    assert!(asked.contains("id-b"), "{asked}");
}

#[test]
fn a_folder_path_that_another_folder_takes_drops_the_trust_of_the_folders_under_it() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let folder = |id: &str, name: &str| {
        format!(
            r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder"}}]}}"#
        )
    };
    transport.push_response(200, folder("id-a", "a"));
    transport.push_response(200, folder("id-b", "b"));
    transport.push_response(200, r#"{"files":[]}"#);
    let first = RemotePath::new("a/b/first.txt").expect("path");
    assert_eq!(provider.stat(&first).expect("stat"), None);
    // The trust of `a` ends before the one of `a/b`. Another device
    // gave `a` another name and made a new folder `a`.
    confirmed_ago(&provider, "a", FOLDER_ID_TRUST + Duration::from_secs(1));
    transport.push_response(200, folder("id-a2", "a"));
    transport.push_response(200, r#"{"files":[]}"#);
    let other = RemotePath::new("a/c/x.txt").expect("path");
    assert_eq!(provider.stat(&other).expect("stat"), None);

    // A look under `a/b` starts in the new folder `a`, and not in the
    // folder `b` of the old one.
    transport.push_response(200, r#"{"files":[]}"#);
    let sent = transport.recorded_requests().len();
    let under = RemotePath::new("a/b/y.txt").expect("path");
    assert_eq!(provider.stat(&under).expect("stat"), None);
    let asked = &transport.recorded_requests()[sent].url;
    assert!(
        asked.contains("id-a2") && !asked.contains("id-b"),
        "{asked}"
    );
}

#[test]
fn a_listing_of_a_folder_under_a_confirmed_one_finds_it_with_one_list() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_confirmed_folder(&transport);
    let before = provider.request_counts();
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-q","name":"q","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-x","name":"x.txt","mimeType":"text/plain","md5Checksum":"aa","size":"1"}]}"#,
    );
    let listing = provider
        .enumerate(&RemotePath::new("t/p/q").expect("path"))
        .expect("listing");
    assert_eq!(listing.len(), 1);
    assert_eq!(
        sent_since(&provider, &before),
        [(RequestKind::List, 2)],
        "the folder in the confirmed one, then its page"
    );
}

#[test]
fn the_look_for_a_removal_walks_from_the_root_under_a_confirmed_folder_too() {
    // A removal on this device acts on a look of that moment, and a
    // confirmed folder is a look of an earlier one.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_confirmed_folder(&transport);
    let first = transport.recorded_requests().len();
    let before = provider.request_counts();
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-t","name":"t","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-p","name":"p","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    transport.push_response(200, r#"{"files":[]}"#); // no live entry
    transport.push_response(200, r#"{"files":[]}"#); // none in the trash
    assert!(matches!(
        provider
            .look_for_removal(&RemotePath::new("t/p/gone.txt").expect("path"), None)
            .expect("look"),
        RemovalLook::Absent
    ));
    assert_eq!(sent_since(&provider, &before), [(RequestKind::List, 4)]);
    let asked = &transport.recorded_requests()[first].url;
    assert!(asked.contains("root-folder"), "{asked}");
}

#[test]
fn a_delete_walks_from_the_root_under_a_confirmed_folder_too() {
    // A mirror removes what the path names with no compare, so its
    // look is one of that moment.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_confirmed_folder(&transport);
    let first = transport.recorded_requests().len();
    let before = provider.request_counts();
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-t","name":"t","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-p","name":"p","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-g","name":"gone.txt","mimeType":"text/plain","parents":["id-p"]}]}"#,
    );
    transport.push_response(
        200,
        r#"{"id":"id-g","name":"gone.txt","mimeType":"text/plain","parents":["id-p"],"trashed":true}"#,
    );
    let outcome = provider
        .delete(
            &RemotePath::new("t/p/gone.txt").expect("path"),
            "op-1",
            None,
        )
        .expect("delete");
    assert_eq!(outcome, DeleteOutcome::Removed);
    assert_eq!(
        sent_since(&provider, &before),
        [(RequestKind::List, 3), (RequestKind::Update, 1)],
        "a list in each folder from the root, then the move to the trash"
    );
    let asked = &transport.recorded_requests()[first].url;
    assert!(asked.contains("root-folder"), "{asked}");
}

#[test]
fn the_look_for_a_removal_checks_the_folder_of_a_known_id_from_the_root() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_confirmed_folder(&transport);
    provider.cache_mapping("t/p/q/f.txt", "id-f");
    let before = provider.request_counts();
    transport.push_response(
        200,
        r#"{"id":"id-f","name":"f.txt","mimeType":"text/plain","parents":["id-q"],"md5Checksum":"aa","size":"1"}"#,
    );
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-t","name":"t","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-p","name":"p","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-q","name":"q","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    assert!(matches!(
        provider
            .look_for_removal(&RemotePath::new("t/p/q/f.txt").expect("path"), None)
            .expect("look"),
        RemovalLook::Present(_)
    ));
    assert_eq!(
        sent_since(&provider, &before),
        [(RequestKind::List, 3), (RequestKind::Get, 1)],
        "the read of the id, then the folder it is in from the root"
    );
}

/// Sets the time at which requests confirmed the folder that the cache
/// binds at `path` to `ago` before now.
fn confirmed_ago(provider: &GoogleDriveProvider, path: &str, ago: Duration) {
    let at = std::time::Instant::now()
        .checked_sub(ago)
        .expect("a clock that runs for longer than the window");
    let id = provider
        .id_by_path
        .lock()
        .expect("lock")
        .get(path)
        .cloned()
        .expect("a folder that the cache binds");
    provider.trust_folder(provider.trust_changes_so_far(), path, &id, at);
}

const FOLDER_A: &str =
    r#"{"files":[{"id":"id-a","name":"a","mimeType":"application/vnd.google-apps.folder"}]}"#;
const FOLDER_B: &str =
    r#"{"files":[{"id":"id-b","name":"b","mimeType":"application/vnd.google-apps.folder"}]}"#;

#[test]
fn a_folder_that_a_look_finds_from_an_older_folder_gets_no_newer_trust() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, FOLDER_A);
    transport.push_response(200, FOLDER_B);
    transport.push_response(200, r#"{"files":[]}"#);
    assert_eq!(
        provider
            .stat(&RemotePath::new("a/b/first.txt").expect("path"))
            .expect("stat"),
        None
    );
    // `a` stands for a read for some seconds more, and `a/b` no longer.
    confirmed_ago(&provider, "a", Duration::from_secs(50));
    confirmed_ago(&provider, "a/b", FOLDER_ID_TRUST + Duration::from_secs(1));

    // A look starts at `a` and finds `b` there. The place of `b` rests
    // on the read of `a`, 50 seconds old.
    let before = provider.request_counts();
    transport.push_response(200, FOLDER_B);
    transport.push_response(200, r#"{"files":[]}"#);
    assert_eq!(
        provider
            .stat(&RemotePath::new("a/b/x.txt").expect("path"))
            .expect("stat"),
        None
    );
    assert_eq!(sent_since(&provider, &before), [(RequestKind::List, 2)]);
    let confirmed = provider.folder_confirmed_at.lock().expect("lock").clone();
    assert_eq!(confirmed["a/b"].0, "id-b");
    assert_eq!(confirmed["a/b"].1, confirmed["a"].1);

    // When that read is too old, an upload into `a/b` confirms the way from
    // the root.
    confirmed_ago(&provider, "a", FOLDER_ID_TRUST + Duration::from_secs(1));
    confirmed_ago(&provider, "a/b", FOLDER_ID_TRUST + Duration::from_secs(1));
    let first = transport.recorded_requests().len();
    let before = provider.request_counts();
    transport.push_response(200, FOLDER_A);
    transport.push_response(200, FOLDER_B);
    assert_eq!(
        provider
            .ensure_parent_id(&RemotePath::new("a/b/y.txt").expect("path"), None)
            .expect("walk"),
        "id-b"
    );
    assert_eq!(sent_since(&provider, &before), [(RequestKind::List, 2)]);
    let asked = &transport.recorded_requests()[first].url;
    assert!(asked.contains("root-folder"), "{asked}");
}

#[test]
fn a_folder_that_an_upload_finds_under_a_confirmed_one_stands_from_its_time() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_confirmed_folder(&transport);
    confirmed_ago(&provider, "t", Duration::from_secs(4));
    confirmed_ago(&provider, "t/p", FOLDER_ID_TRUST + Duration::from_secs(1));
    let before = provider.request_counts();
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-p","name":"p","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    assert_eq!(
        provider
            .ensure_parent_id(&RemotePath::new("t/p/y.txt").expect("path"), None)
            .expect("walk"),
        "id-p"
    );
    assert_eq!(
        sent_since(&provider, &before),
        [(RequestKind::List, 1)],
        "`p` in the confirmed `t`"
    );
    let confirmed = provider.folder_confirmed_at.lock().expect("lock").clone();
    let time = |path: &str| confirmed.get(path).map(|(_, at)| *at);
    assert_eq!(
        time("t/p"),
        time("t"),
        "the place of `p` rests on the read of `t`"
    );
}

#[test]
fn a_time_that_a_path_kept_from_a_folder_that_left_it_confirms_no_folder_bound_there_later() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, FOLDER_A);
    transport.push_response(200, r#"{"files":[]}"#);
    assert_eq!(
        provider
            .stat(&RemotePath::new("a/x.txt").expect("path"))
            .expect("stat"),
        None
    );
    // A look finds the folder under another name, and the cache later
    // binds `a` to another folder with no request that confirms it.
    provider.cache_mapping("b", "id-a");
    provider.cache_mapping("a", "id-a2");
    assert_eq!(provider.trusted_folder_id("a"), None);
    let first = transport.recorded_requests().len();
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-a2","name":"a","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    transport.push_response(200, r#"{"files":[]}"#);
    assert_eq!(
        provider
            .stat(&RemotePath::new("a/y.txt").expect("path"))
            .expect("stat"),
        None
    );
    let asked = &transport.recorded_requests()[first].url;
    assert!(asked.contains("root-folder"), "{asked}");
}

/// A folder that a walk just made is empty, so the walk makes the next folder in it
/// with no look. Another upload can have made that one already.
#[test]
fn a_walk_looks_into_its_new_folder_when_another_upload_was_there() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"id":"id-a"}"#);
    transport.while_request_runs(2, {
        let (provider, transport) = (Arc::downgrade(&provider), Arc::downgrade(&transport));
        move || {
            let provider = provider.upgrade().expect("the provider");
            let transport = transport.upgrade().expect("the transport");
            transport.push_response(200, r#"{"id":"id-b"}"#);
            let made = provider.create_folder_for_an_upload("id-a", "b");
            assert_eq!(made.expect("made"), "id-b");
            transport.push_response(
                200,
                r#"{"files":[{"id":"id-b","name":"b","mimeType":"application/vnd.google-apps.folder"}]}"#,
            );
        }
    });
    let folder = provider
        .ensure_parent_id(&RemotePath::new("a/b/one.txt").expect("path"), None)
        .expect("the folder");
    assert_eq!(folder, "id-b");
    assert_eq!(
        transport.recorded_requests().last().expect("sent").method,
        "GET"
    );
}

/// Another walk is in the new folder at that moment, and it makes something that leaves
/// no record behind. The walk that waited for it looks.
#[test]
fn a_walk_that_waited_looks_into_its_new_folder() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"id":"id-a"}"#);
    let other = provider.folder_makes.turn("id-a/b");
    let folder = std::thread::scope(|scope| {
        let walk = scope.spawn(|| {
            let path = RemotePath::new("a/b/one.txt").expect("path");
            provider.ensure_parent_id(&path, None)
        });
        while provider.folder_makes.waits() == 0 {
            std::thread::yield_now();
        }
        transport.push_response(200, FOLDER_B);
        drop(other);
        walk.join().expect("the walk")
    });
    assert_eq!(folder.expect("the folder"), "id-b");
    let sent = transport.recorded_requests();
    assert_eq!(sent.last().expect("sent").method, "GET");
}

/// The feed moved something while a walk ran, and the walk comes to a folder that is
/// known at that moment. What it makes in that folder is known then.
#[test]
fn a_walk_that_comes_to_a_known_folder_keeps_what_it_makes_in_it() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    transport.push_response(200, FOLDER_A);
    transport.while_request_runs(1, {
        let (provider, transport) = (Arc::downgrade(&provider), Arc::downgrade(&transport));
        move || {
            let provider = provider.upgrade().expect("the provider");
            provider.distrust_folders_at("elsewhere");
            provider.cache_mapping("a/b", "id-b");
            let (seen, now) = (provider.trust_changes_so_far(), crate::time::instant());
            assert!(provider.trust_folder(seen, "a/b", "id-b", now));
            let transport = transport.upgrade().expect("the transport");
            transport.push_response(200, r#"{"files":[]}"#);
            transport.push_response(200, r#"{"id":"id-c"}"#);
        }
    });
    let folder = provider
        .ensure_parent_id(&RemotePath::new("a/b/c/one.txt").expect("path"), None)
        .expect("the folder");
    assert_eq!(folder, "id-c");
    assert_eq!(provider.trusted_folder_id("a/b/c").as_deref(), Some("id-c"));
}

/// Polls the feed while the `nth` request from now runs: its one entry
/// gives the folder `id` the name `name` in the folder `parent`. Then
/// scripts `next`, the answers that the caller of that request gets
/// after it.
fn the_feed_moves_a_folder_while_request_runs(
    provider: &Arc<GoogleDriveProvider>,
    transport: &Arc<ScriptedHttpTransport>,
    nth: usize,
    (id, name, parent): (&'static str, &'static str, &'static str),
    next: Vec<&'static str>,
) {
    let feed = Arc::downgrade(provider);
    let scripted = Arc::downgrade(transport);
    transport.while_request_runs(nth, move || {
        let provider = feed.upgrade().expect("the provider");
        let transport = scripted.upgrade().expect("the transport");
        let changes = poll_the_feed(&provider, &transport, &folder_entry(id, name, parent), &[]);
        assert_eq!(changes.len(), 1, "the feed moves the folder: {changes:?}");
        for answer in next {
            transport.push_response(200, answer);
        }
    });
}

/// Whether the cache binds `path` to an object, or trusts a folder
/// there with no request.
fn kept_at(provider: &GoogleDriveProvider, path: &str) -> (Option<String>, Option<String>) {
    let bound = provider.id_by_path.lock().expect("lock").get(path).cloned();
    (bound, provider.trusted_folder_id(path))
}

#[test]
fn a_walk_from_the_root_keeps_nothing_under_a_folder_that_the_feed_moved_while_it_ran() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    transport.push_response(200, FOLDER_A);
    transport.push_response(200, FOLDER_B);
    // The feed moves `a` to `a2` while the walk lists `b` in it.
    the_feed_moves_a_folder_while_request_runs(
        &provider,
        &transport,
        2,
        ("id-a", "a2", "root-folder"),
        vec![r#"{"files":[]}"#, r#"{"files":[]}"#],
    );
    assert_eq!(
        provider
            .stat(&RemotePath::new("a/b/x.txt").expect("path"))
            .expect("stat"),
        None
    );
    assert_eq!(
        kept_at(&provider, "a/b"),
        (None, None),
        "`b` is at `a2/b` now, and nothing sends a write to `a/b` into it"
    );
}

#[test]
fn a_walk_from_a_confirmed_folder_keeps_nothing_under_it_when_the_feed_moved_it_while_it_ran() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_with_a_confirmed_folder(&transport));
    transport.push_response(200, folder_listed("id-q", "q", "id-p"));
    // The feed moves `t/p` to `t/p2` while the walk lists `q` in it.
    the_feed_moves_a_folder_while_request_runs(
        &provider,
        &transport,
        1,
        ("id-p", "p2", "id-t"),
        // `t/p` moved, so the look is made again, from the root.
        vec![r#"{"files":[]}"#, r#"{"files":[]}"#],
    );
    let before = transport.recorded_requests().len();
    assert_eq!(
        provider
            .stat(&RemotePath::new("t/p/q/x.txt").expect("path"))
            .expect("stat"),
        None
    );
    let walked_from = &transport.recorded_requests()[before].url;
    assert!(walked_from.contains("id-p"), "{walked_from}");
    assert_eq!(kept_at(&provider, "t/p/q"), (None, None));
}

#[test]
fn an_upload_walk_keeps_nothing_under_a_folder_that_the_feed_moved_while_it_ran() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    transport.push_response(200, FOLDER_A);
    transport.push_response(200, FOLDER_B);
    the_feed_moves_a_folder_while_request_runs(
        &provider,
        &transport,
        2,
        ("id-a", "a2", "root-folder"),
        Vec::new(),
    );
    assert_eq!(
        provider
            .ensure_parent_id(&RemotePath::new("a/b/x.txt").expect("path"), None)
            .expect("walk"),
        "id-b",
        "the upload goes where the walk found the folder, as one sent just before the move"
    );
    assert_eq!(kept_at(&provider, "a/b"), (None, None));
}

#[test]
fn a_walk_that_no_change_passed_keeps_what_it_found() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, FOLDER_A);
    transport.push_response(200, FOLDER_B);
    transport.push_response(200, r#"{"files":[]}"#);
    assert_eq!(
        provider
            .stat(&RemotePath::new("a/b/x.txt").expect("path"))
            .expect("stat"),
        None
    );
    for (path, id) in [("a", "id-a"), ("a/b", "id-b")] {
        assert_eq!(
            kept_at(&provider, path),
            (Some(id.to_string()), Some(id.to_string())),
            "{path}"
        );
    }
}

#[test]
fn a_walk_keeps_nothing_of_a_folder_that_the_feed_placed_elsewhere_while_it_ran() {
    // The cache does not know `b` yet. Another device renames it `c`,
    // and the feed reports that while the walk lists `b` in `a`.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    transport.push_response(200, FOLDER_A);
    transport.push_response(200, FOLDER_B);
    the_feed_moves_a_folder_while_request_runs(
        &provider,
        &transport,
        2,
        ("id-b", "c", "id-a"),
        vec![r#"{"files":[]}"#, r#"{"files":[]}"#],
    );
    assert_eq!(
        provider
            .stat(&RemotePath::new("a/b/x.txt").expect("path"))
            .expect("stat"),
        None
    );
    assert_eq!(kept_at(&provider, "a/b"), (None, None));
    assert_eq!(
        provider.id_by_path.lock().expect("lock").get("a/c"),
        Some(&"id-b".to_string()),
        "the place that the feed gave the folder stays"
    );
}

#[test]
fn a_walk_keeps_nothing_under_a_folder_that_a_look_found_elsewhere_while_it_ran() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_with_a_confirmed_folder(&transport));
    transport.push_response(200, folder_listed("id-q", "q", "id-p"));
    transport.push_response(200, r#"{"files":[]}"#);
    // Another look reads `t/p` by its id under the name `p2` while the
    // walk lists `q` in it.
    let look = Arc::downgrade(&provider);
    transport.while_request_runs(1, move || {
        look.upgrade()
            .expect("the provider")
            .cache_mapping("t/p2", "id-p");
    });
    // The look is made again then, from the root.
    transport.push_response(200, r#"{"files":[]}"#);
    assert_eq!(
        provider
            .stat(&RemotePath::new("t/p/q/x.txt").expect("path"))
            .expect("stat"),
        None
    );
    assert_eq!(kept_at(&provider, "t/p/q"), (None, None));
}

#[test]
fn a_listing_binds_nothing_in_a_folder_that_the_feed_moved_while_it_ran() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_with_a_confirmed_folder(&transport));
    // The read of the known folder by its id, then its one page.
    transport.push_response(
        200,
        r#"{"id":"id-p","name":"p","mimeType":"application/vnd.google-apps.folder","parents":["id-t"]}"#,
    );
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-x","name":"x.txt","mimeType":"text/plain","md5Checksum":"aa","size":"1","parents":["id-p"]}]}"#,
    );
    the_feed_moves_a_folder_while_request_runs(
        &provider,
        &transport,
        2,
        ("id-p", "p2", "id-t"),
        Vec::new(),
    );
    let listing = provider
        .enumerate(&RemotePath::new("t/p").expect("path"))
        .expect("listing");
    assert_eq!(listing.len(), 1, "the answer of the listing stands");
    assert_eq!(kept_at(&provider, "t/p/x.txt").0, None);
}

#[test]
fn a_read_of_a_folder_by_its_id_stands_no_longer_than_the_folder_above_it() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_confirmed_folder(&transport);
    provider.cache_mapping("t/p/f.txt", "id-f");
    confirmed_ago(&provider, "t", Duration::from_secs(50));
    confirmed_ago(&provider, "t/p", FOLDER_ID_TRUST + Duration::from_secs(1));
    let before = provider.request_counts();
    transport.push_response(
        200,
        r#"{"id":"id-f","name":"f.txt","mimeType":"text/plain","parents":["id-p"],"md5Checksum":"aa","size":"1"}"#,
    );
    transport.push_response(
        200,
        r#"{"id":"id-p","name":"p","mimeType":"application/vnd.google-apps.folder","parents":["id-t"]}"#,
    );
    assert!(
        provider
            .stat(&RemotePath::new("t/p/f.txt").expect("path"))
            .expect("stat")
            .is_some()
    );
    assert_eq!(
        sent_since(&provider, &before),
        [(RequestKind::Get, 2)],
        "the file and its folder by id; `t` stands for a read"
    );
    let confirmed = provider.folder_confirmed_at.lock().expect("lock").clone();
    assert_eq!(confirmed["t/p"].0, "id-p");
    assert_eq!(
        confirmed["t/p"].1, confirmed["t"].1,
        "the place of `p` rests on the read of `t`, 50 seconds old"
    );
}

#[test]
fn a_removal_of_a_known_path_reads_each_folder_by_its_id_up_to_the_root() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_confirmed_folder(&transport);
    provider.cache_mapping("t/p/f.txt", "id-f");
    // Both folders still stand for a read, and a removal takes neither.
    confirmed_ago(&provider, "t", Duration::from_secs(50));
    confirmed_ago(&provider, "t/p", Duration::from_secs(50));
    let first = transport.recorded_requests().len();
    let before = provider.request_counts();
    transport.push_response(
        200,
        r#"{"id":"id-f","name":"f.txt","mimeType":"text/plain","parents":["id-p"],"md5Checksum":"aa","size":"1"}"#,
    );
    transport.push_response(
        200,
        r#"{"id":"id-p","name":"p","mimeType":"application/vnd.google-apps.folder","parents":["id-t"]}"#,
    );
    transport.push_response(
        200,
        r#"{"id":"id-t","name":"t","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}"#,
    );
    assert!(matches!(
        provider
            .look_for_removal(&RemotePath::new("t/p/f.txt").expect("path"), None)
            .expect("look"),
        RemovalLook::Present(_)
    ));
    assert_eq!(sent_since(&provider, &before), [(RequestKind::Get, 3)]);
    let asked: Vec<String> = transport.recorded_requests()[first..]
        .iter()
        .map(|request| request.url.clone())
        .collect();
    for (asked, id) in asked.iter().zip(["id-f", "id-p", "id-t"]) {
        assert!(asked.contains(&format!("/files/{id}?")), "{asked}");
    }
    // The reads confirmed the way now: a write takes it.
    assert_eq!(provider.trusted_folder_id("t/p"), Some("id-p".to_string()));
}

#[test]
fn a_read_of_a_folder_that_left_its_place_confirms_nothing_for_a_removal() {
    let folder_p = |name: &str, parent: &str, trashed: bool| {
        format!(
            r#"{{"id":"id-p","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["{parent}"],"trashed":{trashed}}}"#
        )
    };
    let cases = [
        ("in the trash", folder_p("p", "id-t", true), false),
        (
            "in another folder",
            folder_p("p", "id-elsewhere", false),
            true,
        ),
        ("under another name", folder_p("p2", "id-t", false), false),
    ];
    for (case, read_of_p, reads_t) in cases {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_with_a_confirmed_folder(&transport);
        provider.cache_mapping("t/p/f.txt", "id-f");
        let before = provider.request_counts();
        transport.push_response(
            200,
            r#"{"id":"id-f","name":"f.txt","mimeType":"text/plain","parents":["id-p"],"md5Checksum":"aa","size":"1"}"#,
        );
        transport.push_response(200, read_of_p);
        if reads_t {
            transport.push_response(
                200,
                r#"{"id":"id-t","name":"t","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}"#,
            );
        }
        // The walk from the root finds no `p` in `t`: for the folder,
        // then for the file.
        for _ in 0..2 {
            transport.push_response(
                200,
                r#"{"files":[{"id":"id-t","name":"t","mimeType":"application/vnd.google-apps.folder"}]}"#,
            );
            transport.push_response(200, r#"{"files":[]}"#);
        }
        let error = provider
            .delete(&RemotePath::new("t/p/f.txt").expect("path"), "op-1", None)
            .expect_err(case);
        assert_eq!(error.kind, ProviderErrorKind::NotFound, "{case}");
        let gets = if reads_t { 3 } else { 2 };
        assert_eq!(
            sent_since(&provider, &before),
            [(RequestKind::List, 4), (RequestKind::Get, gets)],
            "{case}: nothing goes to the trash"
        );
        assert_eq!(provider.trusted_folder_id("t/p"), None, "{case}");
    }
}

/// A transport that runs `hook` before request number `at` (from 0)
/// goes out, as another thread of the daemon can at that moment.
struct HookBefore {
    inner: Arc<ScriptedHttpTransport>,
    at: usize,
    hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl HttpTransport for HookBefore {
    fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
        if self.inner.recorded_requests().len() == self.at {
            let hook = self.hook.lock().expect("hook").take();
            if let Some(hook) = hook {
                hook();
            }
        }
        self.inner.execute(request)
    }
}

#[test]
fn a_walk_confirms_no_folder_that_it_found_in_a_folder_that_joins() {
    // Another thread makes a folder `p` of this device while the walk
    // runs, so the walk began with no folder check owed. The `q` it
    // finds is in that folder, and not where its path says.
    let scripted = Arc::new(ScriptedHttpTransport::new());
    let hooked = Arc::new(HookBefore {
        inner: scripted.clone(),
        at: 2,
        hook: Mutex::new(None),
    });
    scripted.push_response(
        200,
        r#"{"files":[{"id":"root-folder","name":"Vapor","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    let provider = provider_with(hooked.clone());
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    // What the cache held for the path before.
    provider.cache_mapping("t/p/q", "id-old-q");
    let twins = provider.twins.clone();
    *hooked.hook.lock().expect("hook") = Some(Box::new(move || {
        super::twins::NewObjectReport::of_a_folder(&twins, "root-folder", "id-t", "p", "token-p")
            .landed(Some("id-own-p"));
    }));
    let folder = |id: &str, name: &str, parent: &str| {
        format!(
            r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["{parent}"]}}]}}"#
        )
    };
    scripted.push_response(200, folder("id-t", "t", "root-folder"));
    scripted.push_response(200, folder("id-p", "p", "id-t")); // made first, by another device
    scripted.push_response(200, r#"{"files":[]}"#); // no `q` in it
    scripted.push_response(200, folder("id-q", "q", "id-own-p"));
    scripted.push_response(200, r#"{"files":[]}"#); // no `f.txt` in `q`
    assert_eq!(
        provider
            .stat(&RemotePath::new("t/p/q/f.txt").expect("path"))
            .expect("stat"),
        None
    );
    assert_eq!(
        scripted.recorded_requests().len(),
        6,
        "the root and five lists"
    );
    assert_eq!(
        provider.trusted_folder_id("t/p"),
        None,
        "a walk from there would not read the own `p`, which joins it"
    );
    assert_eq!(
        provider.trusted_folder_id("t/p/q"),
        None,
        "the walk did not bind the path, so it confirms nothing there"
    );
}

#[test]
fn a_look_under_a_new_folder_of_this_device_starts_at_the_confirmed_folder_above_it() {
    // This device made `q` and owes its check: `q` can stand for a
    // folder that another device made first. The folders above it join
    // none, so the look lists `q` in the confirmed `t/p`, and again some
    // seconds later.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_confirmed_folder(&transport);
    super::twins::NewObjectReport::of_a_folder(
        &provider.twins,
        "root-folder",
        "id-p",
        "q",
        "token-q",
    )
    .landed(Some("id-q"));
    let folder_q = r#"{"files":[{"id":"id-q","name":"q","mimeType":"application/vnd.google-apps.folder","parents":["id-p"]}]}"#;
    for name in ["f.txt", "g.txt"] {
        confirmed_ago(&provider, "t/p", Duration::from_secs(6));
        let first = transport.recorded_requests().len();
        let before = provider.request_counts();
        transport.push_response(200, folder_q);
        transport.push_response(200, r#"{"files":[]}"#);
        let path = RemotePath::new(format!("t/p/q/{name}")).expect("path");
        assert_eq!(provider.stat(&path).expect("stat"), None);
        assert_eq!(
            sent_since(&provider, &before),
            [(RequestKind::List, 2)],
            "`q` in the confirmed folder above it, then the name in `q`"
        );
        let asked = &transport.recorded_requests()[first].url;
        assert!(asked.contains("id-p"), "{asked}");
        assert_eq!(
            provider.trusted_folder_id("t/p/q"),
            None,
            "it stands from the read of the folder above, and for a short time"
        );
    }
}

#[test]
fn a_walk_confirms_a_new_folder_of_this_device_for_some_seconds_only() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    super::twins::NewObjectReport::of_a_folder(
        &provider.twins,
        "root-folder",
        "id-t",
        "p",
        "token-p",
    )
    .landed(Some("id-p"));
    let folder = |id: &str, name: &str, parent: &str| {
        format!(
            r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["{parent}"]}}]}}"#
        )
    };
    let before = provider.request_counts();
    transport.push_response(200, folder("id-t", "t", "root-folder"));
    transport.push_response(200, folder("id-p", "p", "id-t"));
    transport.push_response(200, folder("id-q", "q", "id-p"));
    transport.push_response(200, r#"{"files":[]}"#);
    assert_eq!(
        provider
            .stat(&RemotePath::new("t/p/q/f.txt").expect("path"))
            .expect("stat"),
        None
    );
    assert_eq!(sent_since(&provider, &before), [(RequestKind::List, 4)]);
    // For some seconds the next file in `q` costs one list.
    assert_eq!(
        provider.trusted_folder_id("t/p/q"),
        Some("id-q".to_string())
    );
    for path in ["t", "t/p", "t/p/q"] {
        confirmed_ago(&provider, path, Duration::from_secs(6));
    }
    assert_eq!(provider.trusted_folder_id("t"), Some("id-t".to_string()));
    assert_eq!(provider.trusted_folder_id("t/p"), None);
    assert_eq!(provider.trusted_folder_id("t/p/q"), None);

    // A look after that starts at `t`, and reads from there which `p` the
    // name stands for.
    let first = transport.recorded_requests().len();
    let before = provider.request_counts();
    transport.push_response(200, folder("id-p", "p", "id-t"));
    transport.push_response(200, folder("id-q", "q", "id-p"));
    transport.push_response(200, r#"{"files":[]}"#);
    assert_eq!(
        provider
            .stat(&RemotePath::new("t/p/q/g.txt").expect("path"))
            .expect("stat"),
        None
    );
    assert_eq!(sent_since(&provider, &before), [(RequestKind::List, 3)]);
    let asked = &transport.recorded_requests()[first].url;
    assert!(asked.contains("id-t"), "{asked}");
}

#[test]
fn a_new_small_file_in_a_folder_that_an_upload_confirmed_costs_one_list_and_its_upload() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with_a_confirmed_folder(&transport);
    let before = provider.request_counts();
    let first = transport.recorded_requests().len();
    transport.push_response(200, r#"{"files":[]}"#); // the name is free
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("new.js");
    std::fs::write(&source, b"export const v = 1;\n").expect("seed");
    transport.push_response(
        200,
        format!(
            r#"{{"id":"new-file","md5Checksum":"{}"}}"#,
            md5_hex_of_bytes(b"export const v = 1;\n")
        ),
    );
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("t/p/new.js").expect("path"),
            op_id: "dev-op-new".to_string(),
            precondition: RemotePrecondition::Absent,
        })
        .expect("session");
    match session.step(u64::MAX).expect("step") {
        TransferStep::Completed(outcome) => {
            assert_eq!(outcome.remote_id.as_deref(), Some("new-file"));
        }
        other => panic!("a small upload ends in one step, got {other:?}"),
    }
    assert_eq!(
        sent_since(&provider, &before),
        [(RequestKind::List, 1), (RequestKind::Upload, 1)],
        "the name in the folder, then the create"
    );
    let asked = &transport.recorded_requests()[first].url;
    assert!(
        asked.contains("id-p"),
        "the look starts at the folder: {asked}"
    );
    let create = transport.recorded_requests().pop().expect("the create");
    assert!(
        String::from_utf8_lossy(&create.body).contains(r#""parents":["id-p"]"#),
        "the file goes into the confirmed folder"
    );
}

/// The transfer reports what the object holds, and the engine compares
/// that with the hash it planned to send. A provider that failed the
/// transfer here would leave the engine with an object it knows
/// nothing of.
#[test]
fn an_upload_reports_the_checksum_that_drive_stored_also_when_it_is_another() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, r#"{"files":[]}"#); // resolve absent
    transport.push_response_with_headers(
        200,
        "",
        vec![(
            "Location".to_string(),
            "https://upload.example/session-9".to_string(),
        )],
    );
    transport.push_response(308, "");
    // Drive answers with the checksum and the size of other bytes.
    transport.push_response(
        200,
        r#"{"id":"big","size":"19","md5Checksum":"0123456789abcdef"}"#,
    );

    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("big.bin");
    std::fs::write(
        &source,
        vec![7_u8; (SIMPLE_UPLOAD_MAX_BYTES + CHUNK_GRANULARITY) as usize],
    )
    .expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("big.bin").expect("path"),
            op_id: "dev-op9".to_string(),
            precondition: RemotePrecondition::None,
        })
        .expect("session");
    session.step(SIMPLE_UPLOAD_MAX_BYTES).expect("initiate");
    session.step(SIMPLE_UPLOAD_MAX_BYTES).expect("chunk 1");
    let TransferStep::Completed(outcome) = session.step(u64::MAX).expect("the object is there")
    else {
        panic!("the last chunk ends the upload");
    };
    assert_eq!(outcome.content_hash, "0123456789abcdef");
    assert_eq!(outcome.bytes_total, 19, "the size of what the object holds");
    assert_eq!(outcome.remote_id.as_deref(), Some("big"));
}

#[test]
fn an_upload_in_one_request_reports_the_size_of_what_it_sent() {
    // A program writes more into the file and takes it back. The upload
    // begins while the file is longer, and reads it when it holds the
    // planned bytes again. They land, and the outcome must not hold the
    // size from the moment the upload began.
    let content = b"the planned bytes";
    for stored_size in [None, Some(content.len())] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let scratch = tempfile::TempDir::new().expect("scratch");
        let source = scratch.path().join("note.txt");
        std::fs::write(&source, content).expect("seed");
        let planned = planned_hash(&source);
        std::fs::write(&source, b"the planned bytes and more").expect("a longer file");
        transport.push_response(200, r#"{"files":[]}"#); // the name is free
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned,
                local_source: source.clone(),
                remote_path: RemotePath::new("note.txt").expect("path"),
                op_id: "dev-op-size".to_string(),
                precondition: RemotePrecondition::None,
            })
            .expect("session");
        std::fs::write(&source, content).expect("the planned bytes again");
        let size = stored_size.map_or(String::new(), |size| format!(r#""size":"{size}","#));
        transport.push_response(
            200,
            format!(
                r#"{{"id":"note",{size}"md5Checksum":"{}"}}"#,
                md5_hex_of_bytes(content)
            ),
        );
        let TransferStep::Completed(outcome) = session.step(u64::MAX).expect("the bytes land")
        else {
            panic!("one request ends the upload");
        };
        assert_eq!(outcome.content_hash, md5_hex_of_bytes(content));
        assert_eq!(
            outcome.bytes_total,
            content.len() as u64,
            "with the size in the answer: {}",
            stored_size.is_some()
        );
    }
}

#[test]
fn large_upload_is_resumable_with_content_range_chunks() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, r#"{"files":[]}"#); // resolve absent
    transport.push_response_with_headers(
        200,
        "",
        vec![(
            "Location".to_string(),
            "https://upload.example/session-1".to_string(),
        )],
    );
    transport.push_response(308, ""); // first chunk accepted
    // Two 256KiB-aligned chunks beyond the simple-upload threshold.
    let payload = vec![7_u8; (SIMPLE_UPLOAD_MAX_BYTES + CHUNK_GRANULARITY) as usize];
    let sent_md5 = md5_hex_of_bytes(&payload);
    transport.push_response(200, format!(r#"{{"id":"big","md5Checksum":"{sent_md5}"}}"#)); // final

    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("big.bin");
    std::fs::write(&source, &payload).expect("seed");

    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("big.bin").expect("path"),
            op_id: "dev-op2".to_string(),
            precondition: RemotePrecondition::None,
        })
        .expect("session");

    // Step 1: initiation.
    assert!(matches!(
        session.step(SIMPLE_UPLOAD_MAX_BYTES).expect("initiate"),
        TransferStep::Progressed { .. }
    ));
    // Step 2: first chunk (bounded by max_bytes → 5MB aligned down).
    assert!(matches!(
        session.step(SIMPLE_UPLOAD_MAX_BYTES).expect("chunk 1"),
        TransferStep::Progressed { .. }
    ));
    // Step 3: remainder completes.
    let outcome = match session.step(u64::MAX).expect("chunk 2") {
        TransferStep::Completed(outcome) => outcome,
        other => panic!("expected completion, got {other:?}"),
    };
    assert_eq!(outcome.content_hash, sent_md5);

    let requests = transport.recorded_requests();
    let initiate = &requests[2];
    assert!(initiate.url.contains("uploadType=resumable"));
    assert!(
        initiate.url.contains("fields=") && initiate.url.contains("md5Checksum"),
        "the request that opens the session asks for the checksum: {}",
        initiate.url
    );
    let chunk1 = &requests[3];
    assert_eq!(chunk1.url, "https://upload.example/session-1");
    let range = chunk1
        .headers
        .iter()
        .find(|(name, _)| name == "Content-Range")
        .map(|(_, value)| value.clone())
        .expect("content range");
    assert!(range.starts_with("bytes 0-"), "range was {range}");
    let chunk2 = &requests[4];
    let range2 = chunk2
        .headers
        .iter()
        .find(|(name, _)| name == "Content-Range")
        .map(|(_, value)| value.clone())
        .expect("content range");
    assert!(
        range2.ends_with(&format!("/{}", SIMPLE_UPLOAD_MAX_BYTES + CHUNK_GRANULARITY)),
        "total must ride in the range: {range2}"
    );
}

#[test]
fn download_fails_a_range_that_returns_no_bytes() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        r#"{"files":[{"id":"dl","name":"data.bin","mimeType":"application/octet-stream","size":"8"}]}"#,
    );
    transport.push_response(206, ""); // a proxy answered the range with nothing

    let scratch = tempfile::TempDir::new().expect("scratch");
    let mut session = provider
        .begin_download(DownloadRequest {
            remote_path: RemotePath::new("data.bin").expect("path"),
            destination: scratch.path().join("data.bin"),
        })
        .expect("session");
    let error = session
        .step(4)
        .expect_err("an empty range body must fail the step");
    assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Transient);
    assert!(error.message.contains("empty body"), "{}", error.message);
}

#[test]
fn download_streams_ranges_and_hashes_with_md5() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        r#"{"files":[{"id":"dl","name":"data.bin","mimeType":"application/octet-stream","size":"8"}]}"#,
    );
    transport.push_response(206, "1234"); // first range
    transport.push_response(206, "5678"); // second range

    let scratch = tempfile::TempDir::new().expect("scratch");
    let destination = scratch.path().join("data.bin");
    let mut session = provider
        .begin_download(DownloadRequest {
            remote_path: RemotePath::new("data.bin").expect("path"),
            destination: destination.clone(),
        })
        .expect("session");

    assert!(matches!(
        session.step(4).expect("range 1"),
        TransferStep::Progressed {
            bytes_transferred: 4
        }
    ));
    let outcome = match session.step(4).expect("range 2") {
        TransferStep::Completed(outcome) => outcome,
        other => panic!("expected completion, got {other:?}"),
    };
    assert_eq!(outcome.bytes_total, 8);
    assert_eq!(outcome.content_hash, md5_hex_of_bytes(b"12345678"));
    assert_eq!(std::fs::read(&destination).expect("payload"), b"12345678");

    let requests = transport.recorded_requests();
    let first_range = requests[2]
        .headers
        .iter()
        .find(|(name, _)| name == "Range")
        .map(|(_, value)| value.clone())
        .expect("range header");
    assert_eq!(first_range, "bytes=0-3");
}

#[test]
fn a_download_makes_no_folder_on_this_device() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        r#"{"files":[{"id":"dl","name":"data.bin","mimeType":"application/octet-stream","size":"8"}]}"#,
    );

    let scratch = tempfile::TempDir::new().expect("scratch");
    let folder = scratch.path().join("docs");
    let error = match provider.begin_download(DownloadRequest {
        remote_path: RemotePath::new("data.bin").expect("path"),
        destination: folder.join("data.bin"),
    }) {
        Ok(_) => panic!("a download with no folder must fail"),
        Err(error) => error,
    };
    assert_eq!(error.kind, ProviderErrorKind::Transient, "{error}");
    assert!(!folder.exists(), "only the engine makes a folder here");
}

#[test]
fn a_download_that_does_not_match_drives_checksum_is_thrown_away_and_read_again() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    // Drive describes the file as it was when the download began.
    let described = md5_hex_of_bytes(b"12345678");
    transport.push_response(
        200,
        format!(
            r#"{{"files":[{{"id":"dl","name":"data.bin","mimeType":"application/octet-stream","size":"8","md5Checksum":"{described}"}}]}}"#
        ),
    );
    // The file is replaced between the two ranges: the head of one
    // version and the tail of another.
    transport.push_response(206, "1234");
    transport.push_response(206, "WXYZ");

    let scratch = tempfile::TempDir::new().expect("scratch");
    let destination = scratch.path().join("data.bin");
    let mut session = provider
        .begin_download(DownloadRequest {
            remote_path: RemotePath::new("data.bin").expect("path"),
            destination: destination.clone(),
        })
        .expect("session");
    session.step(4).expect("range 1");
    let error = session
        .step(4)
        .expect_err("mixed content must not complete");
    assert_eq!(error.kind, ProviderErrorKind::Transient);
    assert!(
        !destination.exists(),
        "the mixed payload is not left where an apply would find it"
    );
}

#[test]
fn delete_moves_the_file_to_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        r#"{"files":[{"id":"victim","name":"gone.txt","mimeType":"text/plain"}]}"#,
    );
    transport.push_response(200, r#"{"id":"victim","trashed":true}"#);

    provider
        .delete(&RemotePath::new("gone.txt").expect("path"), "op-del", None)
        .expect("delete");

    let requests = transport.recorded_requests();
    let trash = requests.last().expect("trash request");
    assert_eq!(trash.method, "PATCH");
    let body: serde_json::Value = serde_json::from_slice(&trash.body).expect("json");
    assert_eq!(body["trashed"], true, "delete must trash, not purge");
}

/// The entry that a caller holds after a look at the file `id` under
/// the name `gone.txt`, with the checksum `md5`.
fn seen_file(id: &str, md5: &str) -> RemoteEntry {
    RemoteEntry {
        path: RemotePath::new("gone.txt").expect("path"),
        kind: RemoteEntryKind::File,
        size_bytes: 3,
        modified_at: SystemTime::UNIX_EPOCH,
        content_hash: Some(md5.to_string()),
        op_id: None,
        id: Some(id.to_string()),
        tag_is_of_a_move: false,
    }
}

fn file_object(id: &str, md5: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"gone.txt","mimeType":"text/plain","size":"3","md5Checksum":"{md5}","parents":["root-folder"]}}"#
    )
}

/// What the `PATCH` requests that leave an object in its folder set
/// for `trashed`, in order.
fn trash_requests(transport: &ScriptedHttpTransport) -> Vec<bool> {
    transport
        .recorded_requests()
        .iter()
        .filter(|request| request.method == "PATCH" && !request.url.contains("addParents"))
        .filter_map(sets_for_the_trash)
        .collect()
}

/// What each request that gives an object another folder sets for
/// `trashed`, in order.
fn what_the_moves_set_for_the_trash(transport: &ScriptedHttpTransport) -> Vec<Option<bool>> {
    transport
        .recorded_requests()
        .iter()
        .filter(|request| request.method == "PATCH" && request.url.contains("addParents"))
        .map(sets_for_the_trash)
        .collect()
}

fn sets_for_the_trash(request: &HttpRequest) -> Option<bool> {
    serde_json::from_slice::<serde_json::Value>(&request.body)
        .ok()?
        .get("trashed")?
        .as_bool()
}

#[test]
fn a_delete_removes_the_file_that_the_caller_saw() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        format!(r#"{{"files":[{}]}}"#, file_object("victim", "aaa")),
    );
    transport.push_response(200, file_object("victim", "aaa"));

    let outcome = provider
        .delete(
            &RemotePath::new("gone.txt").expect("path"),
            "op-del",
            Some(&seen_file("victim", "aaa")),
        )
        .expect("delete");

    assert_eq!(outcome, DeleteOutcome::Removed);
    assert_eq!(trash_requests(&transport), vec![true]);
}

#[test]
fn a_delete_takes_back_a_file_that_changed_before_the_request_landed() {
    // The lookup still shows the bytes that the caller saw. Another
    // device writes the file before the trash request lands: the
    // answer of the request is the object as it went.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        format!(r#"{{"files":[{}]}}"#, file_object("victim", "aaa")),
    );
    transport.push_response(200, file_object("victim", "bbb"));
    // The name is free.
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"victim","trashed":false}"#);

    let outcome = provider
        .delete(
            &RemotePath::new("gone.txt").expect("path"),
            "op-del",
            Some(&seen_file("victim", "aaa")),
        )
        .expect("delete");

    assert_eq!(outcome, DeleteOutcome::NotAsSeen);
    assert_eq!(
        trash_requests(&transport),
        vec![true, false],
        "the file went to the trash and came back"
    );
}

#[test]
fn a_delete_sends_nothing_for_an_object_that_the_lookup_shows_changed() {
    for now in [file_object("another", "aaa"), file_object("victim", "bbb")] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        transport.push_response(200, format!(r#"{{"files":[{now}]}}"#));

        let outcome = provider
            .delete(
                &RemotePath::new("gone.txt").expect("path"),
                "op-del",
                Some(&seen_file("victim", "aaa")),
            )
            .expect("delete");

        assert_eq!(outcome, DeleteOutcome::NotAsSeen, "{now}");
        assert_eq!(trash_requests(&transport), Vec::<bool>::new(), "{now}");
    }
}

#[test]
fn a_file_that_is_gone_for_good_on_its_way_back_is_no_failure() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        format!(r#"{{"files":[{}]}}"#, file_object("victim", "aaa")),
    );
    transport.push_response(200, file_object("victim", "bbb"));
    transport.push_response(200, NO_ENTRY);
    transport.push_response(404, r#"{"error":{"code":404,"message":"File not found"}}"#);

    let outcome = provider
        .delete(
            &RemotePath::new("gone.txt").expect("path"),
            "op-del",
            Some(&seen_file("victim", "aaa")),
        )
        .expect("delete");

    assert_eq!(outcome, DeleteOutcome::NotAsSeen);
}

const FOLDER_OBJECT: &str = r#"{"id":"d1","name":"Reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}"#;

const REMOVED_BEFORE: &str =
    r#"{"id":"f1","name":"old.txt","mimeType":"text/plain","explicitlyTrashed":true}"#;
const CAME_IN: &str =
    r#"{"id":"f2","name":"new.txt","mimeType":"text/plain","explicitlyTrashed":false}"#;
const NO_ENTRY: &str = r#"{"files":[]}"#;

fn entries(entries: &[&str]) -> String {
    format!(r#"{{"files":[{}]}}"#, entries.join(","))
}

/// Deletes the folder `Reports` (`d1`), which the caller saw empty.
/// `answers` are the responses after the lookup of the folder.
fn delete_the_folder_seen_empty(
    answers: &[(u16, String)],
) -> (
    Result<DeleteOutcome, ProviderError>,
    Arc<ScriptedHttpTransport>,
) {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
    for (status, body) in answers {
        transport.push_response(*status, body.clone());
    }
    let look = RemoteEntry {
        path: RemotePath::new("Reports").expect("path"),
        kind: RemoteEntryKind::Directory,
        size_bytes: 0,
        modified_at: SystemTime::UNIX_EPOCH,
        content_hash: None,
        op_id: None,
        id: Some("d1".to_string()),
        tag_is_of_a_move: false,
    };
    let outcome = provider.delete(
        &RemotePath::new("Reports").expect("path"),
        "op-del",
        Some(&look),
    );
    (outcome, transport)
}

/// The requests that list what the folder `d1` holds: whether each
/// one asks only for the entries outside the trash.
fn folder_listings(transport: &ScriptedHttpTransport) -> Vec<bool> {
    transport
        .recorded_requests()
        .iter()
        .filter(|request| request.method == "GET" && request.url.contains("explicitlyTrashed"))
        .map(|request| request.url.contains("trashed%20%3D%20false"))
        .collect()
}

/// The requests that give an object another folder: the object, and
/// the query of the request.
fn moves(transport: &ScriptedHttpTransport) -> Vec<String> {
    transport
        .recorded_requests()
        .iter()
        .filter(|request| request.method == "PATCH" && request.url.contains("addParents"))
        .map(|request| {
            request
                .url
                .rsplit("/files/")
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .collect()
}

#[test]
fn a_delete_sends_nothing_for_a_folder_that_holds_an_entry_now() {
    // The caller saw the folder empty, and another device put a file
    // in it since. The listing before the request shows the file.
    let (outcome, transport) = delete_the_folder_seen_empty(&[(200, entries(&[CAME_IN]))]);
    assert_eq!(outcome.expect("delete"), DeleteOutcome::NotAsSeen);
    assert_eq!(trash_requests(&transport), Vec::<bool>::new());
    assert_eq!(
        folder_listings(&transport),
        vec![true],
        "the listing leaves out what is in the trash"
    );

    // The file is on a later page of the listing.
    let doc = r#"{"id":"g1","name":"Plan","mimeType":"application/vnd.google-apps.document"}"#;
    let (outcome, transport) = delete_the_folder_seen_empty(&[
        (200, format!(r#"{{"nextPageToken":"p2","files":[{doc}]}}"#)),
        (200, entries(&[CAME_IN])),
    ]);
    assert_eq!(outcome.expect("delete"), DeleteOutcome::NotAsSeen);
    assert_eq!(trash_requests(&transport), Vec::<bool>::new());
}

#[test]
fn a_delete_removes_a_folder_whose_entries_went_before() {
    // Drive puts a folder into the trash with everything in it. An
    // entry that the engine removed before went by a request of its
    // own, and no other entry is in the folder.
    let (outcome, transport) = delete_the_folder_seen_empty(&[
        (200, NO_ENTRY.to_string()),
        (200, FOLDER_OBJECT.to_string()),
        (200, entries(&[REMOVED_BEFORE])),
    ]);
    assert_eq!(outcome.expect("delete"), DeleteOutcome::Removed);
    assert_eq!(trash_requests(&transport), vec![true]);
    assert_eq!(
        folder_listings(&transport),
        vec![true, false],
        "the listing after the request reads the entries in the trash too"
    );
}

#[test]
fn an_entry_that_came_in_moves_out_of_the_folder_in_the_trash() {
    // A file landed in the folder between the listing and the request,
    // so it went into the trash with the folder. It moves into a new
    // folder of the same name. The folder that went stays in the
    // trash: its way back would bring `old.txt` back too.
    let rescue = [
        // No folder of the name is outside the trash.
        (200, NO_ENTRY.to_string()),
        (200, r#"{"id":"d2"}"#.to_string()),
        (200, r#"{"id":"f2"}"#.to_string()),
    ];
    let one_page = [
        (200, NO_ENTRY.to_string()),
        (200, FOLDER_OBJECT.to_string()),
        (200, entries(&[REMOVED_BEFORE, CAME_IN])),
    ];
    let two_pages = [
        (200, NO_ENTRY.to_string()),
        (200, FOLDER_OBJECT.to_string()),
        (
            200,
            format!(r#"{{"nextPageToken":"p2","files":[{REMOVED_BEFORE}]}}"#),
        ),
        (200, entries(&[CAME_IN])),
    ];
    for listing in [&one_page[..], &two_pages[..]] {
        let (outcome, transport) = delete_the_folder_seen_empty(&[listing, &rescue[..]].concat());
        assert_eq!(outcome.expect("delete"), DeleteOutcome::NotAsSeen);
        assert_eq!(
            trash_requests(&transport),
            vec![true],
            "the folder that went stays in the trash"
        );
        let requests = transport.recorded_requests();
        let made: Vec<serde_json::Value> = requests
            .iter()
            .filter(|request| request.method == "POST")
            .filter_map(|request| serde_json::from_slice(&request.body).ok())
            .collect();
        assert_eq!(made.len(), 1, "one new folder");
        assert_eq!(made[0]["name"], "Reports");
        assert_eq!(made[0]["parents"][0], "root-folder");
        assert_eq!(
            moves(&transport),
            vec!["f2?fields=id&addParents=d2&removeParents=d1"],
            "only the entry that no deletion removed moves"
        );
        assert_eq!(
            what_the_moves_set_for_the_trash(&transport),
            vec![Some(false)],
            "Drive can mark the entry as in the trash with the folder, so the request that \
             moves it takes it out"
        );
    }
}

#[test]
fn an_entry_that_came_in_moves_into_the_folder_that_has_the_name_now() {
    // Another device made the folder again before this one looked.
    let again = r#"{"id":"d9","name":"Reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}"#;
    let (outcome, transport) = delete_the_folder_seen_empty(&[
        (200, NO_ENTRY.to_string()),
        (200, FOLDER_OBJECT.to_string()),
        (200, entries(&[CAME_IN])),
        (200, entries(&[again])),
        (200, r#"{"id":"f2"}"#.to_string()),
    ]);
    assert_eq!(outcome.expect("delete"), DeleteOutcome::NotAsSeen);
    assert_eq!(trash_requests(&transport), vec![true]);
    assert_eq!(
        moves(&transport),
        vec!["f2?fields=id&addParents=d9&removeParents=d1"]
    );
    assert_eq!(
        what_the_moves_set_for_the_trash(&transport),
        vec![Some(false)]
    );
}

#[test]
fn a_folder_comes_back_when_an_entry_cannot_move_out_of_it() {
    // The new folder cannot be made. The entry that no deletion
    // compared has no other way out of the trash than with the folder.
    let (outcome, transport) = delete_the_folder_seen_empty(&[
        (200, NO_ENTRY.to_string()),
        (200, FOLDER_OBJECT.to_string()),
        (200, entries(&[REMOVED_BEFORE, CAME_IN])),
        (200, NO_ENTRY.to_string()),
        (500, "{}".to_string()),
        // The name of the folder is free.
        (200, NO_ENTRY.to_string()),
        (200, r#"{"id":"d1","trashed":false}"#.to_string()),
    ]);
    assert_eq!(outcome.expect("delete"), DeleteOutcome::NotAsSeen);
    assert_eq!(trash_requests(&transport), vec![true, false]);
}

#[test]
fn a_delete_with_no_look_asks_nothing_about_what_a_folder_holds() {
    // A mirror removes whatever the path holds: one request, as for a
    // file.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
    transport.push_response(200, FOLDER_OBJECT);
    let before = transport.recorded_requests().len();

    let outcome = provider
        .delete(&RemotePath::new("Reports").expect("path"), "op-del", None)
        .expect("delete");

    assert_eq!(outcome, DeleteOutcome::Removed);
    assert_eq!(transport.recorded_requests().len() - before, 2);
}

/// A Google Docs file that came into the folder `d1`.
const DOC_CAME_IN: &str = r#"{"id":"g1","name":"Plan","mimeType":"application/vnd.google-apps.document","explicitlyTrashed":false,"modifiedTime":"2026-12-01T10:00:00.000Z"}"#;

fn unlisted(id: &str, name: &str, modified_at_ms: u64) -> crate::UnlistedObject {
    crate::UnlistedObject {
        id: id.to_string(),
        name: name.to_string(),
        modified_at_ms,
        size: None,
        folder: false,
    }
}

#[test]
fn a_folder_stays_with_what_no_listing_shows_the_engine() {
    // A Google Doc and names with a slash are in no listing, so the
    // engine never compared them, and they do not go with the folder.
    let unseen = r#"{"files":[
            {"id":"g1","name":"Plan","mimeType":"application/vnd.google-apps.document","size":"1024","explicitlyTrashed":false,"modifiedTime":"2026-12-01T10:00:00.000Z"},
            {"id":"g2","name":"a/b.txt","mimeType":"text/plain","size":"4","explicitlyTrashed":false,"modifiedTime":"2026-12-01T10:05:00.000Z"},
            {"id":"g3","name":"Old/New","mimeType":"application/vnd.google-apps.folder","explicitlyTrashed":false,"modifiedTime":"2026-12-01T10:05:00.000Z"}
        ]}"#;
    let (outcome, transport) = delete_the_folder_seen_empty(&[(200, unseen.to_string())]);
    assert_eq!(
        outcome.expect("delete"),
        DeleteOutcome::KeptFor(vec![
            crate::UnlistedObject {
                size: Some(1024),
                ..unlisted("g1", "Plan", 1_796_119_200_000)
            },
            crate::UnlistedObject {
                size: Some(4),
                ..unlisted("g2", "a/b.txt", 1_796_119_500_000)
            },
            crate::UnlistedObject {
                folder: true,
                ..unlisted("g3", "Old/New", 1_796_119_500_000)
            },
        ])
    );
    assert_eq!(trash_requests(&transport), Vec::<bool>::new());
    assert_eq!(moves(&transport), Vec::<String>::new());
    // The read before a removal asks for the size, so the listing
    // that names the objects asks for it too.
    let listings: Vec<String> = transport
        .recorded_requests()
        .iter()
        .filter(|request| request.method == "GET" && request.url.contains("explicitlyTrashed"))
        .map(|request| request.url.clone())
        .collect();
    assert!(!listings.is_empty());
    for url in listings {
        assert!(url.contains("mimeType,size,"), "{url}");
    }
}

#[test]
fn an_object_that_no_listing_shows_and_came_in_keeps_the_folder() {
    // The file landed between the listing and the request, so it went
    // into the trash with the folder. It moves into a new folder of the
    // same name, and the folder is kept for it.
    let (outcome, transport) = delete_the_folder_seen_empty(&[
        (200, NO_ENTRY.to_string()),
        (200, FOLDER_OBJECT.to_string()),
        (200, entries(&[REMOVED_BEFORE, DOC_CAME_IN])),
        (200, NO_ENTRY.to_string()),
        (200, r#"{"id":"d2"}"#.to_string()),
        (200, r#"{"id":"g1"}"#.to_string()),
    ]);
    assert_eq!(
        outcome.expect("delete"),
        DeleteOutcome::KeptFor(vec![unlisted("g1", "Plan", 1_796_119_200_000)])
    );
    assert_eq!(trash_requests(&transport), vec![true]);
    assert_eq!(
        moves(&transport),
        vec!["g1?fields=id&addParents=d2&removeParents=d1"]
    );
}

#[test]
fn only_a_named_object_as_it_was_named_goes_to_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let object = |id: &str, name: &str, parent: &str, at: &str, trashed: bool| {
        format!(
            r#"{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.document","parents":["{parent}"],"trashed":{trashed},"modifiedTime":"{at}"}}"#
        )
    };
    let at = "2026-12-01T10:00:00.000Z";
    let later = "2026-12-01T11:00:00.000Z";
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
    // As named: it goes.
    transport.push_response(200, object("g1", "Plan", "d1", at, false));
    transport.push_response(200, object("g1", "Plan", "d1", at, true));
    // Renamed after the question: it stays.
    transport.push_response(200, object("g2", "Notes v2", "d1", at, false));
    // Saved again between the look and the request: it comes back.
    transport.push_response(200, object("g3", "Slides", "d1", at, false));
    transport.push_response(200, object("g3", "Slides", "d1", later, true));
    transport.push_response(200, object("g3", "Slides", "d1", later, false));
    // Gone, in another folder, and in the trash already.
    transport.push_response(404, r#"{"error":{"code":404,"message":"File not found"}}"#);
    transport.push_response(200, object("g5", "Moved", "elsewhere", at, false));
    transport.push_response(200, object("g6", "Trashed", "d1", at, true));
    let named = [
        unlisted("g1", "Plan", 1_796_119_200_000),
        unlisted("g2", "Notes", 1_796_119_200_000),
        unlisted("g3", "Slides", 1_796_119_200_000),
        unlisted("g4", "Gone", 1_796_119_200_000),
        unlisted("g5", "Moved", 1_796_119_200_000),
        unlisted("g6", "Trashed", 1_796_119_200_000),
    ];

    let removal = provider
        .remove_unlisted(&RemotePath::new("Reports").expect("path"), &named, &|| true)
        .expect("removal");

    assert_eq!(removal.removed, vec![named[0].clone()]);
    assert_eq!(
        removal.changed,
        vec![
            unlisted("g2", "Notes v2", 1_796_119_200_000),
            unlisted("g3", "Slides", 1_796_122_800_000),
        ]
    );
    assert_eq!(removal.gone, named[3..].to_vec());
    assert_eq!(trash_requests(&transport), vec![true, true, false]);
}

/// The Google Docs file `id` named `name`, as the listing of its
/// folder names it: Drive gives a size for such a file.
fn named_doc(id: &str, name: &str, modified_at_ms: u64) -> crate::UnlistedObject {
    crate::UnlistedObject {
        size: Some(1024),
        ..unlisted(id, name, modified_at_ms)
    }
}

/// The Google Docs file `id` named `name` in the folder `parent`,
/// last saved at `at`.
fn doc(id: &str, name: &str, parent: &str, at: &str, trashed: bool) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.document","size":"1024","parents":["{parent}"],"trashed":{trashed},"explicitlyTrashed":{trashed},"modifiedTime":"{at}"}}"#
    )
}

#[test]
fn a_named_object_that_a_listing_shows_now_is_gone_and_stays() {
    // Named as `a/b.txt`, a name that no listing shows. It has a name
    // that syncs now, so normal sync owns it.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
    transport.push_response(
        200,
        r#"{"id":"g2","name":"a-b.txt","mimeType":"text/plain","parents":["d1"],"trashed":false,"size":"4","modifiedTime":"2026-12-01T10:05:00.000Z"}"#,
    );
    let named = [unlisted("g2", "a/b.txt", 1_796_119_500_000)];

    let removal = provider
        .remove_unlisted(&RemotePath::new("Reports").expect("path"), &named, &|| true)
        .expect("removal");

    assert_eq!(removal.gone, named.to_vec());
    assert!(removal.removed.is_empty() && removal.changed.is_empty());
    assert_eq!(trash_requests(&transport), Vec::<bool>::new());
    assert!(started_records(&provider).is_empty());
}

/// The script, with each entry of a listing cut down to the fields
/// that the request names, as Drive answers.
struct SelectsFields(Arc<ScriptedHttpTransport>);

impl HttpTransport for SelectsFields {
    fn execute(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponse, crate::http::HttpTransportError> {
        let named: Option<Vec<String>> = request
            .url
            .split("files(")
            .nth(1)
            .and_then(|rest| rest.split(')').next())
            .map(|fields| fields.split(',').map(str::to_string).collect());
        let mut response = self.0.execute(request)?;
        if let Some(named) = named
            && let Ok(mut body) = serde_json::from_slice::<serde_json::Value>(&response.body)
            && let Some(files) = body.get_mut("files").and_then(|files| files.as_array_mut())
        {
            for file in files.iter_mut().filter_map(|file| file.as_object_mut()) {
                file.retain(|key, _| named.contains(key));
            }
            response.body = serde_json::to_vec(&body).expect("a listing");
        }
        Ok(response)
    }
}

#[test]
fn a_first_remove_takes_a_file_with_a_size_as_its_folder_listed_it() {
    let pdf = |trashed: bool| {
        format!(
            r#"{{"id":"g2","name":"a/b.pdf","mimeType":"application/pdf","size":"4096","parents":["d1"],"trashed":{trashed},"explicitlyTrashed":{trashed},"modifiedTime":"2026-12-01T10:05:00.000Z"}}"#
        )
    };
    let transport = Arc::new(ScriptedHttpTransport::new());
    let selects = || -> Arc<dyn HttpTransport> { Arc::new(SelectsFields(transport.clone())) };
    let ensured = |transport: Arc<dyn HttpTransport>, scripted: &ScriptedHttpTransport| {
        scripted.push_response(
            200,
            r#"{"files":[{"id":"root-folder","name":"Vapor","mimeType":"application/vnd.google-apps.folder"}]}"#,
        );
        let provider = provider_with(transport);
        provider.ensure_cloud_root("/Vapor").expect("ensure");
        provider
    };
    let reports = RemotePath::new("Reports").expect("path");

    // The deletion of the folder lists it and names the file.
    let provider = ensured(selects(), &transport);
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
    transport.push_response(200, entries(&[&pdf(false)]));
    let look = RemoteEntry {
        path: reports.clone(),
        kind: RemoteEntryKind::Directory,
        size_bytes: 0,
        modified_at: SystemTime::UNIX_EPOCH,
        content_hash: None,
        op_id: None,
        id: Some("d1".to_string()),
        tag_is_of_a_move: false,
    };
    let DeleteOutcome::KeptFor(named) = provider
        .delete(&reports, "op-del", Some(&look))
        .expect("delete")
    else {
        panic!("the folder stays for the file");
    };
    assert_eq!(named.len(), 1);
    assert_eq!(named[0].size, Some(4096));

    // The answer, from the next start: the file goes at once, and no
    // second question opens for it.
    let provider = ensured(selects(), &transport);
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
    transport.push_response(200, pdf(false));
    transport.push_response(200, pdf(true));
    let removal = provider
        .remove_unlisted(&reports, &named, &|| true)
        .expect("removal");
    assert_eq!(removal.removed, named, "{removal:?}");
    assert!(removal.changed.is_empty());
}

#[test]
fn an_object_that_the_account_may_not_remove_stays_and_the_others_go() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let at = "2026-12-01T10:00:00.000Z";
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
    transport.push_response(200, doc("g1", "Plan", "d1", at, false));
    transport.push_response(
        403,
        r#"{"error":{"code":403,"errors":[{"reason":"insufficientFilePermissions"}]}}"#,
    );
    transport.push_response(200, doc("g2", "Notes", "d1", at, false));
    transport.push_response(200, doc("g2", "Notes", "d1", at, true));
    let named = [
        named_doc("g1", "Plan", 1_796_119_200_000),
        named_doc("g2", "Notes", 1_796_119_200_000),
    ];

    let removal = provider
        .remove_unlisted(&RemotePath::new("Reports").expect("path"), &named, &|| true)
        .expect("removal");

    assert_eq!(removal.removed, vec![named[1].clone()]);
    assert_eq!(removal.refused.len(), 1, "{removal:?}");
    assert_eq!(removal.refused[0].0, named[0]);
    assert_eq!(trash_requests(&transport), vec![true, true]);
    assert!(started_records(&provider).is_empty(), "each check ended");
}

#[test]
fn a_removal_that_the_caller_stops_ends_the_object_in_work_and_reads_no_other() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let at = "2026-12-01T10:00:00.000Z";
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
    transport.push_response(200, doc("g1", "Plan", "d1", at, false));
    transport.push_response(200, doc("g1", "Plan", "d1", at, true));
    let named = [
        named_doc("g1", "Plan", 1_796_119_200_000),
        named_doc("g2", "Notes", 1_796_119_200_000),
    ];
    let looks = std::sync::atomic::AtomicUsize::new(0);
    // The caller stops the call while it removes the first object: the
    // call asks before the read of an object and after it.
    let go_on = || looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2;

    let removal = provider
        .remove_unlisted(&RemotePath::new("Reports").expect("path"), &named, &go_on)
        .expect("removal");

    assert_eq!(removal.removed, vec![named[0].clone()]);
    assert_eq!(removal.not_reached, vec![named[1].clone()]);
    assert_eq!(trash_requests(&transport), vec![true], "one request");
    assert!(started_records(&provider).is_empty(), "the check ended");
    assert!(
        transport
            .recorded_requests()
            .iter()
            .all(|request| !request.url.contains("/files/g2")),
        "the second object was not read"
    );
}

#[test]
fn a_removal_stopped_during_the_read_of_an_object_sends_no_request_for_it() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
    transport.push_response(
        200,
        doc("g1", "Plan", "d1", "2026-12-01T10:00:00.000Z", false),
    );
    let named = [named_doc("g1", "Plan", 1_796_119_200_000)];
    let looks = std::sync::atomic::AtomicUsize::new(0);
    // The stop comes while the object is read.
    let go_on = || looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;

    let removal = provider
        .remove_unlisted(&RemotePath::new("Reports").expect("path"), &named, &go_on)
        .expect("removal");

    assert_eq!(removal.not_reached, named.to_vec());
    assert!(removal.removed.is_empty());
    assert!(trash_requests(&transport).is_empty(), "no request");
    assert!(provider.take_follow_up_changes().is_empty(), "no record");
}

/// Sends `Plan` (`g1`) to the trash as the answer to a question, and
/// loses the answer of the request. The answer is the record that the
/// removal left.
fn a_removal_whose_answer_is_lost(transport: &Arc<ScriptedHttpTransport>) -> String {
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
    transport.push_response(
        200,
        doc("g1", "Plan", "d1", "2026-12-01T10:00:00.000Z", false),
    );
    transport.push_response(500, "{}");
    let named = [named_doc("g1", "Plan", 1_796_119_200_000)];
    provider
        .remove_unlisted(&RemotePath::new("Reports").expect("path"), &named, &|| true)
        .expect_err("the answer of the request is lost");
    let mut records = started_records(&provider);
    assert_eq!(records.len(), 1, "the removal leaves a record");
    records.remove(0)
}

#[test]
fn a_lost_removal_takes_back_an_object_that_is_not_the_named_one() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let record = a_removal_whose_answer_is_lost(&transport);
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    // The request landed, on a version saved after the question.
    transport.push_response(
        200,
        doc("g1", "Plan", "d1", "2026-12-01T11:00:00.000Z", true),
    );
    // Its folder is under the cloud root, and the name is free there.
    transport.push_response(200, FOLDER_OBJECT);
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"g1"}"#);
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);

    provider.poll_changes(Some("t1"), 100).expect("poll");

    assert_eq!(trash_requests(&transport), vec![true, false]);
    assert!(moves(&transport).is_empty(), "it stays in its folder");
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

/// The first look finds the object at its place. Somebody saves it, and then the
/// request lands on that version. The feed names the object, so it comes back.
#[test]
fn a_lost_removal_that_lands_after_the_first_look_is_compared_too() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let record = a_removal_whose_answer_is_lost(&transport);
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    let plan = |time, gone| doc("g1", "Plan", "d1", time, gone);
    transport.push_response(200, plan("2026-12-01T10:00:00.000Z", false));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(provider.take_follow_up_changes(), Vec::new(), "it waits");

    let gone = plan("2026-12-01T11:00:00.000Z", true);
    transport.push_response(
        200,
        format!(
            r#"{{"changes":[{{"fileId":"g1","removed":false,"file":{gone}}}],"newStartPageToken":"t3"}}"#
        ),
    );
    transport.push_response(200, gone);
    transport.push_response(200, FOLDER_OBJECT);
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"g1"}"#);
    provider.poll_changes(Some("t2"), 100).expect("poll");
    assert_eq!(trash_requests(&transport), vec![true, false]);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn a_lost_removal_of_an_object_that_left_its_folder_takes_it_out_of_the_trash_where_it_is() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let record = a_removal_whose_answer_is_lost(&transport);
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    // A person moved it into a folder outside the cloud root, and it is
    // in the trash there.
    transport.push_response(
        200,
        doc("g1", "Plan", "f9", "2026-12-01T10:00:00.000Z", true),
    );
    transport.push_response(200, r#"{"id":"g1"}"#);
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);

    provider.poll_changes(Some("t1"), 100).expect("poll");

    assert_eq!(trash_requests(&transport), vec![true, false]);
    assert!(moves(&transport).is_empty(), "it stays in its folder");
    assert!(
        transport
            .recorded_requests()
            .iter()
            .all(|request| request.method != "POST" && !request.url.contains("/files/f9")),
        "no folder is made or read"
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn a_lost_removal_puts_the_object_into_the_folder_of_its_path_when_its_folder_is_in_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let record = a_removal_whose_answer_is_lost(&transport);
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    transport.push_response(
        200,
        doc("g1", "Plan", "d1", "2026-12-01T11:00:00.000Z", true),
    );
    // Its folder went to the trash since, and no folder of the name is
    // outside the trash: the folder is made again under the cloud root.
    transport.push_response(
        200,
        r#"{"id":"d1","name":"Reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"],"trashed":true}"#,
    );
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"d2"}"#);
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"g1"}"#);
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);

    provider.poll_changes(Some("t1"), 100).expect("poll");

    let requests = transport.recorded_requests();
    let made: Vec<serde_json::Value> = requests
        .iter()
        .filter(|request| request.method == "POST")
        .filter_map(|request| serde_json::from_slice(&request.body).ok())
        .collect();
    assert_eq!(made.len(), 1, "one new folder");
    assert_eq!(made[0]["name"], "Reports");
    assert_eq!(made[0]["parents"][0], "root-folder");
    assert_eq!(
        moves(&transport),
        vec!["g1?fields=id&addParents=d2&removeParents=d1"]
    );
    assert_eq!(
        what_the_moves_set_for_the_trash(&transport),
        vec![Some(false)]
    );
    // The new folder has a record of its own.
    assert!(
        provider
            .take_follow_up_changes()
            .contains(&FollowUpChange::Finished(record))
    );
}

#[test]
fn a_lost_removal_makes_the_folder_of_its_path_next_to_a_file_that_has_its_name() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let record = a_removal_whose_answer_is_lost(&transport);
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    transport.push_response(
        200,
        doc("g1", "Plan", "d1", "2026-12-01T11:00:00.000Z", true),
    );
    transport.push_response(
        200,
        r#"{"id":"d1","name":"Reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"],"trashed":true}"#,
    );
    // A file has the name of the folder now.
    transport.push_response(
        200,
        entries(&[
            r#"{"id":"f5","name":"Reports","mimeType":"application/pdf","size":"4","parents":["root-folder"],"trashed":false,"createdTime":"2026-12-01T12:00:00.000Z"}"#,
        ]),
    );
    transport.push_response(200, r#"{"id":"d2"}"#);
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"g1"}"#);
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);

    provider.poll_changes(Some("t1"), 100).expect("poll");

    let requests = transport.recorded_requests();
    let made: Vec<serde_json::Value> = requests
        .iter()
        .filter(|request| request.method == "POST")
        .filter_map(|request| serde_json::from_slice(&request.body).ok())
        .collect();
    assert_eq!(made.len(), 1, "the folder is made next to the file");
    assert_eq!(made[0]["name"], "Reports");
    assert_eq!(made[0]["mimeType"], "application/vnd.google-apps.folder");
    assert_eq!(
        moves(&transport),
        vec!["g1?fields=id&addParents=d2&removeParents=d1"]
    );
    assert!(
        requests
            .iter()
            .all(|request| request.method == "GET" || !request.url.contains("f5")),
        "the file is not touched"
    );
    assert!(
        provider
            .take_follow_up_changes()
            .contains(&FollowUpChange::Finished(record))
    );

    // The file keeps the path, and the name is one to ask the user
    // about: the sync comes to rest.
    transport.push_response(
        200,
        entries(&[
            r#"{"id":"f5","name":"Reports","mimeType":"application/pdf","size":"4","parents":["root-folder"],"trashed":false,"createdTime":"2026-12-01T12:00:00.000Z"}"#,
            r#"{"id":"d2","name":"Reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"],"trashed":false,"createdTime":"2026-12-07T12:00:00.000Z","appProperties":{"vaporMade":"t"}}"#,
        ]),
    );
    let listed = provider
        .enumerate_with_unsyncable(&RemotePath::root())
        .expect("listing");
    assert_eq!(listed.entries.len(), 1);
    assert_eq!(listed.entries[0].path.as_str(), "Reports");
    assert_eq!(listed.entries[0].kind, RemoteEntryKind::File);
    assert_eq!(listed.twins.len(), 1);
    assert_eq!(listed.twins[0].name, "Reports");
}

#[test]
fn a_lost_removal_keeps_both_when_another_object_has_the_name_now() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let record = a_removal_whose_answer_is_lost(&transport);
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    transport.push_response(
        200,
        doc("g1", "Plan", "d1", "2026-12-01T11:00:00.000Z", true),
    );
    transport.push_response(200, FOLDER_OBJECT);
    // A new file that syncs has the name in the folder now.
    transport.push_response(
        200,
        entries(&[
            r#"{"id":"g7","name":"Plan","mimeType":"application/pdf","size":"4","parents":["d1"],"trashed":false,"modifiedTime":"2026-12-01T12:00:00.000Z"}"#,
        ]),
    );
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"g1"}"#);
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);

    provider.poll_changes(Some("t1"), 100).expect("poll");

    let copy = vapor_shared::conflict::copy_name(
        "Plan",
        vapor_shared::constants::conflict::REPLACED_VERSION,
        1_796_122_800_000,
        None,
    );
    let requests = transport.recorded_requests();
    let writes: Vec<&HttpRequest> = requests
        .iter()
        .filter(|request| request.method != "GET")
        .collect();
    assert_eq!(
        writes.len(),
        2,
        "the lost removal and the way back: {writes:?}"
    );
    assert!(writes[1].url.contains("/files/g1?"), "{}", writes[1].url);
    let change: serde_json::Value = serde_json::from_slice(&writes[1].body).expect("a body");
    assert_eq!(change["trashed"], false);
    assert_eq!(change["name"], copy.as_str(), "under the name of a copy");
    assert!(
        requests
            .iter()
            .all(|request| request.method == "GET" || !request.url.contains("g7")),
        "the new file is not touched"
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn a_lost_removal_of_the_named_object_leaves_it_in_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let record = a_removal_whose_answer_is_lost(&transport);
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    transport.push_response(
        200,
        doc("g1", "Plan", "d1", "2026-12-01T10:00:00.000Z", true),
    );
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);

    provider.poll_changes(Some("t1"), 100).expect("poll");

    assert_eq!(trash_requests(&transport), vec![true]);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn a_removal_in_a_folder_that_is_gone_removes_nothing() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, NO_ENTRY);
    let named = [unlisted("g1", "Plan", 1_796_119_200_000)];

    let removal = provider
        .remove_unlisted(&RemotePath::new("Reports").expect("path"), &named, &|| true)
        .expect("removal");

    assert_eq!(removal.gone, named.to_vec());
    assert_eq!(trash_requests(&transport), Vec::<bool>::new());
}

#[test]
fn a_folder_that_cannot_be_read_before_the_request_stays_where_it_is() {
    let (outcome, transport) = delete_the_folder_seen_empty(&[(500, "{}".to_string())]);
    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(trash_requests(&transport), Vec::<bool>::new());
}

#[test]
fn a_folder_stays_in_the_trash_when_what_went_with_it_cannot_be_read() {
    // The listing of a moment before showed no entry. The way back of
    // the folder would bring back every entry that a deletion removed
    // from it, so the folder stays.
    let (outcome, transport) = delete_the_folder_seen_empty(&[
        (200, NO_ENTRY.to_string()),
        (200, FOLDER_OBJECT.to_string()),
        (500, "{}".to_string()),
    ]);
    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(trash_requests(&transport), vec![true]);
}

#[test]
fn changes_baseline_and_increments_map_paths_and_op_ids() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());

    transport.push_response(200, r#"{"startPageToken":"token-1"}"#);
    let baseline = provider.poll_changes(None, 100).expect("baseline");
    let cursor = match baseline {
        ChangesPoll::Page(page) => {
            assert!(page.changes.is_empty());
            page.next_cursor
        }
        other => panic!("baseline must be a page, got {other:?}"),
    };
    assert_eq!(cursor, "token-1");

    // One modified file whose parent is the sync root.
    transport.push_response(
        200,
        r#"{"newStartPageToken":"token-2","changes":[
            {"fileId":"f9","file":{"id":"f9","name":"changed.txt","mimeType":"text/plain",
             "size":"3","md5Checksum":"h9","parents":["root-folder"],
             "appProperties":{"vaporOpId":"their-op"}}}
        ]}"#,
    );
    let page = match provider.poll_changes(Some(&cursor), 100).expect("poll") {
        ChangesPoll::Page(page) => page,
        other => panic!("expected page, got {other:?}"),
    };
    assert_eq!(page.next_cursor, "token-2");
    assert_eq!(page.changes.len(), 1);
    assert_eq!(page.changes[0].path.as_str(), "changed.txt");
    assert_eq!(page.changes[0].kind, RemoteChangeKind::CreatedOrModified);
    assert_eq!(page.changes[0].op_id.as_deref(), Some("their-op"));
    assert_eq!(page.changes[0].content_hash.as_deref(), Some("h9"));

    // A trashed file we have mapped surfaces as Removed.
    transport.push_response(
        200,
        r#"{"newStartPageToken":"token-3","changes":[
            {"fileId":"f9","removed":true}
        ]}"#,
    );
    let page = match provider.poll_changes(Some("token-2"), 100).expect("poll") {
        ChangesPoll::Page(page) => page,
        other => panic!("expected page, got {other:?}"),
    };
    assert_eq!(page.changes.len(), 1);
    assert_eq!(page.changes[0].kind, RemoteChangeKind::Removed);
    assert_eq!(page.changes[0].path.as_str(), "changed.txt");
}

#[test]
fn a_second_file_under_one_name_never_reads_as_the_file_the_path_names() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let poll = |cursor: &str| match provider.poll_changes(Some(cursor), 100).expect("poll") {
        ChangesPoll::Page(page) => page.changes,
        other => panic!("expected page, got {other:?}"),
    };
    let change_of = |id: &str, name: &str, hash: &str| {
        format!(
            r#"{{"newStartPageToken":"next","changes":[
                {{"fileId":"{id}","file":{{"id":"{id}","name":"{name}","mimeType":"text/plain",
                 "size":"3","md5Checksum":"{hash}","parents":["root-folder"]}}}}
            ]}}"#
        )
    };
    let both = r#"{"files":[
        {"id":"b-second","name":"n.txt","mimeType":"text/plain","size":"3","md5Checksum":"second"},
        {"id":"a-kept","name":"n.txt","mimeType":"text/plain","size":"3","md5Checksum":"kept"}
    ]}"#;

    // Nothing is known about `n.txt` yet, and the file that changed is
    // the second one of that name. One lookup finds the file the path
    // names, and the change is not a change of the path.
    transport.push_response(200, change_of("b-second", "n.txt", "second"));
    transport.push_response(200, both);
    assert!(poll("t1").is_empty(), "the second file stays in the cloud");

    // The file the path names changes: that is a change of the path,
    // and it needs no lookup.
    transport.push_response(200, change_of("a-kept", "n.txt", "kept-2"));
    let changes = poll("t2");
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path.as_str(), "n.txt");
    assert_eq!(changes[0].content_hash.as_deref(), Some("kept-2"));

    // The second file is trashed, then a third one is renamed away from
    // the name: neither is the removal of `n.txt`. Each asks for a walk of
    // the name, because it shared it.
    let words = |changes: Vec<RemoteChange>| -> Vec<(String, RemoteChangeKind)> {
        (changes.into_iter())
            .map(|change| (change.path.as_str().to_string(), change.kind))
            .collect()
    };
    let a_walk = ("n.txt".to_string(), RemoteChangeKind::FolderMoved);
    transport.push_response(
        200,
        r#"{"newStartPageToken":"next","changes":[{"fileId":"b-second","removed":true}]}"#,
    );
    assert_eq!(
        words(poll("t3")),
        std::slice::from_ref(&a_walk),
        "the path still names the kept file"
    );
    // A third file under the name: one lookup says which file the name
    // stands for, and it is still the kept one.
    transport.push_response(200, change_of("c-third", "n.txt", "third"));
    transport.push_response(
        200,
        r#"{"files":[
            {"id":"c-third","name":"n.txt","mimeType":"text/plain","size":"3","md5Checksum":"third"},
            {"id":"a-kept","name":"n.txt","mimeType":"text/plain","size":"3","md5Checksum":"kept-2"}
        ]}"#,
    );
    assert!(poll("t4").is_empty());
    transport.push_response(200, change_of("c-third", "other.txt", "third"));
    transport.push_response(
        200,
        r#"{"files":[
            {"id":"c-third","name":"other.txt","mimeType":"text/plain","size":"3","md5Checksum":"third"}
        ]}"#,
    );
    let renamed = ("other.txt".to_string(), RemoteChangeKind::CreatedOrModified);
    assert_eq!(
        words(poll("t5")),
        [renamed, a_walk.clone()],
        "the rename gives the new name, and no removal of the name the kept file has"
    );

    // The kept file is trashed: that is the removal of the path.
    transport.push_response(
        200,
        r#"{"newStartPageToken":"next","changes":[{"fileId":"a-kept","removed":true}]}"#,
    );
    let removed = ("n.txt".to_string(), RemoteChangeKind::Removed);
    assert_eq!(words(poll("t6")), [removed, a_walk]);
}

#[test]
fn a_busy_out_of_scope_file_is_walked_once_then_served_from_the_negative_cache() {
    // The changes feed is Drive-wide, so a file the user edits constantly
    // outside the sync root must not re-walk its parent chain every poll.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());

    // Poll 1: a change to a file whose parent is NOT the sync root.
    transport.push_response(
        200,
        r#"{"newStartPageToken":"token-2","changes":[
            {"fileId":"f-out","file":{"id":"f-out","name":"colleague.doc","mimeType":"text/plain",
             "size":"3","md5Checksum":"h","parents":["outside-parent"]}}
        ]}"#,
    );
    // The one parent lookup: a top-level folder that is not our root.
    transport.push_response(
        200,
        r#"{"id":"outside-parent","name":"TheirDrive","mimeType":"application/vnd.google-apps.folder"}"#,
    );
    // Poll 2: the same file changes again.
    transport.push_response(
        200,
        r#"{"newStartPageToken":"token-3","changes":[
            {"fileId":"f-out","file":{"id":"f-out","name":"colleague.doc","mimeType":"text/plain",
             "size":"4","md5Checksum":"h2","parents":["outside-parent"]}}
        ]}"#,
    );

    for cursor in ["token-1", "token-2"] {
        match provider.poll_changes(Some(cursor), 100).expect("poll") {
            ChangesPoll::Page(page) => assert!(
                page.changes.is_empty(),
                "an out-of-scope change must surface nothing"
            ),
            other => panic!("expected page, got {other:?}"),
        }
    }

    let parent_walks = transport
        .recorded_requests()
        .iter()
        .filter(|r| r.url.contains("files/outside-parent"))
        .count();
    assert_eq!(
        parent_walks, 1,
        "the second poll must be served from the negative cache with zero walk requests"
    );
}

/// One poll of the feed: its answer, then the answers to what the
/// provider asks about an entry. Gives the changes as path and kind.
fn poll_the_feed(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    changes: &str,
    lookups: &[(u16, &str)],
) -> Vec<(String, RemoteChangeKind)> {
    poll_the_feed_from(
        provider,
        transport,
        &next_cursor(provider),
        changes,
        lookups,
    )
}

/// The cursor of an engine that takes each page: the one after the
/// cursor of the last read that gave a page, as
/// [`poll_the_feed_from`] answers.
fn next_cursor(provider: &GoogleDriveProvider) -> String {
    provider
        .last_read
        .lock()
        .expect("last read")
        .as_ref()
        .map_or_else(|| "token".to_string(), |read| format!("{}+", read.from))
}

/// [`poll_the_feed`] from `cursor`. A page moves the cursor to
/// `cursor` with a `+` after it.
fn poll_the_feed_from(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    cursor: &str,
    changes: &str,
    lookups: &[(u16, &str)],
) -> Vec<(String, RemoteChangeKind)> {
    transport.push_response(
        200,
        format!(r#"{{"newStartPageToken":"{cursor}+","changes":[{changes}]}}"#),
    );
    for (status, lookup) in lookups {
        transport.push_response(*status, lookup.to_string());
    }
    match provider.poll_changes(Some(cursor), 100).expect("poll") {
        ChangesPoll::Page(page) => page
            .changes
            .into_iter()
            .map(|change| (change.path.as_str().to_string(), change.kind))
            .collect(),
        other => panic!("expected a page, got {other:?}"),
    }
}

fn folder_entry(id: &str, name: &str, parent: &str) -> String {
    format!(
        r#"{{"fileId":"{id}","file":{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["{parent}"]}}}}"#
    )
}

/// A folder entry of the feed with the time the folder was made.
fn folder_entry_made(id: &str, name: &str, parent: &str, made: SystemTime) -> String {
    let seconds = made
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs();
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Days since the epoch to a civil date (the algorithm of Howard
    // Hinnant), so the test needs no date crate.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let stamp = format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    );
    format!(
        r#"{{"fileId":"{id}","file":{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["{parent}"],"createdTime":"{stamp}"}}}}"#
    )
}

fn folder_listed(id: &str, name: &str, parent: &str) -> String {
    format!(
        r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["{parent}"]}}]}}"#
    )
}

/// A provider that listed the root and found the folders `Reports`
/// (`d1`) and `Archive` (`d2`) in it.
fn provider_that_knows_two_folders(transport: &Arc<ScriptedHttpTransport>) -> GoogleDriveProvider {
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        r#"{"files":[
            {"id":"d1","name":"Reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]},
            {"id":"d2","name":"Archive","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}
        ]}"#,
    );
    provider.enumerate(&RemotePath::root()).expect("enumerate");
    provider
}

/// A look finds a folder gone before the feed tells of it. The feed can have one entry for the
/// folder and none for what it held. So the engine still hears that the folder is gone, and
/// when it came back meanwhile, under its name or another one, the engine walks it. While
/// another folder has the name, the path is the place of that one.
#[test]
fn a_look_at_a_folder_that_left_keeps_its_news_for_the_feed() {
    let folder = |id: &str, name: &str, trashed: bool| {
        format!(
            r#"{{"id":"{id}","name":"{name}","parents":["root-folder"],"trashed":{trashed},"mimeType":"application/vnd.google-apps.folder"}}"#
        )
    };
    let entry = |name: &str, trashed| {
        format!(
            r#"{{"fileId":"d1","file":{}}}"#,
            folder("d1", name, trashed)
        )
    };
    let gone = r#"{"fileId":"d1","removed":true}"#.to_string();
    let nothing = r#"{"files":[]}"#.to_string();
    let another = format!(r#"{{"files":[{}]}}"#, folder("d9", "Reports", false));
    let told = |path: &str, kind| (path.to_string(), kind);
    let removed = told("Reports", RemoteChangeKind::Removed);
    let in_the_trash = (200, folder("d1", "Reports", true));
    let not_found = (404, r#"{"error":{"code":404}}"#.to_string());
    for (case, answer, list, news, expected) in [
        (
            "the trash",
            &in_the_trash,
            &nothing,
            entry("Reports", true),
            vec![removed.clone()],
        ),
        (
            "gone for good",
            &not_found,
            &nothing,
            gone.clone(),
            vec![removed.clone()],
        ),
        (
            "back again",
            &in_the_trash,
            &nothing,
            entry("Reports", false),
            vec![told("Reports", RemoteChangeKind::FolderMoved)],
        ),
        (
            "back under another name",
            &in_the_trash,
            &nothing,
            entry("Old reports", false),
            vec![
                told("Old reports", folder_moved_from("Reports")),
                told("Old reports", RemoteChangeKind::FolderMoved),
            ],
        ),
        (
            "another one has the name",
            &in_the_trash,
            &another,
            gone.clone(),
            vec![],
        ),
        (
            "another one had the name",
            &in_the_trash,
            &another,
            gone,
            vec![removed],
        ),
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_knows_two_folders(&transport);
        if case.starts_with("back") {
            assert!(provider.note_the_engine_has("Reports", "d1"));
        }
        transport.push_response(answer.0, answer.1.clone());
        transport.push_response(200, list.clone());
        let path = RemotePath::new("Reports").expect("path");
        let found = provider.stat(&path).expect("stat");
        assert_eq!(found.is_some(), case.starts_with("another one"), "{case}");
        if case == "another one had the name" {
            provider.end_place("d9", None);
        }
        let list = folder_listed("d1", "Old reports", "root-folder");
        let looks: &[(u16, &str)] = match case {
            "back under another name" => &[(200, &list)],
            _ => &[],
        };
        assert_eq!(
            poll_the_feed(&provider, &transport, &news, looks),
            expected,
            "{case}"
        );
    }
}

/// The kind of a change that says a folder is the one that was at
/// `from`.
fn folder_moved_from(from: &str) -> RemoteChangeKind {
    RemoteChangeKind::Moved {
        from: RemotePath::new(from).expect("path"),
        entry_kind: RemoteEntryKind::Directory,
    }
}

#[test]
fn a_folder_that_gets_another_name_or_place_is_reported_as_one_move_or_for_a_walk() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_two_folders(&transport);
    let moved = || RemoteChangeKind::FolderMoved;

    // Drive has one entry for a folder that got another name, and none
    // to count on for the files in it. The provider knows where the
    // folder was, so the one change names both places.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "reports", "root-folder"),
            &[(200, &folder_listed("d1", "reports", "root-folder"))]
        ),
        vec![("reports".to_string(), folder_moved_from("Reports"))]
    );

    // An entry for the folder where it is says nothing new, and costs
    // no request: the echo of each folder this device makes is one.
    let before = transport.recorded_requests().len();
    assert!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "reports", "root-folder"),
            &[]
        )
        .is_empty()
    );
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );

    // A folder that was never seen, made a moment ago by another
    // device, is reported for a walk. Its place is bound: the entry of
    // a file in it reads no folder above it. Each new name costs one
    // look, since Drive can hold two objects of one name in a folder.
    let before = transport.recorded_requests().len();
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry_made("d9", "New", "root-folder", SystemTime::now()),
            &[(200, &folder_listed("d9", "New", "root-folder"))]
        ),
        vec![("New".to_string(), moved())]
    );
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            r#"{"fileId":"f9","file":{"id":"f9","name":"a.txt","mimeType":"text/plain","size":"3","md5Checksum":"h","parents":["d9"]}}"#,
            &[(200, &file_listed("f9", "a.txt", "d9"))]
        ),
        vec![("New/a.txt".to_string(), RemoteChangeKind::CreatedOrModified)]
    );
    let asked: Vec<String> = transport.recorded_requests()[before..]
        .iter()
        .map(|request| request.url.clone())
        .collect();
    assert_eq!(
        asked.len(),
        4,
        "two feeds and two looks at a name: {asked:?}"
    );
    assert!(
        asked.iter().all(|url| !url.contains("/files/")),
        "no folder is read by its id: {asked:?}"
    );

    // A folder that was never seen and that is older moved in from
    // outside the synced folder, or came back from the trash: Drive has
    // this one entry for it and none for its files. It is reported for
    // a walk too.
    let last_year = SystemTime::now() - Duration::from_secs(365 * 24 * 3600);
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry_made("d8", "Moved in", "root-folder", last_year),
            &[]
        ),
        vec![("Moved in".to_string(), moved())]
    );
    // And so is one with no date: a walk costs a request, a folder
    // that is missed costs a day.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d7", "Undated", "root-folder"),
            &[]
        ),
        vec![("Undated".to_string(), moved())]
    );

    // The folder moves into another folder of the sync root: one move
    // again.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "reports", "d2"),
            &[(200, &folder_listed("d1", "reports", "d2"))]
        ),
        vec![("Archive/reports".to_string(), folder_moved_from("reports"))]
    );

    // It moves out of the synced folder: no place in it names the
    // folder now, and the place it had is all there is to walk.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "reports", "elsewhere"),
            &[(
                200,
                r#"{"id":"elsewhere","name":"Other","mimeType":"application/vnd.google-apps.folder"}"#
            )]
        ),
        vec![("Archive/reports".to_string(), moved())]
    );

    // It comes back a moment later. The provider remembers that it was
    // outside, for the folder it was in then: in another folder it is
    // judged again, because the feed says this one time only.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "reports", "root-folder"),
            &[]
        ),
        vec![("reports".to_string(), moved())]
    );
}

fn identity(path: &str, kind: RemoteEntryKind, id: &str) -> RemoteIdentity {
    RemoteIdentity {
        path: RemotePath::new(path).expect("path"),
        kind,
        id: id.to_string(),
    }
}

/// A provider of a new run of the daemon: it listed nothing, and the
/// engine handed it the ids of what was synced. `Reports` (`d1`) holds
/// `q1.pdf` (`f1`), `Archive` (`d2`) is empty, and `notes.txt` (`f9`)
/// is at the top.
fn provider_that_got_its_ids_back(transport: &Arc<ScriptedHttpTransport>) -> GoogleDriveProvider {
    let provider = ensured_provider(transport.clone());
    provider.restore_remote_ids(vec![
        identity("Reports", RemoteEntryKind::Directory, "d1"),
        identity("Reports/q1.pdf", RemoteEntryKind::File, "f1"),
        identity("Archive", RemoteEntryKind::Directory, "d2"),
        identity("notes.txt", RemoteEntryKind::File, "f9"),
    ]);
    provider
}

fn file_entry(id: &str, name: &str, parent: &str, md5: &str) -> String {
    format!(
        r#"{{"fileId":"{id}","file":{{"id":"{id}","name":"{name}","mimeType":"text/plain","size":"3","md5Checksum":"{md5}","parents":["{parent}"],"modifiedTime":"2026-07-06T12:30:00.000Z"}}}}"#
    )
}

fn file_listed(id: &str, name: &str, parent: &str) -> String {
    format!(
        r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"text/plain","size":"3","parents":["{parent}"]}}]}}"#
    )
}

#[test]
fn after_a_restart_a_renamed_folder_is_reported_with_its_old_and_its_new_path() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);

    // The folder got another name while no daemon ran. The provider
    // of this run never listed it: the id that came back says where
    // it was.
    let before = transport.recorded_requests().len();
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "Quarterly", "root-folder"),
            &[(200, &folder_listed("d1", "Quarterly", "root-folder"))]
        ),
        vec![("Quarterly".to_string(), folder_moved_from("Reports"))]
    );
    let asked: Vec<String> = transport.recorded_requests()[before..]
        .iter()
        .map(|request| request.url.clone())
        .collect();
    assert_eq!(
        asked.len(),
        2,
        "the feed, and which folder the new name is: {asked:?}"
    );
    assert!(
        asked[1].contains("name"),
        "no folder is listed for it: {asked:?}"
    );

    // What the folder holds went along, with the ids that came back:
    // a change of the file in it is at the new path, with no request.
    let before = transport.recorded_requests().len();
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &file_entry("f1", "q1.pdf", "d1", "h1"),
            &[]
        ),
        vec![(
            "Quarterly/q1.pdf".to_string(),
            RemoteChangeKind::CreatedOrModified
        )]
    );
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );

    // A move into another folder that came back the same way.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "Quarterly", "d2"),
            &[(200, &folder_listed("d1", "Quarterly", "d2"))]
        ),
        vec![(
            "Archive/Quarterly".to_string(),
            folder_moved_from("Quarterly")
        )]
    );
}

#[test]
fn after_a_restart_a_deletion_in_the_feed_is_applied_by_the_path_that_came_back() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);

    // The feed names a removed object by its id alone.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            r#"{"fileId":"f9","removed":true},{"fileId":"d1","removed":true}"#,
            &[]
        ),
        vec![
            ("notes.txt".to_string(), RemoteChangeKind::Removed),
            ("Reports".to_string(), RemoteChangeKind::Removed)
        ]
    );
    // It is said one time.
    assert!(
        poll_the_feed(
            &provider,
            &transport,
            r#"{"fileId":"f9","removed":true}"#,
            &[]
        )
        .is_empty()
    );
}

#[test]
fn a_provider_whose_root_is_another_folder_now_forgets_the_ids_of_the_folder_before() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);

    // Another folder is at the path of the cloud root: the folder
    // before it was moved away, or removed and made again.
    transport.push_response(
        200,
        r#"{"files":[{"id":"another-root","name":"Vapor","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    assert_the_engine_has_places_of_the_cache(&provider);

    // The objects of the folder before keep their ids in Drive. A
    // removal of one of them is no removal under this root: the path
    // that the id had names another object here, or none.
    assert!(
        poll_the_feed(
            &provider,
            &transport,
            r#"{"fileId":"f9","removed":true},{"fileId":"d1","removed":true}"#,
            &[]
        )
        .is_empty(),
        "an id of the folder before names nothing of this root"
    );
}

#[test]
fn a_path_that_its_file_left_is_free_for_a_new_file_of_that_name() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);

    // While no daemon ran, the folder `Reports` got the name
    // `Quarterly`. A listing of this run finds its file under the new
    // name, before the feed says anything about the folder.
    transport.push_response(
        200,
        r#"{"files":[{"id":"d1","name":"Quarterly","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}]}"#,
    );
    transport.push_response(
        200,
        r#"{"files":[{"id":"f1","name":"q1.pdf","mimeType":"application/pdf","size":"3","md5Checksum":"h1","parents":["d1"]}]}"#,
    );
    let listed = provider
        .enumerate(&RemotePath::new("Quarterly").expect("path"))
        .expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path.as_str(), "Quarterly/q1.pdf");

    // Another device makes a new folder `Reports` with a new file
    // `q1.pdf`. The path `Reports/q1.pdf` was the path of f1, which is
    // elsewhere now: the new file is the file of that path, and no
    // second file of one name.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &file_entry("m1", "q1.pdf", "z1", "h2"),
            &[
                (
                    200,
                    r#"{"id":"z1","name":"Reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}"#
                ),
                (200, &file_listed("m1", "q1.pdf", "z1")),
            ]
        ),
        vec![(
            "Reports/q1.pdf".to_string(),
            RemoteChangeKind::CreatedOrModified
        )],
        "the new file is reported"
    );
}

#[test]
fn a_folder_whose_old_path_another_folder_has_now_is_no_move_from_that_path() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);

    // While no daemon ran, the folder `Reports` (d1) went into
    // `Archive` under another name, and a new folder took the name
    // `Reports`. The scan of the start lists the root before the feed
    // is read, and finds the new folder at the path.
    transport.push_response(
        200,
        r#"{"files":[
            {"id":"z1","name":"Reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]},
            {"id":"d2","name":"Archive","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}
        ]}"#,
    );
    let listed = provider.enumerate(&RemotePath::root()).expect("list");
    assert_eq!(
        listed
            .iter()
            .find(|entry| entry.path.as_str() == "Reports")
            .and_then(|entry| entry.id.as_deref()),
        Some("z1")
    );

    // The feed entry of the folder that left. `Reports` names the new
    // folder now: a move from that path would tell the engine to
    // rename the wrong folder on the device.
    let reported = poll_the_feed(
        &provider,
        &transport,
        &folder_entry("d1", "Quarterly", "d2"),
        &[],
    );
    assert_eq!(
        reported,
        vec![(
            "Archive/Quarterly".to_string(),
            RemoteChangeKind::FolderMoved
        )],
        "no move from the path of another folder: the engine compares the folder that holds it now"
    );

    // The path still stands for the new folder: a change of a file in
    // it is at that path, with no request.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &file_entry("f30", "plan.txt", "z1", "h30"),
            &[]
        ),
        vec![(
            "Reports/plan.txt".to_string(),
            RemoteChangeKind::CreatedOrModified
        )]
    );
}

/// `Reports` (`d1`) as Drive answers for it after a rename in the
/// cloud: the same folder, now `reports`.
fn reports_renamed() -> String {
    r#"{"id":"d1","name":"reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}"#
        .to_string()
}

/// A look at `Reports` after the cloud renamed it: the cached id names
/// the folder under its new name, and no folder has the old one.
fn look_at_the_old_name(provider: &GoogleDriveProvider, transport: &ScriptedHttpTransport) {
    transport.push_response(200, reports_renamed());
    transport.push_response(200, r#"{"files":[]}"#);
    assert!(
        provider
            .stat(&RemotePath::new("Reports").expect("path"))
            .expect("stat")
            .is_none(),
        "no folder has the old name"
    );
}

fn requests_by_the_old_id(transport: &ScriptedHttpTransport) -> usize {
    transport
        .recorded_requests()
        .iter()
        .filter(|request| request.url.contains("files/d1"))
        .count()
}

#[test]
fn a_folder_that_a_look_finds_under_another_name_is_one_move_when_its_entry_comes() {
    // This device looks at the old name of a folder that the cloud
    // renamed (a probe for a removal or a move of the folder here)
    // before the feed reports the rename. Drive can send entries for
    // the files of the folder too, before or after the one of the
    // folder.
    let file = file_entry("f1", "q1.pdf", "d1", "h1");
    let folder = folder_entry_made(
        "d1",
        "reports",
        "root-folder",
        SystemTime::now() - Duration::from_secs(60),
    );
    let folder_found = folder_listed("d1", "reports", "root-folder");
    for file_first in [true, false] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_got_its_ids_back(&transport);
        look_at_the_old_name(&provider, &transport);

        // A second look at the old name asks for the name, not for
        // the object that had it.
        let by_the_old_id = requests_by_the_old_id(&transport);
        transport.push_response(200, r#"{"files":[]}"#);
        assert!(
            provider
                .stat(&RemotePath::new("Reports").expect("path"))
                .expect("stat")
                .is_none()
        );
        assert_eq!(requests_by_the_old_id(&transport), by_the_old_id);

        let changes = if file_first {
            format!("{file},{folder}")
        } else {
            format!("{folder},{file}")
        };
        let reported = poll_the_feed(&provider, &transport, &changes, &[(200, &folder_found)]);
        let file_at = if file_first {
            "Reports/q1.pdf"
        } else {
            "reports/q1.pdf"
        };
        let mut expected = vec![
            ("reports".to_string(), folder_moved_from("Reports")),
            (file_at.to_string(), RemoteChangeKind::CreatedOrModified),
        ];
        if file_first {
            expected.reverse();
        }
        assert_eq!(
            reported, expected,
            "one move of the folder, and the file where the folder is in the provider's view (file first: {file_first})"
        );
    }
}

/// A save of `Reports/new.pdf` after the look at the old name. Gives
/// the requests that it sent.
fn save_under_the_old_name(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
) -> Vec<crate::http::HttpRequest> {
    // No object at the path, no folder of the old name, a new folder,
    // and the file in it.
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"id":"d7"}"#);
    transport.push_response(200, r#"{"id":"f7","md5Checksum":"served"}"#);
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("new.pdf");
    std::fs::write(&source, b"new").expect("seed");
    let before = transport.recorded_requests().len();
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("Reports/new.pdf").expect("path"),
            op_id: "dev-op7".to_string(),
            precondition: RemotePrecondition::Absent,
        })
        .expect("session");
    match session.step(u64::MAX).expect("step") {
        TransferStep::Completed(outcome) => assert_eq!(outcome.remote_id.as_deref(), Some("f7")),
        other => panic!("a small upload ends in one step, got {other:?}"),
    }
    transport.recorded_requests()[before..].to_vec()
}

#[test]
fn a_write_under_the_old_name_of_a_renamed_folder_makes_a_new_folder() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);
    look_at_the_old_name(&provider, &transport);
    let by_the_old_id = requests_by_the_old_id(&transport);

    let sent = save_under_the_old_name(&provider, &transport);
    assert_eq!(
        requests_by_the_old_id(&transport),
        by_the_old_id,
        "nothing goes through the id of the renamed folder: {:?}",
        sent.iter().map(|request| &request.url).collect::<Vec<_>>()
    );
    let made = sent
        .iter()
        .find(|request| request.method == "POST" && !request.url.contains("upload"))
        .expect("a folder is made");
    let made = String::from_utf8_lossy(&made.body);
    assert!(made.contains(r#""name":"Reports""#) && made.contains("root-folder"));
    let upload = sent.last().expect("the upload");
    let body = String::from_utf8_lossy(&upload.body);
    assert!(
        body.contains(r#""parents":["d7"]"#),
        "the file goes into the new folder, never into d1: {body}"
    );
}

#[test]
fn a_folder_that_takes_the_old_name_first_keeps_the_feed_from_a_move_from_it() {
    let file_moved = || RemoteChangeKind::Moved {
        from: RemotePath::new("Reports/q1.pdf").expect("path"),
        entry_kind: RemoteEntryKind::File,
    };
    for file_first in [true, false] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_got_its_ids_back(&transport);
        look_at_the_old_name(&provider, &transport);
        // This device saves a file under the old name before the feed
        // reports the rename: a new folder `Reports` (d7) has the name.
        save_under_the_old_name(&provider, &transport);

        // The renamed folder is no move from `Reports`: the engine
        // walks where it is now. Its file left `Reports/q1.pdf`, and
        // is not in the new folder.
        let file = file_entry("f1", "q1.pdf", "d1", "h1");
        let folder = folder_entry("d1", "reports", "root-folder");
        let folder_found = folder_listed("d1", "reports", "root-folder");
        let file_found = file_listed("f1", "q1.pdf", "d1");
        let (changes, lookups, expected) = if file_first {
            (
                format!("{file},{folder}"),
                vec![reports_renamed(), file_found, folder_found],
                vec![
                    ("reports/q1.pdf".to_string(), file_moved()),
                    ("reports".to_string(), RemoteChangeKind::FolderMoved),
                ],
            )
        } else {
            (
                format!("{folder},{file}"),
                vec![folder_found, file_found],
                vec![
                    ("reports".to_string(), RemoteChangeKind::FolderMoved),
                    ("reports/q1.pdf".to_string(), file_moved()),
                ],
            )
        };
        let lookups: Vec<(u16, &str)> = lookups.iter().map(|body| (200, body.as_str())).collect();
        assert_eq!(
            poll_the_feed(&provider, &transport, &changes, &lookups),
            expected,
            "file first: {file_first}"
        );
    }
}

#[test]
fn a_folder_in_a_renamed_folder_keeps_no_place_under_the_folder_that_took_the_name() {
    // The cloud renames `Reports` (d1), a look at the old name frees
    // it, and a save makes a new `Reports` (d7). A look at
    // `Reports/2024` (d3, still in d1) finds it in a folder that the
    // cache cannot place. d3 has no feed entry of its own to come, so
    // it keeps no place under d7.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    provider.restore_remote_ids(vec![
        identity("Reports", RemoteEntryKind::Directory, "d1"),
        identity("Reports/2024", RemoteEntryKind::Directory, "d3"),
        identity("Reports/2024/x.pdf", RemoteEntryKind::File, "f3"),
    ]);
    look_at_the_old_name(&provider, &transport);
    save_under_the_old_name(&provider, &transport);

    let in_d1 = r#"{"id":"d3","name":"2024","mimeType":"application/vnd.google-apps.folder","parents":["d1"]}"#;
    transport.push_response(200, in_d1);
    transport.push_response(200, r#"{"files":[]}"#);
    assert!(
        provider
            .stat(&RemotePath::new("Reports/2024").expect("path"))
            .expect("stat")
            .is_none(),
        "no folder `2024` in d7"
    );
    assert_eq!(provider.place_of("d3"), None);

    // Another device changes a file in d3. The entry comes before the
    // one of d1.
    let reported = poll_the_feed(
        &provider,
        &transport,
        &file_entry("f3", "x.pdf", "d3", "h3"),
        &[(200, in_d1), (200, &reports_renamed())],
    );
    assert!(
        !reported.is_empty()
            && reported
                .iter()
                .all(|(path, _)| path.starts_with("reports/")),
        "the file is where d1 is now, not in the new folder: {reported:?}"
    );
}

/// `Reports` (`d1`) as Drive answers for it after it left the synced
/// folder.
fn reports_outside() -> String {
    r#"{"id":"d1","name":"Reports","mimeType":"application/vnd.google-apps.folder","parents":["outside"]}"#
        .to_string()
}

#[test]
fn a_folder_that_a_look_finds_outside_the_root_is_reported_and_keeps_no_place() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);
    transport.push_response(200, reports_outside());
    transport.push_response(200, r#"{"files":[]}"#);
    assert!(
        provider
            .stat(&RemotePath::new("Reports").expect("path"))
            .expect("stat")
            .is_none()
    );
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "Reports", "outside"),
            &[(200, &outside())],
        ),
        vec![("Reports".to_string(), RemoteChangeKind::FolderMoved)],
        "the folder left"
    );
    assert_eq!(provider.place_of("d1"), None);
    assert_eq!(
        provider.place_of("f1"),
        None,
        "nothing under `Reports` keeps a place"
    );
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "Reports", "root-folder"),
            &[(200, &folder_listed("d1", "Reports", "root-folder"))],
        ),
        vec![("Reports".to_string(), RemoteChangeKind::FolderMoved)],
        "the folder came back"
    );
}

#[test]
fn a_folder_in_a_renamed_folder_keeps_its_place_until_the_entry_of_the_folder_above() {
    // The cloud renames `Reports` (d1). A look at `Reports/2024` (d3)
    // comes first: d3 itself did not move, and the entry of d1 moves
    // its place along.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    provider.restore_remote_ids(vec![
        identity("Reports", RemoteEntryKind::Directory, "d1"),
        identity("Reports/2024", RemoteEntryKind::Directory, "d3"),
    ]);
    transport.push_response(
        200,
        r#"{"id":"d3","name":"2024","mimeType":"application/vnd.google-apps.folder","parents":["d1"]}"#,
    );
    transport.push_response(200, reports_renamed());
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    assert!(
        provider
            .stat(&RemotePath::new("Reports/2024").expect("path"))
            .expect("stat")
            .is_none()
    );
    assert_eq!(provider.place_of("d3").as_deref(), Some("Reports/2024"));
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "reports", "root-folder"),
            &[(200, &folder_listed("d1", "reports", "root-folder"))],
        ),
        vec![("reports".to_string(), folder_moved_from("Reports"))]
    );
    assert_eq!(provider.place_of("d3").as_deref(), Some("reports/2024"));
}

/// The parent of the cloud root: a folder outside the synced folder.
fn outside() -> String {
    r#"{"id":"outside","name":"Elsewhere","mimeType":"application/vnd.google-apps.folder","parents":[]}"#
        .to_string()
}

#[test]
fn a_folder_that_leaves_the_root_after_a_look_is_reported_when_it_comes_back() {
    // A look finds `Reports` (d1) renamed in the root, and the folder
    // then leaves the root before the feed reports it. Its entry ends
    // the old place, so the folder that comes back under its old name
    // is a change.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);
    look_at_the_old_name(&provider, &transport);
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "reports", "outside"),
            &[(200, &outside())],
        ),
        vec![("Reports".to_string(), RemoteChangeKind::FolderMoved)],
        "the folder left its old place"
    );
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "Reports", "root-folder"),
            &[(200, &folder_listed("d1", "Reports", "root-folder"))],
        ),
        vec![("Reports".to_string(), RemoteChangeKind::FolderMoved)],
        "the folder came back"
    );
}

#[test]
fn a_file_that_the_cloud_renames_after_a_look_at_its_old_name_is_one_move() {
    for looked in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_got_its_ids_back(&transport);
        if looked {
            transport.push_response(
                200,
                r#"{"id":"f9","name":"notes2.txt","mimeType":"text/plain","parents":["root-folder"]}"#,
            );
            transport.push_response(200, r#"{"files":[]}"#);
            assert!(
                provider
                    .stat(&RemotePath::new("notes.txt").expect("path"))
                    .expect("stat")
                    .is_none()
            );
        }
        assert_eq!(
            poll_the_feed(
                &provider,
                &transport,
                &file_entry("f9", "notes2.txt", "root-folder", "h9"),
                &[(200, &file_listed("f9", "notes2.txt", "root-folder"))],
            ),
            vec![(
                "notes2.txt".to_string(),
                RemoteChangeKind::Moved {
                    from: RemotePath::new("notes.txt").expect("path"),
                    entry_kind: RemoteEntryKind::File,
                }
            )],
            "looked: {looked}"
        );
    }
}

#[test]
fn a_folder_trashed_after_a_look_at_its_old_name_is_removed_at_that_name() {
    for looked in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_got_its_ids_back(&transport);
        if looked {
            look_at_the_old_name(&provider, &transport);
        }
        let trashed = r#"{"fileId":"d1","file":{"id":"d1","name":"reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"],"trashed":true}}"#;
        assert_eq!(
            poll_the_feed(&provider, &transport, trashed, &[]),
            vec![("Reports".to_string(), RemoteChangeKind::Removed)],
            "looked: {looked}"
        );
    }
}

#[test]
fn a_file_looked_at_under_a_renamed_folder_and_trashed_later_is_removed_at_its_new_place() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);
    // A look at `Reports/q1.pdf` after the cloud renamed `Reports`.
    transport.push_response(
        200,
        r#"{"id":"f1","name":"q1.pdf","mimeType":"text/plain","parents":["d1"]}"#,
    );
    transport.push_response(200, reports_renamed());
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    assert!(
        provider
            .stat(&RemotePath::new("Reports/q1.pdf").expect("path"))
            .expect("stat")
            .is_none()
    );
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "reports", "root-folder"),
            &[(200, &folder_listed("d1", "reports", "root-folder"))],
        ),
        vec![("reports".to_string(), folder_moved_from("Reports"))]
    );
    let trashed = r#"{"fileId":"f1","file":{"id":"f1","name":"q1.pdf","mimeType":"text/plain","parents":["d1"],"trashed":true}}"#;
    assert_eq!(
        poll_the_feed(&provider, &transport, trashed, &[]),
        vec![("reports/q1.pdf".to_string(), RemoteChangeKind::Removed)]
    );
}

#[test]
fn a_file_whose_name_another_file_took_gets_no_place_back_when_that_one_leaves() {
    // The cloud moved `notes.txt` (f9) into `Archive`, and a new file
    // (f2) took the name. A listing finds f2 at the path before the
    // feed reports f9, and f2 goes to the trash after that.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);
    transport.push_response(200, file_listed("f2", "notes.txt", "root-folder"));
    provider.enumerate(&RemotePath::root()).expect("list");
    let trashed = r#"{"fileId":"f2","file":{"id":"f2","name":"notes.txt","mimeType":"text/plain","parents":["root-folder"],"trashed":true}}"#;
    assert_eq!(
        poll_the_feed(&provider, &transport, trashed, &[]),
        vec![("notes.txt".to_string(), RemoteChangeKind::Removed)]
    );
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &file_entry("f9", "notes.txt", "d2", "h9"),
            &[(200, &file_listed("f9", "notes.txt", "d2"))],
        ),
        vec![(
            "Archive/notes.txt".to_string(),
            RemoteChangeKind::CreatedOrModified
        )],
        "f9 lost the path to f2 for good, so it is no move from that path"
    );
}

#[test]
fn ending_a_place_reads_and_ends_it_only_at_the_path_asked() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);
    assert!(matches!(
        provider.end_place("f9", Some("old.txt")),
        EndedPlace::Unknown
    ));
    assert_eq!(provider.place_of("f9").as_deref(), Some("notes.txt"));
    assert!(matches!(
        provider.end_place("f9", Some("notes.txt")),
        EndedPlace::Left(path) if path == "notes.txt"
    ));
    assert_eq!(provider.place_of("f9"), None);
    assert!(!provider.path_is_bound_to("notes.txt", "f9"));
}

#[test]
fn a_folder_in_the_trash_takes_the_places_of_what_it_holds_along() {
    for looked in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_got_its_ids_back(&transport);
        if looked {
            look_at_the_old_name(&provider, &transport);
        }
        let trashed = r#"{"fileId":"d1","file":{"id":"d1","name":"reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"],"trashed":true}}"#;
        assert_eq!(
            poll_the_feed(&provider, &transport, trashed, &[]),
            vec![("Reports".to_string(), RemoteChangeKind::Removed)]
        );
        // Drive puts what the folder holds in the trash with it. The
        // removal of the folder covers it.
        let in_it = r#"{"fileId":"f1","file":{"id":"f1","name":"q1.pdf","mimeType":"text/plain","parents":["d1"],"trashed":true}}"#;
        assert_eq!(
            poll_the_feed(&provider, &transport, in_it, &[]),
            vec![],
            "looked: {looked}"
        );
    }
}

#[test]
fn a_place_that_a_look_kept_ends_when_the_feed_starts_again() {
    for expired in [true, false] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_got_its_ids_back(&transport);
        // A look finds `Reports` (d1) outside the root. The entry that
        // reports the move is lost: the cursor expired, or the feed
        // starts again from now.
        transport.push_response(200, reports_outside());
        transport.push_response(200, r#"{"files":[]}"#);
        assert!(
            provider
                .stat(&RemotePath::new("Reports").expect("path"))
                .expect("stat")
                .is_none()
        );
        if expired {
            transport.push_response(410, "");
            assert_eq!(
                provider.poll_changes(Some("stale"), 100).expect("poll"),
                ChangesPoll::CursorExpired
            );
        } else {
            transport.push_response(200, r#"{"startPageToken":"fresh"}"#);
            provider.poll_changes(None, 100).expect("baseline");
        }
        // A file in d1 changes outside the root: it left the root, and
        // is no change at its old path.
        assert_eq!(
            poll_the_feed(
                &provider,
                &transport,
                &file_entry("f1", "q1.pdf", "d1", "h1"),
                &[(200, &reports_outside()), (200, &outside())],
            ),
            vec![("Reports/q1.pdf".to_string(), RemoteChangeKind::Removed)],
            "expired: {expired}"
        );
    }
}

#[test]
fn a_folder_that_this_device_moves_keeps_the_paths_of_what_it_holds() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);
    let folder = |id: &str, name: &str, parent: &str| {
        format!(
            r#"{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["{parent}"]}}"#
        )
    };

    // The engine carries a name of this device to the cloud: the
    // folder `Reports` goes into `Archive` under another name.
    let before = transport.recorded_requests().len();
    let archive_listed = format!(
        r#"{{"files":[{}]}}"#,
        folder("d2", "Archive", "root-folder")
    );
    // The source by its id, the folder of the new path, the new name
    // (free), and the move: the look at the new name confirmed the
    // folder for the write.
    transport.push_response(200, folder("d1", "Reports", "root-folder"));
    transport.push_response(200, archive_listed);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"id":"d1"}"#);
    let moved = provider.move_object(
        &RemotePath::new("Reports").expect("path"),
        &RemotePath::new("Archive/Reports 2026").expect("path"),
        "dev-op-move",
        None,
        None,
    );
    assert!(
        moved.is_ok(),
        "{moved:?} after {:?}",
        transport.recorded_requests()[before..]
            .iter()
            .map(|request| format!("{} {}", request.method, request.url))
            .collect::<Vec<_>>()
    );

    let requests = transport.recorded_requests();
    let work = &requests[before..];
    let urls: Vec<&String> = work.iter().map(|request| &request.url).collect();
    assert_eq!(work.len(), 4, "{urls:?}");
    let moved = work.last().expect("the move");
    assert_eq!(moved.method, "PATCH", "{urls:?}");
    assert!(moved.url.contains("/files/d1?"), "{urls:?}");
    assert!(
        moved.url.contains("addParents=d2") && moved.url.contains("removeParents=root-folder"),
        "the folder leaves the root and goes into `Archive`: {urls:?}"
    );
    let body = String::from_utf8_lossy(&moved.body);
    assert!(
        body.contains(r#""name":"Reports 2026""#) && body.contains("dev-op-move"),
        "one request gives the new name and the tag: {body}"
    );

    // What the folder holds went along. The provider knows the file in
    // it by its new path with no listing: a removal in the feed names
    // that path.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            r#"{"fileId":"f1","removed":true}"#,
            &[]
        ),
        vec![(
            "Archive/Reports 2026/q1.pdf".to_string(),
            RemoteChangeKind::Removed
        )]
    );
}

#[test]
fn a_file_that_gets_a_name_with_a_slash_leaves_its_path_and_is_no_move() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);

    // The user gives `notes.txt` the name `10/2026 notes.txt` in
    // Drive. No sync path can hold that name: read as a path, it is a
    // file in a folder `10`, which the cloud does not have. The user has
    // to hear of it, and only a listing of the folder tells of such a
    // name, so the feed names one that nothing in the folder has.
    let look = (
        vapor_shared::new_name::NAME_OF_NOTHING.to_string(),
        RemoteChangeKind::FolderMoved,
    );
    let before = transport.recorded_requests().len();
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &file_entry("f9", "10/2026 notes.txt", "root-folder", "h9"),
            &[]
        ),
        vec![
            look.clone(),
            ("notes.txt".to_string(), RemoteChangeKind::Removed)
        ],
        "the old path is left, no path stands for the new name, and the folder is looked at"
    );
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );

    // A new file with such a name has no path either, and two of them in
    // one folder are one look at it.
    let two = [("f20", "2024/budget.txt"), ("f21", "2025/budget.txt")]
        .map(|(id, name)| file_entry(id, name, "root-folder", "h20"));
    assert_eq!(
        poll_the_feed(&provider, &transport, &two.join(","), &[]),
        vec![look],
    );

    // The name is judged again when it changes: a name that a path can
    // hold brings the file back.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &file_entry("f9", "notes 2026.txt", "root-folder", "h9"),
            &[(200, &file_listed("f9", "notes 2026.txt", "root-folder"))]
        ),
        vec![(
            "notes 2026.txt".to_string(),
            RemoteChangeKind::CreatedOrModified
        )]
    );
}

#[test]
fn a_renamed_file_is_reported_as_one_move_with_the_state_of_the_file() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);
    let file_moved_from = |from: &str| RemoteChangeKind::Moved {
        from: RemotePath::new(from).expect("path"),
        entry_kind: RemoteEntryKind::File,
    };

    transport.push_response(
        200,
        format!(
            r#"{{"newStartPageToken":"next","changes":[{}]}}"#,
            file_entry("f9", "minutes.txt", "root-folder", "h9")
        ),
    );
    transport.push_response(200, file_listed("f9", "minutes.txt", "root-folder"));
    let changes = match provider.poll_changes(Some("token"), 100).expect("poll") {
        ChangesPoll::Page(page) => page.changes,
        other => panic!("expected a page, got {other:?}"),
    };
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].path.as_str(), "minutes.txt");
    assert_eq!(changes[0].kind, file_moved_from("notes.txt"));
    // A file can get new content with its new name, so the change
    // says what the file holds, and which object it is.
    assert_eq!(changes[0].content_hash.as_deref(), Some("h9"));
    assert_eq!(changes[0].size_bytes, Some(3));
    assert!(changes[0].modified_at.is_some());
    assert_eq!(changes[0].id.as_deref(), Some("f9"));

    // The same file moves into a folder: one move again.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &file_entry("f9", "minutes.txt", "d2", "h9"),
            &[(200, &file_listed("f9", "minutes.txt", "d2"))]
        ),
        vec![(
            "Archive/minutes.txt".to_string(),
            file_moved_from("minutes.txt")
        )]
    );
}

#[test]
fn an_entry_for_an_id_that_the_provider_does_not_know_is_no_move() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);

    // A file that is new to this provider: where it was is not known,
    // so it is a new file, and the engine compares it as one.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &file_entry("f5", "new.txt", "root-folder", "h5"),
            &[(200, &file_listed("f5", "new.txt", "root-folder"))]
        ),
        vec![("new.txt".to_string(), RemoteChangeKind::CreatedOrModified)]
    );
    // A removal of an object that never had a path here says nothing.
    assert!(
        poll_the_feed(
            &provider,
            &transport,
            r#"{"fileId":"f6","removed":true}"#,
            &[]
        )
        .is_empty()
    );
    // A folder with no known old place is reported for a walk, as
    // before: it may hold files that the feed never names.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d5", "Moved in", "root-folder"),
            &[]
        ),
        vec![("Moved in".to_string(), RemoteChangeKind::FolderMoved)]
    );
}

#[test]
fn a_path_that_came_back_is_confirmed_before_it_is_used_and_a_listing_of_this_run_stands() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    // This run listed the root and found `notes.txt` as `f-now`.
    transport.push_response(200, file_listed("f-now", "notes.txt", "root-folder"));
    provider.enumerate(&RemotePath::root()).expect("enumerate");

    // The ids of the last run come after it: the file had another id
    // then, and a file that is gone had a path.
    provider.restore_remote_ids(vec![
        identity("notes.txt", RemoteEntryKind::File, "f-then"),
        identity("gone.txt", RemoteEntryKind::File, "f-gone"),
    ]);

    // What this run found stands.
    transport.push_response(
        200,
        r#"{"id":"f-now","name":"notes.txt","mimeType":"text/plain","size":"3","parents":["root-folder"]}"#,
    );
    let entry = provider
        .stat(&RemotePath::new("notes.txt").expect("path"))
        .expect("stat")
        .expect("the file");
    assert_eq!(entry.id.as_deref(), Some("f-now"));

    // A path that came back is asked about before it is trusted: the
    // object is gone, and a lookup by name finds nothing.
    let before = transport.recorded_requests().len();
    transport.push_response(404, r#"{"error":{"code":404,"message":"File not found"}}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    assert!(
        provider
            .stat(&RemotePath::new("gone.txt").expect("path"))
            .expect("stat")
            .is_none()
    );
    let asked = &transport.recorded_requests()[before..];
    assert_eq!(asked.len(), 2);
    assert!(asked[0].url.contains("files/f-gone"));
}

#[test]
fn a_file_judged_outside_is_judged_again_when_a_folder_comes_into_the_root() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_two_folders(&transport);
    let file = r#"{"fileId":"f1","file":{"id":"f1","name":"a.txt","mimeType":"text/plain","size":"3","md5Checksum":"h","parents":["d5"]}}"#;
    let elsewhere =
        r#"{"id":"d5","name":"Elsewhere","mimeType":"application/vnd.google-apps.folder"}"#;

    // A file in a folder outside the sync root changes: not ours, and
    // the next entry for it costs no request.
    assert!(poll_the_feed(&provider, &transport, file, &[(200, elsewhere)]).is_empty());
    let before = transport.recorded_requests().len();
    assert!(poll_the_feed(&provider, &transport, file, &[]).is_empty());
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );

    // Its folder comes into the sync root. The entry of the file names
    // the same folder as before, and the file is ours now.
    let last_year = SystemTime::now() - Duration::from_secs(365 * 24 * 3600);
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry_made("d5", "Elsewhere", "root-folder", last_year),
            &[]
        ),
        vec![("Elsewhere".to_string(), RemoteChangeKind::FolderMoved)]
    );
    assert_eq!(
        poll_the_feed(&provider, &transport, file, &[]),
        vec![(
            "Elsewhere/a.txt".to_string(),
            RemoteChangeKind::CreatedOrModified
        )]
    );
}

#[test]
fn a_folder_that_this_device_made_gives_no_change_from_its_own_echo() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    // An upload into two folders that the cloud does not have: the
    // lookup of the file finds no folder `New`. The provider makes it after a
    // lookup that finds nothing, and `Inner` right after it: a new folder is empty.
    for answer in [
        r#"{"files":[]}"#,
        r#"{"files":[]}"#,
        r#"{"id":"n1"}"#,
        r#"{"id":"n2"}"#,
        r#"{"id":"f1","md5Checksum":"served-md5"}"#,
    ] {
        transport.push_response(200, answer);
    }
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("a.txt");
    std::fs::write(&source, b"new payload").expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("New/Inner/a.txt").expect("path"),
            op_id: "dev-op1".to_string(),
            precondition: RemotePrecondition::Absent,
        })
        .expect("session");
    assert!(matches!(
        session.step(u64::MAX).expect("step"),
        TransferStep::Completed(_)
    ));
    let made: Vec<serde_json::Value> = transport
        .recorded_requests()
        .iter()
        .filter(|request| request.method == "POST" && !request.url.contains("upload"))
        .filter_map(|request| serde_json::from_slice(&request.body).ok())
        .collect();
    assert_eq!(made.len(), 2, "two new folders: {made:?}");

    // The feed has an entry for each folder. The provider knows the
    // place of each folder it made: neither one is a folder for the
    // engine to walk, and no request is made.
    let before = transport.recorded_requests().len();
    let reported = poll_the_feed(
        &provider,
        &transport,
        &format!(
            "{},{}",
            folder_entry_made("n1", "New", "root-folder", SystemTime::now()),
            folder_entry_made("n2", "Inner", "n1", SystemTime::now()),
        ),
        &[],
    );
    assert!(reported.is_empty(), "{reported:?}");
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );
}

#[test]
fn a_new_folder_that_was_seen_outside_is_a_folder_that_moved_in() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_two_folders(&transport);
    let moved = || RemoteChangeKind::FolderMoved;
    let now = SystemTime::now();
    let outside =
        r#"{"id":"top","name":"Elsewhere","mimeType":"application/vnd.google-apps.folder"}"#;

    // A folder is made outside the sync root and a file is put in it.
    // Both are judged outside: the walk up from each reads the folders
    // above it.
    let young = folder_entry_made("d7", "Fresh", "top", now);
    let file = r#"{"fileId":"f7","file":{"id":"f7","name":"a.txt","mimeType":"text/plain","size":"3","md5Checksum":"h","parents":["d7"]}}"#;
    let in_top = r#"{"id":"d7","name":"Fresh","mimeType":"application/vnd.google-apps.folder","parents":["top"]}"#;
    assert!(
        poll_the_feed(
            &provider,
            &transport,
            &format!("{young},{file}"),
            &[(200, outside), (200, in_top), (200, outside)]
        )
        .is_empty()
    );

    // A minute later the folder is moved into the sync root. The feed
    // has this one entry for it and none for the file: the folder gets
    // its walk.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry_made("d7", "Fresh", "root-folder", now),
            &[]
        ),
        vec![("Fresh".to_string(), moved())]
    );
    // After that walk, an entry of the folder where it is says nothing
    // new.
    let entry = folder_entry_made("d7", "Fresh", "root-folder", now);
    assert!(poll_the_feed(&provider, &transport, &entry, &[]).is_empty());

    // A new folder of the sync root leaves it and comes back: the
    // provider judged the folder itself outside in between.
    let known = folder_entry_made("d1", "Reports", "top", now);
    assert_eq!(
        poll_the_feed(&provider, &transport, &known, &[(200, outside)]),
        vec![("Reports".to_string(), moved())]
    );
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry_made("d1", "Reports", "root-folder", now),
            &[]
        ),
        vec![("Reports".to_string(), moved())]
    );
}

#[test]
fn a_folder_that_moved_in_is_walked_when_a_walk_under_it_found_its_place_first() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let now = SystemTime::now();
    let trip = r#"{"id":"trip","name":"Trip","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}"#;
    let day1 = r#"{"id":"day1","name":"Day1","mimeType":"application/vnd.google-apps.folder","parents":["trip"]}"#;

    // Another device made `Trip` outside, with files and the folder
    // `Day1` in it, and moved it in. The feed has the entry of `Day1`
    // first: the read of its parent finds `Trip` in the root already.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry_made("day1", "Day1", "trip", now),
            &[(200, trip), (200, &format!(r#"{{"files":[{day1}]}}"#))]
        ),
        vec![("Trip/Day1".to_string(), RemoteChangeKind::FolderMoved)]
    );

    // The walk of `Day1` reads the path from the root, so the provider
    // learns where `Trip` is.
    transport.push_response(200, day1);
    transport.push_response(200, format!(r#"{{"files":[{trip}]}}"#));
    transport.push_response(200, r#"{"files":[]}"#);
    provider
        .enumerate(&RemotePath::new("Trip/Day1").expect("path"))
        .expect("enumerate");

    // The entry of `Trip` comes in the next poll. Nothing walked `Trip`,
    // which holds files that no entry names: it gets its walk.
    let entry = folder_entry_made("trip", "Trip", "root-folder", now);
    assert_eq!(
        poll_the_feed(&provider, &transport, &entry, &[]),
        vec![("Trip".to_string(), RemoteChangeKind::FolderMoved)]
    );
    // One walk is enough: a later entry of the folder where it is says
    // nothing new.
    assert!(poll_the_feed(&provider, &transport, &entry, &[]).is_empty());
}

#[test]
fn a_folder_that_moved_in_is_walked_when_a_write_on_its_way_found_it_first() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    // A write of this device goes into `Trip`, which another device
    // moved into the root a moment ago: the way to it finds the folder.
    transport.push_response(
        200,
        r#"{"files":[{"id":"trip","name":"Trip","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}]}"#,
    );
    assert_eq!(
        provider
            .ensure_parent_id(&RemotePath::new("Trip/x.txt").expect("path"), None)
            .expect("folder"),
        "trip"
    );
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry_made("trip", "Trip", "root-folder", SystemTime::now()),
            &[]
        ),
        vec![("Trip".to_string(), RemoteChangeKind::FolderMoved)]
    );
}

#[test]
fn a_folder_that_moved_in_is_walked_when_the_download_of_a_file_in_it_found_it_first() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let trip = r#"{"id":"trip","name":"Trip","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}"#;
    let file = r#"{"id":"a1","name":"a.txt","mimeType":"text/plain","size":"3","md5Checksum":"h","parents":["trip"]}"#;

    // Another device moved `Trip` in, with files in it. The feed has
    // the entry of one file first: the read of its folder finds `Trip`
    // in the root.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &file_entry("a1", "a.txt", "trip", "h"),
            &[(200, trip), (200, &format!(r#"{{"files":[{file}]}}"#))]
        ),
        vec![(
            "Trip/a.txt".to_string(),
            RemoteChangeKind::CreatedOrModified
        )]
    );

    // The download of the file reads the file by its id, then the
    // folder that its path names, so the provider learns where `Trip`
    // is.
    transport.push_response(200, file);
    transport.push_response(200, format!(r#"{{"files":[{trip}]}}"#));
    let scratch = tempfile::TempDir::new().expect("scratch");
    provider
        .begin_download(DownloadRequest {
            remote_path: RemotePath::new("Trip/a.txt").expect("path"),
            destination: scratch.path().join("a.txt"),
        })
        .expect("session");

    // The entry of `Trip` comes next. Nothing walked `Trip`, which holds
    // files that no entry names: it gets its walk, and the feed is the
    // one request.
    let before = transport.recorded_requests().len();
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry_made("trip", "Trip", "root-folder", SystemTime::now()),
            &[]
        ),
        vec![("Trip".to_string(), RemoteChangeKind::FolderMoved)]
    );
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );
}

#[test]
fn the_entry_of_a_folder_that_the_index_had_at_the_start_says_nothing_new() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);
    // A change of something else of `Reports`, where it was, after a
    // restart: the engine has the folder there.
    let before = transport.recorded_requests().len();
    let reported = poll_the_feed(
        &provider,
        &transport,
        &folder_entry("d1", "Reports", "root-folder"),
        &[],
    );
    assert!(reported.is_empty(), "{reported:?}");
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );
}

/// A provider of a new run of the daemon, whose index has the folder
/// `Q1` (`q1`) in the folder `Reports` (`d1`), and `Archive` (`d2`).
fn provider_that_got_a_folder_in_a_folder_back(
    transport: &Arc<ScriptedHttpTransport>,
) -> GoogleDriveProvider {
    let provider = ensured_provider(transport.clone());
    provider.restore_remote_ids(vec![
        identity("Reports", RemoteEntryKind::Directory, "d1"),
        identity("Reports/Q1", RemoteEntryKind::Directory, "q1"),
        identity("Archive", RemoteEntryKind::Directory, "d2"),
    ]);
    provider
}

#[test]
fn a_folder_that_a_listing_found_is_walked_at_its_entry() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    // A walk lists the root for the name of another folder in it, and
    // compares that name alone: it finds `Trip`, which another device
    // moved in a moment ago, and compares nothing of it.
    let provider = provider_that_knows_two_folders(&transport);
    transport.push_response(
        200,
        r#"{"files":[
            {"id":"d1","name":"Reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]},
            {"id":"trip","name":"Trip","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}
        ]}"#,
    );
    provider.enumerate(&RemotePath::root()).expect("enumerate");
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry_made("trip", "Trip", "root-folder", SystemTime::now()),
            &[]
        ),
        vec![("Trip".to_string(), RemoteChangeKind::FolderMoved)]
    );
}

#[test]
fn a_folder_that_the_engine_has_keeps_that_record_when_the_folder_above_it_moves() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_a_folder_in_a_folder_back(&transport);

    // Another device renames `Reports`: the engine moves the folder with
    // what is in it.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "Quarterly", "root-folder"),
            &[(200, &folder_listed("d1", "Quarterly", "root-folder"))]
        ),
        vec![("Quarterly".to_string(), folder_moved_from("Reports"))]
    );

    // A later entry of `Q1` or of `Quarterly`, where each one is now,
    // says nothing new.
    let before = transport.recorded_requests().len();
    let reported = poll_the_feed(
        &provider,
        &transport,
        &format!(
            "{},{}",
            folder_entry("q1", "Q1", "d1"),
            folder_entry("d1", "Quarterly", "root-folder")
        ),
        &[],
    );
    assert!(reported.is_empty(), "{reported:?}");
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );
}

#[test]
fn a_folder_that_left_and_came_back_is_walked_when_a_write_found_it_first() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            r#"{"fileId":"d1","removed":true}"#,
            &[]
        ),
        vec![("Reports".to_string(), RemoteChangeKind::Removed)]
    );

    // The folder comes back from the trash with what it held, and a
    // write of this device into it finds it before its entry comes.
    transport.push_response(200, folder_listed("d1", "Reports", "root-folder"));
    assert_eq!(
        provider
            .ensure_parent_id(&RemotePath::new("Reports/x.txt").expect("path"), None)
            .expect("folder"),
        "d1"
    );
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "Reports", "root-folder"),
            &[]
        ),
        vec![("Reports".to_string(), RemoteChangeKind::FolderMoved)]
    );
}

#[test]
fn the_echo_of_a_folder_that_this_device_moved_says_nothing_new() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_two_folders(&transport);
    transport.push_response(
        200,
        r#"{"id":"d2","name":"Archive","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}"#,
    );
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"id":"d2"}"#);
    provider
        .move_object(
            &RemotePath::new("Archive").expect("path"),
            &RemotePath::new("Old").expect("path"),
            "dev-op-move",
            None,
            None,
        )
        .expect("move");
    assert_eq!(
        transport
            .recorded_requests()
            .last()
            .expect("the move")
            .method,
        "PATCH"
    );

    let before = transport.recorded_requests().len();
    let reported = poll_the_feed(
        &provider,
        &transport,
        &folder_entry("d2", "Old", "root-folder"),
        &[],
    );
    assert!(reported.is_empty(), "{reported:?}");
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );
}

#[test]
fn a_folder_in_a_folder_that_left_is_walked_when_a_write_finds_it_after_it_came_back() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_a_folder_in_a_folder_back(&transport);

    // `Reports` leaves the synced folder with `Q1` in it.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "Reports", "elsewhere"),
            &[(
                200,
                r#"{"id":"elsewhere","name":"Other","mimeType":"application/vnd.google-apps.folder"}"#
            )]
        ),
        vec![("Reports".to_string(), RemoteChangeKind::FolderMoved)]
    );

    // It comes back, and a write of this device into `Q1` finds both
    // folders before their entries come.
    transport.push_response(200, folder_listed("d1", "Reports", "root-folder"));
    transport.push_response(200, folder_listed("q1", "Q1", "d1"));
    assert_eq!(
        provider
            .ensure_parent_id(&RemotePath::new("Reports/Q1/x.txt").expect("path"), None)
            .expect("folder"),
        "q1"
    );
    assert_eq!(
        poll_the_feed(&provider, &transport, &folder_entry("q1", "Q1", "d1"), &[]),
        vec![("Reports/Q1".to_string(), RemoteChangeKind::FolderMoved)]
    );
}

#[test]
fn a_folder_that_a_look_found_under_its_new_name_is_walked_and_what_it_holds_follows_it() {
    // Another device renames `Reports` to `reports`. A look of this
    // device finds the folder under its new name before its entry
    // comes. Before that, a look at the old name can have found the
    // rename and kept the old place for the entry.
    for kept in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        provider.restore_remote_ids(vec![
            identity("Reports", RemoteEntryKind::Directory, "d1"),
            identity("Reports/2024", RemoteEntryKind::Directory, "d3"),
            identity("Reports/2024/x.pdf", RemoteEntryKind::File, "f3"),
        ]);
        if kept {
            look_at_the_old_name(&provider, &transport);
        }
        transport.push_response(200, folder_listed("d1", "reports", "root-folder"));
        let before = transport.recorded_requests().len();
        assert!(
            provider
                .stat(&RemotePath::new("reports").expect("path"))
                .expect("stat")
                .is_some()
        );
        assert_eq!(transport.recorded_requests().len() - before, 1);

        // The entry of the folder is no echo: the engine has the folder
        // at `Reports`, and walks it where it is now.
        assert_eq!(
            poll_the_feed(
                &provider,
                &transport,
                &folder_entry("d1", "reports", "root-folder"),
                &[]
            ),
            vec![("reports".to_string(), RemoteChangeKind::FolderMoved)],
            "kept: {kept}"
        );
        // So is the entry of the folder in it: the engine has it at
        // `Reports/2024`.
        assert_eq!(
            poll_the_feed(
                &provider,
                &transport,
                &folder_entry("d3", "2024", "d1"),
                &[]
            ),
            vec![("reports/2024".to_string(), RemoteChangeKind::FolderMoved)],
            "kept: {kept}"
        );
        // The entry of a file in it names the file where it is now,
        // with the feed as the one request.
        let before = transport.recorded_requests().len();
        assert_eq!(
            poll_the_feed(
                &provider,
                &transport,
                &file_entry("f3", "x.pdf", "d3", "h3"),
                &[]
            ),
            vec![(
                "reports/2024/x.pdf".to_string(),
                RemoteChangeKind::CreatedOrModified
            )],
            "kept: {kept}"
        );
        assert_eq!(
            transport.recorded_requests().len() - before,
            1,
            "the feed alone (kept: {kept})"
        );
    }
}

#[test]
fn a_folder_found_under_its_new_name_leaves_the_cache_under_the_folder_that_took_the_old_name() {
    // The cloud renames `Reports` (d1), a look at the old name frees
    // it, and a save makes a new `Reports` (d7) with a file in it. A
    // look then finds d1 under its new name. What the cache holds under
    // `Reports` can be d7's, so none of it goes along with d1.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    provider.restore_remote_ids(vec![
        identity("Reports", RemoteEntryKind::Directory, "d1"),
        identity("Reports/2024", RemoteEntryKind::Directory, "d3"),
        identity("Reports/2024/x.pdf", RemoteEntryKind::File, "f3"),
    ]);
    look_at_the_old_name(&provider, &transport);
    save_under_the_old_name(&provider, &transport);
    // A look at the file in the new folder, which is trusted.
    transport.push_response(200, file_listed("f7", "new.pdf", "d7"));
    assert!(
        provider
            .stat(&RemotePath::new("Reports/new.pdf").expect("path"))
            .expect("stat")
            .is_some()
    );
    transport.push_response(200, folder_listed("d1", "reports", "root-folder"));
    assert!(
        provider
            .stat(&RemotePath::new("reports").expect("path"))
            .expect("stat")
            .is_some()
    );
    assert_eq!(
        provider.place_of("f7").as_deref(),
        Some("Reports/new.pdf"),
        "the file of the new folder stays where it is"
    );
    assert_the_engine_has_places_of_the_cache(&provider);
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "reports", "root-folder"),
            &[]
        ),
        vec![("reports".to_string(), RemoteChangeKind::FolderMoved)]
    );
}

#[test]
fn a_folder_whose_path_another_folder_took_is_walked_when_a_listing_finds_it_back() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);
    // A listing finds another folder `Reports` (z1): d1 lost the path.
    transport.push_response(200, folder_listed("z1", "Reports", "root-folder"));
    provider.enumerate(&RemotePath::root()).expect("enumerate");
    assert_the_engine_has_places_of_the_cache(&provider);
    // d1 comes back, and a listing finds it before its entry comes.
    transport.push_response(200, folder_listed("d1", "Reports", "root-folder"));
    provider.enumerate(&RemotePath::root()).expect("enumerate");
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "Reports", "root-folder"),
            &[]
        ),
        vec![("Reports".to_string(), RemoteChangeKind::FolderMoved)]
    );
}

#[test]
fn a_folder_whose_place_ended_when_the_feed_started_again_is_walked_when_it_comes_back() {
    for expired in [true, false] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_got_its_ids_back(&transport);
        // A look finds `Reports` (d1) outside the root, and the entry
        // that reports the move is lost.
        transport.push_response(200, reports_outside());
        transport.push_response(200, r#"{"files":[]}"#);
        assert!(
            provider
                .stat(&RemotePath::new("Reports").expect("path"))
                .expect("stat")
                .is_none()
        );
        if expired {
            transport.push_response(410, "");
            assert_eq!(
                provider.poll_changes(Some("stale"), 100).expect("poll"),
                ChangesPoll::CursorExpired
            );
        } else {
            transport.push_response(200, r#"{"startPageToken":"fresh"}"#);
            provider.poll_changes(None, 100).expect("baseline");
        }
        assert_the_engine_has_places_of_the_cache(&provider);
        // It comes back, and a write of this device into it finds it
        // before its entry comes.
        transport.push_response(200, folder_listed("d1", "Reports", "root-folder"));
        assert_eq!(
            provider
                .ensure_parent_id(&RemotePath::new("Reports/x.txt").expect("path"), None)
                .expect("folder"),
            "d1"
        );
        assert_eq!(
            poll_the_feed(
                &provider,
                &transport,
                &folder_entry("d1", "Reports", "root-folder"),
                &[]
            ),
            vec![("Reports".to_string(), RemoteChangeKind::FolderMoved)],
            "expired: {expired}"
        );
    }
}

/// Each folder that the engine has is at the place that the cache
/// holds for it: the records never outnumber the cache.
fn assert_the_engine_has_places_of_the_cache(provider: &GoogleDriveProvider) {
    let places = provider.path_by_id.lock().expect("lock").clone();
    for (id, place) in provider.engine_has.lock().expect("lock").iter() {
        assert_eq!(places.get(id), Some(place), "the record of {id}");
    }
}

#[test]
fn the_folders_that_the_engine_has_stay_places_of_the_cache() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_got_its_ids_back(&transport);
    assert_eq!(provider.engine_has.lock().expect("lock").len(), 2);

    // Another device moves `Archive` to `Old`, and a write of this
    // device into `Old` finds it there before its entry comes.
    transport.push_response(200, folder_listed("d2", "Old", "root-folder"));
    assert_eq!(
        provider
            .ensure_parent_id(&RemotePath::new("Old/x.txt").expect("path"), None)
            .expect("folder"),
        "d2"
    );
    assert_the_engine_has_places_of_the_cache(&provider);

    // Another folder `Reports` that Drive made first is in the root
    // too: a listing binds the name to it, and the entry of the folder
    // that lost the name forgets that folder.
    transport.push_response(
        200,
        r#"{"files":[
            {"id":"d0","name":"Reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]},
            {"id":"d1","name":"Reports","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]},
            {"id":"d2","name":"Old","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}
        ]}"#,
    );
    provider.enumerate(&RemotePath::root()).expect("enumerate");
    poll_the_feed(
        &provider,
        &transport,
        &folder_entry("d1", "Reports", "root-folder"),
        &[(200, &folder_listed("d0", "Reports", "root-folder"))],
    );
    assert_the_engine_has_places_of_the_cache(&provider);
}

#[test]
fn a_file_judged_outside_is_ours_when_a_listing_finds_its_folder_inside() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let file = r#"{"fileId":"f1","file":{"id":"f1","name":"a.txt","mimeType":"text/plain","size":"3","md5Checksum":"h","parents":["d5"]}}"#;
    let elsewhere =
        r#"{"id":"d5","name":"Elsewhere","mimeType":"application/vnd.google-apps.folder"}"#;
    assert!(poll_the_feed(&provider, &transport, file, &[(200, elsewhere)]).is_empty());

    // The folder comes into the sync root, and no feed entry that the
    // provider acts on says so: a walk of the root lists it.
    transport.push_response(
        200,
        r#"{"files":[
            {"id":"d5","name":"Elsewhere","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}
        ]}"#,
    );
    provider.enumerate(&RemotePath::root()).expect("enumerate");

    // The entry of the file names the folder it was judged in. That
    // folder is known inside now, so the verdict is out of date.
    assert_eq!(
        poll_the_feed(&provider, &transport, file, &[]),
        vec![(
            "Elsewhere/a.txt".to_string(),
            RemoteChangeKind::CreatedOrModified
        )]
    );
}

#[test]
fn a_file_that_is_moved_out_of_the_sync_root_left_its_path() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let entry = |parent: &str| {
        format!(
            r#"{{"fileId":"f1","file":{{"id":"f1","name":"a.txt","mimeType":"text/plain","size":"3","md5Checksum":"h","parents":["{parent}"]}}}}"#
        )
    };
    assert_eq!(
        poll_the_feed(&provider, &transport, &entry("root-folder"), &[]),
        vec![("a.txt".to_string(), RemoteChangeKind::CreatedOrModified)]
    );

    // The file goes to a folder outside the sync root. The feed names
    // the file and where it is now; the path it had holds nothing.
    let elsewhere =
        r#"{"id":"top","name":"Elsewhere","mimeType":"application/vnd.google-apps.folder"}"#;
    assert_eq!(
        poll_the_feed(&provider, &transport, &entry("top"), &[(200, elsewhere)]),
        vec![("a.txt".to_string(), RemoteChangeKind::Removed)]
    );
    // The next entry for the file outside says nothing more.
    assert!(poll_the_feed(&provider, &transport, &entry("top"), &[]).is_empty());
}

#[test]
fn a_folder_whose_new_place_cannot_be_read_asks_for_a_walk_of_everything() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_two_folders(&transport);
    // The folder moved under a folder this provider does not know, and
    // the cloud does not answer the question about that folder. The
    // feed will not say it again.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            &folder_entry("d1", "Reports", "made-a-moment-ago"),
            &[(503, "")]
        ),
        vec![
            ("Reports".to_string(), RemoteChangeKind::FolderMoved),
            (String::new(), RemoteChangeKind::FolderMoved),
        ],
        "the folder that held it, and the root for the place that is not known"
    );

    // The same for a file whose folder cannot be read.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            r#"{"fileId":"f1","file":{"id":"f1","name":"a.txt","mimeType":"text/plain","md5Checksum":"h","parents":["made-a-moment-ago"]}}"#,
            &[(503, "")]
        ),
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
}

#[test]
fn a_file_under_a_folder_that_moved_is_still_known_when_it_is_removed() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_two_folders(&transport);
    let file = |parent: &str| {
        format!(
            r#"{{"id":"fx","name":"x.txt","mimeType":"text/plain","md5Checksum":"h","size":"1","parents":["{parent}"]}}"#
        )
    };
    let folder = |name: &str| {
        format!(
            r#"{{"id":"d1","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}}"#
        )
    };
    // The file is known under the old name of its folder.
    transport.push_response(200, folder("Reports")); // the folder is still there
    transport.push_response(200, format!(r#"{{"files":[{}]}}"#, file("d1")));
    provider
        .enumerate(&RemotePath::new("Reports").expect("path"))
        .expect("list the folder");

    // The folder gets another name. The walk that follows lists it
    // under the new one.
    poll_the_feed(
        &provider,
        &transport,
        &folder_entry("d1", "Plans", "root-folder"),
        &[(200, &folder_listed("d1", "Plans", "root-folder"))],
    );
    transport.push_response(200, folder("Plans"));
    transport.push_response(200, format!(r#"{{"files":[{}]}}"#, file("d1")));
    provider
        .enumerate(&RemotePath::new("Plans").expect("path"))
        .expect("list the folder under its new name");

    // The engine asks about the path the file had: nothing is there.
    transport.push_response(200, r#"{"files":[]}"#);
    assert!(
        provider
            .stat(&RemotePath::new("Reports/x.txt").expect("path"))
            .expect("stat")
            .is_none()
    );

    // The file is removed in the cloud: the feed names it by its id,
    // and the provider must still know where it is.
    assert_eq!(
        poll_the_feed(
            &provider,
            &transport,
            r#"{"fileId":"fx","removed":true}"#,
            &[]
        ),
        vec![("Plans/x.txt".to_string(), RemoteChangeKind::Removed)]
    );
}

#[test]
fn a_changes_response_that_advances_no_cursor_is_a_transient_error_not_progress() {
    // A parsable 200 with neither nextPageToken nor newStartPageToken must
    // not persist the same cursor (which would re-poll the identical page
    // forever); surface it transiently so the poll retries.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, r#"{"changes":[]}"#);

    let error = provider
        .poll_changes(Some("cursor-1"), 100)
        .expect_err("no-cursor response must not be accepted as progress");
    assert_eq!(error.kind, ProviderErrorKind::Transient);
}

#[test]
fn expired_page_token_maps_to_cursor_expired() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(410, "");
    assert_eq!(
        provider.poll_changes(Some("stale"), 100).expect("poll"),
        ChangesPoll::CursorExpired
    );
}

#[test]
fn rate_limits_classify_with_retry_after() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response_with_headers(
        429,
        r#"{"error":{"errors":[{"reason":"rateLimitExceeded"}]}}"#,
        vec![("Retry-After".to_string(), "7".to_string())],
    );
    let error = provider
        .enumerate(&RemotePath::root())
        .expect_err("rate limit must fail");
    match error.kind {
        ProviderErrorKind::RateLimited { retry_after } => {
            assert_eq!(retry_after, Some(std::time::Duration::from_secs(7)));
        }
        other => panic!("expected RateLimited, got {other:?}"),
    }
}

#[test]
fn each_request_to_drive_counts_once_by_its_kind_and_its_answer() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        429,
        r#"{"error":{"errors":[{"reason":"rateLimitExceeded"}]}}"#,
    );
    provider
        .enumerate(&RemotePath::root())
        .expect_err("a rate limit");
    // A sign-in that Drive refuses once: the refresh goes to Google's
    // sign-in, not to Drive, and the request is sent again.
    transport.push_response(401, "");
    transport.push_response(200, r#"{"access_token":"ya29.fresh","expires_in":3600}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    provider.enumerate(&RemotePath::root()).expect("enumerate");
    transport.push_response(500, "");
    provider
        .enumerate(&RemotePath::root())
        .expect_err("a server error");
    assert_eq!(transport.recorded_requests().len(), 6);
    assert_eq!(
        provider.request_counts(),
        [RequestCount {
            kind: RequestKind::List,
            sent: 5,
            rate_limited: 1,
            failed: 2,
            unanswered: 0,
        }]
    );
}

/// A provider whose check of the root found the folder `Vapor` and
/// read the account of the sign-in: `account`, or none when `account`
/// is a status to answer the read with.
fn provider_of_account(
    account: Result<&str, u16>,
) -> (Arc<ScriptedHttpTransport>, GoogleDriveProvider) {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        r#"{"files":[{"id":"root-folder","name":"Vapor","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    match account {
        Ok(account) => {
            transport.push_response(200, format!(r#"{{"user":{{"permissionId":"{account}"}}}}"#))
        }
        Err(status) => transport.push_response(status, ""),
    }
    provider.root_identity("/Vapor").expect("the root");
    (transport, provider)
}

/// Sends one request that Drive answers with a rate limit.
fn answer_with_a_rate_limit(transport: &ScriptedHttpTransport, provider: &GoogleDriveProvider) {
    transport.push_response(
        403,
        r#"{"error":{"errors":[{"reason":"userRateLimitExceeded"}]}}"#,
    );
    provider
        .enumerate(&RemotePath::root())
        .expect_err("a rate limit");
}

#[test]
fn a_check_of_the_root_reads_the_account_of_the_sign_in_one_time() {
    let (transport, provider) = provider_of_account(Ok("account-read-once"));
    let reads = |transport: &ScriptedHttpTransport| {
        transport
            .recorded_requests()
            .iter()
            .filter(|request| request.url.contains("/about?"))
            .count()
    };
    assert_eq!(reads(&transport), 1);
    transport.push_response(
        200,
        r#"{"files":[{"id":"root-folder","name":"Vapor","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    provider.root_identity("/Vapor").expect("the root again");
    assert_eq!(reads(&transport), 1, "the account is known");
}

#[test]
fn the_providers_of_one_account_share_its_rate_limit_moments() {
    let (first_transport, first) = provider_of_account(Ok("account-shared-by-two"));
    let (second_transport, second) = provider_of_account(Ok("account-shared-by-two"));
    let (_, other) = provider_of_account(Ok("account-of-someone-else"));
    answer_with_a_rate_limit(&first_transport, &first);
    // A 429 counts as well.
    second_transport.push_response(429, "");
    second
        .enumerate(&RemotePath::root())
        .expect_err("a rate limit");
    assert_eq!(first.rate_limit_moments(), 2);
    assert_eq!(second.rate_limit_moments(), 2);
    assert_eq!(other.rate_limit_moments(), 0);
    // Another failure is no rate limit.
    first_transport.push_response(500, "");
    first
        .enumerate(&RemotePath::root())
        .expect_err("a server error");
    assert_eq!(second.rate_limit_moments(), 2);
}

/// The first request goes out, and the second one goes out and is refused while
/// it is under way.
#[test]
fn the_requests_that_were_under_way_together_are_refused_in_one_moment() {
    const REFUSED: &str = r#"{"error":{"errors":[{"reason":"userRateLimitExceeded"}]}}"#;
    let inner = Arc::new(ScriptedHttpTransport::new());
    let transport = Arc::new(HookedTransport {
        inner: inner.clone(),
        hook: Mutex::new(None),
    });
    let provider = Arc::new(provider_with(transport.clone()));
    inner.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("the root");
    let list = |provider: &GoogleDriveProvider| {
        inner.push_response(403, REFUSED);
        let listed = provider.enumerate(&RemotePath::root());
        listed.expect_err("a rate limit");
        provider.rate_limit_moments()
    };

    let second = Arc::downgrade(&provider);
    let answers = inner.clone();
    *transport.hook.lock().expect("the hook") = Some(Box::new(move || {
        let provider = second.upgrade().expect("the provider");
        answers.push_response(403, REFUSED);
        let listed = provider.enumerate(&RemotePath::root());
        listed.expect_err("a rate limit");
        assert_eq!(provider.rate_limit_moments(), 1);
    }));
    assert_eq!(list(&provider), 1, "refused later, and under way before");
    assert_eq!(list(&provider), 2, "it went out after that moment began");
}

/// As an upload that looks for its folder and then sends the file.
#[test]
fn the_second_request_of_a_job_that_was_under_way_begins_no_other_moment() {
    let (transport, provider) = provider_of_account(Ok("account-of-jobs"));
    let (other_transport, other) = provider_of_account(Ok("account-of-jobs"));
    let list_is_refused = || {
        answer_with_a_rate_limit(&transport, &provider);
        provider.rate_limit_moments()
    };
    provider.a_job_begins();
    transport.push_response(200, r#"{"files":[]}"#);
    provider.enumerate(&RemotePath::root()).expect("a listing");
    std::thread::scope(|scope| {
        scope.spawn(|| answer_with_a_rate_limit(&other_transport, &other));
    });
    assert_eq!(provider.rate_limit_moments(), 1);

    assert_eq!(list_is_refused(), 1, "the job began before");
    provider.a_job_begins();
    assert_eq!(list_is_refused(), 2, "the next job began after");
}

#[test]
fn a_provider_that_could_not_read_its_account_counts_alone_and_reads_it_at_the_next_check() {
    let (_, already) = provider_of_account(Ok("account-joined-late"));
    let (transport, late) = provider_of_account(Err(500));
    answer_with_a_rate_limit(&transport, &late);
    answer_with_a_rate_limit(&transport, &late);
    assert_eq!(late.rate_limit_moments(), 2);
    assert_eq!(already.rate_limit_moments(), 0, "not of the account yet");

    transport.push_response(
        200,
        r#"{"files":[{"id":"root-folder","name":"Vapor","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    transport.push_response(200, r#"{"user":{"permissionId":"account-joined-late"}}"#);
    late.root_identity("/Vapor").expect("the next check");
    // The count goes on from its own: the join takes nothing back.
    assert_eq!(late.rate_limit_moments(), 2);
    let (other_transport, other) = provider_of_account(Ok("account-joined-late"));
    answer_with_a_rate_limit(&other_transport, &other);
    assert_eq!(late.rate_limit_moments(), 3);
    assert_eq!(already.rate_limit_moments(), 1);
}

#[test]
fn a_new_sign_in_counts_alone_until_the_next_check_of_the_root_reads_its_account() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(InMemorySecretStore::new());
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), u64::MAX / 2);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("signed in");
    transport.push_response(200, ROOT_LISTING);
    transport.push_response(
        200,
        r#"{"user":{"permissionId":"account-before-a-new-sign-in"}}"#,
    );
    provider
        .root_identity("/Vapor")
        .expect("the check of the root");
    let (other_transport, other) = provider_of_account(Ok("account-before-a-new-sign-in"));
    answer_with_a_rate_limit(&other_transport, &other);
    assert_eq!(provider.rate_limit_moments(), 1);

    // `vapor auth login` stores the sign-in of another account, and the
    // next call takes it, also in the middle of a job.
    provider.a_job_begins();
    secrets
        .set(
            "auth.default.gdrive.token",
            &format!(
                r#"{{"accessToken":"ya29.other","refreshToken":"1//other","expiresAtMs":{}}}"#,
                u64::MAX / 2
            ),
        )
        .expect("store the new sign-in");
    look_at_the_store_now(&provider, Duration::ZERO);
    answer_with_a_rate_limit(&transport, &provider);
    assert_eq!(
        provider.rate_limit_moments(),
        2,
        "its own answer, after the ones that it reported"
    );
    answer_with_a_rate_limit(&other_transport, &other);
    assert_eq!(
        provider.rate_limit_moments(),
        2,
        "the old account is not its account any more"
    );
}

#[test]
fn a_request_to_drive_is_counted_by_what_it_does() {
    let file = format!("{API_BASE}/files/id-1");
    for (method, url, kind) in [
        (
            "GET",
            format!("{API_BASE}/files?q=x&pageSize=1000"),
            RequestKind::List,
        ),
        ("GET", format!("{file}?fields=id"), RequestKind::Get),
        ("GET", format!("{file}?alt=media"), RequestKind::Download),
        (
            "GET",
            format!("{file}/revisions/r1?alt=media"),
            RequestKind::Download,
        ),
        (
            "POST",
            format!("{UPLOAD_BASE}/files?uploadType=multipart"),
            RequestKind::Upload,
        ),
        (
            "PUT",
            format!("{UPLOAD_BASE}/files?uploadType=resumable&upload_id=u"),
            RequestKind::Upload,
        ),
        (
            "POST",
            format!("{API_BASE}/files?fields=id"),
            RequestKind::Create,
        ),
        (
            "PATCH",
            format!("{file}?addParents=a&removeParents=b"),
            RequestKind::Update,
        ),
        ("DELETE", file.clone(), RequestKind::Delete),
        (
            "GET",
            format!("{API_BASE}/changes?pageToken=7"),
            RequestKind::Changes,
        ),
        (
            "GET",
            format!("{API_BASE}/changes/startPageToken"),
            RequestKind::Changes,
        ),
        (
            "GET",
            format!("{file}/revisions?pageSize=1000"),
            RequestKind::Other,
        ),
        // A name with "alt=media" in it is a query value, not the flag.
        (
            "GET",
            format!("{API_BASE}/files?q=name%3D%27alt=media%27"),
            RequestKind::List,
        ),
    ] {
        assert_eq!(request_kind(method, &url), kind, "{method} {url}");
    }
}

#[test]
fn a_request_that_fails_writes_a_line_with_no_part_of_its_address() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with(transport.clone());
    let address = format!("{API_BASE}/files/id-of-diary?fields=id%2Cname%2Cmd5Checksum");
    let send = |method: &'static str| {
        let _ = execute_authed_with(
            &provider.tokens,
            method,
            address.clone(),
            Vec::new(),
            Vec::new(),
        );
    };
    let _ = crate::logging::seen::take();

    transport.push_response(200, "{}");
    send("GET");
    transport.push_response(
        403,
        r#"{"error":{"errors":[{"reason":"userRateLimitExceeded"}]}}"#,
    );
    send("GET");
    assert_eq!(crate::logging::seen::take(), Vec::<String>::new());

    transport.push_response(
        404,
        r#"{"error":{"message":"File not found: id-of-diary."}}"#,
    );
    send("PATCH");
    transport.push_transport_error(format!("{address}: Dns Failed"));
    send("GET");
    let lines = crate::logging::seen::take();
    assert_eq!(
        lines,
        [
            "Google Drive answered a request with a failure. kind=update method=PATCH status=404",
            "Google Drive did not answer a request. kind=get method=GET class=Scripted Failure",
        ]
    );
    for part in [
        "id-of-diary",
        "fields",
        "md5",
        "googleapis",
        "drive/v3",
        "files/",
    ] {
        assert!(
            lines.iter().all(|line| !line.contains(part)),
            "{part} in {lines:?}"
        );
    }
}

#[test]
fn a_401_forces_one_refresh_and_retries() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(401, "");
    // Refresh grant succeeds…
    transport.push_response(200, r#"{"access_token":"ya29.fresh","expires_in":3600}"#);
    // …and the retried call answers.
    transport.push_response(200, r#"{"files":[]}"#);

    let entries = provider.enumerate(&RemotePath::root()).expect("enumerate");
    assert!(entries.is_empty());
    let requests = transport.recorded_requests();
    // ensure + failed call + token refresh + retried call.
    assert_eq!(requests.len(), 4);
    assert!(requests[2].url.contains("oauth2.googleapis.com"));
}

#[test]
fn a_401_on_a_download_chunk_refreshes_and_resends_instead_of_failing_the_intent() {
    // The session hot path (download ranges, upload chunks) shares the
    // provider's TokenManager and its one-shot 401 refresh-retry. A token
    // that expires mid-transfer must resend the chunk, not fail the whole
    // multi-gigabyte intent terminally.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    // resolve the file.
    transport.push_response(
        200,
        r#"{"files":[{"id":"dl","name":"data.bin","mimeType":"application/octet-stream","size":"4"}]}"#,
    );
    transport.push_response(401, ""); // first range: token went stale
    transport.push_response(200, r#"{"access_token":"ya29.fresh","expires_in":3600}"#);
    transport.push_response(206, "data"); // resent range succeeds

    let scratch = tempfile::TempDir::new().expect("scratch");
    let destination = scratch.path().join("data.bin");
    let mut session = provider
        .begin_download(DownloadRequest {
            remote_path: RemotePath::new("data.bin").expect("path"),
            destination: destination.clone(),
        })
        .expect("session");

    let outcome = match session.step(4).expect("range after refresh") {
        TransferStep::Completed(outcome) => outcome,
        other => panic!("expected completion, got {other:?}"),
    };
    assert_eq!(outcome.bytes_total, 4);
    assert_eq!(std::fs::read(&destination).expect("payload"), b"data");

    let requests = transport.recorded_requests();
    assert!(
        requests
            .iter()
            .any(|r| r.url.contains("oauth2.googleapis.com")),
        "a token refresh must have been issued on the session path"
    );
}

#[test]
fn missing_credentials_surface_an_actionable_auth_error() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = GoogleDriveProvider::new(
        GdriveConfig {
            client_id: "client".to_string(),
            client_secret: None,
            profile_id: "workp".to_string(),
        },
        Arc::new(InMemorySecretStore::new()),
        transport,
    );
    let error = provider
        .ensure_cloud_root("/Vapor")
        .expect_err("no credentials must fail");
    assert_eq!(error.kind, ProviderErrorKind::Authentication);
    assert!(error.message.contains("vapor auth login"));
    assert!(error.message.contains("workp"), "names the profile");
}

#[test]
fn a_refused_sign_in_stops_token_requests_until_a_new_sign_in_lands() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(InMemorySecretStore::new());
    secrets
        .set(
            "auth.default.gdrive.token",
            r#"{"accessToken":"ya29.old","refreshToken":"1//dead","expiresAtMs":0}"#,
        )
        .expect("seed expired tokens");
    let provider = GoogleDriveProvider::new(
        GdriveConfig {
            client_id: "client".to_string(),
            client_secret: None,
            profile_id: "default".to_string(),
        },
        secrets.clone(),
        transport.clone(),
    );

    // The refresh token expired (a Testing-mode client drops it after a
    // week): Google answers invalid_grant.
    transport.push_response(400, r#"{"error":"invalid_grant"}"#);
    let error = provider
        .ensure_cloud_root("/Vapor")
        .expect_err("a refused refresh must fail");
    assert_eq!(error.kind, ProviderErrorKind::Authentication);

    // While the store still holds the refused token, a retry fails
    // without asking Google again.
    let error = provider
        .ensure_cloud_root("/Vapor")
        .expect_err("still signed out");
    assert_eq!(error.kind, ProviderErrorKind::Authentication);
    assert!(error.message.contains("vapor auth login --profile default"));
    assert_eq!(transport.recorded_requests().len(), 1);

    // `vapor auth login` stores a new token set; the same provider
    // instance uses it on its next call, without a restart.
    secrets
        .set(
            "auth.default.gdrive.token",
            &format!(
                r#"{{"accessToken":"ya29.new","refreshToken":"1//new","expiresAtMs":{}}}"#,
                u64::MAX / 2
            ),
        )
        .expect("store the new sign-in");
    transport.push_response(
        200,
        r#"{"files":[{"id":"root-folder","name":"Vapor","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    provider
        .ensure_cloud_root("/Vapor")
        .expect("the new sign-in works");
    let requests = transport.recorded_requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer ya29.new")
    );
}

/// A provider over a store the test keeps a hand on, with tokens that
/// expire at `expires_at_ms`.
fn provider_signed_in_until(
    transport: Arc<ScriptedHttpTransport>,
    secrets: Arc<dyn SecretStore>,
    expires_at_ms: u64,
) -> GoogleDriveProvider {
    secrets
        .set(
            "auth.default.gdrive.token",
            &format!(
                r#"{{"accessToken":"ya29.test","refreshToken":"1//rt","expiresAtMs":{expires_at_ms}}}"#
            ),
        )
        .expect("seed tokens");
    GoogleDriveProvider::new(
        GdriveConfig {
            client_id: "client".to_string(),
            client_secret: None,
            profile_id: "default".to_string(),
        },
        secrets,
        transport,
    )
}

const ROOT_LISTING: &str = r#"{"files":[{"id":"root-folder","name":"Vapor","mimeType":"application/vnd.google-apps.folder"}]}"#;

/// The next call looks at the secret store, and a store with no tokens
/// counts as a sign-out after `confirm`.
fn look_at_the_store_now(provider: &GoogleDriveProvider, confirm: Duration) {
    let mut look = provider.tokens.look.lock().expect("look");
    look.check = Duration::ZERO;
    look.confirm = confirm;
    look.due = None;
}

#[test]
fn a_sign_out_that_the_provider_is_told_of_stops_it_at_its_next_request() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(InMemorySecretStore::new());
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), u64::MAX / 2);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("signed in");

    secrets
        .delete("auth.default.gdrive.token")
        .expect("sign out");
    provider.sign_in_changed();
    let before = transport.recorded_requests().len();
    let error = provider
        .ensure_cloud_root("/Vapor")
        .expect_err("signed out");
    assert_eq!(error.kind, ProviderErrorKind::Authentication);
    assert_eq!(transport.recorded_requests().len(), before, "no request");

    // The news of a sign-in is followed the same way.
    secrets
        .set(
            "auth.default.gdrive.token",
            &format!(
                r#"{{"accessToken":"ya29.new","refreshToken":"1//new","expiresAtMs":{}}}"#,
                u64::MAX / 2
            ),
        )
        .expect("sign in");
    provider.sign_in_changed();
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("signed in");
    assert!(
        transport.recorded_requests()[before]
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer ya29.new")
    );
}

/// What Google answers to a token refresh.
const REFRESHED: &str = r#"{"access_token":"ya29.fresh","expires_in":3600}"#;

/// The access token that the last request went with.
fn bearer_of_the_last_request(transport: &ScriptedHttpTransport) -> String {
    let requests = transport.recorded_requests();
    let headers = &requests.last().expect("a request").headers;
    let bearer = headers.iter().find(|(name, _)| name == "Authorization");
    bearer.expect("an access token").1.clone()
}

/// A worker reads the tokens, the user signs out, another worker follows
/// that, and only then the first one writes what it read into memory.
#[test]
fn tokens_that_a_worker_writes_into_memory_after_a_sign_out_are_not_used() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(InMemorySecretStore::new());
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), u64::MAX / 2);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("signed in");
    let read_before = provider.tokens.cached.lock().expect("cached").clone();
    assert!(read_before.is_some());

    secrets
        .delete("auth.default.gdrive.token")
        .expect("sign out");
    provider.sign_in_changed();
    provider
        .ensure_cloud_root("/Vapor")
        .expect_err("another worker follows the sign-out");
    *provider.tokens.cached.lock().expect("cached") = read_before;

    let before = transport.recorded_requests().len();
    transport.push_response(200, ROOT_LISTING);
    let error = provider
        .ensure_cloud_root("/Vapor")
        .expect_err("signed out");
    assert_eq!(error.kind, ProviderErrorKind::Authentication);
    assert_eq!(transport.recorded_requests().len(), before, "no request");
}

/// The user signs out while a token refresh waits for Google, and the
/// probe of the root follows the sign-out before the refresh ends.
#[test]
fn a_refresh_that_ends_after_a_sign_out_gives_no_token() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(InMemorySecretStore::new());
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), 0);
    let (tokens, store) = (provider.tokens.clone(), secrets.clone());
    transport.while_request_runs(1, move || {
        store.delete("auth.default.gdrive.token").expect("sign out");
        tokens.sign_in_changes.fetch_add(1, Ordering::SeqCst);
        tokens.load().map(drop).expect_err("the probe of the root");
    });
    transport.push_response(200, REFRESHED);
    transport.push_response(200, ROOT_LISTING);

    for _ in 0..2 {
        let error = provider
            .ensure_cloud_root("/Vapor")
            .expect_err("signed out");
        assert_eq!(error.kind, ProviderErrorKind::Authentication);
    }
    assert_eq!(transport.recorded_requests().len(), 1, "the refresh alone");
    assert_eq!(secrets.list().expect("list"), Vec::<String>::new());
}

/// The user signs in to another account while a token refresh of the
/// first one waits for Google.
#[test]
fn a_refresh_that_ends_after_a_new_sign_in_gives_no_token_of_the_old_one() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(InMemorySecretStore::new());
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), 0);
    let other = format!(
        r#"{{"accessToken":"ya29.other","refreshToken":"1//other","expiresAtMs":{}}}"#,
        u64::MAX / 2
    );
    let (tokens, store, new) = (provider.tokens.clone(), secrets.clone(), other.clone());
    transport.while_request_runs(1, move || {
        store
            .set("auth.default.gdrive.token", &new)
            .expect("sign in");
        tokens.sign_in_changes.fetch_add(1, Ordering::SeqCst);
    });
    transport.push_response(200, REFRESHED);

    let error = provider
        .ensure_cloud_root("/Vapor")
        .expect_err("the token belongs to the sign-in that was replaced");
    assert_eq!(error.kind, ProviderErrorKind::Transient);
    assert_eq!(
        secrets.get("auth.default.gdrive.token").expect("tokens"),
        other
    );
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("signed in");
    assert_eq!(bearer_of_the_last_request(&transport), "Bearer ya29.other");
}

/// A store in which the user signs out at a read, once `signs_out` is
/// set, and the provider is told of it.
#[derive(Default)]
struct StoreThatIsEmptiedAtALook {
    inner: InMemorySecretStore,
    signs_out: Mutex<Option<Arc<TokenManager>>>,
}

impl SecretStore for StoreThatIsEmptiedAtALook {
    fn get(&self, name: &str) -> Result<String, vapor_platform::SecretStoreError> {
        if let Some(tokens) = self.signs_out.lock().expect("signs out").take() {
            self.inner.delete(name)?;
            tokens.sign_in_changes.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.get(name)
    }
    fn set(&self, name: &str, value: &str) -> Result<(), vapor_platform::SecretStoreError> {
        self.inner.set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), vapor_platform::SecretStoreError> {
        self.inner.delete(name)
    }
    fn list(&self) -> Result<Vec<String>, vapor_platform::SecretStoreError> {
        self.inner.list()
    }
}

/// A store that counts its writes.
#[derive(Default)]
struct StoreThatCountsWrites {
    inner: InMemorySecretStore,
    writes: std::sync::atomic::AtomicU32,
}

impl SecretStore for StoreThatCountsWrites {
    fn get(&self, name: &str) -> Result<String, vapor_platform::SecretStoreError> {
        self.inner.get(name)
    }
    fn set(&self, name: &str, value: &str) -> Result<(), vapor_platform::SecretStoreError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.inner.set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), vapor_platform::SecretStoreError> {
        self.inner.delete(name)
    }
    fn list(&self) -> Result<Vec<String>, vapor_platform::SecretStoreError> {
        self.inner.list()
    }
}

/// A write of a refresh can come right after the user signed out or in,
/// and then it undoes that. So a refresh writes nothing.
#[test]
fn a_refresh_keeps_its_token_in_memory_and_writes_nothing() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(StoreThatCountsWrites::default());
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), 0);
    let signed_in = secrets.get("auth.default.gdrive.token").expect("tokens");
    transport.push_response(200, REFRESHED);
    for _ in 0..2 {
        transport.push_response(200, ROOT_LISTING);
        provider.ensure_cloud_root("/Vapor").expect("signed in");
        assert_eq!(bearer_of_the_last_request(&transport), "Bearer ya29.fresh");
        look_at_the_store_now(&provider, Duration::ZERO);
    }
    assert_eq!(transport.recorded_requests().len(), 3, "one refresh");
    assert_eq!(
        secrets.get("auth.default.gdrive.token").expect("tokens"),
        signed_in
    );
    assert_eq!(
        secrets.writes.load(Ordering::SeqCst),
        1,
        "the sign-in alone"
    );
}

/// The access token in the store is an old one after a refresh. A request
/// that Drive refuses later does not go again with that one.
#[test]
fn a_401_after_a_refresh_does_not_bring_the_stored_access_token_back() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(InMemorySecretStore::new());
    let provider = provider_signed_in_until(transport.clone(), secrets, u64::MAX / 2);
    for (token, bearer) in [
        ("ya29.second", "Bearer ya29.second"),
        ("ya29.third", "Bearer ya29.third"),
    ] {
        transport.push_response(401, "");
        transport.push_response(
            200,
            format!(r#"{{"access_token":"{token}","expires_in":3600}}"#),
        );
        transport.push_response(200, ROOT_LISTING);
        provider.ensure_cloud_root("/Vapor").expect("signed in");
        assert_eq!(bearer_of_the_last_request(&transport), bearer);
    }
    assert_eq!(transport.recorded_requests().len(), 6);
    // Another request that Drive refused with the second token takes the
    // third one, with no request of its own.
    assert_eq!(
        provider
            .tokens
            .refresh_after_rejection("ya29.second")
            .expect("the token of the refresh before"),
        "ya29.third"
    );
    assert_eq!(transport.recorded_requests().len(), 6);
}

/// A new refresh token has to last over a restart, so that one is
/// written, and only over the sign-in that it takes the place of.
#[test]
fn a_new_refresh_token_is_written_over_the_one_that_it_replaces() {
    const REPLACED: &str =
        r#"{"access_token":"ya29.fresh","refresh_token":"1//next","expires_in":3600}"#;
    const OTHER: &str = r#"{"accessToken":"ya29.other","refreshToken":"1//other","expiresAtMs":1}"#;
    const NAME: &str = "auth.default.gdrive.token";
    type Change = fn(&InMemorySecretStore);
    let changes: [(Change, Option<&str>); 3] = [
        (|_| {}, Some("1//next")),
        (|store| store.delete(NAME).expect("sign out"), None),
        (
            |store| store.set(NAME, OTHER).expect("sign in"),
            Some("1//other"),
        ),
    ];
    for (change, refresh_token) in changes {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let secrets = Arc::new(InMemorySecretStore::new());
        let provider = provider_signed_in_until(transport.clone(), secrets.clone(), 0);
        let store = secrets.clone();
        transport.while_request_runs(1, move || change(&store));
        transport.push_response(200, REPLACED);
        transport.push_response(200, ROOT_LISTING);
        provider.ensure_cloud_root("/Vapor").expect("the refresh");
        let stored = secrets.get(NAME).ok().map(|tokens| {
            let tokens: StoredTokens = serde_json::from_str(&tokens).expect("tokens");
            tokens.refresh_token.expect("a refresh token")
        });
        assert_eq!(stored.as_deref(), refresh_token);
    }
}

/// A look into the store that is slow, while the user signs out.
#[test]
fn a_sign_out_during_a_look_into_the_store_counts_for_that_look_too() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(StoreThatIsEmptiedAtALook::default());
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), u64::MAX / 2);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("signed in");
    let before = transport.recorded_requests().len();
    *secrets.signs_out.lock().expect("signs out") = Some(provider.tokens.clone());
    look_at_the_store_now(&provider, Duration::from_secs(2));
    transport.push_response(200, ROOT_LISTING);
    let error = provider
        .ensure_cloud_root("/Vapor")
        .expect_err("signed out");
    assert_eq!(error.kind, ProviderErrorKind::Authentication);
    assert_eq!(transport.recorded_requests().len(), before, "no request");
}

/// The engine says it on the tick thread, and a worker can wait for a
/// store that takes its time.
#[test]
fn the_news_of_a_sign_out_waits_for_no_look_into_the_store() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(InMemorySecretStore::new());
    let provider = provider_signed_in_until(transport, secrets, u64::MAX / 2);
    let _look = provider.tokens.look.lock().expect("look");
    let _cached = provider.tokens.cached.lock().expect("cached");
    provider.sign_in_changed();
}

#[test]
fn a_sign_out_stops_a_provider_that_holds_the_tokens_in_memory() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(InMemorySecretStore::new());
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), u64::MAX / 2);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("signed in");

    // `vapor auth logout` removes the tokens from the store. The
    // provider of a daemon that runs still has them in memory.
    secrets
        .delete("auth.default.gdrive.token")
        .expect("sign out");
    // Inside the time the tokens in memory stand, a call still goes.
    transport.push_response(200, ROOT_LISTING);
    provider
        .ensure_cloud_root("/Vapor")
        .expect("the store is not read at each call");
    // The first look that finds no tokens is not yet a sign-out: the
    // keychain replaces an item by a delete and an add.
    look_at_the_store_now(&provider, Duration::ZERO);
    transport.push_response(200, ROOT_LISTING);
    provider
        .ensure_cloud_root("/Vapor")
        .expect("one look that finds nothing is not a sign-out");
    // The next look finds none again: the profile is signed out, and
    // the call fails with no request.
    let before = transport.recorded_requests().len();
    let error = provider
        .ensure_cloud_root("/Vapor")
        .expect_err("signed out");
    assert_eq!(error.kind, ProviderErrorKind::Authentication);
    assert!(error.message.contains("vapor auth login --profile default"));
    assert_eq!(transport.recorded_requests().len(), before);

    // Another sign-in takes the place of the tokens in memory.
    secrets
        .set(
            "auth.default.gdrive.token",
            &format!(
                r#"{{"accessToken":"ya29.other","refreshToken":"1//other","expiresAtMs":{}}}"#,
                u64::MAX / 2
            ),
        )
        .expect("sign in again");
    transport.push_response(200, ROOT_LISTING);
    provider
        .ensure_cloud_root("/Vapor")
        .expect("signed in again");
    assert!(
        transport
            .recorded_requests()
            .last()
            .expect("a request")
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer ya29.other")
    );
}

#[test]
fn a_store_that_is_empty_for_one_look_does_not_sign_the_profile_out() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(InMemorySecretStore::new());
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), u64::MAX / 2);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("signed in");

    // Another process writes the tokens again: the item is gone for a
    // moment between its delete and its add.
    let stored = secrets.get("auth.default.gdrive.token").expect("tokens");
    secrets.delete("auth.default.gdrive.token").expect("delete");
    look_at_the_store_now(&provider, Duration::ZERO);
    transport.push_response(200, ROOT_LISTING);
    provider
        .ensure_cloud_root("/Vapor")
        .expect("the look in between");
    secrets
        .set("auth.default.gdrive.token", &stored)
        .expect("add");
    transport.push_response(200, ROOT_LISTING);
    provider
        .ensure_cloud_root("/Vapor")
        .expect("the tokens are back: no sign-out");
}

/// A store that fails each read only after `delay`, as a secret
/// program that the daemon ends at its time limit.
struct StoreThatAnswersLate {
    inner: InMemorySecretStore,
    late: std::sync::atomic::AtomicBool,
    delay: Duration,
    late_reads: std::sync::atomic::AtomicU32,
}

impl SecretStore for StoreThatAnswersLate {
    fn get(&self, name: &str) -> Result<String, vapor_platform::SecretStoreError> {
        if !self.late.load(std::sync::atomic::Ordering::SeqCst) {
            return self.inner.get(name);
        }
        self.late_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(self.delay);
        Err(vapor_platform::SecretStoreError::Unavailable(
            "the program did not answer in time".to_string(),
        ))
    }
    fn set(&self, name: &str, value: &str) -> Result<(), vapor_platform::SecretStoreError> {
        self.inner.set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), vapor_platform::SecretStoreError> {
        self.inner.delete(name)
    }
    fn list(&self) -> Result<Vec<String>, vapor_platform::SecretStoreError> {
        self.inner.list()
    }
}

/// The next look at the store counts from its answer. A store that
/// took longer than the time between two looks to fail is asked one
/// time, and the call after it goes with the tokens in memory.
#[test]
fn a_store_that_answers_late_is_not_asked_again_at_once() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let secrets = Arc::new(StoreThatAnswersLate {
        inner: InMemorySecretStore::new(),
        late: std::sync::atomic::AtomicBool::new(false),
        delay: Duration::from_millis(1500),
        late_reads: std::sync::atomic::AtomicU32::new(0),
    });
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), u64::MAX / 2);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("signed in");

    secrets
        .late
        .store(true, std::sync::atomic::Ordering::SeqCst);
    {
        let mut look = provider.tokens.look.lock().expect("look");
        look.check = Duration::from_secs(1);
        look.due = None;
    }
    transport.push_response(200, ROOT_LISTING);
    provider
        .ensure_cloud_root("/Vapor")
        .expect("a store that does not answer is no sign-out");
    transport.push_response(200, ROOT_LISTING);
    provider
        .ensure_cloud_root("/Vapor")
        .expect("the tokens in memory");
    assert_eq!(
        secrets.late_reads.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the store was asked again right after an answer that came late"
    );
}

/// A keychain that is locked after some reads.
struct StoreThatLocks {
    inner: InMemorySecretStore,
    reads_before: std::sync::Mutex<u32>,
    stopped: std::sync::atomic::AtomicBool,
}

impl StoreThatLocks {
    fn new(reads_before: u32) -> Self {
        Self {
            inner: InMemorySecretStore::new(),
            reads_before: std::sync::Mutex::new(reads_before),
            stopped: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl SecretStore for StoreThatLocks {
    fn get(&self, name: &str) -> Result<String, vapor_platform::SecretStoreError> {
        let mut left = self.reads_before.lock().expect("reads");
        if *left == 0 {
            self.stopped
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        *left = left.saturating_sub(1);
        if self.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(vapor_platform::SecretStoreError::Unavailable(
                "the keychain is locked".to_string(),
            ));
        }
        self.inner.get(name)
    }
    fn set(&self, name: &str, value: &str) -> Result<(), vapor_platform::SecretStoreError> {
        self.inner.set(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), vapor_platform::SecretStoreError> {
        self.inner.delete(name)
    }
    fn list(&self) -> Result<Vec<String>, vapor_platform::SecretStoreError> {
        self.inner.list()
    }
}

#[test]
fn a_store_that_does_not_answer_does_not_sign_the_profile_out() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    // The keychain locks after the first read.
    let secrets = Arc::new(StoreThatLocks::new(1));
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), u64::MAX / 2);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("signed in");

    for _ in 0..3 {
        look_at_the_store_now(&provider, Duration::ZERO);
        transport.push_response(200, ROOT_LISTING);
        provider
            .ensure_cloud_root("/Vapor")
            .expect("the tokens in memory are still the sign-in");
    }
}

#[test]
fn a_store_that_cannot_be_asked_at_the_start_is_tried_again_and_asks_for_no_sign_in() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    // The keychain is locked when the daemon starts, before the user
    // unlocks it.
    let secrets = Arc::new(StoreThatLocks::new(u32::MAX));
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), u64::MAX / 2);
    secrets
        .stopped
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let error = provider
        .ensure_cloud_root("/Vapor")
        .expect_err("no tokens can be read");
    assert_eq!(
        error.kind,
        ProviderErrorKind::StoreUnavailable,
        "a store that cannot be asked is no reason to sign in again: {error}"
    );
    assert!(error.message.contains("the keychain is locked"), "{error}");
    assert!(
        transport.recorded_requests().is_empty(),
        "no request without a token"
    );

    // The keychain opens: the next call reads the sign-in.
    secrets
        .stopped
        .store(false, std::sync::atomic::Ordering::SeqCst);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("signed in");
}

#[test]
fn a_401_while_the_store_cannot_be_asked_refreshes_with_the_tokens_in_memory() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    // The keychain locks after the first read.
    let secrets = Arc::new(StoreThatLocks::new(1));
    let provider = provider_signed_in_until(transport.clone(), secrets.clone(), u64::MAX / 2);
    transport.push_response(401, "");
    transport.push_response(200, r#"{"access_token":"ya29.fresh","expires_in":3600}"#);
    transport.push_response(200, ROOT_LISTING);
    provider
        .ensure_cloud_root("/Vapor")
        .expect("the refresh token in memory is still the sign-in");
    let requests = transport.recorded_requests();
    assert!(
        requests
            .last()
            .expect("a request")
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer ya29.fresh"),
        "the call goes again with the new token"
    );
}

#[test]
fn upload_precondition_absent_fails_when_the_target_exists() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        r#"{"files":[{"id":"exists","name":"taken.txt","mimeType":"text/plain","md5Checksum":"h"}]}"#,
    );
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("s.txt");
    std::fs::write(&source, b"x").expect("seed");
    let error = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("taken.txt").expect("path"),
            op_id: "op".to_string(),
            precondition: RemotePrecondition::Absent,
        })
        .err()
        .expect("must fail");
    assert_eq!(error.kind, ProviderErrorKind::PreconditionFailed);
}

/// The guard of an upload names the object that the engine looked at. Another device can
/// have put an equal file of its own at the name since then. That one is another object,
/// so the upload does not begin.
#[test]
fn an_upload_for_one_object_goes_into_no_equal_one() {
    let holds = |id: &str, md5: &str| {
        format!(
            r#"{{"files":[{{"id":"{id}","name":"a.txt","mimeType":"text/plain","md5Checksum":"{md5}"}}]}}"#
        )
    };
    for (there, begins) in [
        (holds("seen", "h"), true),
        (holds("equal", "h"), false),
        (holds("seen", "other"), false),
        (r#"{"files":[]}"#.to_string(), false),
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        transport.push_response(200, there.clone());
        transport.push_response(200, r#"{"files":[]}"#);
        let scratch = tempfile::TempDir::new().expect("scratch");
        let source = scratch.path().join("s.txt");
        std::fs::write(&source, b"x").expect("seed");
        let begun = provider.begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("a.txt").expect("path"),
            op_id: "op".to_string(),
            precondition: RemotePrecondition::SameObject {
                id: "seen".to_string(),
                content_hash: "h".to_string(),
            },
        });
        let refused = begun.err().map(|error| error.kind);
        let wanted = (!begins).then_some(ProviderErrorKind::PreconditionFailed);
        assert_eq!(refused, wanted, "{there}");
    }
}

#[test]
fn rfc3339_parser_round_trips_drive_timestamps() {
    let parsed = parse_rfc3339_millis("2026-07-06T12:30:00.500Z").expect("parse");
    let since_epoch = parsed
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("post-epoch");
    // 2026-07-06 12:30:00.5 UTC (verified against Python's datetime).
    assert_eq!(since_epoch.as_millis(), 1_783_341_000_500);
    assert!(parse_rfc3339_millis("not a timestamp").is_none());
    assert!(parse_rfc3339_millis("2026-07-06T12:30:00Z").is_some());
}

#[test]
fn classifies_daily_and_storage_quota_403s_distinctly() {
    let daily = HttpResponse {
        status: 403,
        headers: Vec::new(),
        body: br#"{"error":{"errors":[{"reason":"dailyLimitExceeded"}]}}"#.to_vec(),
    };
    assert!(matches!(
        classify_api_failure(&daily).kind,
        ProviderErrorKind::RateLimited { .. }
    ));

    let storage = HttpResponse {
        status: 403,
        headers: Vec::new(),
        body: br#"{"error":{"errors":[{"reason":"storageQuotaExceeded"}]}}"#.to_vec(),
    };
    // A full Drive is not a rate limit and not a fault of the file: the
    // upload waits and is tried again when there is room.
    assert!(matches!(
        classify_api_failure(&storage).kind,
        ProviderErrorKind::StorageFull
    ));
}

#[test]
fn a_refusal_names_its_reason_and_no_part_of_the_body() {
    let refused = |status: u16, body: &[u8]| {
        classify_api_failure(&HttpResponse {
            status,
            headers: Vec::new(),
            body: body.to_vec(),
        })
    };
    let denied = refused(
        403,
        br#"{"error":{"code":403,"message":"The user does not have sufficient permissions for file the-folder-id.","errors":[{"reason":"insufficientFilePermissions","message":"diary.txt"}]}}"#,
    );
    assert_eq!(denied.kind, ProviderErrorKind::Permanent);
    assert_eq!(
        denied.message,
        "Drive denied the operation (403): insufficientFilePermissions"
    );
    let odd = refused(
        400,
        br#"{"error":{"message":"Invalid value for the-folder-id","errors":[{"reason":"the-folder-id"}]}}"#,
    );
    assert_eq!(odd.message, "unexpected Drive response (400)");
    let words = format!(
        r#"{{"error":{{"errors":[{{"reason":"{}"}}]}}}}"#,
        "a".repeat(65)
    );
    let long = refused(400, words.as_bytes());
    assert_eq!(long.message, "unexpected Drive response (400)");
    let page = refused(403, b"<html>diary.txt the-folder-id</html>");
    assert_eq!(page.message, "Drive denied the operation (403)");
}

#[test]
fn an_answer_that_cannot_be_read_names_no_part_of_it() {
    // A string where Drive sends a bool: the error of serde_json quotes it.
    let error = serde_json::from_slice::<GdFile>(
        br#"{"id":"the-file-id","name":"diary.txt","mimeType":"text/plain","trashed":"diary.txt"}"#,
    )
    .expect_err("a string for a bool");
    assert!(error.to_string().contains("diary.txt"), "{error}");
    let failure = unparsable("Drive API response", &error);
    assert_eq!(failure.kind, ProviderErrorKind::Transient);
    assert!(
        failure
            .message
            .starts_with("unparsable Drive API response (data error at line 1 column "),
        "{}",
        failure.message
    );
    for part in ["diary", "the-file-id", "text/plain"] {
        assert!(!failure.message.contains(part), "{}", failure.message);
    }
}

#[test]
fn a_failed_attempt_is_one_that_drive_did_not_answer() {
    let answer = |status: u16, body: &[u8]| {
        Ok(HttpResponse {
            status,
            headers: Vec::new(),
            body: body.to_vec(),
        })
    };
    let rate_limit = br#"{"error":{"errors":[{"reason":"userRateLimitExceeded"}]}}"#;
    let denied = br#"{"error":{"errors":[{"reason":"insufficientFilePermissions"}]}}"#;
    let unreachable = Err(HttpTransportError {
        message: "Network Error: connection refused".to_string(),
        class: "Network Error".to_string(),
        lasting: false,
    });

    assert_eq!(failed_attempt(&unreachable).as_deref(), Some("unreachable"));
    assert_eq!(failed_attempt(&answer(429, b"")).as_deref(), Some("429"));
    assert_eq!(failed_attempt(&answer(503, b"")).as_deref(), Some("503"));
    assert_eq!(
        failed_attempt(&answer(403, rate_limit)).as_deref(),
        Some("403")
    );
    for (status, body) in [
        (200, &b""[..]),
        (308, b""),
        (401, b""),
        (403, denied),
        (404, b""),
        (412, b""),
    ] {
        assert_eq!(failed_attempt(&answer(status, body)), None, "{status}");
    }
}

#[test]
fn resumable_range_header_parses_committed_offset() {
    assert_eq!(parse_resumable_range_end("bytes=0-262143"), Some(262_143));
    assert_eq!(parse_resumable_range_end("bytes=0-0"), Some(0));
    assert_eq!(parse_resumable_range_end("garbage"), None);
}

#[test]
fn multipart_boundary_never_collides_with_payload() {
    // Even a payload containing a plausible boundary line gets a boundary
    // that is not a subslice of it.
    let payload = b"--vapor-deadbeef\r\nContent".to_vec();
    let boundary = multipart_boundary_absent_in(&payload);
    assert!(!contains_subslice(
        &payload,
        format!("--{boundary}").as_bytes()
    ));
}

#[test]
fn a_drive_name_that_cannot_be_a_path_is_reported_with_the_listing() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let listing_of_the_root = r#"{"files":[
        {"id":"f1","name":"notes.txt","mimeType":"text/plain","md5Checksum":"h1","size":"3"},
        {"id":"f2","name":"2024/budget.txt","mimeType":"text/plain","md5Checksum":"h2","size":"3"}
    ]}"#;
    // It is reported at every listing, for as long as it is there.
    for _ in 0..2 {
        transport.push_response(200, listing_of_the_root);
        let listing = provider
            .enumerate_with_unsyncable(&RemotePath::root())
            .expect("listing");
        let names: Vec<&str> = listing.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(names, vec!["notes.txt"]);
        assert_eq!(listing.unsyncable.len(), 1);
        assert_eq!(listing.unsyncable[0].name, "2024/budget.txt");
    }
}

#[test]
fn google_native_types_are_excluded_but_folders_and_files_are_not() {
    assert!(is_google_native_non_folder(
        "application/vnd.google-apps.document"
    ));
    assert!(is_google_native_non_folder(
        "application/vnd.google-apps.shortcut"
    ));
    assert!(!is_google_native_non_folder(FOLDER_MIME));
    assert!(!is_google_native_non_folder("application/pdf"));
    assert!(!is_google_native_non_folder("text/plain"));
}

fn revision(id: &str, md5: &str, modified: &str) -> GdRevision {
    GdRevision {
        id: id.to_string(),
        md5_checksum: Some(md5.to_string()),
        modified_time: Some(modified.to_string()),
        size: Some("10".to_string()),
    }
}

/// A version that a check knows by its content alone: no answer of
/// Drive named it.
fn by_content(md5: &str) -> WrittenVersion<'_> {
    WrittenVersion { md5, id: None }
}

/// What the check keeps for an upload of `ours` over `base` that took
/// one second to commit, when the file holds `head` at the time of the
/// check and another device's upload put its tag on the file.
fn replaced(revisions: &[GdRevision], head: &str) -> Vec<GdRevision> {
    versions_of_the_same_moment(
        revisions,
        by_content("base"),
        by_content("ours"),
        CommitSpan::Took(Duration::from_secs(1)),
        &[],
    )
    .into_kept(Some(head), None, false)
}

#[test]
fn a_version_written_at_the_moment_of_an_upload_was_replaced_unseen() {
    let base = revision("r0", "base", "2026-11-23T10:00:00.000Z");
    let theirs = revision("r1", "theirs", "2026-11-23T10:00:05.100Z");
    let ours = revision("r2", "ours", "2026-11-23T10:00:05.300Z");

    // Nobody came in between: the list says so with no look at the head.
    assert!(
        versions_of_the_same_moment(
            &[base.clone(), ours.clone()],
            by_content("base"),
            by_content("ours"),
            CommitSpan::Took(Duration::from_secs(1)),
            &[]
        )
        .others
        .is_empty()
    );
    // Another device's upload landed between the check and the commit.
    assert_eq!(
        replaced(&[base.clone(), theirs.clone(), ours.clone()], "ours"),
        vec![theirs.clone()]
    );
    // An older version that the base itself replaced is history.
    let older = revision("r-1", "older", "2026-11-22T09:00:00.000Z");
    assert!(replaced(&[older, base.clone(), ours.clone()], "ours").is_empty());
    // With no version of the base in the list, nothing can be said.
    assert!(replaced(&[theirs.clone(), ours.clone()], "ours").is_empty());
    // Two devices came in between, one of them twice with one content.
    let third = revision("r1b", "third", "2026-11-23T10:00:05.200Z");
    let theirs_again = revision("r1c", "theirs", "2026-11-23T10:00:05.250Z");
    assert_eq!(
        replaced(
            &[
                base.clone(),
                theirs,
                third.clone(),
                theirs_again.clone(),
                ours.clone()
            ],
            "ours"
        ),
        vec![third, theirs_again]
    );
    // An edit that another device made later, on top of this upload, is
    // the next change of the feed.
    let later = revision("r3", "later", "2026-11-23T10:02:00.000Z");
    assert!(replaced(&[base, ours, later], "later").is_empty());
}

#[test]
fn the_head_of_the_file_says_which_of_two_writes_was_replaced() {
    // Drive gives a version its time before it commits the write. Of
    // two writes of one moment, the one that holds the name can carry
    // the older time and be listed first.
    let base = revision("r0", "base", "2026-11-23T10:00:00.000Z");
    let ours_first = revision("r1", "ours", "2026-11-23T10:00:05.100Z");
    let theirs_last = revision("r2", "theirs", "2026-11-23T10:00:05.150Z");
    let listed = [base.clone(), ours_first, theirs_last.clone()];
    // This upload holds the name: the other write is the one to keep.
    assert_eq!(replaced(&listed, "ours"), vec![theirs_last]);
    // The other write holds the name: nothing of it is lost.
    assert!(replaced(&listed, "theirs").is_empty());

    let theirs_first = revision("r1", "theirs", "2026-11-23T10:00:05.100Z");
    let ours_last = revision("r2", "ours", "2026-11-23T10:00:05.150Z");
    let listed = [base.clone(), theirs_first.clone(), ours_last.clone()];
    // Listed last, and the name holds the other write all the same:
    // that write is not lost, and a copy of it would be a second copy
    // of the file. The device that wrote the head keeps this upload.
    assert!(replaced(&listed, "theirs").is_empty());
    assert_eq!(replaced(&listed, "ours"), vec![theirs_first.clone()]);

    // The check came late, and a later edit holds the name by then.
    // The list does not say which of the two writes that edit
    // replaced, so both are kept, on whichever side Drive lists them:
    // the one that lost the name at that moment is on no device.
    let later = revision("r3", "later", "2026-11-23T10:04:00.000Z");
    assert_eq!(
        replaced(
            &[
                base.clone(),
                theirs_first.clone(),
                ours_last.clone(),
                later.clone()
            ],
            "later"
        ),
        vec![theirs_first, ours_last]
    );
    let ours_first = revision("r1", "ours", "2026-11-23T10:00:05.100Z");
    let theirs_last = revision("r2", "theirs", "2026-11-23T10:00:05.150Z");
    assert_eq!(
        replaced(
            &[base, ours_first.clone(), theirs_last.clone(), later],
            "later"
        ),
        vec![theirs_last, ours_first]
    );
}

#[test]
fn an_upload_that_a_program_other_than_vapor_replaced_keeps_its_own_version() {
    // The other write of that moment holds the name. A device that
    // runs Vapor would keep this upload's version from its own check.
    // The file still has the tag of this upload, so the writer was
    // another program, and nobody else keeps the version.
    let base = revision("r0", "base", "2026-11-23T10:00:00.000Z");
    let ours = revision("r1", "ours", "2026-11-23T10:00:05.100Z");
    let theirs = revision("r2", "theirs", "2026-11-23T10:00:05.400Z");
    let listed = [base.clone(), ours.clone(), theirs.clone()];
    let keep = |head: &str, own_tag: bool| {
        versions_of_the_same_moment(
            &listed,
            by_content("base"),
            by_content("ours"),
            CommitSpan::Took(Duration::from_secs(1)),
            &[],
        )
        .into_kept(Some(head), None, own_tag)
    };
    assert_eq!(keep("theirs", true), vec![ours.clone()]);
    // The tag of another device: its check keeps this version.
    assert!(keep("theirs", false).is_empty());
    // This upload holds the name: its own version needs no copy.
    assert_eq!(keep("ours", true), vec![theirs.clone()]);

    // An edit that such a program made a minute later, on top of this
    // upload, replaced nothing unseen, whatever the tag says.
    let later = revision("r3", "later", "2026-11-23T10:01:05.100Z");
    assert!(
        versions_of_the_same_moment(
            &[base, ours, later],
            by_content("base"),
            by_content("ours"),
            CommitSpan::Took(Duration::from_secs(1)),
            &[]
        )
        .into_kept(Some("later"), None, true)
        .is_empty()
    );
}

#[test]
fn the_next_saves_of_this_device_are_not_writes_of_another_one() {
    // An editor saves a file each two seconds, and the check of the
    // first save runs after the third landed. The saves in between are
    // this device's own, and each replaced the one before it knowingly.
    let base = revision("r0", "base", "2026-11-23T10:00:00.000Z");
    let first = revision("r1", "ours", "2026-11-23T10:00:05.000Z");
    let second = revision("r2", "second save", "2026-11-23T10:00:05.900Z");
    let third = revision("r3", "third save", "2026-11-23T10:00:07.800Z");
    let listed = [base, first.clone(), second.clone(), third];
    let own_writes = [by_content("second save"), by_content("third save")];
    assert!(
        versions_of_the_same_moment(
            &listed,
            by_content("base"),
            by_content("ours"),
            CommitSpan::Took(Duration::from_secs(1)),
            &own_writes
        )
        .into_kept(Some("third save"), None, false)
        .is_empty(),
        "a save of this device is not kept as a replaced version"
    );
    // The same list from a provider that did not write those versions:
    // the one inside the moment of the upload is another device's. A
    // later write holds the name, so the upload's own version is kept
    // next to it.
    assert_eq!(
        versions_of_the_same_moment(
            &listed,
            by_content("base"),
            by_content("ours"),
            CommitSpan::Took(Duration::from_secs(1)),
            &[]
        )
        .into_kept(Some("third save"), None, false),
        vec![second, first]
    );
}

#[test]
fn a_version_of_another_moment_is_history_wherever_drive_lists_it() {
    // The version the upload replaced carries a time its writer set
    // (Drive for desktop puts the time the file has on its disk), so
    // every version Drive stored before it is listed after it.
    let base = revision("r9", "base", "2019-03-01T08:00:00.000Z");
    let last_week = revision("r1", "last week", "2026-11-16T09:00:00.000Z");
    let yesterday = revision("r2", "yesterday", "2026-11-22T18:30:00.000Z");
    let ours = revision("r10", "ours", "2026-11-23T10:00:05.300Z");
    let listed = [base.clone(), last_week, yesterday, ours.clone()];
    assert!(
        replaced(&listed, "ours").is_empty(),
        "the history of a file is not a set of replaced versions"
    );

    // A write that landed while this upload committed is still found
    // among them.
    let theirs = revision("r3", "theirs", "2026-11-23T10:00:04.900Z");
    let mut with_a_race = listed.to_vec();
    with_a_race.insert(3, theirs.clone());
    assert_eq!(replaced(&with_a_race, "ours"), vec![theirs]);

    // A commit that took long leaves that much room for another write.
    let minutes_before = revision("r4", "slow", "2026-11-23T09:57:00.000Z");
    let slow = [base.clone(), minutes_before.clone(), ours.clone()];
    assert!(replaced(&slow, "ours").is_empty());
    assert_eq!(
        versions_of_the_same_moment(
            &slow,
            by_content("base"),
            by_content("ours"),
            CommitSpan::Took(Duration::from_secs(300)),
            &[]
        )
        .into_kept(Some("ours"), None, false),
        vec![minutes_before]
    );

    // A version with a time after the commit of this upload was not
    // replaced by it: a save that came three seconds later, or a
    // version its writer dated in the future.
    let soon_after = revision("r5", "next", "2026-11-23T10:00:08.300Z");
    let future = revision("r6", "future", "2031-01-01T00:00:00.000Z");
    assert!(replaced(&[base, ours, soon_after, future], "ours").is_empty());
}

/// A guarded overwrite of `doc.txt` (file `doc-id` in the root) that
/// lands, with the base `base-md5`.
fn landed_overwrite(provider: &GoogleDriveProvider, transport: &ScriptedHttpTransport) -> String {
    transport.push_response(
        200,
        r#"{"files":[{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["root-folder"]}]}"#,
    );
    // The re-verification before the commit still sees the base.
    transport.push_response(
        200,
        r#"{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["root-folder"]}"#,
    );
    let ours = md5_hex_of_bytes(b"our edit");
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));

    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("doc.txt");
    std::fs::write(&source, b"our edit").expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("doc.txt").expect("path"),
            op_id: "dev-op-doc".to_string(),
            precondition: RemotePrecondition::HashEquals("base-md5".to_string()),
        })
        .expect("session");
    assert!(matches!(
        session.step(u64::MAX).expect("the upload lands"),
        TransferStep::Completed(_)
    ));
    ours
}

#[test]
fn a_version_that_an_upload_replaced_unseen_is_kept_as_a_copy() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);
    let uploads_before = transport.recorded_requests().len();

    // The versions of the file: another device wrote between the
    // re-verification and the commit.
    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
            ]}}"#
        ),
    );
    // The file holds this upload: the other version is the replaced one.
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(
        transport.recorded_requests().len() - uploads_before,
        3,
        "the poll reads the versions, the head, and the feed, and moves no bytes"
    );

    // The engine runs the copy as one of its transfers.
    transport.push_response(200, r#"{"files":[]}"#); // no copy of that name yet
    transport.push_response(200, "their edit"); // the content of r1
    transport.push_response(200, r#"{"id":"copy-id"}"#); // the copy is created
    let outcome = run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(
        (outcome.bytes_total, outcome.content_hash.as_str()),
        (10, theirs.as_str())
    );
    assert!(provider.clone().take_owed_transfer().is_none());

    let requests = transport.recorded_requests();
    let work = &requests[uploads_before..];
    assert_eq!(
        work.len(),
        6,
        "{:?}",
        work.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    assert!(work[0].url.contains("/files/doc-id/revisions?"));
    assert!(work[1].url.contains("/files/doc-id?fields="));
    assert!(work[2].url.contains("/changes?"));
    assert!(work[4].url.contains("/files/doc-id/revisions/r1?alt=media"));
    assert_eq!(work[5].method, "POST");
    let created = String::from_utf8_lossy(&work[5].body);
    // 2026-11-23T10:00:05.100Z in epoch milliseconds.
    assert!(
        created.contains(r#""name":"doc~conflict-replaced-1795428005100.txt""#),
        "{created}"
    );
    assert!(
        created.contains(r#""parents":["root-folder"]"#),
        "{created}"
    );
    assert!(created.contains("their edit"));

    // The work is done: the next poll reads the feed and nothing else.
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    provider.poll_changes(Some("t2"), 100).expect("second poll");
    assert_eq!(transport.recorded_requests().len(), requests.len() + 1);
}

#[test]
fn an_upload_that_replaced_only_its_base_makes_no_copy() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let ours = landed_overwrite(&provider, &transport);
    let uploads_before = transport.recorded_requests().len();

    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");

    let requests = transport.recorded_requests();
    assert_eq!(
        requests.len() - uploads_before,
        2,
        "one check, one read of the feed"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.url.contains("alt=media"))
    );
}

#[test]
fn an_upload_that_holds_the_name_keeps_a_version_that_drive_lists_after_it() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);
    let uploads_before = transport.recorded_requests().len();

    // Both writes landed, and this one committed second: it holds the
    // name. Drive gave the other version the later time all the same,
    // so nothing is listed between the base and this upload.
    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"8"}},
                {{"id":"r2","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.122Z","size":"10"}}
            ]}}"#
        ),
    );
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");

    let requests = transport.recorded_requests();
    let work = &requests[uploads_before..];
    assert!(
        work.iter()
            .any(|request| request.url.contains("/files/doc-id/revisions/r2?alt=media")),
        "the other version is read: {:?}",
        work.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    let created = work
        .iter()
        .find(|request| request.method == "POST")
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .expect("the other version is kept as a copy");
    // 2026-11-23T10:00:05.122Z in epoch milliseconds.
    assert!(
        created.contains(r#""name":"doc~conflict-replaced-1795428005122.txt""#),
        "{created}"
    );
    assert!(created.contains("their edit"));
}

/// One more guarded overwrite of `doc.txt` by the same provider:
/// `content` over the version with the checksum `base`. `commit` is
/// the answer of the request that writes.
fn overwrite_again(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    base: &str,
    content: &[u8],
    op_id: &str,
    commit: (u16, String),
) -> Result<TransferStep, ProviderError> {
    let current = format!(
        r#"{{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"{base}","size":"4","parents":["root-folder"]}}"#
    );
    transport.push_response(200, current.clone()); // the file the path names
    transport.push_response(200, current); // the re-verification
    transport.push_response(commit.0, commit.1);
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("doc.txt");
    std::fs::write(&source, content).expect("seed");
    provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("doc.txt").expect("path"),
            op_id: op_id.to_string(),
            precondition: RemotePrecondition::HashEquals(base.to_string()),
        })
        .expect("session")
        .step(u64::MAX)
}

/// Drive writes by the id of the object, so an upload also lands in one that somebody else
/// just moved. The answer says where the object is.
#[test]
fn an_upload_says_when_its_object_got_another_name_or_folder() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let md5 = md5_hex_of_bytes(b"payload");
    for (place, left) in [
        (r#""name":"doc.txt","parents":["root-folder"]"#, false),
        (r#""name":"doc.txt.old","parents":["root-folder"]"#, true),
        (r#""name":"doc.txt","parents":["id-old"]"#, true),
        (r#""name":"doc.txt.old""#, false),
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let file = r#"{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["root-folder"]}"#;
        transport.push_response(200, format!(r#"{{"files":[{file}]}}"#));
        transport.push_response(200, file);
        transport.push_response(
            200,
            format!(r#"{{"id":"doc-id","md5Checksum":"{md5}",{place}}}"#),
        );
        // Only a file in another folder needs a look at that folder.
        transport.push_response(
            200,
            r#"{"id":"id-old","name":"old","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}"#,
        );
        let base = RemotePrecondition::HashEquals("base-md5".to_string());
        let step = provider
            .begin_upload(an_upload_into(&scratch, "doc.txt", None, base))
            .expect("session")
            .step(u64::MAX);
        let Ok(TransferStep::Completed(outcome)) = step else {
            panic!("{place}: {step:?}");
        };
        assert_eq!(outcome.left_its_name, left, "{place}");
    }
}

#[test]
fn the_next_saves_of_this_device_make_no_copies() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    // An editor saves three times inside one poll of the feed.
    let first = landed_overwrite(&provider, &transport);
    let second = md5_hex_of_bytes(b"second save");
    let third = md5_hex_of_bytes(b"third save");
    for (base, content, md5) in [
        (&first, &b"second save"[..], &second),
        (&second, &b"third save"[..], &third),
    ] {
        let step = overwrite_again(
            &provider,
            &transport,
            base,
            content,
            "dev-op-next",
            (200, format!(r#"{{"id":"doc-id","md5Checksum":"{md5}"}}"#)),
        );
        assert!(matches!(step, Ok(TransferStep::Completed(_))));
    }
    let uploads_before = transport.recorded_requests().len();

    // Each of the three checks reads the same list. The versions after
    // an upload are this device's own.
    let versions = format!(
        r#"{{"revisions":[
            {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
            {{"id":"r1","md5Checksum":"{first}","modifiedTime":"2026-11-23T10:00:05.000Z","size":"8"}},
            {{"id":"r2","md5Checksum":"{second}","modifiedTime":"2026-11-23T10:00:05.900Z","size":"11"}},
            {{"id":"r3","md5Checksum":"{third}","modifiedTime":"2026-11-23T10:00:06.700Z","size":"10"}}
        ]}}"#
    );
    for _ in 0..3 {
        transport.push_response(200, versions.clone());
    }
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");

    let requests = transport.recorded_requests();
    let work = &requests[uploads_before..];
    assert_eq!(
        work.len(),
        4,
        "three lists and the feed: {:?}",
        work.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    assert!(
        !work
            .iter()
            .any(|request| request.method == "POST" || request.url.contains("alt=media")),
        "a save of this device is not kept as a replaced version"
    );
}

#[test]
fn an_upload_that_another_program_replaced_keeps_its_own_version() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);
    let uploads_before = transport.recorded_requests().len();

    // A program that is not Vapor wrote at the same moment and its
    // write committed second. It does not look at what it replaces,
    // and it leaves the tag of this upload on the file.
    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"8"}},
                {{"id":"r2","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.400Z","size":"10"}}
            ]}}"#
        ),
    );
    transport.push_response(
        200,
        format!(
            r#"{{"id":"doc-id","md5Checksum":"{theirs}","appProperties":{{"vaporOpId":"dev-op-doc"}}}}"#
        ),
    );
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "our edit"); // the content of r1
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copies(&provider);

    let requests = transport.recorded_requests();
    let work = &requests[uploads_before..];
    assert!(
        work.iter()
            .any(|request| request.url.contains("/files/doc-id/revisions/r1?alt=media")),
        "the version of this upload is read: {:?}",
        work.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    let created = work
        .iter()
        .find(|request| request.method == "POST")
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .expect("the version of this upload is kept as a copy");
    // 2026-11-23T10:00:05.100Z in epoch milliseconds.
    assert!(
        created.contains(r#""name":"doc~conflict-replaced-1795428005100.txt""#),
        "{created}"
    );
    assert!(created.contains("our edit"));
}

#[test]
fn a_device_that_runs_vapor_and_holds_the_name_is_left_to_keep_the_other_version() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let ours = landed_overwrite(&provider, &transport);
    let uploads_before = transport.recorded_requests().len();

    // The same versions, and the file carries the tag of another
    // upload: a device that runs Vapor wrote the head, and its check
    // keeps the version of this one.
    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"8"}},
                {{"id":"r2","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.400Z","size":"10"}}
            ]}}"#
        ),
    );
    transport.push_response(
        200,
        format!(
            r#"{{"id":"doc-id","md5Checksum":"{theirs}","appProperties":{{"vaporOpId":"other-device-op"}}}}"#
        ),
    );
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    let requests = transport.recorded_requests();
    assert_eq!(
        requests.len() - uploads_before,
        3,
        "the versions, the head, the feed"
    );
}

#[test]
fn a_commit_whose_answer_is_lost_still_gets_its_check() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    // The write lands, and its answer does not come.
    let ours = md5_hex_of_bytes(b"our edit");
    transport.push_response(
        200,
        r#"{"files":[{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["root-folder"]}]}"#,
    );
    transport.push_response(
        200,
        r#"{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["root-folder"]}"#,
    );
    transport.push_response(503, "");
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("doc.txt");
    std::fs::write(&source, b"our edit").expect("seed");
    let error = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("doc.txt").expect("path"),
            op_id: "dev-op-doc".to_string(),
            precondition: RemotePrecondition::HashEquals("base-md5".to_string()),
        })
        .expect("session")
        .step(u64::MAX)
        .expect_err("no answer");
    assert_eq!(error.kind, ProviderErrorKind::Transient);

    // The retry of the engine finds its own bytes in the cloud and
    // sends nothing, so this check is the only one. Another device
    // wrote between the look and the write.
    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert!(
        transport.recorded_requests().iter().any(|request| {
            request.method == "POST"
                && String::from_utf8_lossy(&request.body).contains("their edit")
        }),
        "the version that the lost commit replaced is kept"
    );

    // A commit that did not land leaves a check that finds no version
    // of it: one request. The list was read right after the write, so
    // the check stays and asks again
    // (`a_check_with_no_version_of_its_upload_in_the_list_asks_again`).
    let unsent = overwrite_again(
        &provider,
        &transport,
        &ours,
        b"never stored",
        "dev-op-later",
        (503, String::new()),
    );
    assert!(unsent.is_err());
    let before = transport.recorded_requests().len();
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    provider.poll_changes(Some("t2"), 100).expect("poll");
    assert_eq!(transport.recorded_requests().len() - before, 2);
}

#[test]
fn a_head_that_cannot_be_read_is_asked_again_and_a_file_that_is_gone_ends_the_check() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let ours = landed_overwrite(&provider, &transport);
    let theirs = md5_hex_of_bytes(b"their edit");
    let versions = format!(
        r#"{{"revisions":[
            {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
            {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"10"}},
            {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
        ]}}"#
    );

    // The cloud does not answer the question about the head: the check
    // stays, and the feed is read all the same.
    transport.push_response(200, versions.clone());
    transport.push_response(503, "");
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");

    // At the next poll the file is gone: nothing is left to keep, and
    // the check ends.
    transport.push_response(200, versions);
    transport.push_response(404, "");
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    provider.poll_changes(Some("t2"), 100).expect("poll");
    let before = transport.recorded_requests().len();
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t4"}"#);
    provider.poll_changes(Some("t3"), 100).expect("poll");
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );
    assert!(
        !transport
            .recorded_requests()
            .iter()
            .any(|request| request.method == "POST" && request.url.contains("uploadType=multipart")),
        "no copy was made"
    );
}

#[test]
fn an_upload_that_another_write_replaced_makes_no_copy_of_the_file() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let ours = landed_overwrite(&provider, &transport);
    let uploads_before = transport.recorded_requests().len();

    // Both writes landed. Drive lists this upload last, and the name
    // holds the other write: its commit came second.
    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.150Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(
        200,
        format!(r#"{{"id":"doc-id","md5Checksum":"{theirs}"}}"#),
    );
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");

    let requests = transport.recorded_requests();
    assert_eq!(
        requests.len() - uploads_before,
        3,
        "the versions, the head, the feed"
    );
    assert!(
        !requests[uploads_before..]
            .iter()
            .any(|request| request.method == "POST" || request.url.contains("alt=media")),
        "the head of the file is not a replaced version"
    );
}

#[test]
fn a_check_that_fails_is_tried_again_and_a_copy_that_is_there_is_not_made_twice() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);

    // The first poll cannot read the versions.
    transport.push_response(503, "");
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider
        .poll_changes(Some("t1"), 100)
        .expect("the feed is read all the same");

    // The second can, and another device kept the version already.
    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    transport.push_response(
        200,
        format!(
            r#"{{"files":[{{"id":"copy-id","name":"doc~conflict-replaced-1795428005100.txt","mimeType":"text/plain","md5Checksum":"{theirs}"}}]}}"#
        ),
    );
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t2"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");

    let requests = transport.recorded_requests();
    assert_eq!(
        requests.len() - before,
        4,
        "the versions, the head, the feed, the name"
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.url.contains("alt=media"))
    );
    assert!(
        !requests[before..]
            .iter()
            .any(|request| request.method == "POST")
    );
}

#[test]
fn a_check_waits_through_an_outage_of_any_length() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);

    // The cloud cannot be reached for far more polls than the check
    // has tries: an outage spends none of them.
    for _ in 0..(REPLACED_WORK_ATTEMPTS * 3) {
        transport.push_response(503, "");
        transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
        provider
            .poll_changes(Some("t1"), 100)
            .expect("the feed is read");
    }

    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t2"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");

    assert!(
        transport.recorded_requests().iter().any(|request| {
            request.method == "POST"
                && request.url.contains("uploadType=multipart")
                && String::from_utf8_lossy(&request.body).contains("their edit")
        }),
        "the replaced version is kept when the cloud is back"
    );
}

#[test]
fn a_large_replaced_version_is_copied_one_chunk_for_each_step() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);
    let size = CHUNK_START + 1000;

    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"big-md5","modifiedTime":"2026-11-23T10:00:05.100Z","size":"{size}"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("first poll");

    // The copy is a transfer of the engine: the poll moves none of its
    // bytes, and each step of the session sends one chunk.
    let mut copy = provider
        .clone()
        .take_owed_transfer()
        .expect("a copy is owed");
    assert_eq!(copy.remaining_bytes(), Some(size));
    assert_eq!(copy.step_bytes(), CHUNK_START);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response_with_headers(
        200,
        "",
        vec![(
            "Location".to_string(),
            "https://upload.example/copy-session".to_string(),
        )],
    );
    assert_eq!(
        copy.step(u64::MAX).expect("the session opens"),
        TransferStep::Progressed {
            bytes_transferred: 0
        }
    );
    transport.push_response(206, vec![1_u8; CHUNK_START as usize]); // the first range
    transport.push_response(308, ""); // accepted, not the end
    assert_eq!(
        copy.step(u64::MAX).expect("the first chunk"),
        TransferStep::Progressed {
            bytes_transferred: CHUNK_START
        }
    );
    assert_eq!(copy.remaining_bytes(), Some(1000));

    // A poll in the meantime reads the feed alone, and one copy is out
    // at a time.
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t2"), 100).expect("second poll");
    assert_eq!(transport.recorded_requests().len(), before + 1);
    assert!(provider.clone().take_owed_transfer().is_none());

    // A copy that the engine lets go at a checkpoint (a gate closed,
    // the profile stopped) is owed again, from where it was.
    drop(copy);
    let mut copy = provider
        .clone()
        .take_owed_transfer()
        .expect("the copy is owed again");
    assert_eq!(copy.remaining_bytes(), Some(1000));

    transport.push_response(206, vec![1_u8; 1000]); // the rest
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    assert!(matches!(
        copy.step(u64::MAX),
        Ok(TransferStep::Completed(_))
    ));

    let requests = transport.recorded_requests();
    let ranges: Vec<&str> = requests
        .iter()
        .flat_map(|request| request.headers.iter())
        .filter(|(name, _)| name == "Content-Range")
        .map(|(_, value)| value.as_str())
        .collect();
    assert_eq!(
        ranges,
        vec![
            format!("bytes 0-{}/{size}", CHUNK_START - 1).as_str(),
            format!("bytes {CHUNK_START}-{}/{size}", size - 1).as_str(),
        ]
    );
    // Nothing is left to do.
    drop(copy);
    assert!(provider.clone().take_owed_transfer().is_none());
}

#[test]
fn a_step_of_a_copy_moves_no_more_than_its_grant() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);
    let size = CHUNK_START + 1000;

    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"big-md5","modifiedTime":"2026-11-23T10:00:05.100Z","size":"{size}"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("first poll");

    let mut copy = provider
        .clone()
        .take_owed_transfer()
        .expect("a copy is owed");
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response_with_headers(
        200,
        "",
        vec![(
            "Location".to_string(),
            "https://upload.example/copy-session".to_string(),
        )],
    );
    copy.step(u64::MAX).expect("the session opens");

    // A grant of one and a half units moves one unit.
    transport.push_response(206, vec![1_u8; CHUNK_GRANULARITY as usize]);
    transport.push_response(308, "");
    assert_eq!(
        copy.step(CHUNK_GRANULARITY * 3 / 2).expect("one unit"),
        TransferStep::Progressed {
            bytes_transferred: CHUNK_GRANULARITY
        }
    );
    // A grant under one unit still moves one: Drive takes no smaller
    // chunk but the last.
    transport.push_response(206, vec![1_u8; CHUNK_GRANULARITY as usize]);
    transport.push_response(308, "");
    assert_eq!(
        copy.step(1).expect("the least chunk"),
        TransferStep::Progressed {
            bytes_transferred: CHUNK_GRANULARITY
        }
    );

    let requests = transport.recorded_requests();
    let ranges: Vec<&str> = requests
        .iter()
        .flat_map(|request| request.headers.iter())
        .filter(|(name, _)| name == "Range")
        .map(|(_, value)| value.as_str())
        .collect();
    assert_eq!(
        ranges,
        vec![
            format!("bytes=0-{}", CHUNK_GRANULARITY - 1).as_str(),
            format!("bytes={CHUNK_GRANULARITY}-{}", 2 * CHUNK_GRANULARITY - 1).as_str(),
        ]
    );
}

/// The records that the daemon holds when it has stored what
/// `provider` reported since the last call: each one that started and
/// did not end. An upload reports one record before its commit and
/// replaces it when the commit has an outcome. The end of a record
/// that did not start in the same call fails the test.
fn started_records(provider: &GoogleDriveProvider) -> Vec<String> {
    let mut stored: Vec<String> = Vec::new();
    for change in provider.take_follow_up_changes() {
        match change {
            FollowUpChange::Started(record) => {
                if !stored.contains(&record) {
                    stored.push(record);
                }
            }
            FollowUpChange::Finished(record) => {
                assert!(stored.contains(&record), "a record ended early: {record}");
                stored.retain(|held| held != &record);
            }
        }
    }
    stored
}

/// A provider as the daemon builds it after a stop: nothing in memory,
/// and the records that the stopped daemon had stored.
fn provider_after_a_stop(
    transport: &Arc<ScriptedHttpTransport>,
    records: &[String],
) -> GoogleDriveProvider {
    let provider = provider_with(transport.clone());
    assert_eq!(
        provider.resume_follow_ups(records.to_vec()),
        Vec::<String>::new(),
        "every record is taken back"
    );
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    provider
}

/// The versions of `doc.txt` when another device wrote `their edit`
/// between the look and the write of `landed_overwrite`.
fn versions_with_their_edit(ours: &str, their_size: u64) -> String {
    let theirs = md5_hex_of_bytes(b"their edit");
    format!(
        r#"{{"revisions":[
            {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
            {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"{their_size}"}},
            {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
        ]}}"#
    )
}

#[test]
fn a_check_that_a_stopped_daemon_left_runs_after_the_start_and_makes_the_copy() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let ours = landed_overwrite(&provider, &transport);
    // The record is there when the step of the upload has returned,
    // so the daemon stores it with the outcome of the transfer.
    let records = started_records(&provider);
    assert_eq!(records.len(), 1, "one check for one overwrite");
    assert!(
        !records[0].contains("ya29") && !records[0].contains("1//rt"),
        "no token in what the daemon stores: {}",
        records[0]
    );
    // The daemon stops before a poll made the check.
    drop(provider);

    let provider = Arc::new(provider_after_a_stop(&transport, &records));
    let before = transport.recorded_requests().len();
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    transport.push_response(200, r#"{"files":[]}"#); // no copy of that name yet
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");

    let requests = transport.recorded_requests();
    let work = &requests[before..];
    assert_eq!(
        work.len(),
        6,
        "{:?}",
        work.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    assert!(work[0].url.contains("/files/doc-id/revisions?"));
    assert!(work[4].url.contains("/files/doc-id/revisions/r1?alt=media"));
    assert_eq!(work[5].method, "POST");
    let created = String::from_utf8_lossy(&work[5].body);
    assert!(
        created.contains(r#""name":"doc~conflict-replaced-1795428005100.txt""#),
        "the copy has the name it has with no stop: {created}"
    );
    assert!(
        created.contains(r#""parents":["root-folder"]"#),
        "{created}"
    );
    assert!(created.contains("their edit"));
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())],
        "the daemon forgets the record when the copy is made"
    );

    // Nothing is left: the next poll reads the feed alone.
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    provider.poll_changes(Some("t2"), 100).expect("second poll");
    assert_eq!(transport.recorded_requests().len(), requests.len() + 1);
    assert!(provider.take_follow_up_changes().is_empty());
}

#[test]
fn a_commit_whose_answer_is_lost_leaves_a_check_that_survives_a_stop() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let ours = md5_hex_of_bytes(b"our edit");
    transport.push_response(
        200,
        r#"{"files":[{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["root-folder"]}]}"#,
    );
    transport.push_response(
        200,
        r#"{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["root-folder"]}"#,
    );
    transport.push_response(503, "");
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("doc.txt");
    std::fs::write(&source, b"our edit").expect("seed");
    let failed = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("doc.txt").expect("path"),
            op_id: "dev-op-doc".to_string(),
            precondition: RemotePrecondition::HashEquals("base-md5".to_string()),
        })
        .expect("session")
        .step(u64::MAX);
    assert_eq!(
        failed.expect_err("no answer").kind,
        ProviderErrorKind::Transient
    );
    // The upload failed, and the write can have landed: the record is
    // there for the daemon all the same.
    let records = started_records(&provider);
    assert_eq!(records.len(), 1);
    drop(provider);

    let provider = Arc::new(provider_after_a_stop(&transport, &records));
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert!(
        transport.recorded_requests().iter().any(|request| {
            request.method == "POST"
                && request.url.contains("uploadType=multipart")
                && String::from_utf8_lossy(&request.body).contains("their edit")
        }),
        "the version that the lost commit replaced is kept after the stop"
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );
}

#[test]
fn a_copy_that_a_stop_cut_is_finished_after_the_start_and_made_one_time() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);
    let records = started_records(&provider);
    let size = CHUNK_START + 1000;
    let theirs = md5_hex_of_bytes(b"their edit");
    // A poll makes the check, and the check owes the copy.
    let check = |transport: &ScriptedHttpTransport| {
        transport.push_response(200, versions_with_their_edit(&ours, size));
        transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
        transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    };
    let open_a_session = |transport: &ScriptedHttpTransport| {
        transport.push_response(200, r#"{"files":[]}"#); // no copy under the name
        transport.push_response_with_headers(
            200,
            "",
            vec![(
                "Location".to_string(),
                "https://upload.example/copy-session".to_string(),
            )],
        );
    };

    // The first daemon reads the versions, opens the session of the
    // copy, and stops before a byte of it is in.
    check(&transport);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    open_a_session(&transport);
    let mut copy = provider
        .clone()
        .take_owed_transfer()
        .expect("a copy is owed");
    assert_eq!(
        copy.step(u64::MAX).expect("the session opens"),
        TransferStep::Progressed {
            bytes_transferred: 0
        }
    );
    assert!(
        provider.take_follow_up_changes().is_empty(),
        "the work of the record has not ended, and the address of the session is not for the daemon to store"
    );
    assert!(!records[0].contains("upload.example"));
    drop(copy);
    drop(provider);

    // The second daemon starts the copy again, sends its first chunk,
    // and stops too.
    let provider = Arc::new(provider_after_a_stop(&transport, &records));
    check(&transport);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    open_a_session(&transport);
    transport.push_response(206, vec![1_u8; CHUNK_START as usize]);
    transport.push_response(308, "");
    let mut copy = provider
        .clone()
        .take_owed_transfer()
        .expect("a copy is owed");
    copy.step(u64::MAX).expect("the session opens");
    assert_eq!(
        copy.step(u64::MAX).expect("the first chunk"),
        TransferStep::Progressed {
            bytes_transferred: CHUNK_START
        }
    );
    assert!(provider.take_follow_up_changes().is_empty());
    drop(copy);
    drop(provider);

    // The third daemon makes the whole copy.
    let provider = Arc::new(provider_after_a_stop(&transport, &records));
    check(&transport);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    open_a_session(&transport);
    transport.push_response(206, vec![1_u8; CHUNK_START as usize]);
    transport.push_response(308, "");
    transport.push_response(206, vec![1_u8; 1000]);
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );
    drop(provider);

    // A daemon that stopped after the copy was in and before it stored
    // the end of the record gets the record once more. The copy is
    // under its name, and no second one is made.
    let provider = Arc::new(provider_after_a_stop(&transport, &records));
    let before = transport.recorded_requests().len();
    transport.push_response(200, versions_with_their_edit(&ours, size));
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t4"}"#);
    transport.push_response(
        200,
        format!(
            r#"{{"files":[{{"id":"copy-id","name":"doc~conflict-replaced-1795428005100.txt","mimeType":"text/plain","md5Checksum":"{theirs}"}}]}}"#
        ),
    );
    provider.poll_changes(Some("t3"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(
        transport.recorded_requests().len() - before,
        4,
        "the versions, the head, the feed, the name"
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );

    // Over the four daemons, one session got its last chunk: one copy.
    let last_chunk = format!("bytes {CHUNK_START}-{}/{size}", size - 1);
    let copies_made = transport
        .recorded_requests()
        .iter()
        .filter(|request| {
            request
                .headers
                .iter()
                .any(|(name, value)| name == "Content-Range" && value == &last_chunk)
        })
        .count();
    assert_eq!(copies_made, 1);
}

#[test]
fn a_check_that_finds_nothing_to_keep_after_a_stop_ends_and_is_forgotten() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let ours = landed_overwrite(&provider, &transport);
    let records = started_records(&provider);
    drop(provider);

    // The file is gone, and its versions with it.
    let provider = provider_after_a_stop(&transport, &records);
    let before = transport.recorded_requests().len();
    transport.push_response(404, "");
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(transport.recorded_requests().len() - before, 2);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );
    drop(provider);

    // The versions hold the base and this upload: nothing was replaced
    // unseen.
    let provider = provider_after_a_stop(&transport, &records);
    let before = transport.recorded_requests().len();
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(transport.recorded_requests().len() - before, 2);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );

    // Each of the two is forgotten: the next poll reads the feed alone.
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t2"), 100).expect("poll");
    assert_eq!(transport.recorded_requests().len() - before, 1);
    assert!(
        !transport
            .recorded_requests()
            .iter()
            .any(|request| request.method == "POST" && request.url.contains("uploadType=")),
        "no copy was made"
    );
}

#[test]
fn a_check_that_can_never_be_made_does_not_stay() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    landed_overwrite(&provider, &transport);
    let record = started_records(&provider).remove(0);
    drop(provider);

    // A record that this build cannot read, and one that is older than
    // Drive keeps a version, are not taken back: the daemon forgets
    // them at the start.
    let FollowUpRecord::ReplacedCheck(check) = serde_json::from_str(&record).expect("a record")
    else {
        panic!("a landed overwrite leaves a check that knows its file by the id: {record}");
    };
    let old = serde_json::to_string(&FollowUpRecord::ReplacedCheck(ReplacedCheck {
        landed_at_ms: check.landed_at_ms - (REPLACED_CHECK_MAX_AGE.as_millis() as u64 + 60_000),
        ..check.clone()
    }))
    .expect("a record");
    // So is one whose time is no time: a damaged entry must not stop
    // the daemon at its start.
    let no_time = serde_json::to_string(&FollowUpRecord::ReplacedCheck(ReplacedCheck {
        landed_at_ms: u64::MAX,
        ..check.clone()
    }))
    .expect("a record");
    let provider = provider_with(transport.clone());
    let unusable = vec![
        "not a record".to_string(),
        r#"{"anotherKind":{}}"#.to_string(),
        old,
        no_time,
    ];
    assert_eq!(provider.resume_follow_ups(unusable.clone()), unusable);

    // A check for a file in a folder that is no longer the cloud root
    // of the profile ends with no request and no copy there.
    let elsewhere = serde_json::to_string(&FollowUpRecord::ReplacedCheck(ReplacedCheck {
        root_id: "another-root".to_string(),
        ..check
    }))
    .expect("a record");
    // The account can no longer read the file of the last one: the
    // check has its tries, and then it ends.
    assert!(
        provider
            .resume_follow_ups(vec![elsewhere.clone(), record.clone()])
            .is_empty()
    );
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    let mut ended = Vec::new();
    for _ in 0..REPLACED_WORK_ATTEMPTS {
        transport.push_response(403, r#"{"error":{"errors":[{"reason":"forbidden"}]}}"#);
        transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
        provider.poll_changes(Some("t1"), 100).expect("poll");
        ended.extend(provider.take_follow_up_changes());
    }
    assert_eq!(
        ended,
        vec![
            FollowUpChange::Finished(elsewhere),
            FollowUpChange::Finished(record),
        ]
    );
    let before = transport.recorded_requests().len();
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    provider.poll_changes(Some("t2"), 100).expect("poll");
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );
    assert!(
        !transport
            .recorded_requests()
            .iter()
            .any(|request| request.url.contains("another-root")),
        "nothing was asked of the other folder"
    );
}

#[test]
fn the_next_saves_of_this_device_make_no_copies_after_a_stop() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    // An editor saves two times, and the daemon stops before a poll.
    let first = landed_overwrite(&provider, &transport);
    let second = md5_hex_of_bytes(b"second save");
    let step = overwrite_again(
        &provider,
        &transport,
        &first,
        b"second save",
        "dev-op-next",
        (
            200,
            format!(r#"{{"id":"doc-id","md5Checksum":"{second}"}}"#),
        ),
    );
    assert!(matches!(step, Ok(TransferStep::Completed(_))));
    let records = started_records(&provider);
    assert_eq!(records.len(), 2);
    drop(provider);

    let provider = provider_after_a_stop(&transport, &records);
    let before = transport.recorded_requests().len();
    // The second save is in the list, less than a second after the
    // first: it is this device's own, also after the stop.
    let versions = format!(
        r#"{{"revisions":[
            {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
            {{"id":"r1","md5Checksum":"{first}","modifiedTime":"2026-11-23T10:00:05.000Z","size":"8"}},
            {{"id":"r2","md5Checksum":"{second}","modifiedTime":"2026-11-23T10:00:05.900Z","size":"11"}}
        ]}}"#
    );
    transport.push_response(200, versions.clone());
    transport.push_response(200, versions);
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");

    let requests = transport.recorded_requests();
    let work = &requests[before..];
    assert_eq!(
        work.len(),
        3,
        "two lists and the feed: {:?}",
        work.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        records
            .into_iter()
            .map(FollowUpChange::Finished)
            .collect::<Vec<_>>()
    );
}

/// What the daemon does when an upload that runs again finds its own
/// content in the cloud under the tag `dev-op-lost`, which it gave out
/// and never recorded: one lookup of `doc.txt`, on a worker, and then
/// the call that says so, with the base `base-md5`. Returns the
/// checksum of the content.
fn the_daemon_finds_its_content_in_the_cloud(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
) -> String {
    let ours = md5_hex_of_bytes(b"our edit");
    transport.push_response(
        200,
        format!(
            r#"{{"files":[{{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"{ours}","size":"8","parents":["root-folder"]}}]}}"#
        ),
    );
    let path = RemotePath::new("doc.txt").expect("path");
    let seen = provider.stat(&path).expect("stat").expect("the file");
    assert_eq!(seen.content_hash.as_deref(), Some(ours.as_str()));
    let before = transport.recorded_requests().len();
    provider.note_unrecorded_write(&path, None, "base-md5", &ours, "dev-op-lost", None);
    assert_eq!(
        transport.recorded_requests().len(),
        before,
        "the call runs on the tick thread: it makes no request"
    );
    ours
}

/// Runs the next copy that the provider owes as the engine runs a
/// transfer, step by step to its end. `None` when none is owed.
fn run_owed_copy(
    provider: &Arc<GoogleDriveProvider>,
) -> Option<Result<TransferOutcome, ProviderError>> {
    let mut session = provider.clone().take_owed_transfer()?;
    loop {
        match session.step(u64::MAX) {
            Ok(TransferStep::Progressed { .. }) => {}
            Ok(TransferStep::Completed(outcome)) => return Some(Ok(outcome)),
            Err(error) => return Some(Err(error)),
        }
    }
}

/// Runs every copy that the provider owes, each to its end, and
/// answers how many there were. A copy that fails fails the test.
fn run_owed_copies(provider: &Arc<GoogleDriveProvider>) -> usize {
    let mut copies = 0;
    while let Some(copy) = run_owed_copy(provider) {
        copy.expect("the copy ends");
        copies += 1;
    }
    copies
}

/// How many requests created a file with the bytes `their edit`.
fn copies_of_their_edit(transport: &ScriptedHttpTransport) -> usize {
    transport
        .recorded_requests()
        .iter()
        .filter(|request| {
            request.method == "POST"
                && request.url.contains("uploadType=multipart")
                && String::from_utf8_lossy(&request.body).contains("their edit")
        })
        .count()
}

#[test]
fn a_write_whose_outcome_no_daemon_recorded_gets_its_check_and_the_other_version_is_kept() {
    // Two devices overwrote `doc.txt` in the same moment. The write of
    // this one landed last and holds the name, and the daemon was
    // killed before it stored the outcome: no record of a check is
    // left. The provider of the next start has nothing in memory.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_after_a_stop(&transport, &[]));
    let ours = the_daemon_finds_its_content_in_the_cloud(&provider, &transport);

    // The check is owed from the call on, so the daemon stores it in
    // the tick that records the file as in sync.
    let records = started_records(&provider);
    assert_eq!(records.len(), 1, "one check for one write");
    assert!(
        !records[0].contains("ya29") && !records[0].contains("1//rt"),
        "no token in what the daemon stores: {}",
        records[0]
    );

    let before = transport.recorded_requests().len();
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    transport.push_response(200, r#"{"files":[]}"#); // no copy of that name yet
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");

    let requests = transport.recorded_requests();
    let work = &requests[before..];
    assert_eq!(
        work.len(),
        6,
        "{:?}",
        work.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    assert!(work[0].url.contains("/files/doc-id/revisions?"));
    assert!(work[1].url.contains("/files/doc-id?fields="));
    assert!(work[4].url.contains("/files/doc-id/revisions/r1?alt=media"));
    assert_eq!(work[5].method, "POST");
    let created = String::from_utf8_lossy(&work[5].body);
    assert!(
        created.contains(r#""name":"doc~conflict-replaced-1795428005100.txt""#),
        "the copy has the name it has for a recorded write: {created}"
    );
    assert!(
        created.contains(r#""parents":["root-folder"]"#),
        "{created}"
    );
    assert!(created.contains("their edit"));
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())],
        "the daemon forgets the record when the copy is made"
    );

    // Nothing is left: the next poll reads the feed alone.
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    provider.poll_changes(Some("t2"), 100).expect("second poll");
    assert_eq!(transport.recorded_requests().len(), requests.len() + 1);
    assert_eq!(copies_of_their_edit(&transport), 1);
}

#[test]
fn a_write_with_no_recorded_outcome_that_replaced_its_base_costs_one_request_and_no_copy() {
    // The common case: the upload landed over the content it meant to
    // replace, and the daemon stopped before it stored the outcome.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_after_a_stop(&transport, &[]);
    let ours = the_daemon_finds_its_content_in_the_cloud(&provider, &transport);
    let records = started_records(&provider);
    assert_eq!(records.len(), 1);

    // Nothing is between the base and the content. The versions that
    // the base itself replaced are the history of the file.
    let before = transport.recorded_requests().len();
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r-1","md5Checksum":"older-md5","modifiedTime":"2026-11-23T09:58:00.000Z","size":"6"}},
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");

    let requests = transport.recorded_requests();
    let work = &requests[before..];
    assert_eq!(
        work.len(),
        2,
        "the versions and the feed: {:?}",
        work.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    // A copy is the one thing this work warns about, and none is made:
    // no version is read, and no file is created.
    assert!(
        !work
            .iter()
            .any(|request| request.method != "GET" || request.url.contains("alt=media")),
        "nothing is read or written for a copy"
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())],
        "the check ends, and the daemon forgets it"
    );
}

/// What the daemon does at a start for the record of an upload of
/// `our edit` over `base-md5` whose outcome no run stored: it tells
/// the provider, with the time when it recorded the upload, whatever
/// the object at the path holds. The ids of the file come from a
/// lookup here.
/// Returns the checksum of the content and the record of the check.
fn the_daemon_tells_the_record(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    recorded_at: SystemTime,
) -> (String, String) {
    let ours = md5_hex_of_bytes(b"our edit");
    transport.push_response(200, format!(r#"{{"files":[{DOC_WITH_THE_BASE}]}}"#));
    let path = RemotePath::new("doc.txt").expect("path");
    provider.stat(&path).expect("stat").expect("the file");
    let before = transport.recorded_requests().len();
    provider.note_unrecorded_write(
        &path,
        None,
        "base-md5",
        &ours,
        "dev-op-lost",
        Some(recorded_at),
    );
    assert_eq!(transport.recorded_requests().len(), before, "no request");
    let records = started_records(provider);
    assert_eq!(records.len(), 1, "one check for one record");
    (ours, records[0].clone())
}

/// The answers after the list of versions for a poll whose check owes
/// a copy of `their edit` (version `r1`), and for that copy.
fn answers_of_a_check_that_copies(transport: &ScriptedHttpTransport, ours: &str) {
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
}

#[test]
fn a_write_from_the_record_whose_commit_was_slow_keeps_the_version_it_replaced() {
    // The upload left after its record, two minutes before the list
    // of versions, which is dated 10:02:00 on the clock of Drive: after
    // 10:00:00. Its commit took 90 seconds. Another device wrote `their
    // edit` ten seconds after the upload left. A commit that nobody
    // measured counts as ten seconds long: from that alone, the write
    // of the other device is not of the moment of the upload.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_after_a_stop(&transport, &[]));
    let recorded_at = SystemTime::now() - Duration::from_secs(120);
    let (ours, record) = the_daemon_tells_the_record(&provider, &transport, recorded_at);

    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response_with_headers(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T09:59:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:10.000Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:01:30.000Z","size":"8"}}
            ]}}"#
        ),
        vec![(
            "Date".to_string(),
            "Mon, 23 Nov 2026 10:02:00 GMT".to_string(),
        )],
    );
    answers_of_a_check_that_copies(&transport, &ours);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");

    assert_eq!(copies_of_their_edit(&transport), 1, "the version is kept");
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn a_version_of_the_sent_content_from_before_the_upload_left_is_not_the_upload() {
    // The clock of Drive is far behind the one of this device: the
    // answer to the list of versions is dated 10:00:05 on 23 November.
    // The upload left after its record, two minutes ago on this device,
    // which is after 09:58:05 on the clock of Drive.
    let dated = || {
        vec![(
            "Date".to_string(),
            "Mon, 23 Nov 2026 10:00:05 GMT".to_string(),
        )]
    };
    let versions = |their_at: &str, ours_at: &str, ours: &str| {
        let theirs = md5_hex_of_bytes(b"their edit");
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T09:50:05.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"{their_at}","size":"10"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"{ours_at}","size":"8"}}
            ]}}"#
        )
    };

    // A version with the content of the upload is dated before that:
    // an earlier write of the same bytes. The upload did not land, and
    // a second read says so.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let mut provider = provider_after_a_stop(&transport, &[]);
    provider.own_version_listed_within = Duration::ZERO;
    let two_minutes_ago = SystemTime::now() - Duration::from_secs(120);
    let (ours, record) = the_daemon_tells_the_record(&provider, &transport, two_minutes_ago);
    let before = transport.recorded_requests().len();
    for _ in 0..2 {
        transport.push_response_with_headers(
            200,
            versions(
                "2026-11-23T09:55:03.000Z",
                "2026-11-23T09:55:05.000Z",
                &ours,
            ),
            dated(),
        );
        transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
        provider.poll_changes(Some("t1"), 100).expect("poll");
    }
    assert_eq!(
        transport.recorded_requests().len() - before,
        4,
        "the versions and the feed, two times"
    );
    assert_eq!(copies_of_their_edit(&transport), 0);
    assert_the_check_waits_for_a_late_write(&provider, &record);

    // The same with the version of the upload dated after it: the
    // upload landed, and the write that it replaced is kept.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_after_a_stop(&transport, &[]));
    let (ours, record) = the_daemon_tells_the_record(&provider, &transport, two_minutes_ago);
    transport.push_response_with_headers(
        200,
        versions(
            "2026-11-23T09:59:03.000Z",
            "2026-11-23T09:59:05.000Z",
            &ours,
        ),
        dated(),
    );
    answers_of_a_check_that_copies(&transport, &ours);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(copies_of_their_edit(&transport), 1);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn a_write_from_an_old_record_whose_version_the_list_shows_late_keeps_what_it_replaced() {
    // The record is two minutes old, and the list of versions is behind
    // the commit at the first read. The age of the record says nothing
    // of when the commit landed: the second read lists it, with the
    // write of another device inside its moment.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let mut provider = provider_after_a_stop(&transport, &[]);
    provider.own_version_listed_within = Duration::ZERO;
    let provider = Arc::new(provider);
    let two_minutes_ago = SystemTime::now() - Duration::from_secs(120);
    let (ours, record) = the_daemon_tells_the_record(&provider, &transport, two_minutes_ago);
    let dated = || {
        vec![(
            "Date".to_string(),
            "Mon, 23 Nov 2026 10:02:00 GMT".to_string(),
        )]
    };
    transport.push_response_with_headers(
        200,
        r#"{"revisions":[
            {"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T09:59:00.000Z","size":"4"}
        ]}"#,
        dated(),
    );
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    provider.poll_changes(Some("t1"), 100).expect("first poll");
    assert!(
        provider.take_follow_up_changes().is_empty(),
        "one read is not the answer"
    );

    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response_with_headers(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T09:59:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:30.000Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:31.000Z","size":"8"}}
            ]}}"#
        ),
        dated(),
    );
    answers_of_a_check_that_copies(&transport, &ours);
    provider.poll_changes(Some("t2"), 100).expect("second poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(copies_of_their_edit(&transport), 1, "the version is kept");
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn a_time_of_the_record_that_drive_cannot_place_does_not_widen_the_moment() {
    // The answer carries no time, and the clock of this device is an
    // hour behind the one of Drive: the record says 10:00:00, and the
    // upload committed at 11:00:05 on the clock of Drive. The write of
    // another device 20 minutes before is the one that the upload went
    // over, because it is listed after the base. The write before that one
    // was replaced by a writer that knew it.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_after_a_stop(&transport, &[]));
    let recorded_at =
        SystemTime::UNIX_EPOCH + Duration::from_millis(ms("2026-11-23T10:00:00.000Z"));
    let (ours, record) = the_daemon_tells_the_record(&provider, &transport, recorded_at);

    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:20:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"earlier-md5","modifiedTime":"2026-11-23T10:30:00.000Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:40:00.000Z","size":"10"}},
                {{"id":"r3","md5Checksum":"{ours}","modifiedTime":"2026-11-23T11:00:05.000Z","size":"8"}}
            ]}}"#
        ),
    );
    answers_of_a_check_that_copies(&transport, &ours);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(run_owed_copies(&provider), 1);
    assert_eq!(copies_of_their_edit(&transport), 1);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn a_second_call_for_one_write_makes_no_second_check_and_no_second_copy() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_after_a_stop(&transport, &[]));
    let ours = the_daemon_finds_its_content_in_the_cloud(&provider, &transport);
    let path = RemotePath::new("doc.txt").expect("path");

    // The call comes again while the check waits for its poll: a tick
    // that the database did not save, and the upload that ran again.
    provider.note_unrecorded_write(&path, None, "base-md5", &ours, "dev-op-lost", None);
    let records = started_records(&provider);
    assert_eq!(records.len(), 1, "one check is owed for one write");

    let before = transport.recorded_requests().len();
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(
        transport.recorded_requests().len() - before,
        6,
        "one check, one copy, the feed"
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );

    // The call comes once more after the check has ended. The new
    // check finds the version that the first one found, and ends.
    provider.note_unrecorded_write(&path, None, "base-md5", &ours, "dev-op-lost", None);
    let again = started_records(&provider);
    assert_eq!(again.len(), 1);
    let before = transport.recorded_requests().len();
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    provider.poll_changes(Some("t2"), 100).expect("poll");
    run_owed_copies(&provider);
    assert_eq!(
        transport.recorded_requests().len() - before,
        2,
        "the versions and the feed"
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(again[0].clone())]
    );
    assert_eq!(copies_of_their_edit(&transport), 1);
}

#[test]
fn a_write_that_a_stored_check_names_gets_no_second_check_from_the_call() {
    // The answer of the commit did not come, and the upload left its
    // check with the daemon, which stored it and stopped.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        r#"{"files":[{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["root-folder"]}]}"#,
    );
    transport.push_response(
        200,
        r#"{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["root-folder"]}"#,
    );
    transport.push_response(503, "");
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("doc.txt");
    std::fs::write(&source, b"our edit").expect("seed");
    let failed = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("doc.txt").expect("path"),
            op_id: "dev-op-doc".to_string(),
            precondition: RemotePrecondition::HashEquals("base-md5".to_string()),
        })
        .expect("session")
        .step(u64::MAX);
    assert_eq!(
        failed.expect_err("no answer").kind,
        ProviderErrorKind::Transient
    );
    let stored = started_records(&provider);
    assert_eq!(stored.len(), 1);
    drop(provider);

    // The next daemon takes the check back. Its upload runs again,
    // finds its content in the cloud, and says so: the stored check is
    // the check for that write.
    let provider = Arc::new(provider_after_a_stop(&transport, &stored));
    let ours = the_daemon_finds_its_content_in_the_cloud(&provider, &transport);
    assert!(
        provider.take_follow_up_changes().is_empty(),
        "no second check is owed for the write"
    );

    let before = transport.recorded_requests().len();
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(
        transport.recorded_requests().len() - before,
        6,
        "one check, one copy, the feed"
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(stored[0].clone())]
    );
    assert_eq!(copies_of_their_edit(&transport), 1);
}

#[test]
fn the_check_for_a_write_with_no_recorded_outcome_survives_the_next_stops() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_after_a_stop(&transport, &[]);
    let ours = the_daemon_finds_its_content_in_the_cloud(&provider, &transport);
    let records = started_records(&provider);
    assert_eq!(records.len(), 1);
    // The daemon stored the record, and stops before a poll.
    drop(provider);

    // The second daemon makes the copy, and stops before it stored the
    // end of the record.
    let provider = Arc::new(provider_after_a_stop(&transport, &records));
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(copies_of_their_edit(&transport), 1);
    drop(provider);

    // The third daemon gets the record once more. The copy is under
    // its name, and no second one is made.
    let provider = Arc::new(provider_after_a_stop(&transport, &records));
    let theirs = md5_hex_of_bytes(b"their edit");
    let before = transport.recorded_requests().len();
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    transport.push_response(
        200,
        format!(
            r#"{{"files":[{{"id":"copy-id","name":"doc~conflict-replaced-1795428005100.txt","mimeType":"text/plain","md5Checksum":"{theirs}"}}]}}"#
        ),
    );
    provider.poll_changes(Some("t2"), 100).expect("poll");
    run_owed_copies(&provider);
    assert_eq!(
        transport.recorded_requests().len() - before,
        4,
        "the versions, the head, the feed, the name"
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );
    assert_eq!(copies_of_their_edit(&transport), 1);
}

#[test]
fn a_file_known_by_its_path_only_gets_its_check_when_the_poll_has_read_its_ids() {
    // The feed took the file out of what the provider knows between
    // the lookup of the daemon and its call: the call has no id to
    // name the file by, and it makes no request to read one.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_after_a_stop(&transport, &[]));
    let ours = md5_hex_of_bytes(b"our edit");
    let path = RemotePath::new("notes/doc.txt").expect("path");
    let before = transport.recorded_requests().len();
    provider.note_unrecorded_write(&path, None, "base-md5", &ours, "dev-op-lost", None);
    provider.note_unrecorded_write(&path, None, "base-md5", &ours, "dev-op-lost", None);
    assert_eq!(transport.recorded_requests().len(), before, "no request");
    let records = started_records(&provider);
    assert_eq!(records.len(), 1, "one check for one write");
    assert!(records[0].contains("notes/doc.txt"), "{}", records[0]);

    // The poll reads the folder and the file by the path, and makes
    // the check from there.
    let folder = r#"{"files":[{"id":"notes-id","name":"notes","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}]}"#;
    let file = format!(
        r#"{{"files":[{{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"{ours}","size":"8","parents":["notes-id"]}}]}}"#
    );
    let script_the_check = |transport: &ScriptedHttpTransport, feed: &str| {
        transport.push_response(200, folder);
        transport.push_response(200, file.clone());
        transport.push_response(200, versions_with_their_edit(&ours, 10));
        transport.push_response(
            200,
            format!(
                r#"{{"id":"doc-id","name":"doc.txt","md5Checksum":"{ours}","parents":["notes-id"]}}"#
            ),
        );
        transport.push_response(200, feed.to_string());
    };
    let script_the_copy = |transport: &ScriptedHttpTransport, name_lookup: String| {
        // The folder of the file is read: it is under the cloud root.
        transport.push_response(
            200,
            r#"{"id":"notes-id","name":"notes","parents":["root-folder"]}"#,
        );
        transport.push_response(200, name_lookup);
    };
    script_the_check(&transport, r#"{"changes":[],"newStartPageToken":"t2"}"#);
    script_the_copy(&transport, r#"{"files":[]}"#.to_string());
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");

    let requests = transport.recorded_requests();
    let work = &requests[before..];
    assert_eq!(
        work.len(),
        9,
        "{:?}",
        work.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    assert!(work[2].url.contains("/files/doc-id/revisions?"));
    assert!(work[5].url.contains("/files/notes-id?fields="));
    assert!(work[7].url.contains("/files/doc-id/revisions/r1?alt=media"));
    let created = String::from_utf8_lossy(&work[8].body);
    assert!(
        created.contains(r#""name":"doc~conflict-replaced-1795428005100.txt""#),
        "{created}"
    );
    assert!(
        created.contains(r#""parents":["notes-id"]"#),
        "the copy is next to the file: {created}"
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );
    drop(provider);

    // A daemon that stopped before it stored the end of the record
    // reads the ids again, and finds the copy.
    let provider = Arc::new(provider_after_a_stop(&transport, &records));
    let theirs = md5_hex_of_bytes(b"their edit");
    script_the_check(&transport, r#"{"changes":[],"newStartPageToken":"t3"}"#);
    script_the_copy(
        &transport,
        format!(
            r#"{{"files":[{{"id":"copy-id","name":"doc~conflict-replaced-1795428005100.txt","mimeType":"text/plain","md5Checksum":"{theirs}"}}]}}"#
        ),
    );
    provider.poll_changes(Some("t2"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );
    assert_eq!(copies_of_their_edit(&transport), 1);

    // No file is at the path any more: the check ends with nothing to
    // read.
    let provider = provider_after_a_stop(&transport, &records);
    let before = transport.recorded_requests().len();
    transport.push_response(200, r#"{"files":[]}"#); // no folder of that name
    transport.push_response(200, r#"{"changes":[],"newStartPageToken":"t4"}"#);
    provider.poll_changes(Some("t3"), 100).expect("poll");
    assert_eq!(transport.recorded_requests().len() - before, 2);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );
}

// ---------------------------------------------------------------------
// The check for a replaced version: a list with no version of the
// upload, a base listed after the upload, a check that runs late, the
// place of a copy, the order of the checks of one file, a tag from a
// move, and the record from before the commit.
// ---------------------------------------------------------------------

/// A time of Drive in milliseconds since the Unix epoch.
fn ms(time: &str) -> u64 {
    parse_rfc3339_millis(time)
        .expect("a time")
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("after the epoch")
        .as_millis() as u64
}

fn check_of(record: &str) -> ReplacedCheck {
    match serde_json::from_str(record).expect("a record") {
        FollowUpRecord::ReplacedCheck(check) => check,
        FollowUpRecord::ReplacedCheckAtPath(_) => panic!("a check that knows its file: {record}"),
    }
}

/// `record` as the daemon holds it when its write is `age` older.
fn older(record: &str, age: Duration) -> String {
    let check = check_of(record);
    serde_json::to_string(&FollowUpRecord::ReplacedCheck(ReplacedCheck {
        landed_at_ms: check.landed_at_ms - age.as_millis() as u64,
        ..check
    }))
    .expect("a record")
}

/// The check of `record` left the line. The daemon has another record in place of
/// it, of a check that waits for a late write.
fn assert_the_check_waits_for_a_late_write(provider: &GoogleDriveProvider, record: &str) {
    let changes = provider.take_follow_up_changes();
    let [
        FollowUpChange::Started(waits),
        FollowUpChange::Finished(ended),
    ] = &changes[..]
    else {
        panic!("one record takes the place of another: {changes:?}");
    };
    assert_eq!(ended, record);
    let late = check_of(waits).late.expect("it waits");
    assert!(!late.may_be_in);
}

const FEED: &str = r#"{"changes":[],"newStartPageToken":"t2"}"#;

/// Whether a request created a file or read the bytes of a version:
/// the two requests that only a copy makes.
fn made_a_copy(requests: &[HttpRequest]) -> bool {
    requests
        .iter()
        .any(|request| request.method == "POST" || request.url.contains("alt=media"))
}

#[test]
fn a_check_with_no_version_of_its_upload_in_the_list_asks_again() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);
    let records = started_records(&provider);
    assert_eq!(records.len(), 1);

    // The list is behind the write: it holds what another device wrote
    // in that moment, and nothing of this upload yet.
    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"10"}}
            ]}}"#
        ),
    );
    transport.push_response(200, FEED);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(
        transport.recorded_requests().len() - before,
        2,
        "the versions and the feed"
    );
    assert!(
        provider.take_follow_up_changes().is_empty(),
        "the check did not end: the list was read right after the write"
    );

    // The next poll asks again, and the list holds the upload now.
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, FEED);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(copies_of_their_edit(&transport), 1);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );
}

#[test]
fn a_check_for_a_write_that_did_not_land_leaves_the_line_when_the_list_had_its_time() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let mut provider = ensured_provider(transport.clone());
    // The answer of the commit did not come, and the write did not
    // land either.
    let unsent = overwrite_with_a_dated_look(&provider, &transport, (503, String::new()));
    assert!(unsent.is_err());
    let records = started_records(&provider);
    assert_eq!(records.len(), 1);
    let only_the_base = r#"{"revisions":[
        {"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}
    ]}"#;

    // Until the list had its time, each poll asks again with one
    // request. The time runs from the first read, on the clock that
    // does not jump, so no time of the host decides this test.
    provider.own_version_listed_within = Duration::from_secs(3600);
    for _ in 0..3 {
        transport.push_response(200, only_the_base);
        transport.push_response(200, FEED);
        let before = transport.recorded_requests().len();
        provider.poll_changes(Some("t1"), 100).expect("poll");
        assert_eq!(transport.recorded_requests().len() - before, 2);
        assert!(provider.take_follow_up_changes().is_empty());
    }

    // A read that comes after that time is the answer: the write is
    // not there. The check leaves the line, and nothing is copied. The
    // daemon keeps its record, because Drive can still make the write.
    provider.own_version_listed_within = Duration::ZERO;
    transport.push_response(200, only_the_base);
    transport.push_response(200, FEED);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(transport.recorded_requests().len() - before, 2);
    assert_the_check_waits_for_a_late_write(&provider, &records[0]);
    transport.push_response(200, FEED);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t2"), 100).expect("poll");
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );
    assert!(!made_a_copy(&transport.recorded_requests()));
}

#[test]
fn a_check_from_before_its_commit_with_no_time_of_drive_counts_a_commit_that_left_no_record() {
    // Neither the last look at the file nor the list of versions
    // carried a time of Drive, so the time of the look is on the clock
    // of this device, which can be far behind. The commit counts as one
    // that left no record, and not as one that took no time: a write
    // of another device 40 seconds before the upload's own version is
    // of its moment.
    let check = check_of(&record_from_before_the_commit());
    assert_eq!(check.commit_took_ms, 0, "nobody measured the commit");
    let record = serde_json::to_string(&FollowUpRecord::ReplacedCheck(ReplacedCheck {
        looked_at_ms: None,
        sent_after_ms: Some(ms("2026-11-23T09:00:00.000Z")),
        ..check
    }))
    .expect("a record");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_after_a_stop(
        &transport,
        std::slice::from_ref(&record),
    ));
    let ours = md5_hex_of_bytes(b"our edit");
    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T09:59:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:25.000Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:01:05.000Z","size":"8"}}
            ]}}"#
        ),
    );
    answers_of_a_check_that_copies(&transport, &ours);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(copies_of_their_edit(&transport), 1, "the version is kept");
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn an_old_record_whose_write_is_not_in_the_list_is_asked_two_times() {
    // The record is from before a slow commit, and the daemon comes
    // back long after it was made. The age of the record says nothing
    // of when the commit landed, so the first read that finds no
    // version of it never ends the check.
    let record = older(&record_from_before_the_commit(), Duration::from_secs(3600));
    let transport = Arc::new(ScriptedHttpTransport::new());
    let mut provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    provider.own_version_listed_within = Duration::ZERO;
    let provider = Arc::new(provider);
    let only_the_base = r#"{"revisions":[
        {"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}
    ]}"#;
    transport.push_response(200, only_the_base);
    transport.push_response(200, FEED);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert!(
        provider.take_follow_up_changes().is_empty(),
        "one read is not the answer"
    );

    // The commit lands between the two reads, with a write of another
    // device inside it: the second read finds both.
    let ours = md5_hex_of_bytes(b"our edit");
    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:01:05.000Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:03:05.000Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, FEED);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(copies_of_their_edit(&transport), 1);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn a_base_that_its_writer_dated_after_the_upload_is_found_after_it_in_the_list() {
    // The version that the upload replaced carries a time that its
    // writer set, on a clock that is ahead. Drive lists by the times,
    // so that version comes after the upload.
    let theirs = revision("r1", "theirs", "2026-11-23T10:00:05.100Z");
    let ours = revision("r2", "ours", "2026-11-23T10:00:05.300Z");
    let base = revision("r0", "base", "2026-11-23T10:07:00.000Z");
    assert_eq!(
        replaced(&[theirs.clone(), ours.clone(), base.clone()], "ours"),
        vec![theirs]
    );
    // One writer: the list holds the upload and its base, and nothing
    // is kept.
    assert!(replaced(&[ours.clone(), base.clone()], "ours").is_empty());
    // The place of such a base says nothing, so the times alone bound
    // the moment: the history of the file stays history.
    let last_week = revision("r-2", "last week", "2026-11-16T09:00:00.000Z");
    let a_minute_before = revision("r-1", "a minute before", "2026-11-23T09:59:00.000Z");
    let dated_ahead = revision("r9", "dated ahead", "2027-11-16T09:00:00.000Z");
    assert!(
        replaced(
            &[last_week, a_minute_before, ours, base, dated_ahead],
            "ours"
        )
        .is_empty()
    );
}

#[test]
fn one_writer_gets_no_copy_however_late_the_check_runs_and_whatever_the_times_are() {
    let base = revision("r0", "base", "2026-11-23T10:00:00.000Z");
    let first = revision("r1", "ours", "2026-11-23T10:00:05.000Z");
    let second = revision("r2", "second save", "2026-11-23T10:00:05.900Z");
    let third = revision("r3", "third save", "2026-11-23T10:00:07.800Z");
    let next_day = revision("r4", "next day", "2026-11-24T08:00:00.000Z");
    let own_writes = [
        by_content("second save"),
        by_content("third save"),
        by_content("next day"),
    ];
    let took = CommitSpan::Took(Duration::from_secs(1));
    let looked = CommitSpan::Since(ms("2026-11-23T10:00:03.000Z"));

    // A check that runs after the later saves of the same device,
    // whichever of them holds the name by then.
    let saves = [
        base.clone(),
        first.clone(),
        second.clone(),
        third.clone(),
        next_day,
    ];
    for commit in [took, looked] {
        for head in ["ours", "second save", "third save", "next day"] {
            for tag in [true, false] {
                assert!(
                    versions_of_the_same_moment(
                        &saves,
                        by_content("base"),
                        by_content("ours"),
                        commit,
                        &own_writes
                    )
                    .into_kept(Some(head), None, tag)
                    .is_empty(),
                    "{commit:?}, the name holds {head}"
                );
            }
        }
    }

    // A commit that nobody measured, with a body that took three
    // minutes on the link.
    let slow = revision("r1", "ours", "2026-11-23T10:03:03.000Z");
    assert!(
        versions_of_the_same_moment(
            &[base.clone(), slow],
            by_content("base"),
            by_content("ours"),
            looked,
            &[]
        )
        .into_kept(Some("ours"), None, true)
        .is_empty()
    );

    // A base that is listed after the upload.
    let base_dated_ahead = revision("r0", "base", "2026-11-23T10:30:00.000Z");
    for commit in [took, looked] {
        assert!(
            versions_of_the_same_moment(
                &[first.clone(), base_dated_ahead.clone()],
                by_content("base"),
                by_content("ours"),
                commit,
                &[]
            )
            .into_kept(Some("ours"), None, true)
            .is_empty()
        );
    }

    // Versions with times that are off: one that another program dated
    // 2001 and one that it dated 2031, both long before this upload.
    let dated_2001 = revision("r-2", "dated 2001", "2001-01-01T00:00:00.000Z");
    let dated_2031 = revision("r-1", "dated 2031", "2031-01-01T00:00:00.000Z");
    for commit in [took, looked] {
        assert!(
            versions_of_the_same_moment(
                &[
                    dated_2001.clone(),
                    base.clone(),
                    first.clone(),
                    dated_2031.clone()
                ],
                by_content("base"),
                by_content("ours"),
                commit,
                &[]
            )
            .into_kept(Some("ours"), None, true)
            .is_empty()
        );
    }
}

#[test]
fn a_commit_that_nobody_measured_is_as_long_as_its_body_took() {
    // The last look at the file was answered at 10:00:05. The body
    // took three minutes on a slow link, and Drive gives a version
    // its time when its bytes are in.
    let looked = CommitSpan::Since(ms("2026-11-23T10:00:05.000Z"));
    let base = revision("r0", "base", "2026-11-23T10:00:00.000Z");
    let theirs = revision("r1", "theirs", "2026-11-23T10:01:05.000Z");
    let ours = revision("r2", "ours", "2026-11-23T10:03:05.000Z");
    let listed = [base, theirs.clone(), ours.clone()];
    assert_eq!(
        versions_of_the_same_moment(&listed, by_content("base"), by_content("ours"), looked, &[])
            .into_kept(Some("ours"), None, false),
        vec![theirs]
    );
    // The time that stands for a commit with no record at all does not
    // reach two minutes back: that write had its bytes out in a tick.
    assert!(
        versions_of_the_same_moment(
            &listed,
            by_content("base"),
            by_content("ours"),
            CommitSpan::Took(UNRECORDED_COMMIT_TOOK),
            &[]
        )
        .into_kept(Some("ours"), None, false)
        .is_empty()
    );

    // The moment starts at the look, whatever the list holds before
    // it: with a base that carries an old time, the history of the
    // file is listed after it, and none of it is of this moment.
    let old_base = revision("r0", "base", "2019-03-01T08:00:00.000Z");
    let ten_minutes_before = revision("r-1", "history", "2026-11-23T09:50:00.000Z");
    assert!(
        versions_of_the_same_moment(
            &[old_base.clone(), ten_minutes_before.clone(), ours],
            by_content("base"),
            by_content("ours"),
            looked,
            &[]
        )
        .into_kept(Some("ours"), None, false)
        .is_empty()
    );

    // A look that is dated after the version: its answer carried no
    // time, and the clock of this device is ahead. The time between
    // the two is worth nothing then, and the commit counts as one that
    // left no record: not shorter.
    let looked_too_late = CommitSpan::Since(ms("2026-11-23T10:09:00.000Z"));
    let ours_again = revision("r2", "ours", "2026-11-23T10:03:05.000Z");
    let forty_seconds_before = revision("r1", "theirs", "2026-11-23T10:02:25.000Z");
    assert_eq!(
        versions_of_the_same_moment(
            &[
                revision("r0", "base", "2026-11-23T10:00:00.000Z"),
                forty_seconds_before.clone(),
                ours_again
            ],
            by_content("base"),
            by_content("ours"),
            looked_too_late,
            &[]
        )
        .into_kept(Some("ours"), None, false),
        vec![forty_seconds_before]
    );

    // A fast commit has a short moment: a version of the minute before
    // the look is history there too.
    let fast = revision("r2", "ours", "2026-11-23T10:00:06.200Z");
    let at_the_look = revision("r1", "theirs", "2026-11-23T10:00:05.900Z");
    let a_minute_before = revision("r-1", "history", "2026-11-23T09:59:00.000Z");
    assert_eq!(
        versions_of_the_same_moment(
            &[old_base, a_minute_before, at_the_look.clone(), fast],
            by_content("base"),
            by_content("ours"),
            looked,
            &[]
        )
        .into_kept(Some("ours"), None, false),
        vec![at_the_look]
    );
}

#[test]
fn a_late_check_keeps_the_own_version_only_when_another_writer_wrote_then() {
    let base = revision("r0", "base", "2026-11-23T10:00:00.000Z");
    let ours = revision("r1", "ours", "2026-11-23T10:00:05.100Z");
    let theirs = revision("r2", "theirs", "2026-11-23T10:00:05.400Z");
    let later = revision("r3", "later", "2026-11-23T11:00:00.000Z");
    let took = CommitSpan::Took(Duration::from_secs(1));

    // A later write holds the name, and the other write of the moment
    // came from a program that leaves the tag as it is. The list does
    // not say whether that write or this upload committed last. The
    // one that did not is on no device, so both are kept.
    let listed = [base.clone(), ours.clone(), theirs.clone(), later.clone()];
    for tag in [true, false] {
        assert_eq!(
            versions_of_the_same_moment(&listed, by_content("base"), by_content("ours"), took, &[])
                .into_kept(Some("later"), None, tag),
            vec![theirs.clone(), ours.clone()]
        );
    }
    // With no other writer in the moment, a later write replaced this
    // upload knowingly, and nothing is kept.
    assert!(
        versions_of_the_same_moment(
            &[base, ours, later],
            by_content("base"),
            by_content("ours"),
            took,
            &[]
        )
        .into_kept(Some("later"), None, true)
        .is_empty()
    );
}

/// A guarded overwrite of `notes/doc.txt` (file `doc-id` in the folder
/// `notes-id`) that lands, with the base `base-md5`.
fn landed_overwrite_in_a_folder(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
) -> String {
    transport.push_response(
        200,
        r#"{"files":[{"id":"notes-id","name":"notes","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}]}"#,
    );
    let file = r#"{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["notes-id"]}"#;
    transport.push_response(200, format!(r#"{{"files":[{file}]}}"#));
    transport.push_response(200, file);
    let ours = md5_hex_of_bytes(b"our edit");
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("doc.txt");
    std::fs::write(&source, b"our edit").expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("notes/doc.txt").expect("path"),
            op_id: "dev-op-doc".to_string(),
            precondition: RemotePrecondition::HashEquals("base-md5".to_string()),
        })
        .expect("session");
    assert!(matches!(
        session.step(u64::MAX).expect("the upload lands"),
        TransferStep::Completed(_)
    ));
    ours
}

/// The file that a copy was created as: the JSON part of the request.
fn created_copy(requests: &[HttpRequest]) -> String {
    requests
        .iter()
        .find(|request| request.method == "POST" && request.url.contains("uploadType=multipart"))
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .expect("a copy is created")
}

#[test]
fn a_copy_goes_next_to_the_file_where_the_file_is_now() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);
    let uploads_before = transport.recorded_requests().len();

    transport.push_response(200, versions_with_their_edit(&ours, 10));
    // The file has another name and another folder now: somebody
    // moved it after the upload.
    transport.push_response(
        200,
        format!(
            r#"{{"id":"doc-id","name":"report.txt","md5Checksum":"{ours}","parents":["archive-id"]}}"#
        ),
    );
    transport.push_response(200, FEED);
    // The copy reads each folder on the way to the cloud root.
    transport.push_response(
        200,
        r#"{"id":"archive-id","name":"archive","parents":["year-id"]}"#,
    );
    transport.push_response(
        200,
        r#"{"id":"year-id","name":"2026","parents":["root-folder"]}"#,
    );
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");

    let requests = transport.recorded_requests();
    let work = &requests[uploads_before..];
    assert_eq!(
        work.len(),
        8,
        "{:?}",
        work.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    assert!(work[3].url.contains("/files/archive-id?fields="));
    assert!(work[4].url.contains("/files/year-id?fields="));
    assert!(
        work[5].url.contains("archive-id"),
        "the name is looked up in the folder of the file: {}",
        work[5].url
    );
    let created = created_copy(work);
    assert!(
        created.contains(r#""name":"report~conflict-replaced-1795428005100.txt""#),
        "{created}"
    );
    assert!(created.contains(r#""parents":["archive-id"]"#), "{created}");
    assert!(created.contains("their edit"));
}

/// One file that has no place under the cloud root when its copy is
/// made.
struct NoPlace {
    case: &'static str,
    /// What the read of the file says of it.
    file_now: &'static str,
    /// The answers to the reads of folders that follow.
    folders: Vec<(u16, &'static str)>,
    /// The folder that the copy must go into.
    copy_goes_into: &'static str,
}

#[test]
fn a_copy_for_a_file_with_no_place_goes_to_the_folder_of_the_upload_or_to_the_root() {
    let folder_under_the_root = r#"{"id":"notes-id","name":"notes","parents":["root-folder"]}"#;
    let folder_in_the_trash =
        r#"{"id":"notes-id","name":"notes","parents":["root-folder"],"trashed":true}"#;
    let cases = [
        NoPlace {
            case: "the file is in the trash",
            file_now: r#""name":"doc.txt","parents":["notes-id"],"trashed":true"#,
            folders: vec![(200, folder_under_the_root)],
            copy_goes_into: "notes-id",
        },
        NoPlace {
            case: "the file is outside the cloud root, and the folder of the upload is in the trash",
            file_now: r#""name":"doc.txt","parents":["elsewhere-id"]"#,
            folders: vec![
                (
                    200,
                    r#"{"id":"elsewhere-id","name":"elsewhere","parents":["my-drive-id"]}"#,
                ),
                (200, r#"{"id":"my-drive-id","name":"My Drive"}"#),
                (200, folder_in_the_trash),
            ],
            copy_goes_into: "root-folder",
        },
        NoPlace {
            case: "the folder of the file is in the trash, and Drive says that the file is not",
            file_now: r#""name":"doc.txt","parents":["notes-id"]"#,
            folders: vec![(200, folder_in_the_trash)],
            copy_goes_into: "root-folder",
        },
        NoPlace {
            case: "the file is outside the cloud root, and the folder of the upload is gone for good",
            file_now: r#""name":"doc.txt","parents":["elsewhere-id"]"#,
            folders: vec![(404, ""), (404, "")],
            copy_goes_into: "root-folder",
        },
        NoPlace {
            case: "a folder above the file has a name that no sync path can carry",
            file_now: r#""name":"doc.txt","parents":["notes-id"]"#,
            folders: vec![(
                200,
                r#"{"id":"notes-id","name":"a/b","parents":["root-folder"]}"#,
            )],
            copy_goes_into: "root-folder",
        },
        NoPlace {
            case: "the file has a name that no sync path can carry",
            file_now: r#""name":"a/b.txt","parents":["notes-id"]"#,
            folders: vec![(200, folder_under_the_root)],
            copy_goes_into: "notes-id",
        },
    ];
    for NoPlace {
        case,
        file_now,
        folders,
        copy_goes_into,
    } in cases
    {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = Arc::new(ensured_provider(transport.clone()));
        let ours = landed_overwrite_in_a_folder(&provider, &transport);
        let uploads_before = transport.recorded_requests().len();

        transport.push_response(200, versions_with_their_edit(&ours, 10));
        transport.push_response(
            200,
            format!(r#"{{"id":"doc-id","md5Checksum":"{ours}",{file_now}}}"#),
        );
        transport.push_response(200, FEED);
        let reads = folders.len();
        for (status, folder) in folders {
            transport.push_response(status, folder);
        }
        transport.push_response(200, r#"{"files":[]}"#);
        transport.push_response(200, "their edit");
        transport.push_response(200, r#"{"id":"copy-id"}"#);
        provider.poll_changes(Some("t1"), 100).expect("poll");
        run_owed_copy(&provider)
            .expect("a copy is owed")
            .expect("the copy ends");

        let requests = transport.recorded_requests();
        let work = &requests[uploads_before..];
        assert_eq!(
            work.len(),
            6 + reads,
            "{case}: {:?}",
            work.iter().map(|r| &r.url).collect::<Vec<_>>()
        );
        let created = created_copy(work);
        // The copy has the name that the file had at the upload.
        assert!(
            created.contains(r#""name":"doc~conflict-replaced-1795428005100.txt""#),
            "{case}: {created}"
        );
        assert!(
            created.contains(&format!(r#""parents":["{copy_goes_into}"]"#)),
            "{case}: {created}"
        );
    }
}

#[test]
fn a_copy_that_is_tried_again_reads_again_where_the_file_is() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);

    // The first try reads the place from the check, and the bytes of
    // the version do not come.
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(
        200,
        format!(
            r#"{{"id":"doc-id","name":"doc.txt","md5Checksum":"{ours}","parents":["root-folder"]}}"#
        ),
    );
    transport.push_response(200, FEED);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(503, "");
    assert!(run_owed_copy(&provider).expect("a copy is owed").is_err());

    // Before the next try the file gets another folder.
    let before = transport.recorded_requests().len();
    transport.push_response(
        200,
        format!(
            r#"{{"id":"doc-id","name":"doc.txt","md5Checksum":"{ours}","parents":["archive-id"]}}"#
        ),
    );
    transport.push_response(
        200,
        r#"{"id":"archive-id","name":"archive","parents":["root-folder"]}"#,
    );
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    run_owed_copy(&provider)
        .expect("the copy is owed again")
        .expect("the copy ends");

    let requests = transport.recorded_requests();
    let work = &requests[before..];
    assert!(
        work[0].url.contains("/files/doc-id?fields="),
        "the file is read again: {}",
        work[0].url
    );
    let created = created_copy(work);
    assert!(created.contains(r#""parents":["archive-id"]"#), "{created}");
    assert_eq!(copies_of_their_edit(&transport), 1);
}

/// Three saves of `doc.txt` by one provider inside one moment, and the
/// versions that Drive lists for them. Returns the records of the
/// three checks, in the order of the saves.
fn three_saves(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
) -> (Vec<String>, String) {
    let first = landed_overwrite(provider, transport);
    let mut records = started_records(provider);
    let second = md5_hex_of_bytes(b"second save");
    let third = md5_hex_of_bytes(b"third save");
    for (base, content, md5) in [
        (&first, &b"second save"[..], &second),
        (&second, &b"third save"[..], &third),
    ] {
        let step = overwrite_again(
            provider,
            transport,
            base,
            content,
            "dev-op-next",
            (200, format!(r#"{{"id":"doc-id","md5Checksum":"{md5}"}}"#)),
        );
        assert!(matches!(step, Ok(TransferStep::Completed(_))));
        records.extend(started_records(provider));
    }
    assert_eq!(records.len(), 3);
    let versions = format!(
        r#"{{"revisions":[
            {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
            {{"id":"r1","md5Checksum":"{first}","modifiedTime":"2026-11-23T10:00:05.000Z","size":"8"}},
            {{"id":"r2","md5Checksum":"{second}","modifiedTime":"2026-11-23T10:00:05.900Z","size":"11"}},
            {{"id":"r3","md5Checksum":"{third}","modifiedTime":"2026-11-23T10:00:06.700Z","size":"10"}}
        ]}}"#
    );
    (records, versions)
}

#[test]
fn the_checks_of_one_file_end_in_the_order_of_its_saves_when_one_of_them_fails() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let (records, versions) = three_saves(&provider, &transport);
    let refused = r#"{"error":{"errors":[{"reason":"forbidden"}]}}"#;

    // The check of the first save fails two polls in a row. The checks
    // of the later saves wait behind it: none of them ends first.
    for _ in 0..2 {
        transport.push_response(403, refused);
        transport.push_response(200, FEED);
        let before = transport.recorded_requests().len();
        provider.poll_changes(Some("t1"), 100).expect("poll");
        assert_eq!(
            transport.recorded_requests().len() - before,
            2,
            "one check and the feed"
        );
        assert!(
            provider.take_follow_up_changes().is_empty(),
            "no check of a later save ended before the first"
        );
    }

    // Then it can be made, and the three end in the order of the saves.
    for _ in 0..3 {
        transport.push_response(200, versions.clone());
    }
    transport.push_response(200, FEED);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(
        provider.take_follow_up_changes(),
        records
            .iter()
            .cloned()
            .map(FollowUpChange::Finished)
            .collect::<Vec<_>>()
    );
    assert!(!made_a_copy(&transport.recorded_requests()));
}

#[test]
fn a_stop_between_the_checks_of_three_saves_makes_no_copy_of_a_later_save() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let (records, versions) = three_saves(&provider, &transport);
    let refused = r#"{"error":{"errors":[{"reason":"forbidden"}]}}"#;

    // The check of the first save fails at one poll. At the next poll
    // Drive answers two checks and refuses the third, and then the
    // daemon stops. The checks that ended are the ones of the first
    // two saves: a check never ends before the check of an earlier
    // save of its file.
    transport.push_response(403, refused);
    transport.push_response(200, FEED);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert!(provider.take_follow_up_changes().is_empty());
    transport.push_response(200, versions.clone());
    transport.push_response(200, versions.clone());
    transport.push_response(403, refused);
    transport.push_response(200, FEED);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![
            FollowUpChange::Finished(records[0].clone()),
            FollowUpChange::Finished(records[1].clone()),
        ]
    );
    drop(provider);

    // The next provider knows the saves of this device by the records
    // that come back. The check that is left reads nothing but its own
    // save after its base: one request, and no copy of the save in the
    // middle.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_after_a_stop(&transport, &records[2..]);
    transport.push_response(200, versions);
    transport.push_response(200, FEED);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    let requests = transport.recorded_requests();
    assert_eq!(
        requests.len() - before,
        2,
        "the versions and the feed: {:?}",
        requests[before..]
            .iter()
            .map(|r| &r.url)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[2].clone())]
    );
}

#[test]
fn the_records_that_come_back_run_in_the_order_of_their_writes() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let (records, versions) = three_saves(&provider, &transport);
    drop(provider);
    // The three writes are a second apart, and the daemon hands the
    // records back in the order of their keys.
    let records: Vec<String> = records
        .iter()
        .enumerate()
        .map(|(index, record)| older(record, Duration::from_secs(3 - index as u64)))
        .collect();
    let handed_back = vec![records[2].clone(), records[0].clone(), records[1].clone()];
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_after_a_stop(&transport, &handed_back);
    for _ in 0..3 {
        transport.push_response(200, versions.clone());
    }
    transport.push_response(200, FEED);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(
        provider.take_follow_up_changes(),
        records
            .into_iter()
            .map(FollowUpChange::Finished)
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_move_takes_its_object_out_of_a_trash_that_the_old_folder_went_to() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());

    // This device moves `Old/plan.txt` to `plan.txt`. The look finds
    // both live; another device puts `Old` in the trash before the
    // move, and Google Drive then marks `plan.txt` as in the trash too.
    transport.push_response(
        200,
        r#"{"files":[{"id":"old-id","name":"Old","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}]}"#,
    );
    transport.push_response(
        200,
        r#"{"files":[{"id":"plan-id","name":"plan.txt","mimeType":"text/plain","size":"4","parents":["old-id"]}]}"#,
    );
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"id":"plan-id"}"#);
    provider
        .move_object(
            &RemotePath::new("Old/plan.txt").expect("path"),
            &RemotePath::new("plan.txt").expect("path"),
            "dev-op-move",
            None,
            None,
        )
        .expect("move");

    let moved = transport.recorded_requests().pop().expect("the move");
    assert_eq!(moved.method, "PATCH");
    assert!(
        moved.url.contains("addParents=root-folder") && moved.url.contains("removeParents=old-id"),
        "{}",
        moved.url
    );
    let body: serde_json::Value = serde_json::from_slice(&moved.body).expect("a JSON body");
    assert_eq!(
        body["trashed"],
        serde_json::json!(false),
        "the move takes the object out of the trash, or it stays there in its new folder, \
         where no listing shows it: {body}"
    );
    assert_eq!(body["name"], serde_json::json!("plan.txt"), "{body}");
    assert_eq!(
        body["appProperties"]["vaporOpId"],
        serde_json::json!("dev-op-move"),
        "{body}"
    );
}

/// The engine finds `draft.txt`. Then another device removes it and makes a new
/// file of that name, or a file of that name comes back under another id. The
/// move asks for the object that the engine found, so the new one stays.
#[test]
fn a_move_sends_no_request_for_an_object_that_came_to_the_name() {
    let path = |name: &str| RemotePath::new(name).expect("path");
    let listed = |id: &str| {
        format!(
            r#"{{"files":[{{"id":"{id}","name":"draft.txt","mimeType":"text/plain","size":"25","parents":["root-folder"]}}]}}"#
        )
    };
    for (what, old_one) in [
        (
            "in the trash",
            (
                200,
                r#"{"id":"old-id","name":"draft.txt","trashed":true,"parents":["root-folder"]}"#,
            ),
        ),
        ("gone for good", (404, r#"{"error":{"code":404}}"#)),
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        transport.push_response(200, listed("old-id"));
        let found = provider.stat(&path("draft.txt")).expect("stat");
        let seen = found.expect("the file");
        assert_eq!(seen.id.as_deref(), Some("old-id"));

        transport.push_response(old_one.0, old_one.1);
        transport.push_response(200, listed("new-id"));
        let before = transport.recorded_requests().len();
        let error = provider
            .move_object(
                &path("draft.txt"),
                &path("doc.txt"),
                "dev-op-move",
                None,
                Some(&seen),
            )
            .expect_err("another object is there");

        assert_eq!(
            error.kind,
            vapor_shared::ProviderErrorKind::NotFound,
            "{what}"
        );
        let requests = transport.recorded_requests();
        let methods: Vec<&str> = (requests[before..].iter())
            .map(|request| request.method)
            .collect();
        assert_eq!(methods, ["GET", "GET"], "{what}: nothing moves");
    }
}

#[test]
fn a_move_marks_its_tag_and_a_check_for_that_tag_ends_with_no_copy() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let content = md5_hex_of_bytes(b"written by another device");
    let mark = md5_hex_of_bytes(b"dev-op-move");

    // This device moves `draft.txt` to `doc.txt`.
    transport.push_response(
        200,
        format!(
            r#"{{"files":[{{"id":"doc-id","name":"draft.txt","mimeType":"text/plain","md5Checksum":"{content}","size":"25","parents":["root-folder"]}}]}}"#
        ),
    );
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, r#"{"id":"doc-id"}"#);
    provider
        .move_object(
            &RemotePath::new("draft.txt").expect("path"),
            &RemotePath::new("doc.txt").expect("path"),
            "dev-op-move",
            None,
            None,
        )
        .expect("move");
    let moved = transport.recorded_requests().pop().expect("the move");
    let body = String::from_utf8_lossy(&moved.body).into_owned();
    assert!(body.contains(r#""vaporOpId":"dev-op-move""#), "{body}");
    assert!(
        body.contains(&format!(r#""vaporMoved":"{mark}""#)),
        "the move says that its tag wrote no content: {body}"
    );

    // The daemon stopped before it recorded the move. At its next
    // start it finds its tag on content that the index does not know,
    // and tells the provider. The content came from another device,
    // in a moment in which a third writer wrote too.
    let tagged_by_the_move = format!(
        r#"{{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"{content}","size":"25","parents":["root-folder"],"appProperties":{{"vaporOpId":"dev-op-move","vaporMoved":"{mark}"}}}}"#
    );
    transport.push_response(200, tagged_by_the_move.clone());
    let path = RemotePath::new("doc.txt").expect("path");
    let seen = provider.stat(&path).expect("stat").expect("the file");
    assert_eq!(
        seen.op_id.as_deref(),
        Some("dev-op-move"),
        "the engine still reads the tag of the move"
    );
    provider.note_unrecorded_write(&path, None, "base-md5", &content, "dev-op-move", None);
    let records = started_records(&provider);
    assert_eq!(records.len(), 1);

    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{content}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"25"}}
            ]}}"#
        ),
    );
    transport.push_response(200, tagged_by_the_move);
    transport.push_response(200, FEED);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    let requests = transport.recorded_requests();
    assert_eq!(
        requests.len() - before,
        3,
        "the versions, the file, the feed: {:?}",
        requests[before..]
            .iter()
            .map(|r| &r.url)
            .collect::<Vec<_>>()
    );
    assert!(!made_a_copy(&requests[before..]));
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );
}

#[test]
fn a_mark_of_an_earlier_move_does_not_end_the_check_of_a_later_upload() {
    // The file was moved by this device some time ago, and an upload
    // of this device wrote it after that. An upload leaves the mark of
    // the move on the file, and the mark names another op-id.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);
    let mark = md5_hex_of_bytes(b"dev-op-an-earlier-move");
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(
        200,
        format!(
            r#"{{"id":"doc-id","name":"doc.txt","md5Checksum":"{ours}","parents":["root-folder"],"appProperties":{{"vaporOpId":"dev-op-doc","vaporMoved":"{mark}"}}}}"#
        ),
    );
    transport.push_response(200, FEED);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(copies_of_their_edit(&transport), 1);
}

#[test]
fn the_feed_reports_the_tag_of_a_move_and_not_its_mark() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let mark = md5_hex_of_bytes(b"dev-op-move");
    transport.push_response(
        200,
        format!(
            r#"{{"newStartPageToken":"t2","changes":[
                {{"fileId":"f9","file":{{"id":"f9","name":"moved.txt","mimeType":"text/plain",
                 "size":"3","md5Checksum":"h9","parents":["root-folder"],
                 "appProperties":{{"vaporMoved":"{mark}","vaporOpId":"dev-op-move"}}}}}}
            ]}}"#
        ),
    );
    let ChangesPoll::Page(page) = provider.poll_changes(Some("t1"), 100).expect("poll") else {
        panic!("a page");
    };
    assert_eq!(page.changes.len(), 1);
    assert_eq!(
        page.changes[0].op_id.as_deref(),
        Some("dev-op-move"),
        "loop prevention goes by the tag"
    );
}

/// A transport that notes, at each request that writes content, what
/// the provider has reported to the daemon by then.
struct NotesWhatIsReported {
    inner: Arc<ScriptedHttpTransport>,
    replaced: Mutex<Option<Arc<Mutex<ReplacedState>>>>,
    at_each_write: Mutex<Vec<Vec<FollowUpChange>>>,
}

impl HttpTransport for NotesWhatIsReported {
    fn execute(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponse, crate::http::HttpTransportError> {
        let writes_content = (request.method == "PATCH"
            && request.url.contains("uploadType=multipart"))
            || request.method == "PUT";
        if writes_content && let Some(replaced) = &*self.replaced.lock().expect("lock") {
            self.at_each_write
                .lock()
                .expect("lock")
                .push(replaced.lock().expect("lock").changes.clone());
        }
        self.inner.execute(request)
    }
}

/// A provider whose requests go to a scripted transport through
/// [`NotesWhatIsReported`].
fn provider_that_is_watched() -> (
    GoogleDriveProvider,
    Arc<ScriptedHttpTransport>,
    Arc<NotesWhatIsReported>,
) {
    let inner = Arc::new(ScriptedHttpTransport::new());
    let watch = Arc::new(NotesWhatIsReported {
        inner: inner.clone(),
        replaced: Mutex::new(None),
        at_each_write: Mutex::new(Vec::new()),
    });
    let secrets = InMemorySecretStore::new();
    secrets
        .set(
            "auth.default.gdrive.token",
            &format!(
                r#"{{"accessToken":"ya29.test","refreshToken":"1//rt","expiresAtMs":{}}}"#,
                u64::MAX / 2
            ),
        )
        .expect("seed tokens");
    let provider = GoogleDriveProvider::new(
        GdriveConfig {
            client_id: "client".to_string(),
            client_secret: None,
            profile_id: "default".to_string(),
        },
        Arc::new(secrets),
        watch.clone(),
    );
    inner.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    *watch.replaced.lock().expect("lock") = Some(provider.replaced.clone());
    (provider, inner, watch)
}

const DOC_WITH_THE_BASE: &str = r#"{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["root-folder"]}"#;

/// A guarded overwrite of `doc.txt` with `our edit`, up to its commit:
/// the lookup, and the last look at the file, which Drive answers at
/// 10:00:05 by its own clock. `commit` is the answer of the write.
fn overwrite_with_a_dated_look(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    commit: (u16, String),
) -> Result<TransferStep, ProviderError> {
    transport.push_response(200, format!(r#"{{"files":[{DOC_WITH_THE_BASE}]}}"#));
    transport.push_response_with_headers(
        200,
        DOC_WITH_THE_BASE,
        vec![(
            "Date".to_string(),
            "Mon, 23 Nov 2026 10:00:05 GMT".to_string(),
        )],
    );
    transport.push_response(commit.0, commit.1);
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("doc.txt");
    std::fs::write(&source, b"our edit").expect("seed");
    provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("doc.txt").expect("path"),
            op_id: "dev-op-doc".to_string(),
            precondition: RemotePrecondition::HashEquals("base-md5".to_string()),
        })
        .expect("session")
        .step(u64::MAX)
}

/// The record that an upload of `our edit` reports before its commit,
/// as a daemon holds it that stopped while the commit was on its way.
fn record_from_before_the_commit() -> String {
    let (provider, transport, watch) = provider_that_is_watched();
    let ours = md5_hex_of_bytes(b"our edit");
    let step = overwrite_with_a_dated_look(
        &provider,
        &transport,
        (200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#)),
    );
    assert!(matches!(step, Ok(TransferStep::Completed(_))));
    let at_the_commit = watch.at_each_write.lock().expect("lock").clone();
    let [FollowUpChange::Started(record)] = &at_the_commit[0][..] else {
        panic!("one record is reported when the commit goes out: {at_the_commit:?}");
    };
    record.clone()
}

#[test]
fn an_upload_reports_its_check_before_its_commit_goes_out() {
    let (provider, transport, watch) = provider_that_is_watched();
    let ours = md5_hex_of_bytes(b"our edit");
    let step = overwrite_with_a_dated_look(
        &provider,
        &transport,
        (
            200,
            format!(r#"{{"id":"doc-id","md5Checksum":"{ours}","headRevisionId":"own-v"}}"#),
        ),
    );
    assert!(matches!(step, Ok(TransferStep::Completed(_))));

    // When the request that commits the write goes out, the daemon can
    // already store the check: a stop from here on does not lose it.
    let at_the_commit = watch.at_each_write.lock().expect("lock").clone();
    assert_eq!(at_the_commit.len(), 1, "one request wrote content");
    let [FollowUpChange::Started(before)] = &at_the_commit[0][..] else {
        panic!("one record is reported by then: {at_the_commit:?}");
    };
    let check = check_of(before);
    assert_eq!(
        check.looked_at_ms,
        Some(ms("2026-11-23T10:00:05.000Z")),
        "the time of the last look, on the clock of Drive"
    );
    assert_eq!(
        (check.base_md5.as_str(), check.own_md5.as_str()),
        ("base-md5", ours.as_str())
    );
    assert!(
        !before.contains("ya29") && !before.contains("1//rt"),
        "no token in what the daemon stores: {before}"
    );
    // The commit does not wait for the daemon: it is the request right
    // after the look.
    let requests = transport.recorded_requests();
    let commit = requests
        .iter()
        .position(|request| request.method == "PATCH")
        .expect("the commit");
    assert!(requests[commit - 1].url.contains("/files/doc-id?fields="));

    // With the answer of the commit, the check with the measured time
    // takes the place of that record. The daemon hears of the new
    // record before the end of the old one: whenever it stops between
    // two writes, it holds a record of this write.
    let reported = provider.take_follow_up_changes();
    let [
        FollowUpChange::Started(first),
        FollowUpChange::Started(after),
        FollowUpChange::Finished(ended),
    ] = &reported[..]
    else {
        panic!("{reported:?}");
    };
    assert_eq!((first, ended), (before, before));
    assert_eq!(check_of(after).looked_at_ms, None);
    assert_eq!(started_records_of(reported.clone()), vec![after.clone()]);
}

/// What the daemon holds after it stored `changes`.
fn started_records_of(changes: Vec<FollowUpChange>) -> Vec<String> {
    let mut stored: Vec<String> = Vec::new();
    for change in changes {
        match change {
            FollowUpChange::Started(record) => stored.push(record),
            FollowUpChange::Finished(record) => stored.retain(|held| held != &record),
        }
    }
    stored
}

#[test]
fn a_commit_that_drive_refuses_leaves_no_record_and_no_check() {
    let (provider, transport, _watch) = provider_that_is_watched();
    let step = overwrite_with_a_dated_look(
        &provider,
        &transport,
        (
            403,
            r#"{"error":{"errors":[{"reason":"forbidden"}]}}"#.to_string(),
        ),
    );
    assert!(step.is_err());
    let reported = provider.take_follow_up_changes();
    let [
        FollowUpChange::Started(before),
        FollowUpChange::Finished(ended),
    ] = &reported[..]
    else {
        panic!("the record from before the commit ends with the refusal: {reported:?}");
    };
    assert_eq!(before, ended);
    // No poll works on it.
    transport.push_response(200, FEED);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "the feed alone"
    );
}

#[test]
fn a_stop_while_a_slow_commit_is_on_its_way_still_finds_the_version_it_replaced() {
    // The daemon stored the record from before the commit, and stopped
    // before the commit had an answer. The body took three minutes,
    // and another device wrote one minute after the last look.
    let record = record_from_before_the_commit();
    let ours = md5_hex_of_bytes(b"our edit");
    let theirs = md5_hex_of_bytes(b"their edit");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_after_a_stop(
        &transport,
        std::slice::from_ref(&record),
    ));
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:01:05.000Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:03:05.000Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, FEED);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copy(&provider)
        .expect("a copy is owed")
        .expect("the copy ends");
    assert_eq!(copies_of_their_edit(&transport), 1);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn a_record_from_before_a_commit_that_never_landed_makes_no_copy() {
    // The daemon stored the record and stopped, and the commit never
    // reached Drive. Another device wrote the file some time later.
    let record = record_from_before_the_commit();
    let theirs = md5_hex_of_bytes(b"their edit");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let mut provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    provider.own_version_listed_within = Duration::ZERO;
    let versions = format!(
        r#"{{"revisions":[
            {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
            {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:30.000Z","size":"10"}}
        ]}}"#
    );
    let before = transport.recorded_requests().len();
    for _ in 0..2 {
        transport.push_response(200, versions.clone());
        transport.push_response(200, FEED);
        provider.poll_changes(Some("t1"), 100).expect("poll");
    }
    let requests = transport.recorded_requests();
    assert_eq!(
        requests.len() - before,
        4,
        "the versions and the feed, two times"
    );
    assert!(!made_a_copy(&requests));
    assert_the_check_waits_for_a_late_write(&provider, &record);
}

#[test]
fn a_slow_commit_of_one_writer_with_a_stored_record_makes_no_copy() {
    let record = record_from_before_the_commit();
    let ours = md5_hex_of_bytes(b"our edit");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    // The history of the file, the base, and the upload, whose body
    // took three minutes. Nobody else wrote.
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r-1","md5Checksum":"older-md5","modifiedTime":"2026-11-23T09:40:00.000Z","size":"6"}},
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:03:05.000Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, FEED);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    let requests = transport.recorded_requests();
    assert_eq!(requests.len() - before, 2, "the versions and the feed");
    assert!(!made_a_copy(&requests));
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn the_last_chunk_of_a_resumable_upload_reports_its_check_before_it_goes_out() {
    let (provider, transport, watch) = provider_that_is_watched();
    let size = (SIMPLE_UPLOAD_MAX_BYTES + CHUNK_GRANULARITY) as usize;
    let content = vec![7_u8; size];
    let ours = md5_hex_of_bytes(&content);
    let big = r#"{"id":"big-id","name":"big.bin","mimeType":"application/octet-stream","md5Checksum":"base-md5","size":"5","parents":["root-folder"]}"#;
    transport.push_response(200, format!(r#"{{"files":[{big}]}}"#));
    transport.push_response_with_headers(
        200,
        "",
        vec![(
            "Location".to_string(),
            "https://upload.example/session".to_string(),
        )],
    );
    transport.push_response(308, ""); // the first chunk
    // The look before the last chunk, which Drive then takes in part
    // and does not commit.
    transport.push_response(200, big);
    transport.push_response_with_headers(
        308,
        "",
        vec![(
            "Range".to_string(),
            format!("bytes=0-{}", SIMPLE_UPLOAD_MAX_BYTES + 99),
        )],
    );
    // The look before the rest, and the commit.
    transport.push_response(200, big);
    transport.push_response(200, format!(r#"{{"id":"big-id","md5Checksum":"{ours}"}}"#));

    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("big.bin");
    std::fs::write(&source, &content).expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("big.bin").expect("path"),
            op_id: "dev-op-big".to_string(),
            precondition: RemotePrecondition::HashEquals("base-md5".to_string()),
        })
        .expect("session");
    for _ in 0..3 {
        assert!(matches!(
            session.step(SIMPLE_UPLOAD_MAX_BYTES).expect("a chunk"),
            TransferStep::Progressed { .. }
        ));
    }
    assert!(matches!(
        session.step(SIMPLE_UPLOAD_MAX_BYTES).expect("the rest"),
        TransferStep::Completed(_)
    ));

    let at_each_write = watch.at_each_write.lock().expect("lock").clone();
    assert_eq!(at_each_write.len(), 3, "three chunks went out");
    assert!(
        at_each_write[0].is_empty(),
        "a chunk that does not end the upload reports nothing"
    );
    let [FollowUpChange::Started(first_try)] = &at_each_write[1][..] else {
        panic!("{:?}", at_each_write[1]);
    };
    assert_eq!(check_of(first_try).own_md5, ours);
    // The chunk that Drive did not commit ended its record, and the
    // one that commits reports the check again.
    let [
        FollowUpChange::Started(_),
        FollowUpChange::Finished(ended),
        FollowUpChange::Started(second_try),
    ] = &at_each_write[2][..]
    else {
        panic!("{:?}", at_each_write[2]);
    };
    assert_eq!(ended, first_try);
    // The scripted answers carry no time: the look is on the clock of
    // this device.
    assert!(check_of(second_try).sent_after_ms.is_some());
    // The daemon ends up with the one check that the commit left.
    let held = started_records_of(provider.take_follow_up_changes());
    assert_eq!(held.len(), 1);
    assert_eq!(check_of(&held[0]).looked_at_ms, None);
}

#[test]
fn the_time_of_an_answer_is_read_from_its_date() {
    assert_eq!(
        parse_http_date_millis("Mon, 23 Nov 2026 10:00:05 GMT"),
        Some(ms("2026-11-23T10:00:05.000Z"))
    );
    assert_eq!(
        parse_http_date_millis("Sun, 06 Nov 1994 08:49:37 GMT"),
        Some(784_111_777_000)
    );
    assert_eq!(
        parse_http_date_millis("Thu, 29 Feb 2024 00:00:00 GMT"),
        Some(ms("2024-02-29T00:00:00.000Z"))
    );
    for no_date in [
        "",
        "yesterday",
        "Mon, 23 Nov 2026 10:00:05",
        "Mon, 23 Nov 2026 10:00:05 PST",
        "Mon, 23 Foo 2026 10:00:05 GMT",
        "Mon, 32 Nov 2026 10:00:05 GMT",
        "Mon, 23 Nov 2026 25:00:05 GMT",
        "Mon, 23 Nov 2026 10:00 GMT",
        // A day that the month does not have, and years that no
        // arithmetic of the parser may meet.
        "Tue, 31 Feb 2026 10:00:05 GMT",
        "Mon, 29 Feb 2027 10:00:05 GMT",
        "Mon, 01 Jan 999999999 00:00:00 GMT",
        "Mon, 01 Jan 584556020 00:00:00 GMT",
        "Mon, 01 Jan -9223372036854775808 00:00:00 GMT",
        "Thu, 31 Dec 1969 23:59:59 GMT",
    ] {
        assert_eq!(parse_http_date_millis(no_date), None, "{no_date:?}");
    }
}

#[test]
fn a_tag_from_a_move_does_not_hide_a_program_that_replaced_the_upload() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);

    // A program that is not Vapor wrote at the same moment, and its
    // write committed second. Then a device moved the file, and the
    // move put its own tag on it. That tag does not say that a device
    // that runs Vapor wrote the content, so nobody else is known to
    // keep the version of this upload.
    let theirs = md5_hex_of_bytes(b"their edit");
    let mark = md5_hex_of_bytes(b"other-device-op-move");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"8"}},
                {{"id":"r2","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.400Z","size":"10"}}
            ]}}"#
        ),
    );
    transport.push_response(
        200,
        format!(
            r#"{{"id":"doc-id","name":"doc.txt","md5Checksum":"{theirs}","parents":["root-folder"],"appProperties":{{"vaporOpId":"other-device-op-move","vaporMoved":"{mark}"}}}}"#
        ),
    );
    transport.push_response(200, FEED);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "our edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copies(&provider);
    let created = created_copy(&transport.recorded_requests());
    assert!(
        created.contains(r#""name":"doc~conflict-replaced-1795428005100.txt""#),
        "{created}"
    );
    assert!(created.contains("our edit"), "{created}");
}

#[test]
fn a_copy_whose_session_is_gone_starts_again() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite(&provider, &transport);
    let records = started_records(&provider);
    let size = CHUNK_START + 1000;
    let session = |transport: &ScriptedHttpTransport| {
        transport.push_response_with_headers(
            200,
            "",
            vec![(
                "Location".to_string(),
                "https://upload.example/copy-session".to_string(),
            )],
        );
    };

    // The check.
    transport.push_response(200, versions_with_their_edit(&ours, size));
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, FEED);
    provider.poll_changes(Some("t1"), 100).expect("poll");

    // The copy opens its session, and Drive no longer knows it at the
    // first chunk: it answers 404. The version is still there, so the
    // copy is not given up.
    transport.push_response(200, r#"{"files":[]}"#);
    session(&transport);
    transport.push_response(206, vec![1_u8; CHUNK_START as usize]);
    transport.push_response(404, "");
    assert!(run_owed_copy(&provider).expect("a copy is owed").is_err());
    assert!(
        provider.take_follow_up_changes().is_empty(),
        "the copy is still owed"
    );

    // The next try starts it again: where the file is, the name, a new
    // session.
    let before = transport.recorded_requests().len();
    transport.push_response(
        200,
        format!(
            r#"{{"id":"doc-id","name":"doc.txt","md5Checksum":"{ours}","parents":["root-folder"]}}"#
        ),
    );
    transport.push_response(200, r#"{"files":[]}"#);
    session(&transport);
    let mut copy = provider
        .clone()
        .take_owed_transfer()
        .expect("the copy is owed again");
    copy.step(u64::MAX).expect("a new session");
    let requests = transport.recorded_requests();
    let work = &requests[before..];
    assert!(
        work[0].url.contains("/files/doc-id?fields="),
        "{}",
        work[0].url
    );
    assert!(
        work.iter()
            .any(|request| request.method == "POST" && request.url.contains("uploadType=resumable")),
        "a new session is opened: {:?}",
        work.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    assert!(provider.take_follow_up_changes().is_empty());
    assert_eq!(records.len(), 1);
}

/// A guarded overwrite of `big.bin` that goes in two chunks, up to the
/// answer of the last one, which is `commit`.
fn resumable_overwrite(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    commit: (u16, String),
) -> (Result<TransferStep, ProviderError>, String) {
    let size = (SIMPLE_UPLOAD_MAX_BYTES + CHUNK_GRANULARITY) as usize;
    let content = vec![7_u8; size];
    let big = r#"{"id":"big-id","name":"big.bin","mimeType":"application/octet-stream","md5Checksum":"base-md5","size":"5","parents":["root-folder"]}"#;
    transport.push_response(200, format!(r#"{{"files":[{big}]}}"#));
    transport.push_response_with_headers(
        200,
        "",
        vec![(
            "Location".to_string(),
            "https://upload.example/session".to_string(),
        )],
    );
    transport.push_response(308, ""); // the first chunk
    transport.push_response(200, big); // the look before the last chunk
    transport.push_response(commit.0, commit.1);
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("big.bin");
    std::fs::write(&source, &content).expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("big.bin").expect("path"),
            op_id: "dev-op-big".to_string(),
            precondition: RemotePrecondition::HashEquals("base-md5".to_string()),
        })
        .expect("session");
    for _ in 0..2 {
        assert!(matches!(
            session.step(SIMPLE_UPLOAD_MAX_BYTES).expect("a step"),
            TransferStep::Progressed { .. }
        ));
    }
    (
        session.step(SIMPLE_UPLOAD_MAX_BYTES),
        md5_hex_of_bytes(&content),
    )
}

#[test]
fn the_last_chunk_of_a_resumable_upload_closes_its_record_on_every_outcome() {
    // Drive refuses the last chunk: nothing landed, and no check is
    // owed.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let (step, _) = resumable_overwrite(
        &provider,
        &transport,
        (
            403,
            r#"{"error":{"errors":[{"reason":"forbidden"}]}}"#.to_string(),
        ),
    );
    assert!(step.is_err());
    assert!(started_records(&provider).is_empty());

    // The answer of the last chunk does not come: the write can have
    // landed, and the check with the measured time is left.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let (step, sent) = resumable_overwrite(&provider, &transport, (503, String::new()));
    assert_eq!(
        step.expect_err("no answer").kind,
        ProviderErrorKind::Transient
    );
    let held = started_records(&provider);
    assert_eq!(held.len(), 1);
    assert_eq!(check_of(&held[0]).own_md5, sent);
    assert_eq!(check_of(&held[0]).looked_at_ms, None);

    // Drive answers that it stored other bytes than the upload sent.
    // The transfer reports them, and the write landed: the check is
    // owed for the bytes that Drive holds.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let (step, sent) = resumable_overwrite(
        &provider,
        &transport,
        (
            200,
            r#"{"id":"big-id","md5Checksum":"other-bytes-md5"}"#.to_string(),
        ),
    );
    let TransferStep::Completed(outcome) = step.expect("the object is there") else {
        panic!("the last chunk ends the upload");
    };
    assert_eq!(outcome.content_hash, "other-bytes-md5");
    let held = started_records(&provider);
    assert_eq!(held.len(), 1, "the write landed: its check is owed");
    assert_eq!(check_of(&held[0]).own_md5, "other-bytes-md5");
    assert_ne!(check_of(&held[0]).own_md5, sent);
}

/// A transport that breaks, with a panic, at the request that commits
/// an overwrite of a small file.
struct BreaksAtTheCommit {
    inner: Arc<ScriptedHttpTransport>,
}

impl HttpTransport for BreaksAtTheCommit {
    fn execute(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponse, crate::http::HttpTransportError> {
        if request.method == "PATCH" && request.url.contains("uploadType=multipart") {
            panic!("the transport broke at the commit");
        }
        self.inner.execute(request)
    }
}

#[test]
fn a_step_that_never_came_to_an_outcome_hands_its_record_to_the_line() {
    let inner = Arc::new(ScriptedHttpTransport::new());
    let secrets = InMemorySecretStore::new();
    secrets
        .set(
            "auth.default.gdrive.token",
            &format!(
                r#"{{"accessToken":"ya29.test","refreshToken":"1//rt","expiresAtMs":{}}}"#,
                u64::MAX / 2
            ),
        )
        .expect("seed tokens");
    let provider = GoogleDriveProvider::new(
        GdriveConfig {
            client_id: "client".to_string(),
            client_secret: None,
            profile_id: "default".to_string(),
        },
        Arc::new(secrets),
        Arc::new(BreaksAtTheCommit {
            inner: inner.clone(),
        }),
    );
    inner.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("ensure");

    // The request that commits the write panics. The worker that ran
    // the step lets the session go, and the write can have landed.
    inner.push_response(200, format!(r#"{{"files":[{DOC_WITH_THE_BASE}]}}"#));
    inner.push_response(200, DOC_WITH_THE_BASE);
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("doc.txt");
    std::fs::write(&source, b"our edit").expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("doc.txt").expect("path"),
            op_id: "dev-op-doc".to_string(),
            precondition: RemotePrecondition::HashEquals("base-md5".to_string()),
        })
        .expect("session");
    let broke = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _ = session.step(u64::MAX);
    }));
    assert!(broke.is_err(), "the step panics");

    // The daemon holds the record from before the commit, and this run
    // makes its check: the next poll reads the versions of the file.
    let held = started_records(&provider);
    assert_eq!(held.len(), 1);
    assert!(check_of(&held[0]).sent_after_ms.is_some());
    inner.push_response(
        200,
        r#"{"revisions":[
            {"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}
        ]}"#,
    );
    inner.push_response(200, FEED);
    let before = inner.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    let requests = inner.recorded_requests();
    assert_eq!(requests.len() - before, 2, "the versions and the feed");
    assert!(requests[before].url.contains("/files/doc-id/revisions?"));
}

#[test]
fn a_check_that_waits_goes_behind_the_checks_of_other_files() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let ours = landed_overwrite(&provider, &transport);
    let doc = started_records(&provider);
    // A guarded overwrite of a second file.
    let other = r#"{"id":"other-id","name":"other.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["root-folder"]}"#;
    transport.push_response(200, format!(r#"{{"files":[{other}]}}"#));
    transport.push_response(200, other);
    transport.push_response(
        200,
        format!(r#"{{"id":"other-id","md5Checksum":"{ours}"}}"#),
    );
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("other.txt");
    std::fs::write(&source, b"our edit").expect("seed");
    let step = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("other.txt").expect("path"),
            op_id: "dev-op-other".to_string(),
            precondition: RemotePrecondition::HashEquals("base-md5".to_string()),
        })
        .expect("session")
        .step(u64::MAX);
    assert!(matches!(step, Ok(TransferStep::Completed(_))));
    let other_record = started_records(&provider);

    // The check of the first file fails. The check of the other file
    // is not held back by it: it is the first one of the next poll.
    transport.push_response(403, r#"{"error":{"errors":[{"reason":"forbidden"}]}}"#);
    transport.push_response(200, FEED);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert!(provider.take_follow_up_changes().is_empty());

    let versions = format!(
        r#"{{"revisions":[
            {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
            {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
        ]}}"#
    );
    transport.push_response(200, versions.clone());
    transport.push_response(200, versions);
    transport.push_response(200, FEED);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    let requests = transport.recorded_requests();
    assert!(requests[before].url.contains("/files/other-id/revisions?"));
    assert!(
        requests[before + 1]
            .url
            .contains("/files/doc-id/revisions?")
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![
            FollowUpChange::Finished(other_record[0].clone()),
            FollowUpChange::Finished(doc[0].clone()),
        ]
    );
}

// -- Versions that a check knows by their ids ---------------------------

/// A guarded overwrite of `doc.txt` as [`landed_overwrite`] makes it,
/// with answers that name their versions as Drive does: the last look
/// before the commit finds the version `base-v` under the name, and
/// the commit answers with the version `own-v`.
fn landed_overwrite_of_named_versions(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
) -> String {
    transport.push_response(200, format!(r#"{{"files":[{DOC_WITH_THE_BASE}]}}"#));
    transport.push_response(
        200,
        r#"{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"base-md5","size":"4","parents":["root-folder"],"headRevisionId":"base-v"}"#,
    );
    let ours = md5_hex_of_bytes(b"our edit");
    transport.push_response(
        200,
        format!(r#"{{"id":"doc-id","md5Checksum":"{ours}","headRevisionId":"own-v"}}"#),
    );
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("doc.txt");
    std::fs::write(&source, b"our edit").expect("seed");
    let step = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("doc.txt").expect("path"),
            op_id: "dev-op-doc".to_string(),
            precondition: RemotePrecondition::HashEquals("base-md5".to_string()),
        })
        .expect("session")
        .step(u64::MAX);
    assert!(matches!(step, Ok(TransferStep::Completed(_))));
    ours
}

/// `doc.txt` as a check reads it: the version `version` holds the
/// name with the content `md5`, and the file carries the tag `tag`.
fn doc_under_the_name(version: &str, md5: &str, tag: &str) -> String {
    format!(
        r#"{{"id":"doc-id","md5Checksum":"{md5}","headRevisionId":"{version}","appProperties":{{"vaporOpId":"{tag}"}}}}"#
    )
}

/// The bodies of the requests that made a file: one for each copy.
fn copies_made(requests: &[HttpRequest]) -> Vec<String> {
    requests
        .iter()
        .filter(|request| request.method == "POST")
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect()
}

#[test]
fn the_answers_of_an_overwrite_name_its_two_versions_and_cost_no_request() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let before = transport.recorded_requests().len();
    let ours = landed_overwrite_of_named_versions(&provider, &transport);

    // The lookup, the last look, and the commit: the requests of an
    // overwrite with no check of the versions. The last two ask for
    // the id of the version under the name.
    let requests = transport.recorded_requests();
    let upload = &requests[before..];
    assert_eq!(
        upload.len(),
        3,
        "{:?}",
        upload.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    assert!(!upload[0].url.contains("headRevisionId"), "a lookup");
    assert!(upload[1].url.contains("headRevisionId"), "the last look");
    assert!(upload[2].url.contains("headRevisionId"), "the commit");

    let records = started_records(&provider);
    assert_eq!(records.len(), 1);
    let check = check_of(&records[0]);
    assert_eq!(check.base_revision_id.as_deref(), Some("base-v"));
    assert_eq!(check.own_revision_id.as_deref(), Some("own-v"));
    assert_eq!(check.own_md5, ours);
}

#[test]
fn a_return_to_the_content_of_an_upload_still_finds_the_write_of_its_first_moment() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let ours = landed_overwrite_of_named_versions(&provider, &transport);
    let records = started_records(&provider);
    drop(provider);

    // The check runs after a stop of the daemon. Another device wrote
    // in the moment of the upload. Later the file got other content,
    // and then the content of the upload again: the list holds that
    // content two times, and the later one holds the name.
    let provider = Arc::new(provider_after_a_stop(&transport, &records));
    let theirs = md5_hex_of_bytes(b"their edit");
    let next = md5_hex_of_bytes(b"the next save");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"base-v","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"their-v","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"10"}},
                {{"id":"own-v","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}},
                {{"id":"next-v","md5Checksum":"{next}","modifiedTime":"2026-11-23T10:05:00.000Z","size":"13"}},
                {{"id":"again-v","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:10:00.000Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, doc_under_the_name("again-v", &ours, "dev-op-later"));
    transport.push_response(200, FEED);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copies(&provider);

    let requests = transport.recorded_requests();
    let work = &requests[before..];
    assert!(
        work.iter().any(|request| request
            .url
            .contains("/files/doc-id/revisions/their-v?alt=media")),
        "the write of the first moment is read: {:?}",
        work.iter().map(|r| &r.url).collect::<Vec<_>>()
    );
    let copies = copies_made(work);
    assert_eq!(copies.len(), 1, "one copy, of the other write: {copies:?}");
    // 2026-11-23T10:00:05.100Z in epoch milliseconds.
    assert!(
        copies[0].contains(r#""name":"doc~conflict-replaced-1795428005100.txt""#),
        "{}",
        copies[0]
    );
    assert!(copies[0].contains("their edit"));
}

#[test]
fn a_program_that_puts_the_base_back_over_an_upload_leaves_the_upload_as_a_copy() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite_of_named_versions(&provider, &transport);

    // A program that does not look at what it replaces wrote the
    // content of the base again, and its write committed after the
    // upload. The list holds no other content than the two of the
    // upload. The version with the content of the base that holds the
    // name is not the version that the upload replaced.
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"base-v","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"own-v","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}},
                {{"id":"back-v","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:05.900Z","size":"4"}}
            ]}}"#
        ),
    );
    transport.push_response(200, doc_under_the_name("back-v", "base-md5", "dev-op-doc"));
    transport.push_response(200, FEED);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "our edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copies(&provider);

    let requests = transport.recorded_requests();
    let copies = copies_made(&requests[before..]);
    assert_eq!(copies.len(), 1, "the version of the upload: {copies:?}");
    // 2026-11-23T10:00:05.300Z in epoch milliseconds.
    assert!(
        copies[0].contains(r#""name":"doc~conflict-replaced-1795428005300.txt""#),
        "{}",
        copies[0]
    );
    assert!(copies[0].contains("our edit"));
}

#[test]
fn the_base_put_back_under_an_upload_that_holds_the_name_makes_no_copy() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let ours = landed_overwrite_of_named_versions(&provider, &transport);

    // The same write of the other program, and the upload committed
    // after it. The upload meant to replace that content, so nothing
    // of it is missing.
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"base-v","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"back-v","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:05.100Z","size":"4"}},
                {{"id":"own-v","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
            ]}}"#
        ),
    );
    transport.push_response(200, doc_under_the_name("own-v", &ours, "dev-op-doc"));
    transport.push_response(200, FEED);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");

    let requests = transport.recorded_requests();
    let work = &requests[before..];
    assert_eq!(work.len(), 3, "the versions, the file, the feed");
    assert!(!made_a_copy(work));
    assert!(started_records(&provider).is_empty(), "the check ended");
}

#[test]
fn a_late_check_knows_the_version_under_the_name_by_its_id() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let ours = landed_overwrite_of_named_versions(&provider, &transport);
    let records = started_records(&provider);
    drop(provider);

    // Another device wrote in the moment of the upload. The check runs
    // after a stop, and by then a device that runs Vapor wrote the
    // content of that other write again. The version under the name
    // has that content, and it is no write of the moment: nothing says
    // which write of the moment it replaced, so the version of the
    // upload is kept. The content of the other write is under the
    // name, and needs no copy.
    let provider = Arc::new(provider_after_a_stop(&transport, &records));
    let theirs = md5_hex_of_bytes(b"their edit");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"base-v","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"own-v","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"8"}},
                {{"id":"their-v","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.400Z","size":"10"}},
                {{"id":"their-later-v","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:30:00.000Z","size":"10"}}
            ]}}"#
        ),
    );
    transport.push_response(
        200,
        doc_under_the_name("their-later-v", &theirs, "other-device-op"),
    );
    transport.push_response(200, FEED);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "our edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copies(&provider);

    let requests = transport.recorded_requests();
    let copies = copies_made(&requests[before..]);
    assert_eq!(copies.len(), 1, "the version of the upload: {copies:?}");
    // 2026-11-23T10:00:05.100Z in epoch milliseconds.
    assert!(
        copies[0].contains(r#""name":"doc~conflict-replaced-1795428005100.txt""#),
        "{}",
        copies[0]
    );
    assert!(copies[0].contains("our edit"));
}

#[test]
fn a_version_with_another_id_than_the_answer_of_the_commit_is_not_the_upload() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let ours = landed_overwrite_of_named_versions(&provider, &transport);

    // Drive dropped the version of the upload, and the list holds its
    // content from another write. The check does not take that write
    // for the upload: it asks again, and ends with no verdict.
    let versions = format!(
        r#"{{"revisions":[
            {{"id":"base-v","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
            {{"id":"same-content-v","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}}
        ]}}"#
    );
    transport.push_response(200, versions);
    transport.push_response(200, FEED);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(
        started_records(&provider).len(),
        1,
        "the check is still owed after one read"
    );
}

#[test]
fn a_record_from_before_the_version_ids_runs_its_check_by_content() {
    // The text of a record as a build with no version ids stored it.
    let ours = md5_hex_of_bytes(b"our edit");
    let record = format!(
        r#"{{"replacedCheck":{{"rootId":"root-folder","fileId":"doc-id","parentId":"root-folder","fileName":"doc.txt","baseMd5":"base-md5","ownMd5":"{ours}","commitTookMs":900,"opId":"dev-op-doc","landedAtMs":{}}}}}"#,
        epoch_millis_now()
    );
    let check = check_of(&record);
    assert_eq!(
        (check.base_revision_id, check.own_revision_id),
        (None, None)
    );

    // The next start takes it back, and its check finds the version
    // that the upload replaced, by the content of the two versions.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_after_a_stop(
        &transport,
        std::slice::from_ref(&record),
    ));
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(200, format!(r#"{{"id":"doc-id","md5Checksum":"{ours}"}}"#));
    transport.push_response(200, FEED);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    run_owed_copies(&provider);

    let requests = transport.recorded_requests();
    let copies = copies_made(&requests[before..]);
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert!(copies[0].contains("their edit"));
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)],
        "the record ends under the text that the daemon stored"
    );
}

#[test]
fn a_write_with_no_record_is_checked_at_the_version_that_it_sent() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    // The lookup of the engine left the id of the file here.
    transport.push_response(200, format!(r#"{{"files":[{DOC_WITH_THE_BASE}]}}"#));
    let path = RemotePath::new("doc.txt").expect("path");
    provider.stat(&path).expect("stat");

    // An upload of this device landed in a daemon that stopped before
    // it stored the outcome. A program that keeps the tag wrote the
    // file again 20 minutes later. The engine names the content that
    // the upload sent, and the check looks at the moment of that
    // version, where another device wrote too.
    let ours = md5_hex_of_bytes(b"our edit");
    provider.note_unrecorded_write(&path, None, "base-md5", &ours, "dev-op-doc", None);
    let theirs = md5_hex_of_bytes(b"their edit");
    let later = md5_hex_of_bytes(b"a later edit of the program");
    transport.push_response(
        200,
        format!(
            r#"{{"revisions":[
                {{"id":"r0","md5Checksum":"base-md5","modifiedTime":"2026-11-23T10:00:00.000Z","size":"4"}},
                {{"id":"r1","md5Checksum":"{theirs}","modifiedTime":"2026-11-23T10:00:05.100Z","size":"10"}},
                {{"id":"r2","md5Checksum":"{ours}","modifiedTime":"2026-11-23T10:00:05.300Z","size":"8"}},
                {{"id":"r3","md5Checksum":"{later}","modifiedTime":"2026-11-23T10:20:00.000Z","size":"27"}}
            ]}}"#
        ),
    );
    transport.push_response(200, doc_under_the_name("r3", &later, "dev-op-doc"));
    transport.push_response(200, FEED);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "our edit");
    transport.push_response(200, r#"{"id":"copy-id-2"}"#);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    // The engine runs one copy at a time.
    assert_eq!(run_owed_copies(&provider), 2);

    // A later write holds the name, so both writes of the moment are
    // kept: the one of the other device, and the one of this device.
    let requests = transport.recorded_requests();
    let copies = copies_made(&requests[before..]);
    assert_eq!(copies.len(), 2, "{copies:?}");
    assert!(copies[0].contains("their edit"), "{}", copies[0]);
    assert!(copies[1].contains("our edit"), "{}", copies[1]);
}

#[test]
fn the_base_put_back_is_found_when_the_base_was_an_upload_of_this_device() {
    // The base of most uploads is the last save of the same device,
    // and the provider remembers that save. With its id, another
    // version of that content is no save of this device.
    let base = revision("b1", "base", "2026-11-23T10:00:00.000Z");
    let ours = revision("x1", "ours", "2026-11-23T10:00:05.100Z");
    let back = revision("b2", "base", "2026-11-23T10:00:05.400Z");
    let listed = [base, ours.clone(), back.clone()];
    let named = |md5, id| WrittenVersion { md5, id: Some(id) };
    let took = CommitSpan::Took(Duration::from_secs(1));

    let moment = versions_of_the_same_moment(
        &listed,
        named("base", "b1"),
        named("ours", "x1"),
        took,
        &[named("base", "b1")],
    );
    assert_eq!(moment.base_again, vec![back.clone()]);
    assert!(moment.others.is_empty());
    assert!(!moment.has_one_writer());
    // The other version holds the name, and the file still has the tag
    // of the upload: the version of the upload is the one to keep.
    assert_eq!(
        versions_of_the_same_moment(
            &listed,
            named("base", "b1"),
            named("ours", "x1"),
            took,
            &[named("base", "b1")],
        )
        .into_kept(Some("base"), Some("b2"), true),
        vec![ours]
    );

    // A check that knows the base by its content alone takes each
    // version with that content for the base, as before.
    assert!(
        versions_of_the_same_moment(&listed, by_content("base"), named("ours", "x1"), took, &[])
            .has_one_writer()
    );
}

#[test]
fn the_base_put_back_by_another_upload_holds_the_name_and_the_upload_is_kept() {
    // A slow upload. A program wrote over it in its moment, another
    // device took that write, put the content of the base back, and
    // sent it: that version holds the name with the tag of that
    // device. Its upload started from the write of the program, and
    // not from the base, so its check does not look at the version of
    // this upload: nobody else keeps it.
    let base = revision("b1", "base", "2026-11-23T09:00:00.000Z");
    let ours = revision("x1", "ours", "2026-11-23T10:01:30.000Z");
    let theirs = revision("w1", "theirs", "2026-11-23T10:01:31.500Z");
    let back = revision("b2", "base", "2026-11-23T10:02:20.000Z");
    let listed = [base, ours.clone(), theirs.clone(), back];
    let named = |md5, id| WrittenVersion { md5, id: Some(id) };
    let moment = versions_of_the_same_moment(
        &listed,
        named("base", "b1"),
        named("ours", "x1"),
        CommitSpan::Took(Duration::from_secs(91)),
        &[],
    );
    assert_eq!(moment.others, vec![theirs.clone()]);
    assert_eq!(moment.base_again.len(), 1);
    assert_eq!(
        moment.into_kept(Some("base"), Some("b2"), false),
        vec![theirs, ours]
    );
}

#[test]
fn of_two_versions_with_one_content_the_id_says_which_one_holds_the_name() {
    // Another device wrote one content two times in the moment of the
    // upload, and its first write holds the name: nothing of that
    // content is missing, and the device that wrote it keeps the
    // version of the upload.
    let base = revision("b1", "base", "2026-11-23T10:00:00.000Z");
    let ours = revision("x1", "ours", "2026-11-23T10:00:05.100Z");
    let theirs = revision("t1", "theirs", "2026-11-23T10:00:05.200Z");
    let theirs_again = revision("t2", "theirs", "2026-11-23T10:00:05.300Z");
    let listed = [base, ours.clone(), theirs, theirs_again.clone()];
    let keep = |head_md5, head_id| {
        versions_of_the_same_moment(
            &listed,
            WrittenVersion {
                md5: "base",
                id: Some("b1"),
            },
            WrittenVersion {
                md5: "ours",
                id: Some("x1"),
            },
            CommitSpan::Took(Duration::from_secs(1)),
            &[],
        )
        .into_kept(Some(head_md5), Some(head_id), false)
    };
    assert!(keep("theirs", "t1").is_empty());
    // The upload holds the name: the other content gets one copy.
    assert_eq!(keep("ours", "x1"), vec![theirs_again]);
}

/// A recorded URL with its `%XX` escapes read.
fn decoded(url: &str) -> String {
    let bytes = url.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = (bytes[at] == b'%')
            .then(|| url.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8(out).expect("UTF-8")
}

fn a_folder(id: &str, name: &str, parent: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["{parent}"]}}"#
    )
}

fn a_file(id: &str, name: &str, parent: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","mimeType":"text/plain","size":"4","md5Checksum":"00ff","parents":["{parent}"]}}"#
    )
}

/// An entry in the trash: `by_request` when a request put this entry
/// there, not a folder above it.
fn in_the_trash(entry: &str, by_request: bool) -> String {
    let open = entry.strip_suffix('}').expect("an object");
    format!(r#"{open},"trashed":true,"explicitlyTrashed":{by_request}}}"#)
}

fn listed(entries: &[String]) -> String {
    format!(r#"{{"files":[{}]}}"#, entries.join(","))
}

#[test]
fn a_look_for_a_removal_brings_back_a_file_that_drive_left_marked_under_a_live_folder() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let before = transport.recorded_requests().len();

    transport.push_response(200, listed(&[a_folder("sub-id", "sub", "root-folder")]));
    transport.push_response(200, listed(&[]));
    transport.push_response(
        200,
        listed(&[in_the_trash(
            &a_file("kept-id", "kept.txt", "sub-id"),
            false,
        )]),
    );
    let path = RemotePath::new("sub/kept.txt").expect("path");
    let look = provider.look_for_removal(&path, None).expect("look");
    let RemovalLook::Hidden(entry) = look else {
        panic!("a file that no one removed, under a live folder, is hidden, not gone: {look:?}");
    };
    assert_eq!(entry.id.as_deref(), Some("kept-id"));
    let asked = transport.recorded_requests().split_off(before);
    assert!(
        asked.iter().all(|request| request.method == "GET"),
        "a look writes nothing"
    );
    let trash_query = decoded(&asked.last().expect("the query for the trash").url);
    assert!(
        trash_query.contains("'sub-id' in parents and name = 'kept.txt' and trashed = true")
            && trash_query.contains("explicitlyTrashed"),
        "{trash_query}"
    );

    transport.push_response(200, r#"{"id":"kept-id"}"#);
    let back = provider.restore_hidden(&path).expect("restore");
    assert_eq!(back, entry);
    let restore = transport.recorded_requests().pop().expect("the restore");
    assert_eq!(restore.method, "PATCH");
    assert!(restore.url.contains("/files/kept-id?"), "{}", restore.url);
    let body: serde_json::Value = serde_json::from_slice(&restore.body).expect("a JSON body");
    assert_eq!(body, serde_json::json!({ "trashed": false }));
}

#[test]
fn an_object_is_there_under_any_name_until_it_is_in_the_trash_or_gone() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let file = a_file("a-id", "another name.txt", "sub-id");
    let folder = a_folder("sub-id", "another folder", "root-folder");

    transport.push_response(200, a_file("b-id", "b.txt", "root-folder"));
    assert!(provider.has_object("b-id").expect("an answer"));
    let asked = transport.recorded_requests().pop().expect("the request");
    assert_eq!(asked.method, "GET");
    assert!(asked.url.contains("/files/b-id?"), "{}", asked.url);
    transport.push_response(200, file.clone());
    transport.push_response(200, folder.clone());
    assert!(provider.has_object("a-id").expect("an answer"));
    // The file says nothing of the trash when only its folder is there.
    transport.push_response(200, file.clone());
    transport.push_response(200, in_the_trash(&folder, true));
    assert!(!provider.has_object("a-id").expect("an answer"));
    transport.push_response(200, in_the_trash(&file, true));
    assert!(!provider.has_object("a-id").expect("an answer"));
    transport.push_response(404, r#"{"error":{"code":404,"message":"File not found"}}"#);
    assert!(!provider.has_object("a-id").expect("an answer"));
    // No answer is no "gone".
    transport.push_response(500, "{}");
    assert!(provider.has_object("a-id").is_err());
}

/// A look for a removal finds nothing at `docs/new.txt`. The folder `x-id` has the name
/// `docs`. What Drive says of the object that the index has there decides.
#[test]
fn a_look_for_a_removal_asks_where_the_object_is_that_the_index_has() {
    let gone_for_good = (404, r#"{"error":{"code":404}}"#.to_string());
    let ok = |body: String| (200, body);
    let docs = a_folder("x-id", "docs", "root-folder");
    let second = a_folder("y-id", "docs", "root-folder");
    let other = a_folder("z-id", "other", "root-folder");
    let at = |folder: &str| a_file("new-id", "new.txt", folder);
    let my_drive = r#"{"id":"mine-id","name":"My Drive","mimeType":"folder"}"#.to_string();
    let old = |id: &str| a_file(id, "old.txt", "root-folder");
    let nothing_in_the_trash = ok(listed(&[]));
    let there = |look: &RemovalLook| match look {
        RemovalLook::Present(entry) => entry.id.as_deref() == Some("new-id"),
        _ => false,
    };
    let shadowed = |look: &RemovalLook| *look == RemovalLook::Shadowed;
    let absent = |look: &RemovalLook| *look == RemovalLook::Absent;
    let moved = |look: &RemovalLook| match look {
        RemovalLook::Moved(to) => to.as_str() == "other/new.txt",
        _ => false,
    };
    type Says<'a> = &'a dyn Fn(&RemovalLook) -> bool;
    type Story<'a> = (&'a str, Vec<(u16, String)>, Option<Says<'a>>);
    let stories: [Story; 15] = [
        (
            "in the second folder of the name",
            vec![
                ok(at("y-id")),
                ok(listed(&[at("y-id")])),
                ok(second.clone()),
                ok(listed(&[docs.clone(), second.clone()])),
            ],
            Some(&shadowed),
        ),
        (
            "a second file of a name that another one has",
            vec![ok(old("new-id")), ok(listed(&[old("a-id"), old("new-id")]))],
            Some(&shadowed),
        ),
        (
            "in a folder of the second folder",
            vec![
                ok(at("in-id")),
                ok(listed(&[at("in-id")])),
                ok(a_folder("in-id", "in", "y-id")),
                ok(listed(&[a_folder("in-id", "in", "y-id")])),
                ok(second.clone()),
                ok(listed(&[docs.clone(), second.clone()])),
            ],
            Some(&shadowed),
        ),
        (
            "a name that no path can carry",
            vec![ok(a_file("new-id", "a/b.txt", "root-folder"))],
            Some(&shadowed),
        ),
        (
            "in a folder with such a name",
            vec![
                ok(at("n-id")),
                ok(listed(&[at("n-id")])),
                ok(a_folder("n-id", "1/2", "root-folder")),
            ],
            Some(&shadowed),
        ),
        (
            "in the folder of the look, and the listing was behind",
            vec![ok(at("x-id")), ok(listed(&[at("x-id")]))],
            Some(&there),
        ),
        (
            "moved to another folder",
            vec![
                ok(at("z-id")),
                ok(listed(&[at("z-id")])),
                ok(other.clone()),
                ok(listed(std::slice::from_ref(&other))),
            ],
            Some(&moved),
        ),
        (
            "in the trash alone",
            vec![ok(in_the_trash(&at("x-id"), true))],
            Some(&absent),
        ),
        (
            "in the trash with its folder",
            vec![
                ok(at("y-id")),
                ok(listed(&[at("y-id")])),
                ok(in_the_trash(&second, true)),
                nothing_in_the_trash.clone(),
            ],
            Some(&absent),
        ),
        (
            "in the trash with a folder above its folder",
            vec![
                ok(at("in-id")),
                ok(listed(&[at("in-id")])),
                ok(a_folder("in-id", "in", "y-id")),
                ok(listed(&[a_folder("in-id", "in", "y-id")])),
                ok(in_the_trash(&second, true)),
                nothing_in_the_trash.clone(),
            ],
            Some(&absent),
        ),
        (
            "gone for good",
            vec![gone_for_good, nothing_in_the_trash.clone()],
            Some(&absent),
        ),
        (
            "out of the cloud root",
            vec![
                ok(at("mine-id")),
                ok(listed(&[at("mine-id")])),
                ok(my_drive),
                nothing_in_the_trash,
            ],
            Some(&absent),
        ),
        (
            "no answer about the object",
            vec![(503, String::new())],
            None,
        ),
        (
            "no answer about its folder",
            vec![
                ok(at("y-id")),
                ok(listed(&[at("y-id")])),
                (503, String::new()),
            ],
            None,
        ),
        (
            "alive, and no listing shows it",
            vec![
                ok(at("z-id")),
                ok(listed(&[])),
                ok(other.clone()),
                ok(listed(&[other])),
            ],
            None,
        ),
    ];
    let path = RemotePath::new("docs/new.txt").expect("path");
    for (story, answers, says) in stories {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        transport.push_response(200, listed(&[docs.clone(), second.clone()]));
        transport.push_response(200, listed(&[]));
        let before = transport.recorded_requests().len();
        let sent = answers.len() + 2;
        for (status, body) in answers {
            transport.push_response(status, body);
        }
        let look = provider.look_for_removal(&path, Some("new-id"));
        match says {
            Some(says) => assert!(look.as_ref().is_ok_and(says), "{story}: {look:?}"),
            // No answer is no "gone".
            None => assert!(look.is_err(), "{story}: {look:?}"),
        }
        let asked = transport.recorded_requests().split_off(before);
        assert_eq!(asked.len(), sent, "{story}: {asked:#?}");
        assert!(
            asked.iter().all(|request| request.method == "GET"),
            "{story}"
        );
    }
}

/// A folder that no path stands for can hold thousands of files. The first one asks for the
/// names above it, and the others ask only where they are.
#[test]
fn the_files_of_a_second_folder_ask_for_its_name_one_time() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let folders = listed(&["x-id", "y-id"].map(|id| a_folder(id, "docs", "root-folder")));
    let a = a_file("a-id", "a.txt", "y-id");
    transport.push_response(200, a.clone());
    transport.push_response(200, listed(&[a]));
    transport.push_response(200, a_folder("y-id", "docs", "root-folder"));
    transport.push_response(200, folders);
    assert!(provider.is_shadowed("a-id").expect("an answer"));
    let before = transport.recorded_requests().len();
    transport.push_response(200, a_file("b-id", "b.txt", "y-id"));
    assert!(provider.is_shadowed("b-id").expect("an answer"));
    // One that somebody removed there is no file of it any more.
    transport.push_response(200, in_the_trash(&a_file("c-id", "c.txt", "y-id"), true));
    assert!(!provider.is_shadowed("c-id").expect("an answer"));
    assert_eq!(transport.recorded_requests().len(), before + 2);
}

#[test]
fn a_hidden_file_that_is_gone_for_good_before_its_restore_asks_for_another_look() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());

    transport.push_response(200, listed(&[a_folder("sub-id", "sub", "root-folder")]));
    transport.push_response(200, listed(&[]));
    transport.push_response(
        200,
        listed(&[in_the_trash(
            &a_file("kept-id", "kept.txt", "sub-id"),
            false,
        )]),
    );
    let path = RemotePath::new("sub/kept.txt").expect("path");
    assert!(matches!(
        provider.look_for_removal(&path, None).expect("look"),
        RemovalLook::Hidden(_)
    ));
    // Someone empties the trash between the look and the restore.
    transport.push_response(404, r#"{"error":{"code":404,"message":"File not found"}}"#);
    let failed = provider
        .restore_hidden(&path)
        .expect_err("the hidden file is gone");
    assert_eq!(
        failed.kind,
        ProviderErrorKind::Transient,
        "a removal that waits on this restore tries again, and its next look finds no object"
    );
}

#[test]
fn a_look_for_a_removal_leaves_a_file_that_a_request_put_in_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());

    transport.push_response(200, listed(&[a_folder("sub-id", "sub", "root-folder")]));
    transport.push_response(200, listed(&[]));
    transport.push_response(
        200,
        listed(&[in_the_trash(&a_file("gone-id", "gone.txt", "sub-id"), true)]),
    );
    let path = RemotePath::new("sub/gone.txt").expect("path");
    assert_eq!(
        provider.look_for_removal(&path, None).expect("look"),
        RemovalLook::Absent,
        "a file that someone removed stays removed"
    );
    // The restore looks again: the live question, and no query for the
    // trash, which the look before answered.
    let before = transport.recorded_requests().len();
    transport.push_response(200, listed(&[a_folder("sub-id", "sub", "root-folder")]));
    transport.push_response(200, listed(&[]));
    let refused = provider
        .restore_hidden(&path)
        .expect_err("nothing to bring back");
    assert_eq!(
        refused.kind,
        ProviderErrorKind::Transient,
        "the caller acted on another answer: it tries again, and its next look decides"
    );
    let asked = transport.recorded_requests().split_off(before);
    assert_eq!(asked.len(), 2, "two live questions, no query for the trash");
    assert!(asked.iter().all(|request| request.method == "GET"));
}

#[test]
fn files_of_a_folder_that_a_request_put_in_the_trash_cost_one_query_for_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let before = transport.recorded_requests().len();

    transport.push_response(200, listed(&[]));
    transport.push_response(
        200,
        listed(&[in_the_trash(
            &a_folder("big-id", "big", "root-folder"),
            true,
        )]),
    );
    for file in ["a.txt", "b.txt", "c.txt"] {
        if file != "a.txt" {
            transport.push_response(200, listed(&[]));
        }
        let path = RemotePath::new(format!("big/{file}")).expect("path");
        assert_eq!(
            provider.look_for_removal(&path, None).expect("look"),
            RemovalLook::Absent
        );
    }
    let asked = transport.recorded_requests().split_off(before);
    assert_eq!(
        asked.len(),
        4,
        "one live question for each file, and one query for the trash in all"
    );
}

#[test]
fn a_folder_that_came_back_is_found_live_whatever_the_memory_of_its_trash_says() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());

    transport.push_response(200, listed(&[]));
    transport.push_response(
        200,
        listed(&[in_the_trash(
            &a_folder("big-id", "big", "root-folder"),
            true,
        )]),
    );
    let first = RemotePath::new("big/a.txt").expect("path");
    assert_eq!(
        provider.look_for_removal(&first, None).expect("look"),
        RemovalLook::Absent
    );

    // The user takes the folder out of the trash.
    transport.push_response(200, listed(&[a_folder("big-id", "big", "root-folder")]));
    transport.push_response(200, listed(&[a_file("b-id", "b.txt", "big-id")]));
    let second = RemotePath::new("big/b.txt").expect("path");
    let RemovalLook::Present(entry) = provider.look_for_removal(&second, None).expect("look")
    else {
        panic!("the memory of the trash never answers for a folder that is live");
    };
    assert_eq!(entry.id.as_deref(), Some("b-id"));
}

#[test]
fn a_look_for_a_removal_goes_through_a_marked_folder_and_the_restore_leaves_the_folder() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());

    // The look of the file comes before the look of its folder: both
    // carry the mark, and the folder above them is live.
    transport.push_response(200, listed(&[a_folder("sub-id", "sub", "root-folder")]));
    transport.push_response(200, listed(&[]));
    transport.push_response(
        200,
        listed(&[in_the_trash(
            &a_folder("inner-id", "inner", "sub-id"),
            false,
        )]),
    );
    transport.push_response(200, listed(&[]));
    transport.push_response(
        200,
        listed(&[in_the_trash(&a_file("x-id", "x.txt", "inner-id"), false)]),
    );
    let path = RemotePath::new("sub/inner/x.txt").expect("path");
    let look = provider.look_for_removal(&path, None).expect("look");
    assert!(
        matches!(&look, RemovalLook::Hidden(entry) if entry.id.as_deref() == Some("x-id")),
        "{look:?}"
    );

    // Drive brings a folder back with what a person put in the trash
    // in it: the folder stays there, and the caller tries again.
    let before = transport.recorded_requests().len();
    let refused = provider
        .restore_hidden(&path)
        .expect_err("a marked folder is not taken out of the trash");
    assert_eq!(refused.kind, ProviderErrorKind::Transient);
    assert_eq!(transport.recorded_requests().len(), before, "no request");
}

#[test]
fn a_look_for_a_removal_reads_every_page_and_goes_through_the_marked_entry_of_the_name() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());

    // The folder holds an old `kept.txt` that the user removed, and the
    // one that Drive left marked, on the next page.
    transport.push_response(200, listed(&[a_folder("sub-id", "sub", "root-folder")]));
    transport.push_response(200, listed(&[]));
    transport.push_response(
        200,
        format!(
            r#"{{"files":[{}],"nextPageToken":"page-2"}}"#,
            in_the_trash(&a_file("old-id", "kept.txt", "sub-id"), true)
        ),
    );
    transport.push_response(
        200,
        listed(&[in_the_trash(
            &a_file("kept-id", "kept.txt", "sub-id"),
            false,
        )]),
    );
    let look = provider
        .look_for_removal(&RemotePath::new("sub/kept.txt").expect("path"), None)
        .expect("look");
    assert!(
        matches!(&look, RemovalLook::Hidden(entry) if entry.id.as_deref() == Some("kept-id")),
        "{look:?}"
    );
    let second_page = transport
        .recorded_requests()
        .pop()
        .expect("the second page");
    assert!(
        second_page.url.contains("pageToken=page-2"),
        "{}",
        second_page.url
    );
}

/// A page can be empty and not be the last. A caller that stops saves the
/// requests for the pages after it.
#[test]
fn an_account_keeps_the_contract_of_pages() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let before = transport.recorded_requests().len();
    let page =
        |files: &str, next: &str| format!(r#"{{"files":[{files}],"nextPageToken":"{next}"}}"#);
    let first = page(&a_file("a-id", "a.txt", "root-folder"), "page-2");
    for _ in 0..2 {
        transport.push_response(200, first.clone());
        transport.push_response(200, page("", "page-3"));
        transport.push_response(200, listed(&[a_file("b-id", "b.txt", "root-folder")]));
    }
    transport.push_response(200, first);
    transport.push_response(200, listed(&[]));
    let gone = RemotePath::new("gone").expect("path");
    crate::tests::contract_of_pages(&provider, &RemotePath::root(), &gone);
    assert_eq!(transport.recorded_requests().len() - before, 8);
}

/// Three files have one name, and the one that syncs, which was made first,
/// is on the second page. A listing that stops before that page does not
/// know it, and leaves the report to one that reads everything.
#[test]
fn a_listing_that_stops_early_reports_no_second_file_of_a_name() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let x = |id: &str, day: u32| {
        let made = format!("2026-12-0{day}T12:00:00.000Z");
        let file = a_file(id, "x.txt", "root-folder").replace("00ff", &format!("00f{day}"));
        made_at(&file, &made)
    };
    let first_page = format!(
        r#"{{"files":[{},{}],"nextPageToken":"page-2"}}"#,
        x("second-id", 2),
        x("third-id", 3)
    );
    crate::logging::seen::take_warnings();

    transport.push_response(200, first_page.clone());
    let ended = provider.enumerate_pages(&RemotePath::root(), &mut |_| false);
    assert_eq!(ended, Ok(false));
    assert_eq!(crate::logging::seen::take_warnings(), Vec::<String>::new());

    transport.push_response(200, first_page);
    transport.push_response(200, listed(&[x("first-id", 1)]));
    let entries = provider.enumerate(&RemotePath::root()).expect("list");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id.as_deref(), Some("first-id"));
    let warnings = crate::logging::seen::take_warnings();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    for line in warnings {
        assert!(line.contains("path=x"), "{line}");
        assert_eq!(vapor_shared::logging::given_out::find(&line), None);
    }
}

/// An entry of a listing, made by Drive at `made`.
fn made_at(entry: &str, made: &str) -> String {
    let open = entry.strip_suffix('}').expect("an object");
    format!(r#"{open},"createdTime":"{made}"}}"#)
}

#[test]
fn a_look_for_a_removal_goes_only_through_an_entry_that_a_lookup_would_take() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());

    // Drive matches the name in any case. A Google Doc and an entry of
    // another spelling are no object of the path.
    transport.push_response(200, listed(&[a_folder("sub-id", "sub", "root-folder")]));
    transport.push_response(200, listed(&[]));
    let doc = r#"{"id":"doc-id","name":"kept.txt","mimeType":"application/vnd.google-apps.document","parents":["sub-id"]}"#;
    transport.push_response(
        200,
        listed(&[
            in_the_trash(&a_file("other-id", "Kept.txt", "sub-id"), false),
            in_the_trash(doc, false),
        ]),
    );
    assert_eq!(
        provider
            .look_for_removal(&RemotePath::new("sub/kept.txt").expect("path"), None)
            .expect("look"),
        RemovalLook::Absent
    );

    // A name above the last one takes a folder only.
    transport.push_response(200, listed(&[a_folder("sub-id", "sub", "root-folder")]));
    transport.push_response(200, listed(&[]));
    transport.push_response(
        200,
        listed(&[in_the_trash(&a_file("file-id", "inner", "sub-id"), false)]),
    );
    assert_eq!(
        provider
            .look_for_removal(&RemotePath::new("sub/inner/x.txt").expect("path"), None)
            .expect("look"),
        RemovalLook::Absent
    );

    // Of two marked entries of the name, the look takes the one that a
    // live lookup would take: the one that Drive made first.
    transport.push_response(200, listed(&[a_folder("sub-id", "sub", "root-folder")]));
    transport.push_response(200, listed(&[]));
    transport.push_response(
        200,
        listed(&[
            made_at(
                &in_the_trash(&a_file("later-id", "kept.txt", "sub-id"), false),
                "2026-12-02T10:00:00.000Z",
            ),
            made_at(
                &in_the_trash(&a_file("first-id", "kept.txt", "sub-id"), false),
                "2026-12-01T10:00:00.000Z",
            ),
        ]),
    );
    let look = provider
        .look_for_removal(&RemotePath::new("sub/kept.txt").expect("path"), None)
        .expect("look");
    assert!(
        matches!(&look, RemovalLook::Hidden(entry) if entry.id.as_deref() == Some("first-id")),
        "{look:?}"
    );
}

/// A provider that polled its feed once, and knows `x.txt` in the cloud
/// root as the file `x-id`.
fn provider_that_knows_x(transport: &Arc<ScriptedHttpTransport>) -> GoogleDriveProvider {
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, r#"{"startPageToken":"token-1"}"#);
    provider.poll_changes(None, 100).expect("baseline");
    transport.push_response(
        200,
        format!(
            r#"{{"newStartPageToken":"token-2","changes":[{{"fileId":"x-id","file":{}}}]}}"#,
            a_file("x-id", "x.txt", "root-folder")
        ),
    );
    provider.poll_changes(Some("token-1"), 100).expect("poll");
    provider
}

/// The feed reports that `x-id` went to the trash, by a request of its
/// own when `by_request`.
fn feed_reports_x_in_the_trash(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    by_request: bool,
) {
    transport.push_response(
        200,
        format!(
            r#"{{"newStartPageToken":"token-3","changes":[{{"fileId":"x-id","file":{}}}]}}"#,
            in_the_trash(&a_file("x-id", "x.txt", "root-folder"), by_request)
        ),
    );
    let ChangesPoll::Page(page) = provider.poll_changes(Some("token-2"), 100).expect("poll") else {
        panic!("a page");
    };
    assert_eq!(page.changes.len(), 1);
    assert_eq!(page.changes[0].kind, RemoteChangeKind::Removed);
}

/// The requests of a look for `x.txt`, with the answers in `answers`.
fn look_for_x(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    answers: &[String],
) -> (RemovalLook, Vec<String>) {
    let before = transport.recorded_requests().len();
    for answer in answers {
        transport.push_response(200, answer.clone());
    }
    let look = provider
        .look_for_removal(&RemotePath::new("x.txt").expect("path"), None)
        .expect("look");
    let asked = transport
        .recorded_requests()
        .split_off(before)
        .into_iter()
        .map(|request| {
            assert_eq!(request.method, "GET", "a look writes nothing");
            decoded(&request.url)
        })
        .collect();
    (look, asked)
}

fn queries_the_trash(asked: &[String]) -> bool {
    asked.iter().any(|url| url.contains("trashed = true"))
}

#[test]
fn the_feed_asks_for_the_mark_of_a_request_in_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    provider_that_knows_x(&transport);
    let polls: Vec<String> = transport
        .recorded_requests()
        .into_iter()
        .map(|request| decoded(&request.url))
        .filter(|url| url.contains("/changes?"))
        .collect();
    assert!(!polls.is_empty());
    assert!(
        polls.iter().all(|url| url.contains("explicitlyTrashed")),
        "{polls:?}"
    );
}

#[test]
fn a_file_that_a_person_put_in_the_trash_costs_its_look_no_query_for_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_x(&transport);
    feed_reports_x_in_the_trash(&provider, &transport, true);

    let (look, asked) = look_for_x(&provider, &transport, &[listed(&[])]);
    assert_eq!(look, RemovalLook::Absent);
    assert_eq!(asked.len(), 1, "the live question only: {asked:?}");
}

#[test]
fn the_note_of_the_feed_says_nothing_of_another_file() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_x(&transport);
    feed_reports_x_in_the_trash(&provider, &transport, true);
    let path = RemotePath::new("x.txt").expect("path");

    // The file of the caller had the name too, and somebody gave it another one.
    let other = a_file("other-id", "y.txt", "root-folder");
    for answer in [listed(&[]), other.clone(), listed(&[other])] {
        transport.push_response(200, answer);
    }
    let look = provider.look_for_removal(&path, Some("other-id"));
    let its_place = RemotePath::new("y.txt").expect("path");
    assert_eq!(look.expect("look"), RemovalLook::Moved(its_place));

    transport.push_response(200, listed(&[]));
    let look = provider.look_for_removal(&path, Some("x-id"));
    assert_eq!(look.expect("look"), RemovalLook::Absent);
}

#[test]
fn a_file_that_went_to_the_trash_with_its_folder_costs_its_look_the_query_for_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_x(&transport);
    feed_reports_x_in_the_trash(&provider, &transport, false);

    let (look, asked) = look_for_x(
        &provider,
        &transport,
        &[
            listed(&[]),
            listed(&[in_the_trash(&a_file("x-id", "x.txt", "root-folder"), false)]),
        ],
    );
    assert!(matches!(look, RemovalLook::Hidden(_)), "{look:?}");
    assert!(queries_the_trash(&asked), "{asked:?}");
}

#[test]
fn a_file_that_a_person_took_back_after_the_poll_is_present() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_x(&transport);
    feed_reports_x_in_the_trash(&provider, &transport, true);

    let (look, asked) = look_for_x(
        &provider,
        &transport,
        &[listed(&[a_file("x-id", "x.txt", "root-folder")])],
    );
    assert!(
        matches!(&look, RemovalLook::Present(entry) if entry.id.as_deref() == Some("x-id")),
        "the note of the feed never answers for a live file: {look:?}"
    );
    assert_eq!(asked.len(), 1);
}

#[test]
fn the_note_of_the_feed_answers_one_look_for_a_name_that_two_files_share() {
    // Two files are named `x.txt` in one folder. The path stands for
    // `x-id`, which a person put in the trash. The other one carries a
    // mark that Drive left, and the feed said nothing about it.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_x(&transport);
    feed_reports_x_in_the_trash(&provider, &transport, true);

    let (look, asked) = look_for_x(&provider, &transport, &[listed(&[])]);
    assert_eq!(
        look,
        RemovalLook::Absent,
        "the file of the path went by a request: the note answers"
    );
    assert!(!queries_the_trash(&asked), "{asked:?}");

    let (look, asked) = look_for_x(
        &provider,
        &transport,
        &[
            listed(&[]),
            listed(&[
                in_the_trash(&a_file("x-id", "x.txt", "root-folder"), true),
                in_the_trash(&a_file("other-id", "x.txt", "root-folder"), false),
            ]),
        ],
    );
    assert!(queries_the_trash(&asked), "a note answers one look");
    assert!(
        matches!(&look, RemovalLook::Hidden(entry) if entry.id.as_deref() == Some("other-id")),
        "{look:?}"
    );
}

#[test]
fn a_new_start_of_the_feed_ends_every_note_of_the_trash() {
    let marked = || listed(&[in_the_trash(&a_file("x-id", "x.txt", "root-folder"), true)]);

    // Drive refuses the cursor: the changes since it are lost.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_x(&transport);
    feed_reports_x_in_the_trash(&provider, &transport, true);
    transport.push_response(410, r#"{"error":{"code":410,"message":"Gone"}}"#);
    assert!(matches!(
        provider.poll_changes(Some("token-3"), 100).expect("poll"),
        ChangesPoll::CursorExpired
    ));
    let (_, asked) = look_for_x(&provider, &transport, &[listed(&[]), marked()]);
    assert!(queries_the_trash(&asked), "{asked:?}");

    // The feed starts at a new cursor.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_knows_x(&transport);
    feed_reports_x_in_the_trash(&provider, &transport, true);
    transport.push_response(200, r#"{"startPageToken":"token-9"}"#);
    provider.poll_changes(None, 100).expect("baseline");
    let (_, asked) = look_for_x(&provider, &transport, &[listed(&[]), marked()]);
    assert!(queries_the_trash(&asked), "{asked:?}");
}

#[test]
fn every_note_of_the_trash_goes_at_the_cap() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport);
    for index in 0..TRASH_NOTES_MAX {
        provider.note_trashed_by_request(
            ("folder-id".to_string(), format!("{index}.txt")),
            TrashNote::Reported(format!("id-{index}")),
        );
    }
    let count = || provider.trashed_by_request.lock().expect("notes").len();
    assert_eq!(count(), TRASH_NOTES_MAX);
    provider.note_trashed_by_request(
        ("folder-id".to_string(), "one-more.txt".to_string()),
        TrashNote::Reported("id-one-more".to_string()),
    );
    assert_eq!(count(), 1);
}

#[test]
fn a_read_that_gave_no_cursor_leaves_the_walk_of_its_folders_owed() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let entry = folder_entry_made("trip", "Trip", "root-folder", SystemTime::now());
    // Drive answers with the entry of `Trip` and no cursor: the poll
    // fails, and the engine keeps its cursor.
    transport.push_response(200, format!(r#"{{"changes":[{entry}]}}"#));
    assert!(provider.poll_changes(Some("token"), 100).is_err());
    // The engine reads from the same cursor again. Nothing walked
    // `Trip` yet.
    assert_eq!(
        poll_the_feed_from(&provider, &transport, "token", &entry, &[]),
        vec![("Trip".to_string(), RemoteChangeKind::FolderMoved)]
    );
}

#[test]
fn a_page_that_the_engine_did_not_take_gives_the_walk_of_its_folders_again() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let entry = folder_entry_made("trip", "Trip", "root-folder", SystemTime::now());
    let walk_of_trip = vec![("Trip".to_string(), RemoteChangeKind::FolderMoved)];
    assert_eq!(
        poll_the_feed_from(&provider, &transport, "token", &entry, &[]),
        walk_of_trip
    );
    // The engine did not take the page (a write of its state failed
    // before it saved the cursor): it reads from the same cursor again.
    assert_eq!(
        poll_the_feed_from(&provider, &transport, "token", &entry, &[]),
        walk_of_trip
    );
    // It took that page: the entry from the cursor that the page gave
    // is the echo of a folder that the engine has.
    assert_eq!(
        poll_the_feed_from(&provider, &transport, "token+", &entry, &[]),
        Vec::<(String, RemoteChangeKind)>::new()
    );
}

#[test]
fn a_quiet_read_that_keeps_the_cursor_drops_no_record_of_a_page_the_engine_took() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let entry = folder_entry_made("trip", "Trip", "root-folder", SystemTime::now());
    assert_eq!(
        poll_the_feed_from(&provider, &transport, "token", &entry, &[]),
        vec![("Trip".to_string(), RemoteChangeKind::FolderMoved)]
    );
    // The engine took the page and reads from `token+`. Nothing changed
    // in Drive, so the feed gives the same cursor back, two times.
    for _ in 0..2 {
        transport.push_response(200, r#"{"newStartPageToken":"token+","changes":[]}"#);
        match provider.poll_changes(Some("token+"), 100).expect("poll") {
            ChangesPoll::Page(page) => assert!(page.changes.is_empty()),
            other => panic!("expected a page, got {other:?}"),
        }
    }
    // The entry that comes late is still the echo of a folder that the
    // engine has.
    assert_eq!(
        poll_the_feed_from(&provider, &transport, "token+", &entry, &[]),
        Vec::<(String, RemoteChangeKind)>::new()
    );
}
