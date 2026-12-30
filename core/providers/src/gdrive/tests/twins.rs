//! One object for a name that two devices made at the same moment
//! (`gdrive::twins`), over the scripted transport.

use std::sync::LazyLock;

use super::*;
use crate::http::HttpRequest;

/// Two times that Drive gives two objects, a minute apart and both
/// of the last minutes: such a pair is young, whatever the day of the
/// run.
static FIRST: LazyLock<String> = LazyLock::new(|| made_ago(120));
static LATER: LazyLock<String> = LazyLock::new(|| made_ago(60));
/// A time long before those: an object of that time is one that a
/// listing can have asked the user about.
static LONG_AGO: LazyLock<String> = LazyLock::new(|| made_ago(86_400));
const ROOT: &str = "root-folder";

/// A provider whose checks run at the first poll after a create, as
/// they do outside a test.
fn checking_provider(transport: &Arc<ScriptedHttpTransport>) -> GoogleDriveProvider {
    let provider = ensured_provider(transport.clone());
    check_at_the_next_poll(&provider);
    provider
}

fn check_at_the_next_poll(provider: &GoogleDriveProvider) {
    provider.twins.lock().expect("lock").wait = Some(Duration::ZERO);
}

/// A file as a listing shows it.
fn file(id: &str, name: &str, parent: &str, content: &[u8], op_id: &str, made: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","mimeType":"text/plain","size":"{}","md5Checksum":"{}",
            "parents":["{parent}"],"appProperties":{{"vaporOpId":"{op_id}"}},"createdTime":"{made}"}}"#,
        content.len(),
        md5_hex_of_bytes(content)
    )
}

/// The same file in the trash, as the answer of the request that put
/// it there shows it.
fn file_in_the_trash(
    id: &str,
    name: &str,
    parent: &str,
    content: &[u8],
    op_id: &str,
    twin_of: &str,
) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","mimeType":"text/plain","size":"{}","md5Checksum":"{}",
            "parents":["{parent}"],"trashed":true,
            "appProperties":{{"vaporOpId":"{op_id}","vaporTwin":"{twin_of}"}}}}"#,
        content.len(),
        md5_hex_of_bytes(content)
    )
}

/// A folder as a listing shows it, with the token of the create that
/// made it.
fn folder(id: &str, name: &str, parent: &str, token: &str, made: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder",
            "parents":["{parent}"],"appProperties":{{"vaporMade":"{token}"}},"createdTime":"{made}"}}"#
    )
}

fn listed(objects: &[String]) -> String {
    format!(r#"{{"files":[{}]}}"#, objects.join(","))
}

fn nothing_listed() -> String {
    listed(&[])
}

/// The requests that the transport saw from the `from`-th on.
fn requests_from(transport: &ScriptedHttpTransport, from: usize) -> Vec<HttpRequest> {
    transport.recorded_requests().split_off(from)
}

fn body_of(request: &HttpRequest) -> serde_json::Value {
    serde_json::from_slice(&request.body).expect("a JSON body")
}

/// Uploads a new file whose folder the provider knows: `lookups`
/// answers the lookups of the path, and the create answers with `id`.
fn make_file(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    path: &str,
    content: &[u8],
    op_id: &str,
    id: &str,
    lookups: &[String],
) {
    for lookup in lookups {
        transport.push_response(200, lookup.clone());
    }
    transport.push_response(
        200,
        format!(
            r#"{{"id":"{id}","md5Checksum":"{}"}}"#,
            md5_hex_of_bytes(content)
        ),
    );
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("source");
    std::fs::write(&source, content).expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new(path).expect("path"),
            op_id: op_id.to_string(),
            precondition: RemotePrecondition::Absent,
        })
        .expect("session");
    match session.step(u64::MAX).expect("step") {
        TransferStep::Completed(outcome) => assert_eq!(outcome.remote_id.as_deref(), Some(id)),
        other => panic!("a small upload ends in one step, got {other:?}"),
    }
}

/// One changes poll. `answers` are for the requests that the checks
/// make before the feed is read, `feed` holds the entries of the feed,
/// and `after` answers what the provider asks about an entry. Every
/// answer must be used, and no request may go without one.
fn poll(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    answers: &[(u16, String)],
    feed: &str,
    after: &[String],
) -> Vec<(String, RemoteChangeKind)> {
    let before = transport.recorded_requests().len();
    for (status, answer) in answers {
        transport.push_response(*status, answer.clone());
    }
    let cursor = next_cursor(provider);
    transport.push_response(
        200,
        format!(r#"{{"newStartPageToken":"{cursor}+","changes":[{feed}]}}"#),
    );
    for answer in after {
        transport.push_response(200, answer.clone());
    }
    let changes = match provider.poll_changes(Some(&cursor), 100).expect("poll") {
        ChangesPoll::Page(page) => page
            .changes
            .into_iter()
            .map(|change| (change.path.as_str().to_string(), change.kind))
            .collect(),
        other => panic!("expected a page, got {other:?}"),
    };
    let sent = requests_from(transport, before);
    assert_eq!(
        sent.len(),
        answers.len() + 1 + after.len(),
        "the poll sent other requests than the test answers: {:#?}",
        sent.iter()
            .map(|request| format!("{} {}", request.method, request.url))
            .collect::<Vec<_>>()
    );
    changes
}

fn ok(answer: String) -> (u16, String) {
    (200, answer)
}

/// The records that the daemon holds after the changes that the
/// provider reported, given the ones it held before.
fn stored_after(provider: &GoogleDriveProvider, mut stored: Vec<String>) -> Vec<String> {
    for change in provider.take_follow_up_changes() {
        match change {
            FollowUpChange::Started(record) => stored.push(record),
            FollowUpChange::Finished(record) => stored.retain(|held| held != &record),
        }
    }
    stored
}

/// What a test of two files under `n.txt` starts from: this device
/// made the object `own_id`, and the daemon holds the record.
fn after_a_create(
    transport: &Arc<ScriptedHttpTransport>,
    own_id: &str,
) -> (GoogleDriveProvider, Vec<String>) {
    let provider = checking_provider(transport);
    make_file(
        &provider,
        transport,
        "n.txt",
        b"same bytes",
        "dev-x-op1",
        own_id,
        &[nothing_listed()],
    );
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 1, "one record for one create");
    (provider, stored)
}

fn own(id: &str, made: &str) -> String {
    file(id, "n.txt", ROOT, b"same bytes", "dev-x-op1", made)
}

fn theirs(id: &str, made: &str) -> String {
    file(id, "n.txt", ROOT, b"same bytes", "dev-y-op7", made)
}

fn own_in_the_trash(id: &str, twin_of: &str) -> String {
    file_in_the_trash(id, "n.txt", ROOT, b"same bytes", "dev-x-op1", twin_of)
}

#[test]
fn two_devices_that_make_one_new_file_end_with_one_object() {
    // The object that Drive made first keeps the name, whatever the
    // ids are. With one time for both, the lower id keeps it.
    for (own_id, their_id, own_made, their_made) in [
        ("x-own", "a-theirs", &LATER, &FIRST),
        ("a-own", "x-theirs", &LATER, &FIRST),
        ("x-own", "a-theirs", &FIRST, &FIRST),
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, stored) = after_a_create(&transport, own_id);
        let before = transport.recorded_requests().len();

        let changes = poll(
            &provider,
            &transport,
            &[
                // The name in its folder: two objects with one content.
                ok(listed(&[
                    own(own_id, own_made),
                    theirs(their_id, their_made),
                ])),
                // The own object goes to the trash, as the list showed it.
                ok(own_in_the_trash(own_id, their_id)),
                // The name again: the other object is there.
                ok(listed(&[theirs(their_id, their_made)])),
            ],
            "",
            &[],
        );

        let sent = requests_from(&transport, before);
        assert!(sent[0].url.contains("name%20%3D%20%27n.txt%27"));
        assert_eq!(sent[1].method, "PATCH");
        assert!(sent[1].url.contains(&format!("/files/{own_id}?")));
        assert_eq!(
            body_of(&sent[1]),
            serde_json::json!({"trashed": true, "appProperties": {"vaporTwin": their_id}}),
            "the trash of Drive, with the id of the object that keeps the name"
        );
        assert!(
            sent.iter().all(|request| request.method != "DELETE"),
            "nothing is deleted for good"
        );
        assert_eq!(
            changes,
            vec![(String::new(), RemoteChangeKind::FolderMoved)],
            "the engine walks the folder, and a listing gives it the id of the object at the path"
        );
        assert!(
            stored_after(&provider, stored).is_empty(),
            "the check ended, and the daemon forgets its record"
        );

        // The maps of the provider: the path is the other object.
        let lookups = transport.recorded_requests().len();
        transport.push_response(200, theirs(their_id, their_made));
        let stat = provider
            .stat(&RemotePath::new("n.txt").expect("path"))
            .expect("stat")
            .expect("present");
        assert_eq!(stat.id.as_deref(), Some(their_id));
        let sent = requests_from(&transport, lookups);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].url.contains(&format!("/files/{their_id}?")));

        // The feed reports the own object in the trash. That is no
        // removal of the path, and it costs no request.
        let changes = poll(
            &provider,
            &transport,
            &[],
            &format!(
                r#"{{"fileId":"{own_id}","file":{}}}"#,
                own_in_the_trash(own_id, their_id)
            ),
            &[],
        );
        assert!(
            changes.is_empty(),
            "the local file must not follow the object into the trash: {changes:?}"
        );
    }
}

#[test]
fn the_device_of_the_object_that_drive_made_first_removes_nothing() {
    for (own_id, their_id, own_made, their_made) in [
        ("x-own", "a-theirs", &FIRST, &LATER),
        ("a-own", "x-theirs", &FIRST, &FIRST),
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, stored) = after_a_create(&transport, own_id);
        let changes = poll(
            &provider,
            &transport,
            &[ok(listed(&[
                theirs(their_id, their_made),
                own(own_id, own_made),
            ]))],
            "",
            &[],
        );
        assert!(changes.is_empty());
        assert!(
            stored_after(&provider, stored).is_empty(),
            "the check ended"
        );
    }
}

#[test]
fn two_objects_with_other_content_stay_and_the_user_is_asked() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    let other = file(
        "a-theirs",
        "n.txt",
        ROOT,
        b"other bytes",
        "dev-y-op7",
        &FIRST,
    );
    let both = listed(&[own("x-own", &LATER), other]);

    // One read, and no request after it.
    let changes = poll(&provider, &transport, &[ok(both.clone())], "", &[]);
    assert!(changes.is_empty());
    assert!(
        stored_after(&provider, stored).is_empty(),
        "the check ended"
    );

    // The listing of the folder tells of the two at once: they were made a
    // moment ago, and they are not the same.
    transport.push_response(200, both);
    let listing = provider
        .enumerate_with_unsyncable(&RemotePath::root())
        .expect("listing");
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].id.as_deref(), Some("a-theirs"));
    assert_eq!(listing.twins.len(), 1);
    assert_eq!(listing.twins[0].name, "n.txt");
    assert!(!listing.twins[0].are_equal());
}

#[test]
fn a_file_against_a_folder_of_its_name_is_not_taken_out() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    let changes = poll(
        &provider,
        &transport,
        &[ok(listed(&[
            own("x-own", &LATER),
            folder("a-theirs", "n.txt", ROOT, "token-y", &FIRST),
        ]))],
        "",
        &[],
    );
    assert!(changes.is_empty());
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn an_object_that_changed_since_its_create_is_not_taken_out() {
    // A later upload of this device wrote the object again (another
    // tag), a move tagged it, or it holds other bytes: it is not the
    // object of the create any more.
    let written_again = file("x-own", "n.txt", ROOT, b"same bytes", "dev-x-op2", &LATER);
    let other_bytes = file("x-own", "n.txt", ROOT, b"edited", "dev-x-op1", &LATER);
    let moved = format!(
        r#"{{"id":"x-own","name":"n.txt","mimeType":"text/plain","size":"10","md5Checksum":"{}",
            "parents":["{ROOT}"],"createdTime":"{}",
            "appProperties":{{"vaporOpId":"dev-x-op1","vaporMoved":"{}"}}}}"#,
        md5_hex_of_bytes(b"same bytes"),
        *LATER,
        moved_mark("dev-x-op1")
    );
    for own_now in [written_again, other_bytes, moved] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, stored) = after_a_create(&transport, "x-own");
        let before = transport.recorded_requests().len();
        let changes = poll(
            &provider,
            &transport,
            &[
                ok(listed(&[own_now.clone(), theirs("a-theirs", &FIRST)])),
                // The object of the create is not under the name as
                // the create left it. A read by its id says that it is
                // not in the trash by a removal of this device either.
                ok(own_now),
            ],
            "",
            &[],
        );
        assert!(changes.is_empty());
        let sent = requests_from(&transport, before);
        assert!(sent[1].url.contains("/files/x-own?"));
        assert!(sent.iter().all(|request| request.method == "GET"));
        assert!(stored_after(&provider, stored).is_empty());
    }
}

#[test]
fn one_writer_pays_one_listing_for_the_creates_of_one_folder() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);

    // One create: the lookup of the name and the request that makes
    // the file, as before the check existed.
    let before = transport.recorded_requests().len();
    make_file(
        &provider,
        &transport,
        "one.txt",
        b"1",
        "dev-x-op1",
        "id-one",
        &[nothing_listed()],
    );
    assert_eq!(requests_from(&transport, before).len(), 2);

    // Its check: one read of the name, and the read of the feed.
    let before = transport.recorded_requests().len();
    let alone = file("id-one", "one.txt", ROOT, b"1", "dev-x-op1", &FIRST);
    assert!(poll(&provider, &transport, &[ok(listed(&[alone]))], "", &[]).is_empty());
    let sent = requests_from(&transport, before);
    assert!(sent[0].url.contains("name%20%3D%20%27one.txt%27"));
    assert!(sent[0].url.contains("pageSize=100"));
    // A poll with nothing to check sends the read of the feed only.
    assert!(poll(&provider, &transport, &[], "", &[]).is_empty());

    // Three creates in one folder share one listing of that folder.
    let mut objects = Vec::new();
    for (index, name) in ["a.txt", "b.txt", "c.txt"].into_iter().enumerate() {
        let op_id = format!("dev-x-op{}", index + 2);
        let id = format!("id-{name}");
        make_file(
            &provider,
            &transport,
            name,
            name.as_bytes(),
            &op_id,
            &id,
            &[nothing_listed()],
        );
        objects.push(file(&id, name, ROOT, name.as_bytes(), &op_id, &FIRST));
    }
    let stored = stored_after(&provider, Vec::new());
    let before = transport.recorded_requests().len();
    assert!(poll(&provider, &transport, &[ok(listed(&objects))], "", &[]).is_empty());
    let sent = requests_from(&transport, before);
    assert!(
        !sent[0].url.contains("name%20%3D") && sent[0].url.contains("pageSize=1000"),
        "one listing of the folder for the three names: {}",
        sent[0].url
    );
    assert!(
        stored_after(&provider, stored).is_empty(),
        "every check ended"
    );
}

#[test]
fn a_folder_that_no_page_holds_is_read_name_by_name() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    let mut objects = Vec::new();
    for (index, name) in ["a.txt", "b.txt"].into_iter().enumerate() {
        let op_id = format!("dev-x-op{index}");
        make_file(
            &provider,
            &transport,
            name,
            name.as_bytes(),
            &op_id,
            name,
            &[nothing_listed()],
        );
        objects.push(file(name, name, ROOT, name.as_bytes(), &op_id, &FIRST));
    }
    let stored = stored_after(&provider, Vec::new());
    let first_page = format!(
        r#"{{"nextPageToken":"more","files":[{}]}}"#,
        objects.join(",")
    );
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(first_page),
            ok(listed(&objects[..1])),
            ok(listed(&objects[1..])),
        ],
        "",
        &[],
    );
    assert!(changes.is_empty());
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_read_that_fails_takes_nothing_out_and_the_check_runs_again() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    let both = listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)]);

    // The read of the name fails.
    let before = transport.recorded_requests().len();
    assert!(poll(&provider, &transport, &[(500, String::new())], "", &[]).is_empty());
    assert!(
        requests_from(&transport, before)
            .iter()
            .all(|request| request.method == "GET"),
        "nothing was written"
    );
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 1, "the check is still owed");

    // The request that takes the object out fails.
    assert!(
        poll(
            &provider,
            &transport,
            &[ok(both.clone()), (500, String::new())],
            "",
            &[]
        )
        .is_empty()
    );
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 1, "the check is still owed");

    // The next poll does the whole check again.
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(both),
            ok(own_in_the_trash("x-own", "a-theirs")),
            ok(listed(&[theirs("a-theirs", &FIRST)])),
        ],
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn an_object_that_changed_between_the_read_and_the_removal_comes_back() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    let before = transport.recorded_requests().len();
    // The answer of the request shows the object as it went: another
    // program wrote it after the list was read.
    let went_with_other_bytes =
        file_in_the_trash("x-own", "n.txt", ROOT, b"an edit", "dev-x-op1", "a-theirs");
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
            ok(went_with_other_bytes),
            ok(r#"{"id":"x-own","trashed":false}"#.to_string()),
        ],
        "",
        &[],
    );
    assert!(changes.is_empty(), "the path names what it named");
    let sent = requests_from(&transport, before);
    assert_eq!(sent[2].method, "PATCH");
    assert_eq!(
        body_of(&sent[2]),
        serde_json::json!({"trashed": false, "appProperties": {"vaporTwin": null}}),
        "out of the trash, and the mark off"
    );
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn an_object_whose_other_one_is_gone_after_the_removal_comes_back() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
            ok(own_in_the_trash("x-own", "a-theirs")),
            // The name again: the other object went to the trash in
            // that moment.
            ok(nothing_listed()),
            ok(r#"{"id":"x-own","trashed":false}"#.to_string()),
        ],
        "",
        &[],
    );
    assert!(changes.is_empty());
    let sent = requests_from(&transport, before);
    assert!(sent[3].url.contains("/files/x-own?"));
    assert_eq!(body_of(&sent[3])["trashed"], false);
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_read_after_the_removal_that_fails_is_made_at_the_next_poll() {
    for other_is_there in [true, false] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, stored) = after_a_create(&transport, "x-own");
        let changes = poll(
            &provider,
            &transport,
            &[
                ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
                ok(own_in_the_trash("x-own", "a-theirs")),
                (500, String::new()),
            ],
            "",
            &[],
        );
        assert!(changes.is_empty());
        let stored = stored_after(&provider, stored);
        assert_eq!(stored.len(), 1, "the read is still owed");

        // The next poll finds the own object in the trash with its
        // mark, and reads the object that the mark names.
        let before = transport.recorded_requests().len();
        if other_is_there {
            let changes = poll(
                &provider,
                &transport,
                &[
                    ok(listed(&[theirs("a-theirs", &FIRST)])),
                    ok(own_in_the_trash("x-own", "a-theirs")),
                    ok(theirs("a-theirs", &FIRST)),
                ],
                "",
                &[],
            );
            assert_eq!(
                changes,
                vec![(String::new(), RemoteChangeKind::FolderMoved)]
            );
            let sent = requests_from(&transport, before);
            assert!(sent[2].url.contains("/files/a-theirs?"));
        } else {
            let changes = poll(
                &provider,
                &transport,
                &[
                    ok(nothing_listed()),
                    ok(own_in_the_trash("x-own", "a-theirs")),
                    (404, String::new()),
                    ok(r#"{"id":"x-own","trashed":false}"#.to_string()),
                ],
                "",
                &[],
            );
            assert!(changes.is_empty());
            let sent = requests_from(&transport, before);
            assert!(sent[3].url.contains("/files/x-own?"));
            assert_eq!(body_of(&sent[3])["trashed"], false);
        }
        assert!(stored_after(&provider, stored).is_empty());
    }
}

#[test]
fn a_removal_whose_answer_did_not_come_is_finished_by_a_read_of_the_object() {
    // The request that puts the own object in the trash can land with
    // no answer. Its answer is the check of the object as it went, so
    // the record of the check stays, and the next poll reads the
    // object in the trash.
    for went_as_listed in [true, false] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, stored) = after_a_create(&transport, "x-own");
        transport.push_response(
            200,
            listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)]),
        );
        transport.push_transport_error("the connection broke");
        transport.push_response(200, r#"{"newStartPageToken":"next","changes":[]}"#);
        provider.poll_changes(Some("token"), 100).expect("poll");
        let stored = stored_after(&provider, stored);
        assert_eq!(stored.len(), 1, "no answer was compared: the check stays");

        let before = transport.recorded_requests().len();
        if went_as_listed {
            let changes = poll(
                &provider,
                &transport,
                &[
                    ok(listed(&[theirs("a-theirs", &FIRST)])),
                    ok(own_in_the_trash("x-own", "a-theirs")),
                    ok(theirs("a-theirs", &FIRST)),
                ],
                "",
                &[],
            );
            assert_eq!(
                changes,
                vec![(String::new(), RemoteChangeKind::FolderMoved)]
            );
            assert!(
                requests_from(&transport, before)
                    .iter()
                    .all(|request| request.method == "GET"),
                "the object stays in the trash, and nothing more is written"
            );
        } else {
            // Another program wrote the object before the request
            // landed. It went with bytes that nobody compared, and the
            // mark hides it from every device: it comes back.
            let went_with_other_bytes =
                file_in_the_trash("x-own", "n.txt", ROOT, b"an edit", "dev-x-op1", "a-theirs");
            let changes = poll(
                &provider,
                &transport,
                &[
                    ok(listed(&[theirs("a-theirs", &FIRST)])),
                    ok(went_with_other_bytes),
                    ok(r#"{"id":"x-own","trashed":false}"#.to_string()),
                ],
                "",
                &[],
            );
            assert!(changes.is_empty());
            let sent = requests_from(&transport, before);
            assert!(sent[2].url.contains("/files/x-own?"));
            assert_eq!(
                body_of(&sent[2]),
                serde_json::json!({"trashed": false, "appProperties": {"vaporTwin": null}}),
                "out of the trash and the mark off, in one request"
            );
        }
        assert!(stored_after(&provider, stored).is_empty());
    }
}

#[test]
fn a_way_back_that_fails_one_time_is_tried_again() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    let went_with_other_bytes =
        file_in_the_trash("x-own", "n.txt", ROOT, b"an edit", "dev-x-op1", "a-theirs");
    // The object went with other bytes than the list showed, and the
    // request that takes it back out of the trash fails.
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
            ok(went_with_other_bytes.clone()),
            (500, String::new()),
        ],
        "",
        &[],
    );
    assert!(changes.is_empty());
    let stored = stored_after(&provider, stored);
    assert_eq!(
        stored.len(),
        1,
        "the object is in the trash: the check stays"
    );

    // The next poll finds it there and takes it back.
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[theirs("a-theirs", &FIRST)])),
            ok(went_with_other_bytes),
            ok(r#"{"id":"x-own","trashed":false}"#.to_string()),
        ],
        "",
        &[],
    );
    assert!(changes.is_empty());
    let sent = requests_from(&transport, before);
    assert_eq!(sent[2].method, "PATCH");
    assert_eq!(body_of(&sent[2])["trashed"], false);
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn another_write_of_the_object_that_keeps_the_name_does_not_bring_the_own_one_back() {
    // The device of the first object saves again in the moment of the
    // removal. The own object was compared before it went, and its
    // bytes are the version that this save replaced: it stays in the
    // trash, and no question comes for a file that one device saved
    // two times.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    let written_since = file(
        "a-theirs",
        "n.txt",
        ROOT,
        b"a newer save",
        "dev-y-op8",
        &FIRST,
    );
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
            ok(own_in_the_trash("x-own", "a-theirs")),
            // The name again: the other object has it, with other
            // bytes by now.
            ok(listed(&[written_since])),
        ],
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    let writes = requests_from(&transport, before)
        .iter()
        .filter(|request| request.method != "GET")
        .count();
    assert_eq!(writes, 1, "the removal, and no way back");
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn an_other_object_that_left_the_name_brings_the_own_one_back() {
    // In the moment of the removal the other object got another name,
    // or another folder. The path would have no object, which reads as
    // a deletion on every device: the own object comes back.
    let renamed = theirs("a-theirs", &FIRST).replace(r#""name":"n.txt""#, r#""name":"m.txt""#);
    let moved_away = theirs("a-theirs", &FIRST)
        .replace(r#""parents":["root-folder"]"#, r#""parents":["elsewhere"]"#);
    for other_now in [renamed, moved_away] {
        // In the same poll: the name is read again, and the other
        // object is not under it.
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, stored) = after_a_create(&transport, "x-own");
        let before = transport.recorded_requests().len();
        let changes = poll(
            &provider,
            &transport,
            &[
                ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
                ok(own_in_the_trash("x-own", "a-theirs")),
                ok(nothing_listed()),
                ok(r#"{"id":"x-own","trashed":false}"#.to_string()),
            ],
            "",
            &[],
        );
        assert!(changes.is_empty());
        let sent = requests_from(&transport, before);
        assert_eq!(body_of(&sent[3])["trashed"], false);
        assert!(stored_after(&provider, stored.clone()).is_empty());
        drop(provider);

        // After a stop between the removal and that read: the own
        // object and the other one are read by their ids, and the
        // other one does not have the name.
        let provider = provider_after_a_stop(&transport, &stored);
        let answers = [
            ok(nothing_listed()),
            ok(own_in_the_trash("x-own", "a-theirs")),
            ok(other_now),
            ok(r#"{"id":"x-own","trashed":false}"#.to_string()),
        ];
        let before = transport.recorded_requests().len();
        let changes = poll(&provider, &transport, &answers, "", &[]);
        assert!(changes.is_empty());
        let sent = requests_from(&transport, before);
        assert!(sent[1].url.contains("/files/x-own?"));
        assert!(sent[2].url.contains("/files/a-theirs?"));
        assert!(sent[3].url.contains("/files/x-own?"));
        assert_eq!(body_of(&sent[3])["trashed"], false);
        assert!(stored_after(&provider, stored).is_empty());
    }
}

/// The next save of this device over the object `x-own`, which the
/// maps of the provider hold for `n.txt`. `answers` are for the
/// requests that the upload makes before it has a session.
fn save_again(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    answers: &[String],
) -> Result<Box<dyn TransferSession>, ProviderError> {
    for answer in answers {
        transport.push_response(200, answer.clone());
    }
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("source");
    std::fs::write(&source, b"a newer save").expect("seed");
    provider.begin_upload(UploadRequest {
        folder_known: None,
        planned_hash: planned_hash(&source),
        local_source: source,
        remote_path: RemotePath::new("n.txt").expect("path"),
        op_id: "dev-x-op2".to_string(),
        precondition: RemotePrecondition::HashEquals(md5_hex_of_bytes(b"same bytes")),
    })
}

/// A provider whose maps hold its own new object for `n.txt`: a lookup
/// bound it before Drive showed any other one.
fn after_a_create_and_a_lookup(
    transport: &Arc<ScriptedHttpTransport>,
) -> (GoogleDriveProvider, Vec<String>) {
    let (provider, stored) = after_a_create(transport, "x-own");
    transport.push_response(200, listed(&[own("x-own", &LATER)]));
    provider
        .stat(&RemotePath::new("n.txt").expect("path"))
        .expect("stat")
        .expect("present");
    (provider, stored)
}

#[test]
fn an_upload_into_the_later_object_and_its_removal_never_run_at_the_same_time() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create_and_a_lookup(&transport);
    // The next save of this device writes over that object: Drive
    // shows it alone under the name when the upload asks.
    let alone = listed(&[own("x-own", &LATER)]);
    let session = save_again(
        &provider,
        &transport,
        &[own("x-own", &LATER), alone.clone(), alone],
    )
    .expect("session");

    // While that upload is on its way, the object stays.
    let both = listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)]);
    let before = transport.recorded_requests().len();
    assert!(poll(&provider, &transport, &[ok(both)], "", &[]).is_empty());
    assert!(
        requests_from(&transport, before)
            .iter()
            .all(|request| request.method == "GET"),
        "the object that an upload writes into is not taken out"
    );
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 1, "the check asks again later");

    // That upload ended and wrote nothing: the check runs.
    drop(session);
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
            ok(own_in_the_trash("x-own", "a-theirs")),
            ok(listed(&[theirs("a-theirs", &FIRST)])),
        ],
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_save_before_the_check_writes_over_the_object_that_keeps_the_name() {
    // The user saves the file again before the check of its create
    // ran, and another device made the name first. A save into the own
    // object would be in an object that no device syncs. The upload
    // settles the name first: the own object leaves, and the save goes
    // into the one that keeps the name.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create_and_a_lookup(&transport);
    let before = transport.recorded_requests().len();
    let mut session = save_again(
        &provider,
        &transport,
        &[
            // The lookup of the path: the object that the maps hold.
            own("x-own", &LATER),
            // The name: two objects with one content.
            listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)]),
            own_in_the_trash("x-own", "a-theirs"),
            listed(&[theirs("a-theirs", &FIRST)]),
            // The object that the name stands for now.
            listed(&[theirs("a-theirs", &FIRST)]),
        ],
    )
    .expect("session");
    let sent = requests_from(&transport, before);
    assert_eq!(sent[2].method, "PATCH");
    assert_eq!(body_of(&sent[2])["trashed"], true);
    assert!(
        stored_after(&provider, stored).is_empty(),
        "the check of the create ended with the removal"
    );

    // The save: the look before the commit, then the commit, both at
    // the object that keeps the name.
    transport.push_response(200, theirs("a-theirs", &FIRST));
    transport.push_response(
        200,
        format!(
            r#"{{"id":"a-theirs","md5Checksum":"{}"}}"#,
            md5_hex_of_bytes(b"a newer save")
        ),
    );
    let before = transport.recorded_requests().len();
    match session.step(u64::MAX).expect("step") {
        TransferStep::Completed(outcome) => {
            assert_eq!(outcome.remote_id.as_deref(), Some("a-theirs"))
        }
        other => panic!("a small upload ends in one step, got {other:?}"),
    }
    let sent = requests_from(&transport, before);
    assert_eq!(sent.len(), 2);
    assert!(sent[1].url.contains("/files/a-theirs?uploadType=multipart"));
}

#[test]
fn a_save_into_a_new_object_looks_at_its_name_again_before_the_commit() {
    // Drive shows the own object alone when the upload begins, so the
    // upload takes it as its target. Before the commit it looks again:
    // by then Drive shows the object that another device made first.
    // The upload ends with no write, and the next try settles the
    // name.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create_and_a_lookup(&transport);
    let alone = listed(&[own("x-own", &LATER)]);
    let mut session = save_again(
        &provider,
        &transport,
        &[own("x-own", &LATER), alone.clone(), alone],
    )
    .expect("session");
    transport.push_response(
        200,
        listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)]),
    );
    let before = transport.recorded_requests().len();
    let error = session
        .step(u64::MAX)
        .expect_err("the name is another object");
    assert_eq!(
        error.kind,
        ProviderErrorKind::Transient,
        "the upload is tried again, and no conflict copy is made"
    );
    let sent = requests_from(&transport, before);
    assert_eq!(sent.len(), 1, "no byte was written");
    assert_eq!(sent[0].method, "GET");
    drop(session);
    assert_eq!(
        stored_after(&provider, stored).len(),
        1,
        "the check of the create is still owed"
    );
}

#[test]
fn a_burst_is_worked_off_poll_by_poll_and_the_engine_walks_the_folder_one_time() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    let names: Vec<String> = (0..10).map(|index| format!("n{index}.txt")).collect();
    let op_id = |name: &str| format!("dev-x-{name}");
    let own = |name: &str| {
        file(
            &format!("x-{name}"),
            name,
            ROOT,
            name.as_bytes(),
            &op_id(name),
            &LATER,
        )
    };
    let theirs = |name: &str| {
        file(
            &format!("y-{name}"),
            name,
            ROOT,
            name.as_bytes(),
            "dev-y-op",
            &FIRST,
        )
    };
    let gone = |name: &str| {
        file_in_the_trash(
            &format!("x-{name}"),
            name,
            ROOT,
            name.as_bytes(),
            &op_id(name),
            &format!("y-{name}"),
        )
    };
    for name in &names {
        make_file(
            &provider,
            &transport,
            name,
            name.as_bytes(),
            &op_id(name),
            &format!("x-{name}"),
            &[nothing_listed()],
        );
    }
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 10);
    let everything: Vec<String> = names
        .iter()
        .flat_map(|name| [own(name), theirs(name)])
        .collect();
    let all_of_theirs: Vec<String> = names.iter().map(|name| theirs(name)).collect();

    // The first poll: one listing of the folder, then as many removals
    // as the poll may spend, and the listing after them. The walk of
    // the folder waits for the rest.
    let mut answers = vec![ok(listed(&everything))];
    answers.extend(names[..7].iter().map(|name| ok(gone(name))));
    answers.push(ok(listed(&all_of_theirs)));
    let before = transport.recorded_requests().len();
    let changes = poll(&provider, &transport, &answers, "", &[]);
    assert!(changes.is_empty(), "{changes:?}");
    let removals = requests_from(&transport, before)
        .iter()
        .filter(|request| request.method == "PATCH")
        .count();
    assert_eq!(removals, 7, "a poll stays quick");
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 3);

    // The second poll does the rest, and asks for one walk.
    let rest: Vec<String> = names[7..]
        .iter()
        .flat_map(|name| [own(name), theirs(name)])
        .chain(names[..7].iter().map(|name| theirs(name)))
        .collect();
    let mut answers = vec![ok(listed(&rest))];
    answers.extend(names[7..].iter().map(|name| ok(gone(name))));
    answers.push(ok(listed(&all_of_theirs)));
    let changes = poll(&provider, &transport, &answers, "", &[]);
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)],
        "one change stands for every path of the folder"
    );
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_create_that_drive_refused_leaves_no_record() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    transport.push_response(200, nothing_listed());
    transport.push_response(
        403,
        r#"{"error":{"errors":[{"reason":"insufficientFilePermissions"}]}}"#,
    );
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("source");
    std::fs::write(&source, b"same bytes").expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("n.txt").expect("path"),
            op_id: "dev-x-op1".to_string(),
            precondition: RemotePrecondition::Absent,
        })
        .expect("session");
    session.step(u64::MAX).expect_err("refused");
    drop(session);
    assert!(
        stored_after(&provider, Vec::new()).is_empty(),
        "the record of a create that made nothing ends with it"
    );
    assert!(poll(&provider, &transport, &[], "", &[]).is_empty());
}

#[test]
fn a_create_whose_answer_did_not_come_is_checked_all_the_same() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    transport.push_response(200, nothing_listed());
    transport.push_transport_error("the connection broke");
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("source");
    std::fs::write(&source, b"same bytes").expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("n.txt").expect("path"),
            op_id: "dev-x-op1".to_string(),
            precondition: RemotePrecondition::Absent,
        })
        .expect("session");
    session.step(u64::MAX).expect_err("no answer");
    drop(session);
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 1, "the create can have landed");

    // It landed: the object carries the tag of the upload, and the
    // other device made the name first.
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
            ok(own_in_the_trash("x-own", "a-theirs")),
            ok(listed(&[theirs("a-theirs", &FIRST)])),
        ],
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    assert!(stored_after(&provider, stored).is_empty());
}

/// What the daemon tells a provider when its own record holds the
/// upload `op_id` of `n.txt` and no index row records the path.
fn told_of_the_create(provider: &GoogleDriveProvider, op_id: &str) {
    provider.note_unrecorded_create(
        &RemotePath::new("n.txt").expect("path"),
        &md5_hex_of_bytes(b"same bytes"),
        op_id,
    );
}

#[test]
fn a_create_whose_record_a_kill_lost_is_checked_when_the_daemon_tells_of_it() {
    // A daemon that is killed in the tick of a create stores no record
    // of it, and the next run reads no name on its own.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _stored) = after_a_create(&transport, "x-own");
    drop(provider);
    let provider = provider_after_a_stop(&transport, &[]);
    check_at_the_next_poll(&provider);
    assert!(poll(&provider, &transport, &[], "", &[]).is_empty());

    // The daemon wrote the upload down before it went out. It tells
    // the provider when it looks at the path, and the check runs as
    // the one of a create of this run does.
    told_of_the_create(&provider, "dev-x-op1");
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 1, "the daemon stores the check: {stored:?}");
    assert!(
        !stored[0].contains("ya29") && !stored[0].contains("1//rt"),
        "no token in what the daemon stores: {}",
        stored[0]
    );
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
            ok(own_in_the_trash("x-own", "a-theirs")),
            ok(listed(&[theirs("a-theirs", &FIRST)])),
        ],
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    assert_eq!(requests_from(&transport, before)[1].method, "PATCH");
    assert!(stored_after(&provider, stored.clone()).is_empty());
    drop(provider);

    // The daemon stopped again before the poll: the check comes back
    // with its record, and the daemon that tells of the upload a
    // second time starts no second one.
    let provider = provider_after_a_stop(&transport, &stored);
    check_at_the_next_poll(&provider);
    told_of_the_create(&provider, "dev-x-op1");
    assert_eq!(stored_after(&provider, stored.clone()), stored);
}

#[test]
fn an_upload_that_made_no_object_ends_its_check_at_the_reads_of_the_name_and_of_its_trash() {
    // The daemon tells of every upload in its record, also of one that
    // failed before its commit. The name then holds the object of
    // another device, or nothing, and the trash under the name holds
    // no object of that upload.
    for named in [listed(&[theirs("a-theirs", &FIRST)]), nothing_listed()] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_after_a_stop(&transport, &[]);
        check_at_the_next_poll(&provider);
        told_of_the_create(&provider, "dev-x-op1");
        let stored = stored_after(&provider, Vec::new());
        assert_eq!(stored.len(), 1);
        // `poll` fails on a request that has no answer here: the read
        // of the name and the read of the trash under it are the only
        // ones.
        let before = transport.recorded_requests().len();
        let answers = [ok(named), ok(nothing_listed())];
        assert!(poll(&provider, &transport, &answers, "", &[]).is_empty());
        let sent = requests_from(&transport, before);
        assert!(
            sent[0].url.contains("false") && sent[1].url.contains("true"),
            "the name is read first, and the trash under it second: {} then {}",
            sent[0].url,
            sent[1].url
        );
        // Drive can still make it, and the feed tells of it then.
        assert_eq!(stored_after(&provider, stored).len(), 1);
        assert_eq!(provider.how_many_can_come_late(), 1);
    }
}

#[test]
fn a_removal_that_a_stop_cut_is_finished_for_a_create_that_the_daemon_told_of() {
    // The check of a told create put the own object in the trash, and
    // the daemon stopped before a tick stored the id of that object or
    // the end of the record. The record that comes back names no
    // object, and the name no longer shows the own one.
    let told_and_stopped = || {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_after_a_stop(&transport, &[]);
        told_of_the_create(&provider, "dev-x-op1");
        let stored = stored_after(&provider, Vec::new());
        assert_eq!(stored.len(), 1);
        drop(provider);
        let provider = provider_after_a_stop(&transport, &stored);
        check_at_the_next_poll(&provider);
        (transport, provider, stored)
    };

    // The other object still has the name: the own one stays in the
    // trash, and nothing is written.
    let (transport, provider, stored) = told_and_stopped();
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[theirs("a-theirs", &FIRST)])),
            ok(listed(&[own_in_the_trash("x-own", "a-theirs")])),
            ok(theirs("a-theirs", &FIRST)),
        ],
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    assert!(
        requests_from(&transport, before)
            .iter()
            .all(|request| request.method == "GET")
    );
    assert!(stored_after(&provider, stored).is_empty());

    // The other object left the name in that moment: the own object
    // comes back out of the trash, so the name stands for a file.
    let (transport, provider, stored) = told_and_stopped();
    let before = transport.recorded_requests().len();
    let other_in_the_trash =
        theirs("a-theirs", &FIRST).replace(r#""parents""#, r#""trashed":true,"parents""#);
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(nothing_listed()),
            ok(listed(&[own_in_the_trash("x-own", "a-theirs")])),
            ok(other_in_the_trash),
            ok(r#"{"id":"x-own","trashed":false}"#.to_string()),
        ],
        "",
        &[],
    );
    assert!(changes.is_empty());
    let sent = requests_from(&transport, before);
    assert_eq!(sent[3].method, "PATCH");
    assert_eq!(body_of(&sent[3])["trashed"], false);
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_record_of_four_uploads_costs_one_read_of_the_name_and_one_of_its_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_after_a_stop(&transport, &[]);
    check_at_the_next_poll(&provider);
    let uploads = ["dev-x-op1", "dev-x-op2", "dev-x-op3", "dev-x-op4"];
    for op_id in uploads {
        told_of_the_create(&provider, op_id);
    }
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 4, "one check for each upload: {stored:?}");
    // The first upload made the later object of two. The other three
    // made none: the trash under the name holds no object of theirs.
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
            ok(own_in_the_trash("x-own", "a-theirs")),
            ok(listed(&[own_in_the_trash("x-own", "a-theirs")])),
            ok(listed(&[theirs("a-theirs", &FIRST)])),
        ],
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    let sent = requests_from(&transport, before);
    assert_eq!(
        sent.iter()
            .filter(|request| request.method == "GET")
            .count(),
        4,
        "one read of the name and one of its trash for four uploads, the read after the \
         removal, and the feed"
    );
    // Three of the four made no object that anybody saw.
    assert_eq!(stored_after(&provider, stored).len(), 3);
    assert_eq!(provider.how_many_can_come_late(), 3);

    // The daemon tells of them again before the index records the
    // path: nothing is owed a second time, and the poll reads only the
    // feed.
    for op_id in uploads {
        told_of_the_create(&provider, op_id);
    }
    assert!(stored_after(&provider, Vec::new()).is_empty());
    assert!(poll(&provider, &transport, &[], "", &[]).is_empty());
}

#[test]
fn an_upload_of_this_run_is_no_news_when_the_daemon_tells_of_it() {
    // The create of this run left its own record, and its check is
    // owed or done. The upload that sent no create at all owes none.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    told_of_the_create(&provider, "dev-x-op1");
    assert_eq!(stored_after(&provider, stored.clone()), stored);

    transport.push_transport_error("the lookup of the name failed");
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("source");
    std::fs::write(&source, b"same bytes").expect("seed");
    let begun = provider.begin_upload(UploadRequest {
        folder_known: None,
        planned_hash: planned_hash(&source),
        local_source: source,
        remote_path: RemotePath::new("other.txt").expect("path"),
        op_id: "dev-x-op2".to_string(),
        precondition: RemotePrecondition::Absent,
    });
    assert!(begun.is_err(), "the upload sent no create");
    provider.note_unrecorded_create(
        &RemotePath::new("other.txt").expect("path"),
        &md5_hex_of_bytes(b"same bytes"),
        "dev-x-op2",
    );
    assert_eq!(stored_after(&provider, stored.clone()), stored);
}

#[test]
fn a_create_that_the_daemon_tells_of_in_a_folder_it_does_not_know_reads_the_folder_first() {
    let in_docs = |id: &str, op_id: &str, made: &str| {
        file(id, "n.txt", "docs-id", b"same bytes", op_id, made)
    };
    let tell = |provider: &GoogleDriveProvider| {
        provider.note_unrecorded_create(
            &RemotePath::new("docs/n.txt").expect("path"),
            &md5_hex_of_bytes(b"same bytes"),
            "dev-x-op1",
        );
    };

    // The folder is there: the poll reads its id by the path, and the
    // name in it after that.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_after_a_stop(&transport, &[]);
    check_at_the_next_poll(&provider);
    tell(&provider);
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 1);
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[folder("docs-id", "docs", ROOT, "", &LONG_AGO)])),
            ok(listed(&[
                in_docs("x-own", "dev-x-op1", &LATER),
                in_docs("a-theirs", "dev-y-op7", &FIRST),
            ])),
            ok(file_in_the_trash(
                "x-own",
                "n.txt",
                "docs-id",
                b"same bytes",
                "dev-x-op1",
                "a-theirs",
            )),
            ok(listed(&[in_docs("a-theirs", "dev-y-op7", &FIRST)])),
        ],
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![("docs".to_string(), RemoteChangeKind::FolderMoved)]
    );
    assert!(stored_after(&provider, stored).is_empty());

    // No folder is at the path: no object of the upload is under the
    // path, and the check ends with that read.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_after_a_stop(&transport, &[]);
    check_at_the_next_poll(&provider);
    tell(&provider);
    let stored = stored_after(&provider, Vec::new());
    assert!(poll(&provider, &transport, &[ok(nothing_listed())], "", &[]).is_empty());
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_check_that_a_stopped_daemon_left_runs_after_the_start() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    assert!(
        !stored[0].contains("ya29") && !stored[0].contains("1//rt"),
        "no token in what the daemon stores: {}",
        stored[0]
    );
    // The daemon stops before a poll made the check.
    drop(provider);

    let provider = provider_after_a_stop(&transport, &stored);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
            ok(own_in_the_trash("x-own", "a-theirs")),
            ok(listed(&[theirs("a-theirs", &FIRST)])),
        ],
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    assert_eq!(requests_from(&transport, before)[1].method, "PATCH");
    assert!(stored_after(&provider, stored.clone()).is_empty());
    drop(provider);

    // A daemon that stopped after the removal, before it compared the
    // answer or stored the end of the record, finishes the removal:
    // it reads the own object in the trash and the object that keeps
    // the name, and writes nothing.
    let provider = provider_after_a_stop(&transport, &stored);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[theirs("a-theirs", &FIRST)])),
            ok(own_in_the_trash("x-own", "a-theirs")),
            ok(theirs("a-theirs", &FIRST)),
        ],
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    assert!(
        requests_from(&transport, before)
            .iter()
            .all(|request| request.method == "GET")
    );
    assert!(stored_after(&provider, stored.clone()).is_empty());
    drop(provider);

    // The same stop, and the other object left in that moment: the
    // own object comes back.
    let provider = provider_after_a_stop(&transport, &stored);
    let before = transport.recorded_requests().len();
    let other_in_the_trash =
        theirs("a-theirs", &FIRST).replace(r#""parents""#, r#""trashed":true,"parents""#);
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(nothing_listed()),
            ok(own_in_the_trash("x-own", "a-theirs")),
            ok(other_in_the_trash),
            ok(r#"{"id":"x-own","trashed":false}"#.to_string()),
        ],
        "",
        &[],
    );
    assert!(changes.is_empty());
    let sent = requests_from(&transport, before);
    assert_eq!(body_of(&sent[3])["trashed"], false);
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_record_of_another_cloud_root_or_of_another_kind_is_not_worked() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    drop(provider);

    // The profile syncs another cloud folder now.
    let provider = provider_with(transport.clone());
    check_at_the_next_poll(&provider);
    assert!(provider.resume_follow_ups(stored.clone()).is_empty());
    transport.push_response(
        200,
        r#"{"files":[{"id":"another-root","name":"Vapor","mimeType":"application/vnd.google-apps.folder"}]}"#,
    );
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    assert!(poll(&provider, &transport, &[], "", &[]).is_empty());
    assert!(
        stored_after(&provider, stored).is_empty(),
        "the record ends with no request"
    );

    // Text that is no record of this build, and a record with a time
    // that no clock gave, are handed back for the daemon to forget.
    let unusable = vec![
        r#"{"newThing":{"rootId":"root-folder"}}"#.to_string(),
        format!(
            r#"{{"newFile":{{"rootId":"{ROOT}","parentId":"{ROOT}","name":"n.txt","md5":"m","opId":"o","madeAtMs":{}}}}}"#,
            u64::MAX
        ),
    ];
    let provider = provider_with(transport.clone());
    assert_eq!(provider.resume_follow_ups(unusable.clone()), unusable);
}

/// A later start finishes the removal of a file that the user did not choose, before the path
/// of its folder is known. The engine hears of it one time, when the path is known.
#[test]
fn a_file_that_left_its_name_is_told_of_when_its_folder_is_known() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let made_at_ms = u64::try_from(now.expect("a time").as_millis()).expect("a time");
    let record = serde_json::json!({ "leavingFile": {
        "rootId": ROOT,
        "parentId": "folder-docs",
        "name": "n.txt",
        "md5": md5_hex_of_bytes(b"own text"),
        "id": "x-own",
        "stays": "a-theirs",
        "staysMd5": md5_hex_of_bytes(b"their text"),
        "chosen": true,
        "madeAtMs": made_at_ms,
    } });
    assert!(
        provider
            .resume_follow_ups(vec![record.to_string()])
            .is_empty()
    );
    let stays = file(
        "a-theirs",
        "n.txt",
        "folder-docs",
        b"their text",
        "op",
        &FIRST,
    );
    let gone = file_in_the_trash(
        "x-own",
        "n.txt",
        "folder-docs",
        b"own text",
        "op",
        "a-theirs",
    );
    poll(
        &provider,
        &transport,
        &[
            ok(listed(std::slice::from_ref(&stays))),
            ok(gone),
            ok(stays.clone()),
        ],
        "",
        &[],
    );
    assert_eq!(provider.take_trashed_twins(), []);
    provider.cache_mapping("Docs", "folder-docs");
    let told = crate::TrashedTwin {
        path: RemotePath::new("Docs/n.txt").expect("path"),
        chosen: true,
    };
    assert_eq!(provider.take_trashed_twins(), [told]);
    assert_eq!(provider.take_trashed_twins(), []);
}

#[test]
fn after_a_restart_the_object_in_the_trash_is_no_removal_of_its_path() {
    // The daemon stopped after the own object went to the trash, and
    // before the engine learned the id of the other one: its index
    // still holds the id of the own object for the path.
    let feed_entry = format!(
        r#"{{"fileId":"x-own","file":{}}}"#,
        own_in_the_trash("x-own", "a-theirs")
    );
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with(transport.clone());
    provider.restore_remote_ids(vec![identity("n.txt", RemoteEntryKind::File, "x-own")]);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("ensure");

    let changes = poll(&provider, &transport, &[], &feed_entry, &[]);
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)],
        "a walk of the folder, and never the removal of the path"
    );
    // The next lookup of the path finds the object that keeps the name.
    transport.push_response(200, listed(&[theirs("a-theirs", &FIRST)]));
    let stat = provider
        .stat(&RemotePath::new("n.txt").expect("path"))
        .expect("stat")
        .expect("present");
    assert_eq!(stat.id.as_deref(), Some("a-theirs"));

    // The same object in the trash with no such mark is a removal that
    // somebody made.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with(transport.clone());
    provider.restore_remote_ids(vec![identity("n.txt", RemoteEntryKind::File, "x-own")]);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    let by_hand = feed_entry.replace(r#","vaporTwin":"a-theirs""#, "");
    assert_eq!(
        poll(&provider, &transport, &[], &by_hand, &[]),
        vec![("n.txt".to_string(), RemoteChangeKind::Removed)]
    );
}

#[test]
fn the_name_stands_for_the_object_that_drive_made_first() {
    // The later object has the lower id: the time decides, in a
    // lookup, in a listing, and in the feed.
    let first = file("z-first", "n.txt", ROOT, b"one", "dev-y-op1", &FIRST);
    let later = file("a-later", "n.txt", ROOT, b"two", "dev-x-op1", &LATER);
    for both in [
        listed(&[first.clone(), later.clone()]),
        listed(&[later.clone(), first.clone()]),
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        transport.push_response(200, both.clone());
        let stat = provider
            .stat(&RemotePath::new("n.txt").expect("path"))
            .expect("stat")
            .expect("present");
        assert_eq!(stat.id.as_deref(), Some("z-first"));

        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        transport.push_response(200, both.clone());
        let entries = provider.enumerate(&RemotePath::root()).expect("enumerate");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id.as_deref(), Some("z-first"));

        // A change of the later object is no change of the path, and a
        // change of the first one is.
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let changes = poll(
            &provider,
            &transport,
            &[],
            &format!(r#"{{"fileId":"a-later","file":{later}}}"#),
            std::slice::from_ref(&both),
        );
        assert!(changes.is_empty(), "{changes:?}");
        let changes = poll(
            &provider,
            &transport,
            &[],
            &format!(r#"{{"fileId":"z-first","file":{first}}}"#),
            &[],
        );
        assert_eq!(
            changes,
            vec![("n.txt".to_string(), RemoteChangeKind::CreatedOrModified)]
        );
    }
}

/// A time that Drive gives an object, `seconds_ago` before now.
pub(super) fn made_ago(seconds_ago: u64) -> String {
    let at = SystemTime::now() - Duration::from_secs(seconds_ago);
    let entry = folder_entry_made("id", "name", "parent", at);
    let stamp = entry
        .split(r#""createdTime":""#)
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("a time");
    stamp.to_string()
}

#[test]
fn two_objects_that_two_devices_made_a_moment_ago_give_no_question_yet() {
    let listing_of = |objects: &[String]| {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        transport.push_response(200, listed(objects));
        provider
            .enumerate_with_unsyncable(&RemotePath::root())
            .expect("listing")
    };
    let now = made_ago(5);
    let long_ago = made_ago(3_600);

    // Two files with one content, both with the tag of an upload.
    let young = listing_of(&[
        file("a", "n.txt", ROOT, b"same", "dev-x-op1", &now),
        file("b", "n.txt", ROOT, b"same", "dev-y-op1", &now),
    ]);
    assert_eq!(young.entries.len(), 1, "one entry for the name");
    assert!(
        young.twins.is_empty(),
        "the later object still goes: {:?}",
        young.twins
    );
    // The same two an hour later: nobody took the later one out, and
    // the listing tells of two equal files.
    let old = listing_of(&[
        file("a", "n.txt", ROOT, b"same", "dev-x-op1", &long_ago),
        file("b", "n.txt", ROOT, b"same", "dev-y-op1", &long_ago),
    ]);
    assert_eq!(old.twins.len(), 1);
    assert!(old.twins[0].are_equal());
    // Other content is told at once.
    let differ = listing_of(&[
        file("a", "n.txt", ROOT, b"one", "dev-x-op1", &now),
        file("b", "n.txt", ROOT, b"two", "dev-y-op1", &now),
    ]);
    assert_eq!(differ.twins.len(), 1);
    assert!(!differ.twins[0].are_equal());
    // So is a second file that no upload of Vapor made.
    let by_hand = listing_of(&[
        file("a", "n.txt", ROOT, b"same", "dev-x-op1", &now),
        file("b", "n.txt", ROOT, b"same", "dev-y-op1", &now)
            .replace(r#""appProperties":{"vaporOpId":"dev-y-op1"},"#, ""),
    ]);
    assert_eq!(by_hand.twins.len(), 1);

    // Two folders that uploads made.
    let young = listing_of(&[
        folder("a", "docs", ROOT, "token-x", &now),
        folder("b", "docs", ROOT, "token-y", &now),
    ]);
    assert_eq!(young.entries.len(), 1);
    assert!(young.twins.is_empty());
    let old = listing_of(&[
        folder("a", "docs", ROOT, "token-x", &long_ago),
        folder("b", "docs", ROOT, "token-y", &long_ago),
    ]);
    assert_eq!(old.twins.len(), 1);
}

#[test]
fn no_request_that_makes_an_object_sets_the_time_that_orders_two_objects() {
    // The name stands for the object that Drive made first, by the
    // time that Drive gives it. A create that set that time itself
    // would order two objects by the clock of a device.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    // A folder on the way, and a small file in it.
    make_file(
        &provider,
        &transport,
        "docs/small.txt",
        b"small",
        "dev-x-op1",
        "id-small",
        &[
            nothing_listed(),
            nothing_listed(),
            r#"{"id":"id-docs"}"#.to_string(),
        ],
    );
    // A file that goes in chunks.
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("large");
    let content = vec![7_u8; (SIMPLE_UPLOAD_MAX_BYTES + 1) as usize];
    std::fs::write(&source, &content).expect("seed");
    transport.push_response(200, nothing_listed());
    transport.push_response_with_headers(
        200,
        "",
        vec![(
            "Location".to_string(),
            "https://upload.example/session".to_string(),
        )],
    );
    transport.push_response(
        200,
        format!(
            r#"{{"id":"id-large","md5Checksum":"{}"}}"#,
            md5_hex_of_bytes(&content)
        ),
    );
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("large.bin").expect("path"),
            op_id: "dev-x-op2".to_string(),
            precondition: RemotePrecondition::Absent,
        })
        .expect("session");
    loop {
        if let TransferStep::Completed(_) = session.step(u64::MAX).expect("step") {
            break;
        }
    }

    let writes: Vec<HttpRequest> = transport
        .recorded_requests()
        .into_iter()
        .filter(|request| request.method != "GET")
        .collect();
    assert_eq!(writes.len(), 4, "a folder, a file, a session, its bytes");
    for request in &writes {
        // The bytes of the large file are no metadata.
        if request.method == "PUT" {
            continue;
        }
        // The address may ask for the time in the answer (`fields`).
        // What an object gets is in the body.
        let body = String::from_utf8_lossy(&request.body);
        assert!(
            !body.contains("createdTime"),
            "{} {} sets the time: {body}",
            request.method,
            request.url
        );
    }
    // Both creates left a record, and the folder carries its token.
    let folder_body = body_of(&writes[0]);
    let token = folder_body["appProperties"]["vaporMade"]
        .as_str()
        .expect("a token");
    assert_eq!(token.len(), 32);
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 3, "a folder and two files: {stored:?}");
    assert!(stored.iter().any(|record| record.contains(token)));
}

/// The trust in a folder just made is over: a look lists it again.
fn some_seconds_later(provider: &GoogleDriveProvider) {
    for (_, at) in (provider.folder_confirmed_at.lock().expect("lock")).values_mut() {
        *at -= super::super::NEW_FOLDER_TRUST + Duration::from_secs(1);
    }
}

/// What the folder tests start from: this device made the folder
/// `docs` (`fx`) for an upload and put `a.txt` and `z.txt` into it.
/// The answer holds the token of the folder and the records.
fn after_a_new_folder(
    transport: &Arc<ScriptedHttpTransport>,
) -> (GoogleDriveProvider, String, Vec<String>) {
    let provider = checking_provider(transport);
    let before = transport.recorded_requests().len();
    make_file(
        &provider,
        transport,
        "docs/a.txt",
        b"content of a",
        "dev-x-op1",
        "xa",
        &[
            nothing_listed(),
            nothing_listed(),
            r#"{"id":"fx"}"#.to_string(),
        ],
    );
    let made_the_folder = &requests_from(transport, before)[2];
    let token = body_of(made_the_folder)["appProperties"]["vaporMade"]
        .as_str()
        .expect("a token")
        .to_string();
    some_seconds_later(&provider);
    make_file(
        &provider,
        transport,
        "docs/z.txt",
        b"content of z",
        "dev-x-op2",
        "xz",
        &[
            listed(&[folder("fx", "docs", ROOT, &token, &LATER)]),
            nothing_listed(),
        ],
    );
    some_seconds_later(&provider);
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 3, "the folder and two files");
    (provider, token, stored)
}

fn own_a() -> String {
    file("xa", "a.txt", "fx", b"content of a", "dev-x-op1", &LATER)
}

fn own_z() -> String {
    file("xz", "z.txt", "fx", b"content of z", "dev-x-op2", &LATER)
}

fn their_a() -> String {
    file("ya", "a.txt", "fy", b"content of a", "dev-y-op1", &FIRST)
}

fn own_a_in_the_trash() -> String {
    file_in_the_trash("xa", "a.txt", "fx", b"content of a", "dev-x-op1", "ya")
}

fn two_folders(token: &str) -> String {
    listed(&[
        folder("fx", "docs", ROOT, token, &LATER),
        folder("fy", "docs", ROOT, "token-y", &FIRST),
    ])
}

/// The folder that Drive made first, as a read of it by its id shows
/// it: under the name, in the cloud root, and not in the trash.
fn first_folder() -> String {
    format!(
        r#"{{"id":"fy","name":"docs","mimeType":"application/vnd.google-apps.folder","parents":["{ROOT}"]}}"#
    )
}

fn folder_in_the_trash(token: &str) -> String {
    format!(
        r#"{{"id":"fx","name":"docs","mimeType":"application/vnd.google-apps.folder",
            "parents":["{ROOT}"],"trashed":true,
            "appProperties":{{"vaporMade":"{token}","vaporTwin":"fy"}}}}"#
    )
}

/// What a folder holds, as the listing after its removal shows it:
/// each object with whether it went to the trash by a request of its
/// own. That listing has no filter for the trash.
fn held(objects: &[(&str, bool)]) -> String {
    let files: Vec<String> = objects
        .iter()
        .map(|(id, own_request)| format!(r#"{{"id":"{id}","explicitlyTrashed":{own_request}}}"#))
        .collect();
    format!(r#"{{"files":[{}]}}"#, files.join(","))
}

fn moved() -> String {
    r#"{"id":"moved"}"#.to_string()
}

fn without_its_token() -> String {
    r#"{"id":"fx"}"#.to_string()
}

fn in_the_first_folder(id: &str, name: &str, content: &[u8], op_id: &str) -> String {
    file(id, name, "fy", content, op_id, &LATER)
}

/// The folder `docs` of this device (`fx`) as a read of it by its id
/// shows it, with the note that it is joined into `fy`.
fn own_folder(token: &str) -> String {
    let own = own_folder_with_no_note(token);
    own.replace(r#""vaporMade""#, r#""vaporJoins":"fy","vaporMade""#)
}

/// The same before the first entry leaves it.
fn own_folder_with_no_note(token: &str) -> String {
    folder("fx", "docs", ROOT, token, &LATER)
}

/// The entry `id` in the first folder, with the note of the join that
/// moved it there, as a listing with the trash shows it after somebody
/// removed that folder. `alone` says that it went by a request of its own.
fn joined_and_gone(id: &str, name: &str, of: &str, alone: bool) -> String {
    let entry = file(id, name, "fy", b"content", "dev-x-op1", &LATER);
    entry.replace(
        r#""appProperties":{"#,
        &format!(
            r#""trashed":true,"explicitlyTrashed":{alone},"appProperties":{{"vaporJoined":"{of}","#
        ),
    )
}

/// What each pass of a merge reads first: the own folder by its id,
/// and the folder that stays, up to the cloud root.
fn a_pass(token: &str) -> Vec<(u16, String)> {
    vec![ok(own_folder(token)), ok(first_folder())]
}

/// The end of a merge whose folder is empty: the folder that stays is
/// read, the own folder goes to the trash, what it holds is listed with
/// no filter for the trash, and the folder that stays is read again.
fn the_folder_goes(token: &str, held_in_it: &[(&str, bool)]) -> Vec<(u16, String)> {
    vec![
        ok(first_folder()),
        ok(folder_in_the_trash(token)),
        ok(held(held_in_it)),
        ok(first_folder()),
    ]
}

fn answers(parts: &[Vec<(u16, String)>]) -> Vec<(u16, String)> {
    parts.concat()
}

#[test]
fn two_devices_that_make_one_new_folder_end_with_one_folder_and_each_file_one_time() {
    // In a merge the folder decides. The other device can come to a file
    // of the folder a little later than this one, or long before it.
    for made in [FIRST.clone(), made_ago(1), LONG_AGO.clone()] {
        one_folder_is_left_when_the_other_file_was_made_at(&made);
    }
}

/// The folder of another device has the name of a new folder of this one. It is moved only
/// when the two are one, or when the check of the name is over in another way: it failed too
/// many times, or the own folder went. A move before that is refused with an error that says
/// "later" and not "it is not there".
#[test]
fn a_folder_that_has_to_take_in_another_one_is_moved_when_the_check_is_over() {
    let docs = RemotePath::new("docs").expect("path");
    let refused = || {
        (
            403,
            r#"{"error":{"errors":[{"reason":"insufficientFilePermissions"}]}}"#.to_string(),
        )
    };
    let the_other_one = || listed(&[folder("fy", "docs", ROOT, "token-y", &FIRST)]);
    for end in [
        "they are one",
        "the check failed for good",
        "the own one went",
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, token, _stored) = after_a_new_folder(&transport);
        assert!(
            !provider.can_have_another_half(&docs),
            "{end}: the own one alone"
        );
        provider.cache_mapping("docs", "fy");
        assert!(provider.can_have_another_half(&docs), "{end}");
        transport.push_response(200, first_folder());
        let new = RemotePath::new("notes").expect("path");
        let before = transport.recorded_requests().len();
        let error = provider.move_object(&docs, &new, "op-move", None, None);
        assert_eq!(
            requests_from(&transport, before).len(),
            1,
            "{end}: it reads the folder, and asks nothing for the move"
        );
        assert_eq!(
            error.expect_err("refused").kind,
            ProviderErrorKind::Transient,
            "{end}"
        );

        let polls: Vec<Vec<(u16, String)>> = match end {
            "they are one" => vec![answers(&[
                vec![ok(two_folders(&token))],
                a_pass(&token),
                vec![
                    ok(listed(&[own_a(), own_z()])),
                    ok(listed(&[their_a()])),
                    ok(own_a_in_the_trash()),
                    ok(moved()),
                    ok(listed(&[their_a()])),
                    ok(first_folder()),
                    ok(nothing_listed()),
                ],
                the_folder_goes(&token, &[("xa", true)]),
            ])],
            "the check failed for good" => {
                let mut polls = vec![vec![refused()]; 20];
                // The last one also reads whether the own folder is in the trash.
                polls[19].push(ok(folder("fx", "docs", ROOT, &token, &LATER)));
                polls
            }
            _ => vec![vec![ok(the_other_one()), (404, String::new())]],
        };
        let last = polls.len() - 1;
        for (number, poll_answers) in polls.iter().enumerate() {
            poll(&provider, &transport, poll_answers, "", &[]);
            let waits = provider.can_have_another_half(&docs);
            assert_eq!(waits, number < last, "{end}: after poll {number}");
        }
    }
}

/// The index still has the own folder when the two are one. The note on that one, which is in
/// the trash, says which folder it went into. No other folder at the path is that one, and
/// neither is a folder that came back out of the trash or that another device removed.
#[test]
fn a_folder_that_went_into_the_first_one_says_so() {
    let docs = RemotePath::new("docs").expect("path");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with(transport.clone());
    let own = |trashed: bool, twin: Option<&str>| {
        serde_json::json!({
            "id": "fx", "name": "docs", "mimeType": FOLDER_MIME, "parents": [ROOT],
            "trashed": trashed,
            "appProperties": twin.map(|twin| BTreeMap::from([("vaporTwin", twin)])),
        })
        .to_string()
    };
    for (answer, went) in [
        ((200, own(true, Some("fy"))), true),
        ((200, own(true, Some("fz"))), false),
        ((200, own(true, None)), false),
        ((200, own(false, Some("fy"))), false),
        ((404, String::new()), false),
    ] {
        transport.push_response(answer.0, answer.1.clone());
        let says = provider.went_into(&docs, "fx", "fy").expect("an answer");
        assert_eq!(says, went, "{answer:?}");
    }
}

/// After a start, no look of this run saw whether the name of an own folder has another one:
/// it can have a first one with files of this device until its check ends. The same holds for
/// what is in a folder that can have another half, also while the path has no id.
#[test]
fn a_new_folder_of_an_earlier_run_can_have_another_half_until_its_check_ends() {
    let docs = RemotePath::new("docs").expect("path");
    let sub = RemotePath::new("docs/sub").expect("path");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (before, token, stored) = after_a_new_folder(&transport);
    assert!(!before.can_have_another_half(&docs));
    before.cache_mapping("docs", "fy");
    assert!(before.can_have_another_half(&sub), "with no id for it");
    drop(before);

    let provider = checking_provider(&transport);
    assert!(provider.resume_follow_ups(stored).is_empty());
    provider.cache_mapping("docs", "fx");
    assert!(provider.can_have_another_half(&docs));
    let alone = listed(&[folder("fx", "docs", ROOT, &token, &LATER)]);
    poll(&provider, &transport, &[ok(alone)], "", &[]);
    assert!(!provider.can_have_another_half(&docs));
}

fn one_folder_is_left_when_the_other_file_was_made_at(made: &str) {
    let their_a = || file("ya", "a.txt", "fy", b"content of a", "dev-y-op1", made);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    let before = transport.recorded_requests().len();

    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            // The name of the folder: the other device made it first.
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                // What the own folder holds, and what the other one
                // holds.
                ok(listed(&[own_a(), own_z()])),
                ok(listed(&[their_a()])),
                // `a.txt` is there with the same content: the own one
                // goes to the trash. `z.txt` is not there: it moves.
                ok(own_a_in_the_trash()),
                ok(moved()),
                // The other folder again, its `a.txt` still has the
                // name, and the folder is still at its path.
                ok(listed(&[their_a()])),
                ok(first_folder()),
                // The own folder is empty.
                ok(nothing_listed()),
            ],
            the_folder_goes(&token, &[("xa", true)]),
        ]),
        "",
        &[],
    );
    let sent = requests_from(&transport, before);
    assert!(sent[5].url.contains("/files/xa?"));
    assert_eq!(
        body_of(&sent[5]),
        serde_json::json!({"trashed": true, "appProperties": {"vaporTwin": "ya"}})
    );
    assert_eq!(sent[6].method, "PATCH");
    assert!(
        sent[6].url.contains("/files/xz?")
            && sent[6].url.contains("addParents=fy")
            && sent[6].url.contains("removeParents=fx"),
        "a move, with no content written: {}",
        sent[6].url
    );
    assert_eq!(
        body_of(&sent[6]),
        serde_json::json!({"appProperties": {"vaporJoined": "fx"}}),
        "the note on what moved goes with the move"
    );
    assert!(sent[11].url.contains("/files/fx?"));
    assert_eq!(
        body_of(&sent[11]),
        serde_json::json!({
            "trashed": true,
            "appProperties": {"vaporTwin": "fy", "vaporJoins": "fy"},
        })
    );
    let asked = sent[12].url.split("&fields=").next().unwrap_or_default();
    assert!(
        asked.contains("in%20parents") && !asked.contains("trashed"),
        "the listing after the removal has no filter for the trash: {}",
        sent[12].url
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)],
        "the engine walks the folder that holds `docs`"
    );
    // The file that moved keeps a record: in the other folder it can
    // be the later one of two again.
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert!(stored[0].contains(r#""parentId":"fy""#) && stored[0].contains("z.txt"));

    // The maps of the provider: the path of the folder is the other
    // folder, so the next upload goes into it.
    let before = transport.recorded_requests().len();
    make_file(
        &provider,
        &transport,
        "docs/new.txt",
        b"new",
        "dev-x-op3",
        "xn",
        // The look at the name confirms the folder for the upload that
        // goes into it.
        &[
            listed(&[folder("fy", "docs", ROOT, "token-y", &FIRST)]),
            nothing_listed(),
        ],
    );
    let sent = requests_from(&transport, before);
    assert_eq!(sent.len(), 3, "two lists and the create");
    let body = String::from_utf8_lossy(&sent.last().expect("the create").body).to_string();
    assert!(body.contains(r#""parents":["fy"]"#), "{body}");

    // The feed reports the own folder and the own file in the trash:
    // neither is the removal of a path.
    let stored = stored_after(&provider, stored);
    let changes = poll(
        &provider,
        &transport,
        &[ok(listed(&[
            in_the_first_folder("xz", "z.txt", b"content of z", "dev-x-op2"),
            in_the_first_folder("xn", "new.txt", b"new", "dev-x-op3"),
        ]))],
        &format!(
            r#"{{"fileId":"fx","file":{}}},{{"fileId":"xa","file":{}}}"#,
            folder_in_the_trash(&token),
            own_a_in_the_trash()
        ),
        &[],
    );
    assert!(changes.is_empty(), "{changes:?}");
    assert!(
        stored_after(&provider, stored).is_empty(),
        "the two files are alone under their names in the folder that stays"
    );
}

/// The first create of `docs` got no answer. A check of it reads the name, and in that
/// moment the next try makes `docs` (`fx`), next to the one of another device. The read
/// is older than `fx` and says nothing of it, so the next poll finds the two and joins
/// them.
#[test]
fn a_folder_that_is_made_while_a_check_of_its_name_runs_is_checked_at_the_next_poll() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(checking_provider(&transport));
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("source");
    std::fs::write(&source, b"content of a").expect("seed");
    transport.push_response(200, nothing_listed());
    transport.push_response(200, nothing_listed());
    transport.push_transport_error("the connection broke");
    let tried = provider.begin_upload(UploadRequest {
        folder_known: None,
        planned_hash: planned_hash(&source),
        local_source: source,
        remote_path: RemotePath::new("docs/a.txt").expect("path"),
        op_id: "dev-x-op0".to_string(),
        precondition: RemotePrecondition::Absent,
    });
    let tried = tried.and_then(|mut session| session.step(u64::MAX));
    tried.expect_err("no answer for the folder");
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 1, "the create can have landed: {stored:?}");

    let before = transport.recorded_requests().len();
    transport.push_response(200, nothing_listed());
    transport.while_request_runs(1, {
        let (transport, provider) = (transport.clone(), provider.clone());
        move || {
            let folder = r#"{"id":"fx"}"#.to_string();
            let looks = [nothing_listed(), nothing_listed(), folder];
            let (body, op_id): (&[u8], _) = (b"content of a", "dev-x-op1");
            make_file(
                &provider,
                &transport,
                "docs/a.txt",
                body,
                op_id,
                "xa",
                &looks,
            );
            // The trash holds nothing of the first create, and the feed is empty.
            transport.push_response(200, nothing_listed());
            transport.push_response(200, r#"{"newStartPageToken":"token+","changes":[]}"#);
        }
    });
    let polled = provider.poll_changes(Some("token"), 100);
    let sent = requests_from(&transport, before);
    let old_read_judges_it = sent
        .iter()
        .any(|request| request.url.contains("/files/fx?"));
    assert!(
        !old_read_judges_it,
        "a look at the new folder by the old read"
    );
    polled.unwrap_or_else(|error| {
        let sent = sent
            .iter()
            .map(|sent| format!("{} {}", sent.method, sent.url));
        panic!("{error:?}: {:#?}", sent.collect::<Vec<_>>())
    });
    let create = sent.iter().find(|request| {
        request.method == "POST" && String::from_utf8_lossy(&request.body).contains("vaporMade")
    });
    let token = body_of(create.expect("the create"))["appProperties"]["vaporMade"]
        .as_str()
        .expect("a token")
        .to_string();
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 3, "the folder and its file: {stored:?}");
    assert_eq!(provider.how_many_can_come_late(), 1, "the first try");
    assert!(stored.iter().any(|record| record.contains(&token)));

    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a()])),
                ok(nothing_listed()),
                ok(moved()),
                ok(first_folder()),
                ok(nothing_listed()),
            ],
            the_folder_goes(&token, &[]),
        ]),
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)],
        "the engine walks the folder that holds `docs`"
    );
    let stored = stored_after(&provider, stored);
    assert_eq!(
        stored.len(),
        2,
        "the first try and the file in the first folder: {stored:?}"
    );
    assert!((stored.iter()).any(|record| record.contains(r#""parentId":"fy""#)));
}

#[test]
fn a_child_with_other_content_stays_and_its_folder_with_it() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    let their_other_a = file("ya", "a.txt", "fy", b"other content", "dev-y-op1", &FIRST);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(listed(std::slice::from_ref(&their_other_a))),
                // `z.txt` moves. `a.txt` holds other content than the
                // one there: it stays where it is.
                ok(moved()),
                ok(first_folder()),
                // The own folder again: `a.txt` is left, and nothing
                // can be done for it. Its name is not read a second
                // time.
                ok(listed(&[own_a()])),
                ok(listed(std::slice::from_ref(&their_other_a))),
                // The folder stays, so its token goes.
                ok(without_its_token()),
            ],
        ]),
        "",
        &[],
    );
    let sent = requests_from(&transport, before);
    let writes: Vec<&HttpRequest> = sent
        .iter()
        .filter(|request| request.method != "GET")
        .collect();
    assert_eq!(writes.len(), 2, "one move, and nothing in the trash");
    assert!(writes[0].url.contains("/files/xz?"));
    assert!(writes[1].url.contains("/files/fx?"));
    assert_eq!(
        body_of(writes[1]),
        serde_json::json!({"appProperties": {"vaporMade": null}}),
        "a folder that stays is no folder that a device still takes out"
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)],
        "what moved is under the path now"
    );
    // The walk that this asks for lists the two folders. The later
    // one has no token any more, so the listing asks about the name
    // at once, and does not wait as it does for a pair that a device
    // still takes apart.
    transport.push_response(
        200,
        listed(&[
            folder("fx", "docs", ROOT, &token, &LATER).replace(
                &format!(r#""appProperties":{{"vaporMade":"{token}"}},"#),
                "",
            ),
            folder("fy", "docs", ROOT, "token-y", &FIRST),
        ]),
    );
    let listing = provider
        .enumerate_with_unsyncable(&RemotePath::root())
        .expect("listing");
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].id.as_deref(), Some("fy"));
    assert_eq!(listing.twins.len(), 1, "the user is asked now");

    // The folder and its record are done with. `a.txt` and `z.txt`
    // keep theirs, and their checks run now: each is alone under its
    // name in its folder.
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 2, "{stored:?}");
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own_a()])),
            ok(listed(&[in_the_first_folder(
                "xz",
                "z.txt",
                b"content of z",
                "dev-x-op2",
            )])),
        ],
        "",
        &[],
    );
    assert!(changes.is_empty());
    assert!(stored_after(&provider, stored).is_empty());
}

/// The writes of the requests from the `from`-th on: the address up to the query, and the body.
fn writes_from(transport: &ScriptedHttpTransport, from: usize) -> Vec<(String, serde_json::Value)> {
    requests_from(transport, from)
        .iter()
        .filter(|request| request.method != "GET")
        .map(|request| {
            let address = request.url.split('?').next().unwrap_or_default();
            let id = address.rsplit('/').next().unwrap_or_default();
            (id.to_string(), body_of(request))
        })
        .collect()
}

#[test]
fn the_first_move_of_a_join_waits_for_the_note_on_the_later_folder() {
    // The note goes first, one time, and each move carries its own. A
    // note that Drive refuses stops the pass before anything moves.
    for refused in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, token, _stored) = after_a_new_folder(&transport);
        let before = transport.recorded_requests().len();
        let own = own_folder_with_no_note(&token);
        let mut pass = vec![
            ok(two_folders(&token)),
            ok(own),
            ok(first_folder()),
            ok(listed(&[own_a(), own_z()])),
            ok(nothing_listed()),
        ];
        if refused {
            pass.push((500, String::new()));
        } else {
            pass.extend([ok(moved()), ok(moved()), ok(moved()), ok(first_folder())]);
            pass.push(ok(nothing_listed()));
            pass.extend(the_folder_goes(&token, &[]));
        }
        poll(&provider, &transport, &pass, "", &[]);
        let writes = writes_from(&transport, before);
        let note = serde_json::json!({"appProperties": {"vaporJoins": "fy"}});
        assert_eq!(writes[0], ("fx".to_string(), note), "{refused}");
        let joined = serde_json::json!({"appProperties": {"vaporJoined": "fx"}});
        let moves = [
            ("xa".to_string(), joined.clone()),
            ("xz".to_string(), joined),
        ];
        match refused {
            true => assert_eq!(writes.len(), 1),
            false => {
                assert_eq!(writes[1..3], moves);
                assert_eq!(
                    writes.len(),
                    4,
                    "and the folder goes: no request for the notes"
                );
            }
        }
    }
}

#[test]
fn what_a_join_moved_comes_back_when_somebody_removes_the_first_folder() {
    // Two files moved, and then the first folder is in the trash. The
    // file with the note of this join comes back. One that a person put
    // into the trash by itself stays there, and so does one with the note
    // of another join, and one with no note.
    let in_the_trash = first_folder().replace(r#""parents""#, r#""trashed":true,"parents""#);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    let before = transport.recorded_requests().len();
    let held = listed(&[
        joined_and_gone("xa", "a.txt", "fx", false),
        joined_and_gone("xz", "z.txt", "fx", true),
        joined_and_gone("xo", "o.txt", "another", false),
        file("yn", "n.txt", "fy", b"content", "dev-y-op1", &FIRST),
    ]);
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(nothing_listed()),
                ok(moved()),
                ok(moved()),
                ok(in_the_trash),
                ok(held),
                ok(moved()),
                ok(nothing_listed()),
            ],
        ]),
        "",
        &[],
    );
    let writes = writes_from(&transport, before);
    let back = serde_json::json!({"trashed": false, "appProperties": {"vaporJoined": null}});
    assert_eq!(writes.len(), 3, "two moves, and one back: {writes:?}");
    assert_eq!(writes[2], ("xa".to_string(), back));
    let last = requests_from(&transport, before)
        .into_iter()
        .rfind(|request| request.method == "PATCH")
        .expect("the way back");
    assert!(
        last.url.contains("addParents=fx") && last.url.contains("removeParents=fy"),
        "{}",
        last.url
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)],
        "the join is over"
    );
}

#[test]
fn a_first_folder_with_another_name_keeps_what_a_join_moved_there() {
    let renamed = first_folder().replace(r#""name":"docs""#, r#""name":"docs (old)""#);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(nothing_listed()),
                ok(moved()),
                ok(moved()),
                ok(renamed),
            ],
        ]),
        "",
        &[],
    );
    assert_eq!(
        writes_from(&transport, before).len(),
        2,
        "nothing comes back"
    );
}

#[test]
fn what_somebody_took_out_of_the_first_folder_stays_where_it_is() {
    // Two files moved. A person moved one of them on to another folder,
    // and then removed the first folder. Only what is in the first folder
    // comes back.
    let in_the_trash = first_folder().replace(r#""parents""#, r#""trashed":true,"parents""#);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    let before = transport.recorded_requests().len();
    let elsewhere = joined_and_gone("xa", "a.txt", "fx", false).replace(r#""fy""#, r#""other""#);
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(nothing_listed()),
                ok(moved()),
                ok(moved()),
                ok(in_the_trash),
                ok(listed(&[joined_and_gone("xz", "z.txt", "fx", false)])),
                // The listing can be behind the move of this run, so the
                // file is read by its id.
                ok(elsewhere),
                ok(moved()),
                ok(nothing_listed()),
            ],
        ]),
        "",
        &[],
    );
    let sent: Vec<String> = writes_from(&transport, before)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(sent, ["xa", "xz", "xz"], "two moves, and one back");
}

#[test]
fn a_join_that_a_stopped_daemon_left_brings_back_what_moved() {
    // The daemon stopped after a move, and somebody removed the first
    // folder. The later folder is alone under the name then, and only its
    // note says that a join was under way.
    let in_the_trash = first_folder().replace(r#""parents""#, r#""trashed":true,"parents""#);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    drop(provider);
    let provider = provider_after_a_stop(&transport, &stored);
    check_at_the_next_poll(&provider);
    // Before the first check of this run, no read says what the folder
    // holds: a file that moved is not in it.
    // The later folder can also be in the trash by its join still.
    let docs = RemotePath::new("docs").expect("path");
    for named in [vec![own_folder(&token)], vec![]] {
        let before = transport.recorded_requests().len();
        transport.push_response(200, listed(&named));
        let error = provider.enumerate(&docs).expect_err("nothing is known yet");
        assert_eq!(error.kind, ProviderErrorKind::Transient);
        assert_eq!(requests_from(&transport, before).len(), 1);
    }

    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own_folder(&token)])),
            ok(own_folder(&token)),
            ok(in_the_trash),
            ok(listed(&[joined_and_gone("xa", "a.txt", "fx", false)])),
            ok(moved()),
            ok(nothing_listed()),
        ],
        "",
        &[],
    );
    let writes = writes_from(&transport, before);
    let back = serde_json::json!({"trashed": false, "appProperties": {"vaporJoined": null}});
    assert_eq!(writes, [("xa".to_string(), back)]);
}

/// Asks for what left the later folder `fx`, with `there` in the first folder `fy` (`None`: `fy` is
/// gone for good). `moves` answers the moves back, `here` is what `fx` holds after them (`None`: the
/// call ended before), and `then` answers what follows. Gives the ids of the writes, and whether the
/// call failed.
fn what_comes_back(
    there: Option<&[String]>,
    moves: &[(u16, String)],
    here: Option<&[String]>,
    then: &[(u16, String)],
) -> (Vec<String>, bool) {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    let before = transport.recorded_requests().len();
    // Drive lists a folder that is gone for good as an empty one, so an
    // empty listing is followed by a read of the folder.
    let mut answers = vec![ok(listed(there.unwrap_or_default()))];
    match there {
        Some([_, ..]) => {}
        Some([]) => answers.push(ok(gone(&first_folder(), true))),
        None => answers.push((404, String::new())),
    }
    answers.extend_from_slice(moves);
    answers.extend(here.map(|here| ok(listed(here))));
    answers.extend_from_slice(then);
    for (status, answer) in &answers {
        transport.push_response(*status, answer.clone());
    }
    let answer = provider.bring_back_what_left("fx", "fy", ROOT);
    let sent = requests_from(&transport, before).len();
    assert_eq!(sent, answers.len(), "an answer for each request");
    let ids = writes_from(&transport, before)
        .into_iter()
        .map(|(id, _)| id);
    (ids.collect(), answer.is_err())
}

/// `entry` in the trash: `alone` by a request of its own, else with its folder.
fn gone(entry: &str, alone: bool) -> String {
    let marks = format!(r#""trashed":true,"explicitlyTrashed":{alone},"parents""#);
    entry.replace(r#""parents""#, &marks)
}

/// `entry` with the mark that `twin` has its name.
fn marked(entry: &str, twin: &str) -> String {
    let mark = format!(r#""appProperties":{{"vaporTwin":"{twin}","#);
    entry.replace(r#""appProperties":{"#, &mark)
}

#[test]
fn only_what_a_join_took_comes_back_out_of_the_first_folder() {
    let of_this = |id: &str| joined_and_gone(id, "a.txt", "fx", false);
    let answered = || (200, moved());
    let refused = || (403, String::new());
    let away = || (500, String::new());
    let cases = [
        (
            "it moved",
            of_this("xa"),
            vec![answered()],
            vec!["xa"],
            false,
        ),
        (
            "a person removed it",
            joined_and_gone("xa", "a.txt", "fx", true),
            vec![],
            vec![],
            false,
        ),
        (
            "another join",
            joined_and_gone("xa", "a.txt", "f0", false),
            vec![],
            vec![],
            false,
        ),
        ("no note", gone(&their_a(), false), vec![], vec![], false),
        ("refused", of_this("xa"), vec![refused()], vec!["xa"], true),
    ];
    for (case, there, then, writes, fails) in cases {
        let (sent, failed) = what_comes_back(Some(&[there]), &then, Some(&[]), &[]);
        assert_eq!(
            (sent, failed),
            (writes.into_iter().map(String::from).collect(), fails),
            "{case}"
        );
    }
    // One that Drive refuses keeps no other one away, and an error of the
    // cloud itself ends the pass.
    let both = [of_this("xa"), of_this("xz")];
    let (sent, failed) = what_comes_back(Some(&both), &[refused(), answered()], Some(&[]), &[]);
    assert_eq!((sent.len(), failed), (2, true));
    let (sent, failed) = what_comes_back(Some(&both), &[away()], None, &[]);
    assert_eq!((sent.len(), failed), (1, true));
}

#[test]
fn what_gave_way_comes_back_when_the_other_one_is_in_the_removed_folder() {
    let double = marked(&gone(&own_a(), true), "ya");
    let cases = [
        (
            "the other one went with its folder",
            Some(gone(&their_a(), false)),
            &double,
            true,
        ),
        (
            "a person removed the other one",
            Some(gone(&their_a(), true)),
            &double,
            false,
        ),
        ("the other one is somewhere else", None, &double, false),
        (
            "it has no mark",
            Some(gone(&their_a(), false)),
            &gone(&own_a(), true),
            false,
        ),
        (
            "it is not in the trash",
            Some(gone(&their_a(), false)),
            &marked(&own_a(), "ya"),
            false,
        ),
    ];
    for (case, there, here, comes_back) in cases {
        let there: Vec<String> = there.into_iter().collect();
        let then = if comes_back {
            vec![ok(moved())]
        } else {
            vec![]
        };
        let (sent, failed) =
            what_comes_back(Some(&there), &[], Some(std::slice::from_ref(here)), &then);
        assert_eq!(
            (sent.len(), failed),
            (usize::from(comes_back), false),
            "{case}"
        );
    }
    // The first folder is gone for good: nothing says what became of the
    // other one, and the text is still here.
    let (sent, _) = what_comes_back(None, &[], Some(&[double]), &[ok(moved())]);
    assert_eq!(sent, ["xa"]);
}

#[test]
fn what_left_a_folder_in_the_later_one_comes_back_by_the_note_on_it() {
    // `sub` was joined into `sy`, and the note on it says so. The names and
    // the places of the folders say nothing: `sy` can have left `docs`.
    let own_sub = folder("sx", "sub", "fx", "token-sx", &LATER);
    let noted = own_sub.replace(r#""vaporMade""#, r#""vaporJoins":"sy","vaporMade""#);
    let there = [gone(&folder("s3", "sub", "fy", "token-y", &FIRST), false)];
    let in_it = joined_and_gone("xs", "s.txt", "sx", false).replace(r#""fy""#, r#""sy""#);
    let with_its_folder = [ok(first_sub()), ok(gone(&first_folder(), true))];
    let by_itself = [ok(gone(&first_sub(), true))];
    // It is asked for the folders in it then.
    let elsewhere = [
        ok(first_sub().replace(r#""fy""#, &format!("\"{ROOT}\""))),
        ok(nothing_listed()),
    ];
    let back = [ok(listed(&[in_it])), ok(moved()), ok(nothing_listed())];
    let gave_way = marked(&gone(&noted, true), "sy");
    // The folder of this device, the answers after the two listings, and
    // the ids of the writes.
    type Case<'a> = (&'a str, &'a String, Vec<(u16, String)>, &'a [&'a str]);
    let cases: [Case<'_>; 6] = [
        (
            "with its folder",
            &noted,
            [&with_its_folder[..], &back].concat(),
            &["xs"],
        ),
        (
            "by itself",
            &noted,
            [&by_itself[..], &back].concat(),
            &["xs"],
        ),
        (
            "it is somewhere else in the synced folder",
            &noted,
            elsewhere.to_vec(),
            &[],
        ),
        (
            "the own one gave way",
            &gave_way,
            [&by_itself[..], &back, &[ok(moved())]].concat(),
            &["xs", "sx"],
        ),
        (
            "a person removed the own one",
            &gone(&noted, true),
            vec![],
            &[],
        ),
        ("nothing left it", &own_sub, vec![], &[]),
    ];
    for (case, own, then, writes) in cases {
        let (sent, _) = what_comes_back(Some(&there), &[], Some(std::slice::from_ref(own)), &then);
        assert_eq!(sent, writes, "{case}");
    }

    // `sy` got another name, so `sub` moved into `fy` itself. It comes back,
    // and its note is followed after that.
    let note = r#""vaporJoins":"sy","vaporJoined":"fx","vaporMade""#;
    let it_moved = own_sub.replace(r#""vaporMade""#, note);
    let it_moved = gone(
        &it_moved.replace(r#""parents":["fx"]"#, r#""parents":["fy"]"#),
        false,
    );
    let moves = [ok(moved())];
    let then = [&with_its_folder[..], &back].concat();
    let (sent, _) = what_comes_back(Some(&[it_moved]), &moves, Some(&[noted]), &then);
    assert_eq!(sent, ["sx", "xs"]);
}

#[test]
fn a_first_folder_of_two_pages_is_read_to_its_end() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    let before = transport.recorded_requests().len();
    let more = listed(&[their_a()]).replacen('{', r#"{"nextPageToken":"more","#, 1);
    transport.push_response(200, more);
    transport.push_response(200, listed(&[joined_and_gone("xa", "a.txt", "fx", false)]));
    transport.push_response(200, moved());
    transport.push_response(200, nothing_listed());
    provider
        .bring_back_what_left("fx", "fy", ROOT)
        .expect("the way back");
    let sent = requests_from(&transport, before);
    assert!(sent[1].url.contains("pageToken=more"), "{}", sent[1].url);
    assert_eq!(writes_from(&transport, before).len(), 1);
}

#[test]
fn a_child_that_moved_out_of_the_trash_comes_back_too() {
    // The later folder went to the trash, and a child that came into it
    // moves into the first folder. Somebody removes that one in this
    // moment. The later folder comes back, and everything with it: in the
    // pass that put it into the trash, and in the pass after an error.
    let in_the_trash = gone(&first_folder(), true);
    let moved_there = listed(&[
        joined_and_gone("xa", "a.txt", "fx", false),
        joined_and_gone("xz", "z.txt", "fx", false),
        joined_and_gone("yl", "late.txt", "fx", false),
    ]);
    let the_end = vec![
        ok(nothing_listed()),
        ok(moved()),
        ok(nothing_listed()),
        ok(in_the_trash),
        ok(r#"{"id":"fx","trashed":false}"#.to_string()),
        ok(moved_there),
        ok(moved()),
        ok(moved()),
        ok(moved()),
        ok(nothing_listed()),
    ];
    for in_a_later_pass in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, token, stored) = after_a_new_folder(&transport);
        let up_to_it = a_merge_up_to_the_trash(&token);
        let late = ok(listed(&[late_file()]));
        let before = if in_a_later_pass {
            let first = answers(&[up_to_it, vec![(500, String::new())]]);
            poll(&provider, &transport, &first, "", &[]);
            let checks = listed(&[
                in_the_first_folder("xa", "a.txt", b"content of a", "dev-x-op1"),
                in_the_first_folder("xz", "z.txt", b"content of z", "dev-x-op2"),
            ]);
            let before = transport.recorded_requests().len();
            let start = vec![
                ok(checks),
                ok(folder_in_the_trash(&token)),
                ok(first_folder()),
                late,
            ];
            poll(
                &provider,
                &transport,
                &answers(&[start, the_end.clone()]),
                "",
                &[],
            );
            before
        } else {
            let before = transport.recorded_requests().len() + up_to_it.len();
            let all = answers(&[up_to_it, vec![late, ok(first_folder())], the_end.clone()]);
            poll(&provider, &transport, &all, "", &[]);
            before
        };
        let sent: Vec<String> = (writes_from(&transport, before).into_iter())
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            sent,
            ["yl", "fx", "xa", "xz", "yl"],
            "a later pass: {in_a_later_pass}"
        );
        let stored = stored_after(&provider, stored);
        let ended = !stored.iter().any(|record| record.contains("newFolder"));
        assert!(ended, "the join is over: {stored:?}");
    }
}

#[test]
fn a_child_that_cannot_move_ends_no_join_before_a_look_at_the_first_folder() {
    // Two files came into the later folder as it went. One moved, and the
    // name of the other one is taken. Somebody removed the first folder
    // before that move.
    let second = file("ym", "more.txt", "fx", b"more", "dev-y-op8", &LATER);
    let taken = file("yt", "more.txt", "fy", b"another text", "dev-y-op7", &FIRST);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    let up_to_it = a_merge_up_to_the_trash(&token);
    let before = transport.recorded_requests().len() + up_to_it.len();
    poll(
        &provider,
        &transport,
        &answers(&[
            up_to_it,
            vec![
                ok(listed(&[late_file(), second])),
                ok(first_folder()),
                ok(nothing_listed()),
                ok(moved()),
                ok(listed(&[taken])),
                ok(gone(&first_folder(), true)),
                ok(r#"{"id":"fx","trashed":false}"#.to_string()),
                ok(listed(&[joined_and_gone("yl", "late.txt", "fx", false)])),
                // The two files that moved before the folder went are not
                // in the listing yet: they are read by their ids.
                ok(joined_and_gone("xa", "a.txt", "fx", false)),
                ok(joined_and_gone("xz", "z.txt", "fx", false)),
                ok(moved()),
                ok(moved()),
                ok(moved()),
                ok(nothing_listed()),
            ],
        ]),
        "",
        &[],
    );
    let sent: Vec<String> = (writes_from(&transport, before).into_iter())
        .map(|(id, _)| id)
        .collect();
    assert_eq!(sent, ["yl", "fx", "yl", "xa", "xz"]);
}

#[test]
fn a_join_that_a_stop_cut_goes_back_to_its_own_first_folder() {
    // The daemon stopped in a join. Somebody removed the first folder, and
    // a third one has the name by now, made in the same moment. The files
    // are in the first one.
    let third = folder("fo", "docs", ROOT, "token-o", &FIRST);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    drop(provider);
    let provider = provider_after_a_stop(&transport, &stored);
    check_at_the_next_poll(&provider);
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &[
            ok(listed(&[third, own_folder(&token)])),
            ok(own_folder(&token)),
            ok(gone(&first_folder(), true)),
            ok(listed(&[joined_and_gone("xa", "a.txt", "fx", false)])),
            ok(moved()),
            ok(nothing_listed()),
        ],
        "",
        &[],
    );
    let writes = writes_from(&transport, before);
    let back = serde_json::json!({"trashed": false, "appProperties": {"vaporJoined": null}});
    assert_eq!(writes, [("xa".to_string(), back)]);
}

#[test]
fn a_later_folder_that_was_empty_gives_back_what_came_into_it_as_it_went() {
    // Nothing left the later folder before it went to the trash. A file
    // that came into it at that moment moved, and the daemon stopped. Then
    // somebody removed the first folder.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    drop(provider);
    let provider = provider_after_a_stop(&transport, &stored);
    check_at_the_next_poll(&provider);
    let went =
        folder_in_the_trash(&token).replace(r#""vaporMade""#, r#""vaporJoins":"fy","vaporMade""#);
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &[
            ok(nothing_listed()),
            ok(went),
            ok(gone(&first_folder(), true)),
            ok(r#"{"id":"fx","trashed":false}"#.to_string()),
            ok(own_folder(&token)),
            ok(gone(&first_folder(), true)),
            ok(listed(&[joined_and_gone("yl", "late.txt", "fx", false)])),
            ok(moved()),
            ok(nothing_listed()),
        ],
        "",
        &[],
    );
    let sent: Vec<String> = (writes_from(&transport, before).into_iter())
        .map(|(id, _)| id)
        .collect();
    assert_eq!(sent, ["fx", "yl"]);
}

#[test]
fn a_join_inside_another_one_goes_on_after_a_stop() {
    // The daemon stopped right after the own `sub` went to the trash.
    // Somebody removed the `sub` that it was joined into, and the folder
    // above that one stays. The own `sub` comes back, and then what left it.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, docs_token, sub_token, stored) = after_a_new_folder_in_a_new_folder(&transport);
    drop(provider);
    let provider = provider_after_a_stop(&transport, &stored);
    check_at_the_next_poll(&provider);
    let with_the_note =
        |sub: String| sub.replace(r#""vaporMade""#, r#""vaporJoins":"sy","vaporMade""#);
    let went = with_the_note(trashed_folder("sx", "sub", "fx", &sub_token, "sy"));
    let theirs = gone(&first_sub(), true);
    let in_it = joined_and_gone("xs", "s.txt", "sx", false).replace(r#""fy""#, r#""sy""#);
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&docs_token))],
            a_pass(&docs_token),
            vec![
                ok(nothing_listed()),
                ok(went),
                ok(theirs.clone()),
                ok(r#"{"id":"sx","trashed":false}"#.to_string()),
                ok(with_the_note(own_sub(&sub_token))),
                ok(theirs),
                ok(listed(&[in_it])),
                ok(moved()),
                ok(nothing_listed()),
            ],
        ]),
        "",
        &[],
    );
    let sent: Vec<String> = (writes_from(&transport, before).into_iter())
        .map(|(id, _)| id)
        .collect();
    assert_eq!(sent, ["sx", "xs"]);
}

#[test]
fn a_cut_join_of_a_folder_inside_goes_on_before_its_name_is_judged() {
    // The daemon stopped while `sub` was joined, and somebody removed the
    // `sub` made first. By the next start its name is free, or a third
    // folder has it. What left the own `sub` comes back first.
    let third = folder("s3", "sub", "fy", "token-3", &FIRST);
    for named in [vec![], vec![third]] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, docs_token, sub_token, stored) =
            after_a_new_folder_in_a_new_folder(&transport);
        drop(provider);
        let provider = provider_after_a_stop(&transport, &stored);
        check_at_the_next_poll(&provider);
        let noted =
            own_sub(&sub_token).replace(r#""vaporMade""#, r#""vaporJoins":"sy","vaporMade""#);
        let in_it = joined_and_gone("xs", "s.txt", "sx", false).replace(r#""fy""#, r#""sy""#);
        let before = transport.recorded_requests().len();
        poll(
            &provider,
            &transport,
            &answers(&[
                vec![ok(two_folders(&docs_token))],
                a_pass(&docs_token),
                vec![
                    ok(listed(std::slice::from_ref(&noted))),
                    ok(listed(&named)),
                    ok(noted),
                    ok(gone(&first_sub(), true)),
                    ok(listed(&[in_it])),
                    ok(moved()),
                    ok(nothing_listed()),
                ],
            ]),
            "",
            &[],
        );
        let sent: Vec<String> = (writes_from(&transport, before).into_iter())
            .map(|(id, _)| id)
            .collect();
        assert_eq!(sent, ["xs"], "{named:?}");
    }
}

#[test]
fn a_third_folder_inside_a_join_says_nothing_before_the_files_are_back() {
    // `docs` is joined, and so is `sub` in it. Somebody removed the `sub`
    // made first, a third folder has its name, and Drive did not answer the
    // request that brings the file back. The third folder is without it.
    let third = folder("s3", "sub", "fy", "token-3", &FIRST);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, docs_token, sub_token, stored) = after_a_new_folder_in_a_new_folder(&transport);
    drop(provider);
    let provider = provider_after_a_stop(&transport, &stored);
    check_at_the_next_poll(&provider);
    let noted = own_sub(&sub_token).replace(r#""vaporMade""#, r#""vaporJoins":"sy","vaporMade""#);
    let in_it = joined_and_gone("xs", "s.txt", "sx", false).replace(r#""fy""#, r#""sy""#);
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&docs_token))],
            a_pass(&docs_token),
            vec![
                ok(listed(std::slice::from_ref(&noted))),
                ok(listed(std::slice::from_ref(&third))),
                ok(noted),
                ok(gone(&first_sub(), true)),
                ok(listed(&[in_it])),
                (500, String::new()),
            ],
        ]),
        "",
        &[],
    );
    let before = transport.recorded_requests().len();
    transport.push_response(200, two_folders(&docs_token));
    transport.push_response(200, listed(&[third]));
    let sub = RemotePath::new("docs/sub").expect("path");
    let error = provider.enumerate(&sub).expect_err("nothing is known yet");
    assert_eq!(error.kind, ProviderErrorKind::Transient);
    let asked = requests_from(&transport, before).len();
    assert_eq!(
        asked, 2,
        "the looks at the two names, and no listing of the third"
    );
}

#[test]
fn a_first_folder_with_another_name_is_no_target_after_a_stop() {
    // The daemon stopped in a join, and somebody gave the first folder
    // another name. This run does not know the path of the folder above
    // them, so the path of the first folder is no path of the join.
    let above = |folder: String| folder.replace(ROOT, "pdir");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    drop(provider);
    let in_projects = format!(r#""parentId":"{ROOT}""#);
    let stored: Vec<String> = (stored.iter())
        .map(|record| record.replace(&in_projects, r#""parentId":"pdir""#))
        .collect();
    let provider = provider_after_a_stop(&transport, &stored);
    check_at_the_next_poll(&provider);
    let renamed = first_folder().replace(r#""name":"docs""#, r#""name":"docs (old)""#);
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &[
            ok(listed(&[above(own_folder(&token))])),
            ok(above(own_folder(&token))),
            ok(above(renamed)),
            ok(folder("pdir", "projects", ROOT, "", &LONG_AGO)),
        ],
        "",
        &[],
    );
    let writes = writes_from(&transport, before);
    assert!(writes.is_empty(), "nothing moves: {writes:?}");
}

#[test]
fn a_record_goes_back_with_its_file() {
    // The first folder went after the moves. The files are in the later
    // one again, and so are their checks.
    let with_the_note = |entry: String| {
        let note = r#""appProperties":{"vaporJoined":"fx","#;
        gone(&entry.replace(r#""appProperties":{"#, note), false)
    };
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    let in_the_first = [
        with_the_note(in_the_first_folder(
            "xa",
            "a.txt",
            b"content of a",
            "dev-x-op1",
        )),
        with_the_note(in_the_first_folder(
            "xz",
            "z.txt",
            b"content of z",
            "dev-x-op2",
        )),
    ];
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(nothing_listed()),
                ok(moved()),
                ok(moved()),
                ok(gone(&first_folder(), true)),
                ok(listed(&in_the_first)),
                ok(moved()),
                ok(moved()),
                ok(nothing_listed()),
            ],
        ]),
        "",
        &[],
    );
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 2, "{stored:?}");
    let is_back = |record: &String| record.contains(r#""parentId":"fx""#);
    assert!(stored.iter().all(is_back), "{stored:?}");
}

#[test]
fn no_read_says_what_a_folder_holds_before_its_join_gave_everything_back() {
    // Somebody removed the first folder, and Drive refused the request that
    // brings the first of two files back. The later folder is under the
    // name now without them. A listing that says so would take them away on
    // this device, so it is tried again until they are back.
    let in_the_trash = first_folder().replace(r#""parents""#, r#""trashed":true,"parents""#);
    let both = listed(&[
        joined_and_gone("xa", "a.txt", "fx", false),
        joined_and_gone("xz", "z.txt", "fx", false),
    ]);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(nothing_listed()),
                ok(moved()),
                ok(moved()),
                ok(in_the_trash.clone()),
                ok(both.clone()),
                (500, String::new()),
            ],
        ]),
        "",
        &[],
    );
    let docs = RemotePath::new("docs").expect("path");
    // A third folder of the name says nothing about them either, and
    // neither does a name that stands for nothing.
    let third = folder("fo", "docs", ROOT, "token-o", &LONG_AGO);
    let with_a_third = vec![third, own_folder(&token)];
    for named in [vec![own_folder(&token)], with_a_third, vec![]] {
        let before = transport.recorded_requests().len();
        transport.push_response(200, listed(&named));
        let error = provider.enumerate(&docs).expect_err("nothing is known yet");
        assert_eq!(error.kind, ProviderErrorKind::Transient);
        let asked = requests_from(&transport, before).len();
        assert_eq!(
            asked, 1,
            "the look at the name, and no listing of the folder"
        );
    }

    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &[
            // The checks of the two files, in the folder that they moved
            // into: it is in the trash.
            ok(nothing_listed()),
            ok(joined_and_gone("xa", "a.txt", "fx", false)),
            ok(joined_and_gone("xz", "z.txt", "fx", false)),
            ok(own_folder(&token)),
            ok(in_the_trash),
            ok(both),
            ok(moved()),
            ok(moved()),
            ok(nothing_listed()),
        ],
        "",
        &[],
    );
    assert_eq!(writes_from(&transport, before).len(), 2, "both are back");
    transport.push_response(200, listed(&[own_folder(&token)]));
    transport.push_response(200, listed(&[own_a(), own_z()]));
    let entries = provider.enumerate(&docs).expect("the listing");
    assert_eq!(entries.len(), 2);
}

#[test]
fn a_child_that_this_device_did_not_make_is_never_put_in_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    // Another device put `b.txt` into the own folder, and the folder
    // that stays holds a `b.txt` with the same content.
    let foreign = file("zb", "b.txt", "fx", b"content of b", "dev-z-op1", &LATER);
    let there = file("yb", "b.txt", "fy", b"content of b", "dev-y-op2", &FIRST);
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z(), foreign.clone()])),
                ok(listed(std::slice::from_ref(&there))),
                // The two files of this device move.
                ok(moved()),
                ok(moved()),
                ok(first_folder()),
                ok(listed(&[foreign])),
                ok(listed(&[there])),
                // The folder stays with that child, and its token goes.
                ok(without_its_token()),
            ],
        ]),
        "",
        &[],
    );
    let writes: Vec<HttpRequest> = requests_from(&transport, before)
        .into_iter()
        .filter(|request| request.method != "GET")
        .collect();
    assert_eq!(writes.len(), 3, "two moves, and the token");
    assert!(
        writes
            .iter()
            .all(|request| !request.url.contains("/files/zb?")
                && body_of(request).get("trashed").is_none()),
        "the object of another device stays: nothing goes to the trash"
    );
    assert_eq!(
        body_of(&writes[2]),
        serde_json::json!({"appProperties": {"vaporMade": null}})
    );
}

#[test]
fn a_child_that_arrives_during_the_merge_is_moved() {
    // Between the last move and the listing that follows it: the child
    // is listed, and it moves like any other. The poll may spend no
    // more by then, so the move is the work of the next one.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    let late = file("yl", "late.txt", "fx", b"late", "dev-y-op9", &LATER);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(nothing_listed()),
                ok(moved()),
                ok(moved()),
                // After moves, the folder that stays is read again.
                ok(first_folder()),
                ok(listed(std::slice::from_ref(&late))),
                ok(nothing_listed()),
            ],
        ]),
        "",
        &[],
    );
    assert!(changes.is_empty(), "the merge is not at its end");
    assert_eq!(
        requests_from(&transport, before).len(),
        11,
        "eight requests of the poll, the read of the folder that stays, and the feed"
    );
    let moved_files = listed(&[
        in_the_first_folder("xa", "a.txt", b"content of a", "dev-x-op1"),
        in_the_first_folder("xz", "z.txt", b"content of z", "dev-x-op2"),
    ]);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            // The checks of the two files that moved.
            vec![ok(moved_files.clone())],
            a_pass(&token),
            vec![
                ok(listed(std::slice::from_ref(&late))),
                ok(moved_files),
                ok(moved()),
                ok(first_folder()),
                ok(nothing_listed()),
            ],
            the_folder_goes(&token, &[]),
        ]),
        "",
        &[],
    );
    let sent = requests_from(&transport, before);
    assert!(sent[5].url.contains("/files/yl?") && sent[5].url.contains("addParents=fy"));
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
}

/// A poll that moves the two files of the own folder, lists it empty,
/// and puts it in the trash: the answers up to the listing of what the
/// folder holds after that request.
fn a_merge_up_to_the_trash(token: &str) -> Vec<(u16, String)> {
    answers(&[
        vec![ok(two_folders(token))],
        a_pass(token),
        vec![
            ok(listed(&[own_a(), own_z()])),
            ok(nothing_listed()),
            ok(moved()),
            ok(moved()),
            ok(first_folder()),
            ok(nothing_listed()),
            ok(first_folder()),
            ok(folder_in_the_trash(token)),
        ],
    ])
}

/// A file that another device put into the own folder after the
/// listing that showed it empty.
fn late_file() -> String {
    file("yl", "late.txt", "fx", b"late", "dev-y-op9", &LATER)
}

/// The requests that take an object back out of the trash in the
/// folder that it has.
fn back_out_of_the_trash(sent: &[HttpRequest]) -> Vec<String> {
    sent.iter()
        .filter(|request| {
            request.method == "PATCH"
                && !request.url.contains("addParents")
                && body_of(request)["trashed"] == serde_json::json!(false)
        })
        .map(|request| request.url.clone())
        .collect()
}

/// The objects that leave the trash with the request that moves them
/// into the folder that stays. Drive can mark what a folder in the
/// trash holds as in the trash too, and an object with that mark
/// keeps it in its new folder.
fn leave_the_trash_as_they_move(sent: &[HttpRequest]) -> Vec<String> {
    let take_out: Vec<HttpRequest> = sent
        .iter()
        .filter(|request| {
            request.method == "PATCH" && body_of(request)["trashed"] == serde_json::json!(false)
        })
        .cloned()
        .collect();
    moves_into_the_first_folder(&take_out)
}

/// The requests that move an object from the own folder into the
/// folder that stays.
fn moves_into_the_first_folder(sent: &[HttpRequest]) -> Vec<String> {
    sent.iter()
        .filter(|request| request.url.contains("addParents=fy&removeParents=fx"))
        .map(|request| {
            let id = request.url.split("/files/").nth(1).unwrap_or_default();
            id.split('?').next().unwrap_or_default().to_string()
        })
        .collect()
}

/// Drive brings a folder back from its trash with every entry in it,
/// also the entries that went by a request of their own. So a child
/// that came in between the listing that showed the folder empty and
/// the request that put it in the trash moves into the folder that
/// stays, and the own folder stays in the trash.
#[test]
fn a_child_that_came_in_as_the_folder_went_moves_and_the_folder_stays_in_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            a_merge_up_to_the_trash(&token),
            vec![
                // Drive can show what a folder in the trash holds as
                // in the trash too. The child did not go there by a
                // request of its own, and that is what counts.
                ok(listed(&[late_file()])),
                ok(first_folder()),
                // The name is free in the folder that stays.
                ok(nothing_listed()),
                ok(moved()),
                // Nothing more came in while it moved, and the first
                // folder is still at its path.
                ok(nothing_listed()),
                ok(first_folder()),
            ],
        ]),
        "",
        &[],
    );
    let sent = requests_from(&transport, before);
    assert_eq!(moves_into_the_first_folder(&sent), ["xa", "xz", "yl"]);
    assert_eq!(
        leave_the_trash_as_they_move(&sent),
        ["yl"],
        "only the child that went into the trash with the folder"
    );
    assert_eq!(
        back_out_of_the_trash(&sent),
        Vec::<String>::new(),
        "the folder stays in the trash"
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)],
        "the merge ended, and the path is walked"
    );
}

/// The same for the pass that finds the folder in the trash: a pass
/// before it put the folder there and did not see its end.
#[test]
fn a_pass_that_finds_the_folder_in_the_trash_moves_what_came_into_it() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    // The listing after the request fails: the folder is in the trash
    // with the mark, and the merge is still owed.
    poll(
        &provider,
        &transport,
        &answers(&[a_merge_up_to_the_trash(&token), vec![(500, String::new())]]),
        "",
        &[],
    );
    let stored = stored_after(&provider, stored);
    let moved_files = listed(&[
        in_the_first_folder("xa", "a.txt", b"content of a", "dev-x-op1"),
        in_the_first_folder("xz", "z.txt", b"content of z", "dev-x-op2"),
    ]);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(moved_files),
            ok(folder_in_the_trash(&token)),
            ok(first_folder()),
            ok(listed(&[late_file()])),
            ok(nothing_listed()),
            ok(moved()),
            ok(nothing_listed()),
            ok(first_folder()),
        ],
        "",
        &[],
    );
    let sent = requests_from(&transport, before);
    assert_eq!(moves_into_the_first_folder(&sent), ["yl"]);
    assert_eq!(leave_the_trash_as_they_move(&sent), ["yl"]);
    assert_eq!(
        back_out_of_the_trash(&sent),
        Vec::<String>::new(),
        "the folder stays in the trash"
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    assert!(
        !stored_after(&provider, stored)
            .iter()
            .any(|record| record.contains("newFolder")),
        "the merge ended"
    );
}

/// A child that came in and whose name the folder that stays holds
/// cannot move. The own folder comes back with everything in it, and
/// stays: keeping the child wins over a clean trash.
#[test]
fn a_child_that_came_in_under_a_taken_name_brings_the_folder_back() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    let theirs = file("zl", "late.txt", "fy", b"other", "dev-z-op1", &FIRST);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            a_merge_up_to_the_trash(&token),
            vec![
                ok(listed(&[late_file()])),
                ok(first_folder()),
                ok(listed(&[theirs])),
                ok(r#"{"id":"fx","trashed":false}"#.to_string()),
                // The folder stays, so its token goes.
                ok(without_its_token()),
            ],
        ]),
        "",
        &[],
    );
    let sent = requests_from(&transport, before);
    assert_eq!(
        moves_into_the_first_folder(&sent),
        ["xa", "xz"],
        "the child that came in did not move"
    );
    let back = back_out_of_the_trash(&sent);
    assert_eq!(back.len(), 1, "{back:?}");
    assert!(back[0].contains("/files/fx?"));
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)],
        "what moved before that is under the path"
    );
}

#[test]
fn an_upload_on_its_way_into_the_later_folder_lands_before_the_merge() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    // An upload of this device took the id of the own folder for its
    // new file, and has not sent the file yet.
    transport.push_response(200, listed(&[folder("fx", "docs", ROOT, &token, &LATER)]));
    transport.push_response(200, nothing_listed());
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("source");
    std::fs::write(&source, b"on its way").expect("seed");
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source.clone(),
            remote_path: RemotePath::new("docs/w.txt").expect("path"),
            op_id: "dev-x-op5".to_string(),
            precondition: RemotePrecondition::Absent,
        })
        .expect("session");

    // The check of the folder finds the other one, and the merge
    // waits: it reads nothing of the own folder yet.
    let before = transport.recorded_requests().len();
    assert!(poll(&provider, &transport, &[ok(two_folders(&token))], "", &[]).is_empty());
    assert_eq!(requests_from(&transport, before).len(), 2);
    assert!(poll(&provider, &transport, &[], "", &[]).is_empty());

    // From the moment the merge is found, no write of this device goes
    // to the folder or under it: each one is refused with no request,
    // and is tried again when the merge has ended.
    let before = transport.recorded_requests().len();
    let refused = [
        provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: RemotePath::new("docs/v.txt").expect("path"),
                op_id: "dev-x-op6".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .err(),
        provider
            .delete(
                &RemotePath::new("docs/a.txt").expect("path"),
                "dev-x-op7",
                None,
            )
            .err(),
        provider
            .move_object(
                &RemotePath::new("docs/a.txt").expect("path"),
                &RemotePath::new("other.txt").expect("path"),
                "dev-x-op8",
                None,
                None,
            )
            .err(),
        // A folder that an upload would make inside the own folder.
        provider.create_folder_for_an_upload("fx", "sub").err(),
    ];
    for error in refused {
        assert_eq!(
            error.expect("refused").kind,
            ProviderErrorKind::Transient,
            "tried again, and no conflict copy"
        );
    }
    assert!(requests_from(&transport, before).is_empty());

    // The upload that was on its way lands in the own folder.
    transport.push_response(
        200,
        format!(
            r#"{{"id":"xw","md5Checksum":"{}"}}"#,
            md5_hex_of_bytes(b"on its way")
        ),
    );
    assert!(matches!(
        session.step(u64::MAX).expect("step"),
        TransferStep::Completed(_)
    ));
    let body = String::from_utf8_lossy(&transport.recorded_requests().last().expect("create").body)
        .to_string();
    assert!(body.contains(r#""parents":["fx"]"#), "{body}");
    drop(session);

    // Now the merge runs, and the file of that upload moves with the
    // others.
    let own_w = file("xw", "w.txt", "fx", b"on its way", "dev-x-op5", &LATER);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_w, own_z()])),
                ok(nothing_listed()),
                ok(moved()),
                ok(moved()),
                ok(moved()),
                ok(first_folder()),
                ok(nothing_listed()),
            ],
            the_folder_goes(&token, &[]),
        ]),
        "",
        &[],
    );
    let sent = requests_from(&transport, before);
    assert!(sent[5].url.contains("/files/xw?") && sent[5].url.contains("addParents=fy"));
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
}

#[test]
fn a_first_folder_that_left_the_name_ends_the_merge() {
    // A person removed the folder that Drive made first, or gave it
    // another name, after the check. What moved into it now would go
    // where it went, and the path would have no folder: the merge
    // ends, and the own folder stays with what it holds.
    let in_the_trash = first_folder().replace(r#""parents""#, r#""trashed":true,"parents""#);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(two_folders(&token)),
            ok(own_folder_with_no_note(&token)),
            ok(in_the_trash),
        ],
        "",
        &[],
    );
    assert!(
        requests_from(&transport, before)
            .iter()
            .all(|request| request.method == "GET"),
        "nothing moves, and nothing goes to the trash"
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    assert_eq!(
        stored_after(&provider, stored).len(),
        2,
        "the folder is done with, and its two files keep their checks"
    );
    // No write is refused any more, and a lookup of the path asks
    // Drive: the own folder has the name alone.
    transport.push_response(200, listed(&[folder("fx", "docs", ROOT, &token, &LATER)]));
    transport.push_response(200, listed(&[own_a()]));
    transport.push_response(200, r#"{"id":"xa","trashed":true}"#);
    provider
        .delete(
            &RemotePath::new("docs/a.txt").expect("path"),
            "dev-x-op9",
            None,
        )
        .expect("the deletion goes through");

    // The same at the last step: the other folder is read one more
    // time before the own one goes to the trash.
    let renamed = first_folder().replace(r#""name":"docs""#, r#""name":"docs (old)""#);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(nothing_listed()),
                ok(moved()),
                ok(moved()),
                ok(renamed),
            ],
        ]),
        "",
        &[],
    );
    assert!(
        requests_from(&transport, before)
            .iter()
            .filter(|request| request.method != "GET")
            .all(|request| request.url.contains("addParents=fy")),
        "the own folder does not go to the trash: the path would have no folder"
    );
}

#[test]
fn a_save_of_a_file_in_a_new_folder_settles_the_folder_first() {
    // The user saves `docs/a.txt` again before the check of the new
    // folder `docs` ran. The folder is the later one of two, so the
    // other object of this file is in the other folder. A save into
    // the own file would be in a folder that no device syncs.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    transport.push_response(200, listed(&[folder("fx", "docs", ROOT, &token, &LATER)]));
    transport.push_response(200, listed(&[own_a()]));
    provider
        .stat(&RemotePath::new("docs/a.txt").expect("path"))
        .expect("stat")
        .expect("present");

    let save = |answers: &[String]| {
        for answer in answers {
            transport.push_response(200, answer.clone());
        }
        let scratch = tempfile::TempDir::new().expect("scratch");
        let source = scratch.path().join("source");
        std::fs::write(&source, b"a newer save").expect("seed");
        provider.begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("docs/a.txt").expect("path"),
            op_id: "dev-x-op9".to_string(),
            precondition: RemotePrecondition::HashEquals(md5_hex_of_bytes(b"content of a")),
        })
    };
    // The upload reads the file, and then the name of its folder.
    let before = transport.recorded_requests().len();
    let error = save(&[own_a(), two_folders(&token)])
        .err()
        .expect("the folder is merged first");
    assert_eq!(error.kind, ProviderErrorKind::Transient);
    let sent = requests_from(&transport, before);
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|request| request.method == "GET"));
    // A try while the merge runs is refused with no request.
    let before = transport.recorded_requests().len();
    assert_eq!(
        save(&[]).err().expect("refused").kind,
        ProviderErrorKind::Transient
    );
    assert!(requests_from(&transport, before).is_empty());

    // The merge: the own `a.txt` leaves, `z.txt` moves, the folder
    // goes.
    poll(
        &provider,
        &transport,
        &answers(&[
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(listed(&[their_a()])),
                ok(own_a_in_the_trash()),
                ok(moved()),
                ok(listed(&[their_a()])),
                ok(first_folder()),
                ok(nothing_listed()),
            ],
            the_folder_goes(&token, &[("xa", true)]),
        ]),
        "",
        &[],
    );
    // The next try writes over the file in the folder that stays: the
    // maps of the provider hold it for the path, and its folder is
    // confirmed.
    let mut session = save(&[their_a(), first_folder()]).expect("session");
    transport.push_response(200, their_a());
    transport.push_response(
        200,
        format!(
            r#"{{"id":"ya","md5Checksum":"{}"}}"#,
            md5_hex_of_bytes(b"a newer save")
        ),
    );
    match session.step(u64::MAX).expect("step") {
        TransferStep::Completed(outcome) => assert_eq!(outcome.remote_id.as_deref(), Some("ya")),
        other => panic!("a small upload ends in one step, got {other:?}"),
    }
}

#[test]
fn a_child_that_moved_and_is_still_listed_does_not_keep_the_folder() {
    // The listing of the own folder can be behind a move. A child that
    // is in the other folder already is no child that cannot go.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    let moved_files = listed(&[
        in_the_first_folder("xa", "a.txt", b"content of a", "dev-x-op1"),
        in_the_first_folder("xz", "z.txt", b"content of z", "dev-x-op2"),
    ]);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(nothing_listed()),
                ok(moved()),
                ok(moved()),
                ok(first_folder()),
                // The own folder still shows `z.txt`, and the other one
                // holds it.
                ok(listed(&[own_z()])),
                ok(moved_files.clone()),
            ],
        ]),
        "",
        &[],
    );
    assert!(changes.is_empty());
    assert!(
        requests_from(&transport, before)
            .iter()
            .filter(|request| request.method != "GET")
            .all(|request| request.url.contains("addParents=fy")),
        "the folder keeps its token: it still goes"
    );
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(moved_files)],
            a_pass(&token),
            vec![ok(nothing_listed())],
            the_folder_goes(&token, &[]),
        ]),
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
}

#[test]
fn a_merge_into_a_folder_that_no_page_holds_reads_each_name_within_the_budget() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                // The folder that stays holds more than one page shows.
                ok(r#"{"nextPageToken":"more","files":[]}"#.to_string()),
                // Each name is read alone, and each read counts.
                ok(nothing_listed()),
                ok(moved()),
                ok(nothing_listed()),
                ok(moved()),
            ],
        ]),
        "",
        &[],
    );
    assert!(changes.is_empty(), "the rest is the work of the next poll");
    let sent = requests_from(&transport, before);
    assert_eq!(
        sent.len(),
        10,
        "eight requests, the read of the folder that stays, and the feed"
    );
    assert!(sent[5].url.contains("name%20%3D%20%27a.txt%27"));
    assert!(sent[7].url.contains("name%20%3D%20%27z.txt%27"));
}

/// A merge that a failed move stopped: the own `a.txt` is in the
/// trash, `z.txt` is still in the own folder, and the maps name the
/// folder that stays.
fn a_merge_that_stops_halfway(
    transport: &Arc<ScriptedHttpTransport>,
) -> (GoogleDriveProvider, Vec<String>) {
    let (provider, token, stored) = after_a_new_folder(transport);
    let changes = poll(
        &provider,
        transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(listed(&[their_a()])),
                ok(own_a_in_the_trash()),
                // The move of `z.txt` fails.
                (500, String::new()),
                // The read after the removal of `a.txt`.
                ok(listed(&[their_a()])),
                ok(first_folder()),
            ],
        ]),
        "",
        &[],
    );
    assert!(changes.is_empty(), "{changes:?}");
    let stored = stored_after(&provider, stored);
    assert!(
        stored.iter().any(|record| record.contains(r#""token""#)),
        "the merge of the folder is still owed: {stored:?}"
    );
    (provider, stored)
}

/// The names of a listing, each with the id of its object.
fn names_and_ids(listing: &[RemoteEntry]) -> Vec<(String, String)> {
    listing
        .iter()
        .map(|entry| {
            (
                entry.path.as_str().to_string(),
                entry.id.clone().unwrap_or_default(),
            )
        })
        .collect()
}

#[test]
fn a_listing_during_a_merge_shows_the_children_that_have_not_moved_yet() {
    // A scan reads the folder while the merge is half done. A child
    // that is still in the own folder is not gone from the cloud: the
    // device must not put its local copy in the trash.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _stored) = a_merge_that_stops_halfway(&transport);
    let before = transport.recorded_requests().len();
    // The path of the folder, then the own folder, then the folder that
    // stays: a child that moves between the two reads is in one of
    // them.
    transport.push_response(200, two_folders("token-x"));
    transport.push_response(200, listed(&[own_z()]));
    transport.push_response(200, listed(&[their_a()]));
    let listing = provider
        .enumerate(&RemotePath::new("docs").expect("path"))
        .expect("listing");
    assert_eq!(
        names_and_ids(&listing),
        vec![
            ("docs/a.txt".to_string(), "ya".to_string()),
            ("docs/z.txt".to_string(), "xz".to_string()),
        ]
    );
    let sent = requests_from(&transport, before);
    assert_eq!(
        sent.len(),
        3,
        "the folder, the own folder, and what the folder holds"
    );
    assert!(
        sent[1].url.contains("%27fx%27%20in%20parents"),
        "{}",
        sent[1].url
    );
}

#[test]
fn a_lookup_during_a_merge_finds_a_child_that_has_not_moved_yet() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _stored) = a_merge_that_stops_halfway(&transport);
    // The path of the folder names the folder that stays, which does
    // not hold `z.txt` yet: the own folder does.
    transport.push_response(200, two_folders("token-x"));
    transport.push_response(200, nothing_listed());
    transport.push_response(200, listed(&[own_z()]));
    let entry = provider
        .stat(&RemotePath::new("docs/z.txt").expect("path"))
        .expect("lookup")
        .expect("the file is in the cloud");
    assert_eq!(entry.id.as_deref(), Some("xz"));
    // A name that neither folder holds is gone. The folder that stays
    // is read again: a merge can move the child between two reads.
    transport.push_response(200, two_folders("token-x"));
    transport.push_response(200, nothing_listed());
    transport.push_response(200, nothing_listed());
    transport.push_response(200, nothing_listed());
    assert!(
        provider
            .stat(&RemotePath::new("docs/gone.txt").expect("path"))
            .expect("lookup")
            .is_none()
    );
}

/// Another look read the way to the folder a moment ago. The name stands for the
/// folder that stays, and only a walk reads the own one that joins it. A look that
/// starts at the first one would call `z.txt` gone, and a removal of the user would
/// end with nothing done.
#[test]
fn a_look_after_another_one_during_a_merge_reads_the_own_folder_too() {
    let docs = RemotePath::new("docs").expect("path");
    for look in ["for the folder", "for the place of a new file"] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, _stored) = a_merge_that_stops_halfway(&transport);
        let found = if look == "for the folder" {
            transport.push_response(200, first_folder());
            let found = provider.resolve_folder_id(&docs, WalkFrom::Confirmed(FOLDER_ID_TRUST));
            found.expect("a look").expect("the folder that stays").0
        } else {
            transport.push_response(200, two_folders("token-x"));
            let new_file = docs.join("new.txt").expect("path");
            provider.ensure_parent_id(&new_file, None).expect("a walk")
        };
        assert_eq!(found, "fy", "{look}");
        transport.push_response(200, two_folders("token-x"));
        transport.push_response(200, nothing_listed());
        transport.push_response(200, listed(&[own_z()]));
        let entry = provider.stat(&docs.join("z.txt").expect("path"));
        let entry = entry.expect("lookup").expect("the file is in the cloud");
        assert_eq!(entry.id.as_deref(), Some("xz"), "{look}");
    }
}

/// A look begins at the own folder, which is trusted, and its request takes a while. In
/// that time the merge gives the name to the first folder and moves the file there. The
/// own folder holds it no more, and it is not gone.
#[test]
fn a_look_finds_a_child_that_the_merge_moves_while_its_request_runs() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _) = after_a_new_folder(&transport);
    let provider = Arc::new(provider);
    let docs = RemotePath::new("docs").expect("path");
    transport.push_response(200, folder("fx", "docs", ROOT, &token, &LATER));
    let found = provider.resolve_folder_id(&docs, WalkFrom::Confirmed(FOLDER_ID_TRUST));
    assert_eq!(found.expect("a look").expect("the own folder").0, "fx");
    provider.unbind_path("docs/z.txt");
    transport.push_response(200, nothing_listed());
    transport.while_request_runs(1, {
        let provider = provider.clone();
        move || {
            provider.distrust_folders_at("docs");
            provider.cache_mapping("docs", "fy");
        }
    });
    transport.push_response(200, two_folders(&token));
    let moved = in_the_first_folder("xz", "z.txt", b"content of z", "dev-x-op2");
    transport.push_response(200, listed(&[moved]));
    let entry = provider.stat(&docs.join("z.txt").expect("path"));
    let entry = entry.expect("lookup").expect("the file is in the cloud");
    assert_eq!(entry.id.as_deref(), Some("xz"));
}

#[test]
fn a_look_for_a_removal_in_a_folder_that_the_merge_has_not_moved_waits_for_the_merge() {
    // `inner` is in the own folder only. A look for a file in it reads
    // a folder that the merge empties, and the trash of that folder is
    // not where the path says.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _stored) = a_merge_that_stops_halfway(&transport);
    transport.push_response(200, two_folders("token-x"));
    transport.push_response(200, nothing_listed());
    transport.push_response(
        200,
        listed(&[folder("xi", "inner", "fx", "token-i", &LATER)]),
    );
    transport.push_response(200, nothing_listed());
    let waits = provider
        .look_for_removal(&RemotePath::new("docs/inner/x.txt").expect("path"), None)
        .expect_err("no answer before the merge is done");
    assert_eq!(
        waits.kind,
        ProviderErrorKind::Transient,
        "a removal on this device waits for the merge"
    );
}

#[test]
fn after_a_start_a_listing_shows_what_the_later_folder_holds_before_its_check() {
    // The daemon stopped before the check of a new folder, and the scan
    // at the start comes before the check. The path names the folder
    // that Drive made first; the files of this device are still in its
    // own folder.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    drop(provider);
    let provider = provider_after_a_stop(&transport, &stored);
    let before = transport.recorded_requests().len();
    transport.push_response(200, two_folders(&token));
    transport.push_response(200, listed(&[own_a(), own_z()]));
    transport.push_response(200, listed(&[their_a()]));
    let listing = provider
        .enumerate(&RemotePath::new("docs").expect("path"))
        .expect("listing");
    // `a.txt` is in both folders: the name stands for the object in the
    // folder that stays, which the merge keeps.
    assert_eq!(
        names_and_ids(&listing),
        vec![
            ("docs/a.txt".to_string(), "ya".to_string()),
            ("docs/z.txt".to_string(), "xz".to_string()),
        ]
    );
    assert_eq!(requests_from(&transport, before).len(), 3);
}

/// `z.txt` after the merge moved it into the folder that stays.
fn z_in_the_folder_that_stays() -> String {
    file("xz", "z.txt", "fy", b"content of z", "dev-x-op2", &LATER)
}

/// A save of `path` that writes over whatever is there.
fn save_to(
    provider: &GoogleDriveProvider,
    path: &str,
) -> Result<Box<dyn TransferSession>, ProviderError> {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("source");
    std::fs::write(&source, b"a save").expect("seed");
    provider.begin_upload(UploadRequest {
        folder_known: None,
        planned_hash: planned_hash(&source),
        local_source: source,
        remote_path: RemotePath::new(path).expect("path"),
        op_id: "dev-x-op9".to_string(),
        precondition: RemotePrecondition::None,
    })
}

#[test]
fn a_lookup_finds_a_child_that_the_merge_moves_between_two_reads() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _stored) = a_merge_that_stops_halfway(&transport);
    // The folder that stays does not hold `z.txt` yet, and the own
    // folder holds it no more: the merge moved it between the two
    // reads. A third read finds it.
    transport.push_response(200, two_folders("token-x"));
    transport.push_response(200, nothing_listed());
    transport.push_response(200, nothing_listed());
    transport.push_response(200, listed(&[z_in_the_folder_that_stays()]));
    let entry = provider
        .stat(&RemotePath::new("docs/z.txt").expect("path"))
        .expect("lookup")
        .expect("the file is in the cloud");
    assert_eq!(entry.id.as_deref(), Some("xz"));
}

#[test]
fn a_listing_shows_the_first_of_two_objects_of_one_name_in_the_own_folder() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _stored) = a_merge_that_stops_halfway(&transport);
    // Another device wrote a second `z.txt` into the own folder. A
    // lookup of the path finds the one that Drive made first.
    let z_first = file("wz", "z.txt", "fx", b"another z", "dev-w-op1", &FIRST);
    transport.push_response(200, two_folders("token-x"));
    transport.push_response(200, listed(&[own_z(), z_first]));
    transport.push_response(200, listed(&[their_a()]));
    let listing = provider
        .enumerate(&RemotePath::new("docs").expect("path"))
        .expect("listing");
    assert_eq!(
        names_and_ids(&listing),
        vec![
            ("docs/a.txt".to_string(), "ya".to_string()),
            ("docs/z.txt".to_string(), "wz".to_string()),
        ]
    );
}

/// The feed asks for a walk of a name when one of the objects that share it leaves it, and
/// for nothing else. What a listing or a lookup read last says who shares a name.
#[test]
fn the_feed_tells_of_a_shared_name_when_one_object_leaves_it() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let object = |id: &str, name: &str| file(id, name, ROOT, id.as_bytes(), id, &LONG_AGO);
    let lists = |objects: &[String]| {
        transport.push_response(200, listed(objects));
        provider.enumerate(&RemotePath::root()).expect("listing");
    };
    let changes_to = |id: &str, file: &str| format!(r#"{{"fileId":"{id}","file":{file}}}"#);
    let goes = |id: &str| format!(r#"{{"fileId":"{id}","removed":true}}"#);
    // The names that the feed tells of, for one entry and the lookup that it costs.
    let told = |entry: &str, lookup: &[String]| -> Vec<String> {
        let changes = poll(&provider, &transport, &[], entry, lookup);
        (changes.into_iter())
            .filter(|(_, kind)| *kind == RemoteChangeKind::FolderMoved)
            .map(|(path, _)| path)
            .collect()
    };
    let none = Vec::<String>::new();
    let [a1, a2] = ["a1", "a2"].map(|id| object(id, "a.txt"));
    let [c1, c2] = ["c1", "c2"].map(|id| object(id, "c.txt"));
    lists(&[a1.clone(), a2.clone(), c1.clone(), c2]);

    // An edit leaves the name shared, and the lookup of one name says nothing of another.
    let lookup = listed(&[a1.clone(), a2.clone()]);
    assert_eq!(told(&changes_to("a2", &a2), &[lookup]), none);
    let free = object("c2", "free.txt");
    let lookup = listed(std::slice::from_ref(&free));
    assert_eq!(told(&changes_to("c2", &free), &[lookup]), ["c.txt"]);

    // A listing shows one object of the name, and the two share nothing any more.
    let [d1, d2] = ["d1", "d2"].map(|id| object(id, "d.txt"));
    let other_folder = folder("other-id", "other", ROOT, "", &LONG_AGO);
    lists(&[a1, a2, c1, free, d1, d2, other_folder]);
    let free = object("c1", "free too.txt");
    let lookup = listed(std::slice::from_ref(&free));
    assert_eq!(told(&changes_to("c1", &free), &[lookup]), none);

    // An object that goes to another folder leaves the name with it.
    let moved = file("d2", "d.txt", "other-id", b"d2", "d2", &LONG_AGO);
    let lookup = listed(std::slice::from_ref(&moved));
    assert_eq!(told(&changes_to("d2", &moved), &[lookup]), ["d.txt"]);

    // Two devices made one file a moment ago, and one of the two is taken out.
    let young = |id: &str| file(id, "y.txt", ROOT, b"the same", id, &made_ago(1));
    let lookup = listed(&["y1", "y2"].map(young));
    assert_eq!(told(&changes_to("y2", &young("y2")), &[lookup]), none);
    assert_eq!(told(&goes("y2"), &[]), none);

    // One page has an edit of one object, which costs a lookup, and the end of the other one.
    let left = listed(&[object("a2", "a.txt")]);
    let page = [changes_to("a2", &object("a2", "a.txt")), goes("a1")].join(",");
    assert_eq!(told(&page, &[left]), ["a.txt"]);

    // Listings that are no walk come between the end of an object and the word of the feed.
    // The word is said all the same, and not again after the next listing.
    let [e1, e2] = ["e1", "e2"].map(|id| object(id, "e.txt"));
    lists(&[e1, e2.clone()]);
    lists(std::slice::from_ref(&e2));
    lists(std::slice::from_ref(&e2));
    assert_eq!(told(&goes("e1"), &[]), ["e.txt"]);
    lists(&[e2]);
    assert_eq!(told(&goes("e1"), &[]), none);

    // The listing shows the object under a free name of the same folder.
    let [f1, f2] = ["f1", "f2"].map(|id| object(id, "f.txt"));
    let free = object("f1", "f free.txt");
    lists(&[f1, f2.clone()]);
    lists(&[free.clone(), f2]);
    assert_eq!(told(&changes_to("f1", &free), &[]), ["f.txt"]);

    // The listing shows it as the second one of another name. The word is about the first one.
    let [z1, z2] = ["z1", "z2"].map(|id| object(id, "z.txt"));
    let [h1, second] = ["h1", "z2"].map(|id| object(id, "h.txt"));
    lists(&[z1.clone(), z2, h1.clone()]);
    lists(&[z1, h1.clone(), second.clone()]);
    let lookup = listed(&[h1, second.clone()]);
    assert_eq!(told(&changes_to("z2", &second), &[lookup]), ["z.txt"]);

    // The feed starts again after the end of an object, and no word of it comes.
    let [k1, k2] = ["k1", "k2"].map(|id| object(id, "k.txt"));
    lists(&[k1, k2.clone()]);
    lists(std::slice::from_ref(&k2));
    provider.the_feed_lost_its_place();
    lists(&[k2]);
    assert!(
        !provider
            .sharing_a_name
            .lock()
            .expect("lock")
            .contains_key("k1")
    );
}

/// Two files in `lib` share a name. One page of the feed removes one of them, and gives the folder
/// another name after that. The word names the path that the folder has now.
#[test]
fn a_shared_name_ends_under_the_new_name_of_its_folder() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let lib = |name: &str| folder("lib-id", name, ROOT, "", &LONG_AGO);
    let object = |id: &str| file(id, "a.txt", "lib-id", id.as_bytes(), id, &LONG_AGO);
    transport.push_response(200, listed(&[lib("lib")]));
    transport.push_response(200, listed(&["a1", "a2"].map(object)));
    let path = RemotePath::new("lib").expect("path");
    provider.enumerate(&path).expect("the folder");
    let page = format!(
        r#"{{"fileId":"a1","removed":true}},{{"fileId":"lib-id","file":{}}}"#,
        lib("source")
    );
    let lookup = listed(&[lib("source")]);
    let changes = poll(&provider, &transport, &[], &page, &[lookup]);
    let word = ("source/a.txt".to_string(), RemoteChangeKind::FolderMoved);
    assert!(changes.contains(&word), "{changes:?}");
}

#[test]
fn a_listing_whose_own_folder_went_away_is_tried_again() {
    // A listing that took the folder for empty would make a scan take
    // every file in it for gone from the cloud.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _stored) = a_merge_that_stops_halfway(&transport);
    transport.push_response(200, two_folders("token-x"));
    transport.push_response(404, String::new());
    let error = provider
        .enumerate(&RemotePath::new("docs").expect("path"))
        .expect_err("no listing");
    assert_eq!(error.kind, ProviderErrorKind::Transient);
}

#[test]
fn a_rename_in_the_own_folder_during_a_merge_removes_nothing() {
    // A lookup during the merge found `z.txt` in the own folder. Then
    // another device renamed it there. The file is still in the cloud:
    // the feed must not report `docs/z.txt` as removed.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _stored) = a_merge_that_stops_halfway(&transport);
    transport.push_response(200, two_folders("token-x"));
    transport.push_response(200, nothing_listed());
    transport.push_response(200, listed(&[own_z()]));
    provider
        .stat(&RemotePath::new("docs/z.txt").expect("path"))
        .expect("lookup")
        .expect("the file is in the cloud");
    let renamed = file("xz", "z2.txt", "fx", b"content of z", "dev-w-op1", &LATER);
    let changes = poll(
        &provider,
        &transport,
        // The merge waits for a later poll.
        &[(500, String::new())],
        &format!(r#"{{"fileId":"xz","file":{renamed}}}"#),
        &[own_folder("token-x"), first_folder()],
    );
    assert!(
        !changes
            .iter()
            .any(|(_, kind)| *kind == RemoteChangeKind::Removed),
        "{changes:?}"
    );
}

#[test]
fn after_a_start_a_listing_shows_what_a_later_folder_in_a_later_folder_holds() {
    // Both devices made `docs/sub`, and this device stopped before the
    // checks. The path names the two folders of the other device.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, docs_token, _sub_token, stored) = after_a_new_folder_in_a_new_folder(&transport);
    drop(provider);
    let provider = provider_after_a_stop(&transport, &stored);
    let before = transport.recorded_requests().len();
    let own_a = file("xa", "a.txt", "sx", b"content of a", "dev-x-op1", &LATER);
    let their_b = file("yb", "b.txt", "sy", b"content of b", "dev-y-op2", &FIRST);
    transport.push_response(200, two_folders(&docs_token));
    transport.push_response(200, listed(&[their_sub()]));
    transport.push_response(200, listed(&[own_a]));
    transport.push_response(200, listed(&[their_b]));
    let listing = provider
        .enumerate(&RemotePath::new("docs/sub").expect("path"))
        .expect("listing");
    assert_eq!(
        names_and_ids(&listing),
        vec![
            ("docs/sub/a.txt".to_string(), "xa".to_string()),
            ("docs/sub/b.txt".to_string(), "yb".to_string()),
        ]
    );
    let sent = requests_from(&transport, before);
    assert_eq!(sent.len(), 4);
    assert!(
        sent[2].url.contains("%27sx%27%20in%20parents"),
        "{}",
        sent[2].url
    );
}

#[test]
fn a_folder_that_a_lookup_finds_in_a_later_folder_takes_no_new_file() {
    // Both devices made `docs/sub`, and this device stopped before the
    // checks. A lookup finds `docs/sub` only in the own `docs`. A new
    // file under it waits for the merge: it must not go into the own
    // `sub`, which is not where the path says, nor into a third `sub`.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, docs_token, sub_token, stored) = after_a_new_folder_in_a_new_folder(&transport);
    drop(provider);
    let provider = provider_after_a_stop(&transport, &stored);
    let before = transport.recorded_requests().len();
    let walk = |last: String| {
        transport.push_response(200, two_folders(&docs_token));
        transport.push_response(200, nothing_listed());
        transport.push_response(200, listed(&[own_sub(&sub_token)]));
        transport.push_response(200, last);
    };
    // Two lookups find `a.txt` there; neither makes the path trusted.
    for _ in 0..2 {
        walk(listed(&[file(
            "xa",
            "a.txt",
            "sx",
            b"content of a",
            "dev-x-op1",
            &LATER,
        )]));
        let entry = provider
            .stat(&RemotePath::new("docs/sub/a.txt").expect("path"))
            .expect("lookup")
            .expect("the file is in the cloud");
        assert_eq!(entry.id.as_deref(), Some("xa"));
    }
    walk(nothing_listed());
    let error = save_to(&provider, "docs/sub/new.txt")
        .err()
        .expect("the save waits");
    assert_eq!(error.kind, ProviderErrorKind::Transient);
    let sent = requests_from(&transport, before);
    assert_eq!(sent.len(), 12);
    assert!(sent.iter().all(|request| request.method == "GET"));
}

#[test]
fn a_write_to_an_object_in_a_later_folder_waits_for_the_merge() {
    // This device stopped before the check of `docs`, and another
    // device put `b.txt` into the own folder. A write to it waits until
    // the merge moved it into the folder that stays: a save into the
    // own folder would stay there if that folder were kept.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    drop(provider);
    let provider = provider_after_a_stop(&transport, &stored);
    let before = transport.recorded_requests().len();
    let look_up_b = || {
        transport.push_response(200, two_folders(&token));
        transport.push_response(200, nothing_listed());
        transport.push_response(
            200,
            listed(&[file("wb", "b.txt", "fx", b"v1", "dev-w-op1", &LATER)]),
        );
    };
    let b = RemotePath::new("docs/b.txt").expect("path");
    look_up_b();
    let saved = save_to(&provider, "docs/b.txt")
        .err()
        .expect("the save waits");
    look_up_b();
    let removed = provider
        .delete(&b, "dev-x-op9", None)
        .expect_err("the removal waits");
    look_up_b();
    let moved = provider
        .move_object(
            &b,
            &RemotePath::new("c.txt").expect("path"),
            "dev-x-op9",
            None,
            None,
        )
        .expect_err("the move waits");
    for error in [saved, removed, moved] {
        assert_eq!(error.kind, ProviderErrorKind::Transient);
    }
    let sent = requests_from(&transport, before);
    assert_eq!(sent.len(), 9);
    assert!(sent.iter().all(|request| request.method == "GET"));
}

#[test]
fn a_file_with_the_name_of_a_later_folder_takes_nothing_from_it() {
    // Another device made a file `docs` first. The own folder of that
    // name joins no file.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    drop(provider);
    let provider = provider_after_a_stop(&transport, &stored);
    let before = transport.recorded_requests().len();
    let their_file = file("fy", "docs", ROOT, b"plain", "dev-y-op1", &FIRST);
    transport.push_response(200, listed(&[their_file, own_folder(&token)]));
    transport.push_response(200, nothing_listed());
    assert!(
        provider
            .stat(&RemotePath::new("docs/z.txt").expect("path"))
            .expect("lookup")
            .is_none()
    );
    assert_eq!(requests_from(&transport, before).len(), 2);
}

#[test]
fn a_folder_that_stays_under_another_name_takes_nothing_from_the_merge() {
    // A person renamed the folder that stays during the merge. The own
    // folder joins the name `docs`, not the folder under its new name.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _stored) = a_merge_that_stops_halfway(&transport);
    let before = transport.recorded_requests().len();
    transport.push_response(
        200,
        listed(&[folder("fy", "docs-old", ROOT, "token-y", &FIRST)]),
    );
    transport.push_response(200, listed(&[their_a()]));
    let listing = provider
        .enumerate(&RemotePath::new("docs-old").expect("path"))
        .expect("listing");
    assert_eq!(
        names_and_ids(&listing),
        vec![("docs-old/a.txt".to_string(), "ya".to_string())]
    );
    assert_eq!(requests_from(&transport, before).len(), 2);
}

/// What the tests of a folder in a folder start from: this device made
/// `docs` (`fx`) and `docs/sub` (`sx`), and put `docs/sub/a.txt` (`xa`)
/// into it. The answer holds the two tokens.
fn after_a_new_folder_in_a_new_folder(
    transport: &Arc<ScriptedHttpTransport>,
) -> (GoogleDriveProvider, String, String, Vec<String>) {
    let provider = checking_provider(transport);
    let before = transport.recorded_requests().len();
    make_file(
        &provider,
        transport,
        "docs/sub/a.txt",
        b"content of a",
        "dev-x-op1",
        "xa",
        &[
            nothing_listed(),
            nothing_listed(),
            r#"{"id":"fx"}"#.to_string(),
            r#"{"id":"sx"}"#.to_string(),
        ],
    );
    let sent = requests_from(transport, before);
    let token_of = |request: &HttpRequest| {
        body_of(request)["appProperties"]["vaporMade"]
            .as_str()
            .expect("a token")
            .to_string()
    };
    let (docs_token, sub_token) = (token_of(&sent[2]), token_of(&sent[3]));
    some_seconds_later(&provider);
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 3);
    (provider, docs_token, sub_token, stored)
}

fn own_sub(token: &str) -> String {
    folder("sx", "sub", "fx", token, &LATER)
}

fn their_sub() -> String {
    folder("sy", "sub", "fy", "token-sy", &FIRST)
}

/// The folder `sub` that stays, as a read of it by its id shows it: in
/// the folder `docs` that stays.
fn first_sub() -> String {
    r#"{"id":"sy","name":"sub","mimeType":"application/vnd.google-apps.folder","parents":["fy"]}"#
        .to_string()
}

fn trashed_folder(id: &str, name: &str, parent: &str, token: &str, twin: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder",
            "parents":["{parent}"],"trashed":true,
            "appProperties":{{"vaporMade":"{token}","vaporTwin":"{twin}"}}}}"#
    )
}

#[test]
fn a_folder_inside_the_later_folder_is_merged_the_same_way() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, docs_token, sub_token, stored) = after_a_new_folder_in_a_new_folder(&transport);
    let own_a = file("xa", "a.txt", "sx", b"content of a", "dev-x-op1", &LATER);
    let their_a = file("ya", "a.txt", "sy", b"content of a", "dev-y-op1", &FIRST);
    // The folder `sub` that stays is read up to the cloud root: it is
    // in `docs`, which is in the root.
    let the_path_of_sub = || vec![ok(first_sub()), ok(first_folder())];
    // First poll: `docs` is the later of two, and so is `sub` in it.
    // The inner merge runs first, and the outer one waits for it.
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&docs_token))],
            a_pass(&docs_token),
            vec![
                ok(listed(&[own_sub(&sub_token)])),
                ok(listed(&[their_sub()])),
                // `sub`: its file is there with the same content.
                ok(own_sub(&sub_token)),
            ],
            the_path_of_sub(),
            vec![
                ok(listed(std::slice::from_ref(&own_a))),
                ok(listed(std::slice::from_ref(&their_a))),
                // The note of the inner merge, before anything leaves.
                ok(moved()),
                ok(file_in_the_trash(
                    "xa",
                    "a.txt",
                    "sx",
                    b"content of a",
                    "dev-x-op1",
                    "ya",
                )),
                ok(listed(&[their_a])),
            ],
            the_path_of_sub(),
        ]),
        "",
        &[],
    );
    assert!(
        changes.is_empty(),
        "the walk is asked for when the outer folder is settled: {changes:?}"
    );
    // Second poll: `sub` is empty and goes, and then `docs`.
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(own_sub(&sub_token))],
            the_path_of_sub(),
            vec![ok(nothing_listed())],
            the_path_of_sub(),
            vec![
                ok(trashed_folder("sx", "sub", "fx", &sub_token, "sy")),
                ok(held(&[("xa", true)])),
            ],
            the_path_of_sub(),
            a_pass(&docs_token),
            vec![ok(nothing_listed())],
            vec![
                ok(first_folder()),
                ok(trashed_folder("fx", "docs", ROOT, &docs_token, "fy")),
                ok(held(&[("sx", true)])),
                ok(first_folder()),
            ],
        ]),
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)],
        "one walk covers both folders"
    );
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_folder_inside_the_later_folder_stops_when_the_outer_first_folder_leaves() {
    // A person removes the folder `docs` that Drive made first while
    // `sub` in it is merged. The folder `sub` that stays reads as not
    // in the trash, so its path up to the cloud root is read: it is
    // gone, and the inner merge ends before anything of `sub` moves.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, docs_token, sub_token, stored) = after_a_new_folder_in_a_new_folder(&transport);
    let docs_in_the_trash = first_folder().replace(r#""parents""#, r#""trashed":true,"parents""#);
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&docs_token))],
            vec![
                ok(own_folder(&docs_token)),
                ok(first_folder()),
                ok(listed(&[own_sub(&sub_token)])),
                ok(listed(&[their_sub()])),
                ok(own_sub(&sub_token)),
                ok(first_sub()),
                ok(docs_in_the_trash.clone()),
            ],
        ]),
        "",
        &[],
    );
    // The file in `sub` is checked now that its folder is settled:
    // it is alone under its name. The outer merge ends at its next
    // pass, for the same reason as the inner one.
    poll(
        &provider,
        &transport,
        &[
            ok(listed(&[file(
                "xa",
                "a.txt",
                "sx",
                b"content of a",
                "dev-x-op1",
                &LATER,
            )])),
            ok(own_folder(&docs_token)),
            ok(docs_in_the_trash),
            // What each of the two folders holds: nothing left the later
            // ones, and `sub` has no note.
            ok(listed(&[their_sub()])),
            ok(listed(&[own_sub(&sub_token)])),
        ],
        "",
        &[],
    );
    assert!(
        requests_from(&transport, before)
            .iter()
            .all(|request| request.method == "GET"),
        "nothing moves, and nothing goes to the trash"
    );
    assert!(stored_after(&provider, stored).is_empty());
}

fn own_deep(token: &str) -> String {
    folder("dx", "deep", "sx", token, &LATER)
}

fn their_deep() -> String {
    folder("dy", "deep", "sy", "token-dy", &FIRST)
}

/// The folder `deep` that stays, as a read of it by its id shows it:
/// in the folder `sub` that stays.
fn first_deep() -> String {
    r#"{"id":"dy","name":"deep","mimeType":"application/vnd.google-apps.folder","parents":["sy"]}"#
        .to_string()
}

#[test]
fn three_folders_one_inside_the_other_are_merged_from_the_inside_out() {
    // This device made `docs` (`fx`), `docs/sub` (`sx`), and
    // `docs/sub/deep` (`dx`), and put `docs/sub/deep/a.txt` (`xa`) into
    // it. The other device made the same three folders and the same
    // file first. Each merge waits while a folder in it is merged, so
    // the poll budget goes to the innermost one, and every folder ends.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    let before = transport.recorded_requests().len();
    make_file(
        &provider,
        &transport,
        "docs/sub/deep/a.txt",
        b"content of a",
        "dev-x-op1",
        "xa",
        &[
            nothing_listed(),
            nothing_listed(),
            r#"{"id":"fx"}"#.to_string(),
            r#"{"id":"sx"}"#.to_string(),
            r#"{"id":"dx"}"#.to_string(),
        ],
    );
    let sent = requests_from(&transport, before);
    let token_of = |request: &HttpRequest| {
        body_of(request)["appProperties"]["vaporMade"]
            .as_str()
            .expect("a token")
            .to_string()
    };
    let (docs_token, sub_token, deep_token) =
        (token_of(&sent[2]), token_of(&sent[3]), token_of(&sent[4]));
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 4);

    let own_a = file("xa", "a.txt", "dx", b"content of a", "dev-x-op1", &LATER);
    let their_a = file("ya", "a.txt", "dy", b"content of a", "dev-y-op1", &FIRST);
    let the_path_of_sub = || vec![ok(first_sub()), ok(first_folder())];
    let the_path_of_deep = || vec![ok(first_deep()), ok(first_sub()), ok(first_folder())];
    // First poll: `docs` is the later of two. Its merge finds `sub`, and
    // the merge of `sub` finds `deep`. The budget ends at the first read
    // of `deep`.
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&docs_token))],
            a_pass(&docs_token),
            vec![
                ok(listed(&[own_sub(&sub_token)])),
                ok(listed(&[their_sub()])),
                ok(own_sub(&sub_token)),
            ],
            the_path_of_sub(),
            vec![
                ok(listed(&[own_deep(&deep_token)])),
                ok(listed(&[their_deep()])),
                // The note of each inner merge, before anything leaves.
                ok(moved()),
                ok(own_deep(&deep_token)),
            ],
            the_path_of_deep(),
        ]),
        "",
        &[],
    );
    assert!(changes.is_empty(), "nothing is settled yet: {changes:?}");
    // Second poll: `deep` works first, and the two merges around it
    // spend nothing until it ended. Its file goes, then the folder.
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(own_deep(&deep_token))],
            the_path_of_deep(),
            vec![
                ok(listed(std::slice::from_ref(&own_a))),
                ok(listed(std::slice::from_ref(&their_a))),
                ok(moved()),
                ok(file_in_the_trash(
                    "xa",
                    "a.txt",
                    "dx",
                    b"content of a",
                    "dev-x-op1",
                    "ya",
                )),
                ok(listed(&[their_a])),
            ],
            the_path_of_deep(),
            vec![ok(nothing_listed())],
            the_path_of_deep(),
            vec![
                ok(trashed_folder("dx", "deep", "sx", &deep_token, "dy")),
                ok(held(&[("xa", true)])),
            ],
            the_path_of_deep(),
            // `deep` ended, so the merge of `sub` goes on: it is empty
            // now, and goes too.
            vec![ok(own_sub(&sub_token))],
            the_path_of_sub(),
            vec![ok(nothing_listed())],
            the_path_of_sub(),
            vec![
                ok(trashed_folder("sx", "sub", "fx", &sub_token, "sy")),
                ok(held(&[("dx", true)])),
            ],
            the_path_of_sub(),
            // The merge of `docs` starts its pass, and the budget ends.
            a_pass(&docs_token),
        ]),
        "",
        &[],
    );
    assert!(changes.is_empty(), "`docs` is not settled yet: {changes:?}");
    // Third poll: `docs` is empty and goes.
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            a_pass(&docs_token),
            vec![ok(nothing_listed())],
            vec![
                ok(first_folder()),
                ok(trashed_folder("fx", "docs", ROOT, &docs_token, "fy")),
                ok(held(&[("sx", true)])),
                ok(first_folder()),
            ],
        ]),
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)],
        "one walk covers the three folders"
    );
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_merge_that_a_stopped_daemon_left_goes_on_after_the_start() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    drop(provider);

    // The new provider knows the ids from the records, and reads the
    // name of the folder first, and the names of the files after it.
    let provider = provider_after_a_stop(&transport, &stored);
    check_at_the_next_poll(&provider);
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(listed(&[their_a()])),
                ok(own_a_in_the_trash()),
                ok(moved()),
                ok(listed(&[their_a()])),
                ok(first_folder()),
                ok(nothing_listed()),
            ],
            the_folder_goes(&token, &[("xa", true)]),
        ]),
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 1, "the file that moved: {stored:?}");
}

#[test]
fn a_removal_that_a_stopped_daemon_left_for_a_folder_is_finished_after_the_start() {
    for came_in in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, token, stored) = after_a_new_folder(&transport);
        drop(provider);
        // The daemon stopped after the own folder went to the trash,
        // before the listing after that request.
        let provider = provider_after_a_stop(&transport, &stored);
        check_at_the_next_poll(&provider);
        let other = folder("fy", "docs", ROOT, "token-y", &FIRST);
        let before = transport.recorded_requests().len();
        if came_in {
            let changes = poll(
                &provider,
                &transport,
                &[
                    ok(listed(std::slice::from_ref(&other))),
                    ok(folder_in_the_trash(&token)),
                    ok(first_folder()),
                    // Something came into the folder as it went. It
                    // moves into the folder that stays, and the own
                    // folder stays in the trash: Drive would bring it
                    // back with every file in it.
                    ok(listed(&[late_file()])),
                    ok(nothing_listed()),
                    ok(moved()),
                    ok(nothing_listed()),
                    ok(first_folder()),
                ],
                "",
                &[],
            );
            let sent = requests_from(&transport, before);
            assert_eq!(moves_into_the_first_folder(&sent), ["yl"]);
            assert_eq!(leave_the_trash_as_they_move(&sent), ["yl"]);
            assert_eq!(
                back_out_of_the_trash(&sent),
                Vec::<String>::new(),
                "the folder stays in the trash"
            );
            assert_eq!(
                changes,
                vec![(String::new(), RemoteChangeKind::FolderMoved)]
            );
        } else {
            let changes = poll(
                &provider,
                &transport,
                &[
                    ok(listed(std::slice::from_ref(&other))),
                    ok(folder_in_the_trash(&token)),
                    ok(first_folder()),
                    ok(held(&[("xa", true)])),
                ],
                "",
                &[],
            );
            assert!(
                requests_from(&transport, before)
                    .iter()
                    .all(|request| request.method == "GET")
            );
            // The checks of the two files run in a later poll, so the
            // walk is asked for at once.
            assert_eq!(
                changes,
                vec![(String::new(), RemoteChangeKind::FolderMoved)]
            );
        }
    }
}

#[test]
fn a_folder_removal_that_failed_after_its_request_is_finished_by_the_next_pass() {
    // The own folder went to the trash, and the listing of what it
    // holds failed. The folder is in the trash with the mark, and the
    // next pass sees it there before anything else.
    for first_still_there in [true, false] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, token, stored) = after_a_new_folder(&transport);
        poll(
            &provider,
            &transport,
            &answers(&[
                vec![ok(two_folders(&token))],
                a_pass(&token),
                vec![
                    ok(listed(&[own_a(), own_z()])),
                    ok(nothing_listed()),
                    ok(moved()),
                    ok(moved()),
                    ok(first_folder()),
                    ok(nothing_listed()),
                    ok(first_folder()),
                    ok(folder_in_the_trash(&token)),
                    (500, String::new()),
                ],
            ]),
            "",
            &[],
        );
        let stored = stored_after(&provider, stored);
        assert!(
            stored.iter().any(|record| record.contains("newFolder")),
            "the merge is still owed"
        );
        let moved_files = listed(&[
            in_the_first_folder("xa", "a.txt", b"content of a", "dev-x-op1"),
            in_the_first_folder("xz", "z.txt", b"content of z", "dev-x-op2"),
        ]);
        let before = transport.recorded_requests().len();
        if first_still_there {
            let changes = poll(
                &provider,
                &transport,
                &[
                    ok(moved_files),
                    ok(folder_in_the_trash(&token)),
                    ok(first_folder()),
                    ok(held(&[])),
                ],
                "",
                &[],
            );
            assert!(
                requests_from(&transport, before)
                    .iter()
                    .all(|request| request.method == "GET"),
                "the folder stays in the trash"
            );
            assert_eq!(
                changes,
                vec![(String::new(), RemoteChangeKind::FolderMoved)]
            );
        } else {
            // The folder that stays was removed meanwhile: the own one
            // comes back, then what moved, and the merge ends.
            let gone = first_folder().replace(r#""parents""#, r#""trashed":true,"parents""#);
            poll(
                &provider,
                &transport,
                &[
                    ok(moved_files),
                    ok(folder_in_the_trash(&token)),
                    ok(gone),
                    ok(r#"{"id":"fx","trashed":false}"#.to_string()),
                    ok(listed(&[
                        joined_and_gone("xa", "a.txt", "fx", false),
                        joined_and_gone("xz", "z.txt", "fx", false),
                    ])),
                    ok(moved()),
                    ok(moved()),
                    ok(nothing_listed()),
                ],
                "",
                &[],
            );
            let sent = requests_from(&transport, before);
            assert!(sent[3].url.contains("/files/fx?"));
            assert_eq!(body_of(&sent[3])["trashed"], false);
            let back: Vec<String> = writes_from(&transport, before)
                .into_iter()
                .map(|(id, _)| id)
                .collect();
            assert_eq!(back, ["fx", "xa", "xz"]);
        }
        assert!(
            !stored_after(&provider, stored)
                .iter()
                .any(|record| record.contains("newFolder")),
            "the merge ended"
        );
    }
}

#[test]
fn a_child_removal_that_did_not_see_its_end_is_finished_before_the_folder_goes() {
    // The own `a.txt` went to the trash, and the read after it failed.
    // The next pass lists the folder empty, and first finishes that
    // removal: the other `a.txt` is in the folder that stays.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(listed(&[their_a()])),
                ok(own_a_in_the_trash()),
                ok(moved()),
                (500, String::new()),
            ],
        ]),
        "",
        &[],
    );
    let stored = stored_after(&provider, stored);
    assert!(stored.iter().any(|record| record.contains("a.txt")));
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &answers(&[
            // The check of `z.txt`, which moved: alone under its name.
            vec![ok(listed(&[in_the_first_folder(
                "xz",
                "z.txt",
                b"content of z",
                "dev-x-op2",
            )]))],
            a_pass(&token),
            vec![
                ok(nothing_listed()),
                // The own `a.txt` by its id, and the other one.
                ok(own_a_in_the_trash()),
                ok(their_a()),
                ok(first_folder()),
                ok(nothing_listed()),
            ],
            the_folder_goes(&token, &[("xa", true)]),
        ]),
        "",
        &[],
    );
    let writes: Vec<HttpRequest> = requests_from(&transport, before)
        .into_iter()
        .filter(|request| request.method != "GET")
        .collect();
    assert_eq!(
        writes.len(),
        1,
        "only the folder goes; `a.txt` stays where it is"
    );
    assert!(writes[0].url.contains("/files/fx?"));
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_folder_that_a_person_renamed_before_it_went_comes_back() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    let renamed_in_the_trash =
        folder_in_the_trash(&token).replace(r#""name":"docs""#, r#""name":"docs 2""#);
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(nothing_listed()),
                ok(moved()),
                ok(moved()),
                ok(first_folder()),
                ok(nothing_listed()),
                ok(first_folder()),
                // The answer of the request shows the folder as it
                // went: under another name.
                ok(renamed_in_the_trash),
                ok(first_folder()),
                ok(r#"{"id":"fx","trashed":false}"#.to_string()),
            ],
        ]),
        "",
        &[],
    );
    let writes: Vec<HttpRequest> = requests_from(&transport, before)
        .into_iter()
        .filter(|request| request.method != "GET")
        .collect();
    let last = writes.last().expect("a write");
    assert!(last.url.contains("/files/fx?"));
    assert_eq!(body_of(last)["trashed"], false);
}

#[test]
fn an_object_that_the_user_was_asked_about_leaves_and_the_engine_walks_everything() {
    // The device of the later object was away for a day. A listing on
    // another device asked the user about the name by then. A walk of
    // everything is the one that withdraws such a question, so that is
    // the walk the provider asks for.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    let older = made_ago(86_400 + 60);
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[
                own("x-own", &LONG_AGO),
                theirs("a-theirs", &older),
            ])),
            ok(own_in_the_trash("x-own", "a-theirs").replace(
                r#""trashed":true"#,
                &format!(r#""trashed":true,"createdTime":"{}""#, *LONG_AGO),
            )),
            ok(listed(&[theirs("a-theirs", &older)])),
        ],
        "",
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)],
        "the root as the path: the engine walks everything"
    );
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn an_object_with_the_mark_that_is_not_in_the_trash_is_an_object_like_any_other() {
    // The owner took the object back out of the trash of Drive by
    // hand. It still carries the mark, and it is alone under its name.
    let marked = own_in_the_trash("x-own", "a-theirs").replace(r#""trashed":true,"#, "");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, listed(std::slice::from_ref(&marked)));
    let entries = provider.enumerate(&RemotePath::root()).expect("enumerate");
    assert_eq!(entries.len(), 1, "it is listed and syncs");
    assert_eq!(entries[0].id.as_deref(), Some("x-own"));
    let changes = poll(
        &provider,
        &transport,
        &[],
        &format!(r#"{{"fileId":"x-own","file":{marked}}}"#),
        &[],
    );
    assert_eq!(
        changes,
        vec![("n.txt".to_string(), RemoteChangeKind::CreatedOrModified)],
        "a change of it is a change of its path"
    );

    // A person removes it later. The mark is still on it, so the feed
    // entry does not say who removed it. The path is not reported as
    // removed, and it is not passed over either: the engine walks the
    // folder, finds no object under the name, and the deletion goes on
    // from there.
    let changes = poll(
        &provider,
        &transport,
        &[],
        &format!(
            r#"{{"fileId":"x-own","file":{}}}"#,
            own_in_the_trash("x-own", "a-theirs")
        ),
        &[],
    );
    assert_eq!(
        changes,
        vec![(String::new(), RemoteChangeKind::FolderMoved)]
    );
}

#[test]
fn a_removal_with_no_metadata_is_reported_for_the_engine_to_confirm() {
    // Drive empties its trash after 30 days, and the feed then gives
    // an id and nothing else: no mark. A device that was away, with a
    // row that still holds that id, gets the removal of the path. The
    // engine asks Drive for the path before it removes the local file
    // (only a lookup that answers "no object" confirms a deletion),
    // finds the object that keeps the name, and removes nothing.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with(transport.clone());
    provider.restore_remote_ids(vec![identity("n.txt", RemoteEntryKind::File, "x-own")]);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    assert_eq!(
        poll(
            &provider,
            &transport,
            &[],
            r#"{"fileId":"x-own","removed":true}"#,
            &[]
        ),
        vec![("n.txt".to_string(), RemoteChangeKind::Removed)]
    );
    // That lookup finds the object that the name stands for.
    transport.push_response(200, listed(&[theirs("a-theirs", &FIRST)]));
    let stat = provider
        .stat(&RemotePath::new("n.txt").expect("path"))
        .expect("stat")
        .expect("the path has an object");
    assert_eq!(stat.id.as_deref(), Some("a-theirs"));
}

#[test]
fn two_objects_that_are_in_drive_from_before_follow_the_new_rule_and_nothing_is_written() {
    // A pair from before this rule, with other content: the name stood
    // for the lower id, and stands for the older object now.
    let older = file(
        "z-older",
        "n.txt",
        ROOT,
        b"the older bytes",
        "dev-y-op1",
        &LONG_AGO,
    );
    let newer = file(
        "a-newer",
        "n.txt",
        ROOT,
        b"the newer bytes",
        "dev-x-op1",
        &FIRST,
    );
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with(transport.clone());
    // The index of this device holds the lower id for the path.
    provider.restore_remote_ids(vec![identity("n.txt", RemoteEntryKind::File, "a-newer")]);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    let before = transport.recorded_requests().len();

    // The scan lists one entry for the name, the older object, and
    // asks the user about the name: the other object stays in the
    // cloud. The engine compares the entry with its row. A local file
    // that equals the row takes the content of the entry, and one that
    // changed is kept next to it as a conflict copy.
    transport.push_response(200, listed(&[newer.clone(), older.clone()]));
    let listing = provider
        .enumerate_with_unsyncable(&RemotePath::root())
        .expect("listing");
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].id.as_deref(), Some("z-older"));
    assert_eq!(
        listing.entries[0].content_hash.as_deref(),
        Some(md5_hex_of_bytes(b"the older bytes").as_str())
    );
    assert_eq!(listing.twins.len(), 1, "the question stays open");

    // A lookup of the path gives the same object from now on.
    transport.push_response(200, older);
    let stat = provider
        .stat(&RemotePath::new("n.txt").expect("path"))
        .expect("stat")
        .expect("present");
    assert_eq!(stat.id.as_deref(), Some("z-older"));
    // A change of the object that lost the name is no change of the
    // path, and costs no request.
    let changes = poll(
        &provider,
        &transport,
        &[],
        &format!(r#"{{"fileId":"a-newer","file":{newer}}}"#),
        &[listed(&[
            file(
                "z-older",
                "n.txt",
                ROOT,
                b"the older bytes",
                "dev-y-op1",
                &LONG_AGO,
            ),
            file(
                "a-newer",
                "n.txt",
                ROOT,
                b"the newer bytes",
                "dev-x-op1",
                &FIRST,
            ),
        ])],
    );
    assert!(changes.is_empty(), "{changes:?}");
    assert!(
        requests_from(&transport, before)
            .iter()
            .all(|request| request.method == "GET"),
        "no object of a pair that is there from before is changed"
    );
}

#[test]
fn of_two_cloud_root_folders_with_one_name_the_older_one_is_the_root() {
    // A device that adopted the newer one finds another identity at
    // its path. The engine then holds the profile and asks
    // (`root-replaced`), and mirrors nothing.
    let two_roots = format!(
        r#"{{"files":[
            {{"id":"a-newer-root","name":"Vapor","mimeType":"application/vnd.google-apps.folder","createdTime":"{}"}},
            {{"id":"z-older-root","name":"Vapor","mimeType":"application/vnd.google-apps.folder","createdTime":"{}"}}
        ]}}"#,
        *FIRST, *LONG_AGO
    );
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_with(transport.clone());
    transport.push_response(200, two_roots.clone());
    assert_eq!(
        provider.root_identity("/Vapor").expect("identity"),
        Some("z-older-root".to_string())
    );
    transport.push_response(200, two_roots);
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    assert_eq!(provider.root_ancestry(), ["z-older-root"]);
    assert!(
        transport
            .recorded_requests()
            .iter()
            .all(|request| request.method == "GET"),
        "neither folder is changed"
    );
}

#[test]
fn a_time_that_another_program_set_orders_the_two_objects_as_it_says() {
    // `createdTime` can be set by the program that makes an object. A
    // desktop client can send the time of the local file. The rule
    // takes the time as the object carries it, so the object with the
    // earlier one has the name. No time here is the one of this create:
    // nobody takes an object out, and the listing asks about the name
    // at once.
    for (made, has_the_name) in [(LONG_AGO.clone(), "a-theirs"), (made_ago(1), "x-own")] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, stored) = after_a_create(&transport, "x-own");
        let dated =
            theirs("a-theirs", &made).replace(r#""appProperties":{"vaporOpId":"dev-y-op7"},"#, "");
        let both = listed(&[own("x-own", &LATER), dated]);
        assert!(poll(&provider, &transport, &[ok(both.clone())], "", &[]).is_empty());
        assert!(stored_after(&provider, stored).is_empty());
        transport.push_response(200, both);
        let listing = provider
            .enumerate_with_unsyncable(&RemotePath::root())
            .expect("listing");
        assert_eq!(listing.entries[0].id.as_deref(), Some(has_the_name));
        assert_eq!(listing.twins.len(), 1);
        assert_eq!(listing.twins[0].objects[0].id, has_the_name);
    }
}

/// A file from before the upload is no second one of the same create, also when an upload
/// of Vapor made it: somebody gave it the name since. Nor is a young one that had another
/// name first, or that a move of Vapor brought to the name. An upload counts from its begin:
/// with a large file the other device can be done half an hour earlier.
#[test]
fn only_a_file_from_the_time_of_the_upload_is_a_twin() {
    let half_an_hour = Duration::from_secs(1_800);
    let (tag, name) = (r#""vaporOpId":"dev-y-op7""#, r#""name":"n.txt""#);
    let moved = format!(r#"{tag},"vaporMoved":"{}""#, md5_hex_of_bytes(b"dev-y-op7"));
    let renamed = format!(r#"{name},"originalFilename":"older.txt""#);
    let named_so_first = format!(r#"{name},"originalFilename":"n.txt""#);
    let spelled = format!(r#"{name},"originalFilename":"N.txt""#);
    for (took, made, what, is_a_twin) in [
        (Duration::ZERO, LONG_AGO.clone(), (tag, tag), false),
        (Duration::ZERO, made_ago(60 + 1_500), (tag, tag), false),
        (half_an_hour, made_ago(60 + 1_500), (tag, tag), true),
        (half_an_hour, LONG_AGO.clone(), (tag, tag), false),
        (
            Duration::ZERO,
            FIRST.clone(),
            (name, &*named_so_first),
            true,
        ),
        (Duration::ZERO, FIRST.clone(), (name, &*spelled), true),
        (Duration::ZERO, FIRST.clone(), (name, &*renamed), false),
        (Duration::ZERO, FIRST.clone(), (tag, &*moved), false),
    ] {
        let case = format!(
            "an upload of {took:?}, the other file of {made} with {}",
            what.1
        );
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = checking_provider(&transport);
        transport.push_response(200, listed(&[]));
        let md5 = md5_hex_of_bytes(b"same bytes");
        transport.push_response(200, format!(r#"{{"id":"x-own","md5Checksum":"{md5}"}}"#));
        let scratch = tempfile::TempDir::new().expect("scratch");
        let source = scratch.path().join("source");
        std::fs::write(&source, b"same bytes").expect("seed");
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: None,
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: RemotePath::new("n.txt").expect("path"),
                op_id: "dev-x-op1".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .expect("session");
        crate::time::run_ahead_by(crate::time::Ahead {
            by: took,
            asleep: Duration::ZERO,
        });
        session.step(u64::MAX).expect("it lands");
        let first = theirs("a-theirs", &made).replace(what.0, what.1);
        // Drive spells the first name of both files in one way.
        let mut own = own("x-own", &LATER);
        if what.1 == spelled {
            own = own.replace(what.0, what.1);
        }
        let mut answers = vec![ok(listed(&[own, first.clone()]))];
        if is_a_twin {
            answers.push(ok(own_in_the_trash("x-own", "a-theirs")));
            answers.push(ok(listed(&[first])));
        }
        let before = transport.recorded_requests().len();
        let changes = poll(&provider, &transport, &answers, "", &[]);
        let look = &requests_from(&transport, before)[0].url;
        assert!(look.contains("originalFilename"), "{look}");
        assert_eq!(changes.is_empty(), !is_a_twin, "{case}: {changes:?}");
        assert!(stored_after(&provider, Vec::new()).is_empty(), "{case}");
        crate::time::run_ahead_by(crate::time::Ahead::default());
    }
}

#[test]
fn a_lookup_that_fails_leaves_a_bound_path_with_its_object_and_asks_for_a_walk() {
    // The path is bound to the object that Drive made first. The feed
    // reports a change of a second object of that name, and the
    // request that says which object the name stands for fails.
    let first = file("z-first", "n.txt", ROOT, b"one", "dev-y-op1", &FIRST);
    let second = file("a-second", "n.txt", ROOT, b"two", "dev-x-op1", &LATER);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, listed(&[first.clone(), second.clone()]));
    provider
        .stat(&RemotePath::new("n.txt").expect("path"))
        .expect("stat")
        .expect("present");

    let before = transport.recorded_requests().len();
    transport.push_response(
        200,
        format!(
            r#"{{"newStartPageToken":"next","changes":[{{"fileId":"a-second","file":{second}}}]}}"#
        ),
    );
    transport.push_response(429, "");
    let changes = match provider.poll_changes(Some("token"), 100).expect("poll") {
        ChangesPoll::Page(page) => page.changes,
        other => panic!("expected a page, got {other:?}"),
    };
    assert_eq!(requests_from(&transport, before).len(), 2);
    assert_eq!(changes.len(), 1);
    assert_eq!(
        (changes[0].path.as_str(), &changes[0].kind),
        ("", &RemoteChangeKind::FolderMoved),
        "no change of the path with the content of the second object: the folder that holds it is walked"
    );
    assert!(changes[0].content_hash.is_none());

    // The path still is the first object: a change of it is a change
    // of the path, with no request.
    let changes = poll(
        &provider,
        &transport,
        &[],
        &format!(r#"{{"fileId":"z-first","file":{first}}}"#),
        &[],
    );
    assert_eq!(
        changes,
        vec![("n.txt".to_string(), RemoteChangeKind::CreatedOrModified)]
    );
    // A removal of the second object is no removal of the path.
    let changes = poll(
        &provider,
        &transport,
        &[],
        r#"{"fileId":"a-second","removed":true}"#,
        &[],
    );
    assert!(changes.is_empty(), "{changes:?}");
}

#[test]
fn a_file_in_the_second_folder_of_one_name_is_not_the_file_at_the_path() {
    // This device made `docs` (`fx`) and `docs/a.txt` (`xa`), and its
    // maps hold both. Another device made a second `docs` (`fy`) with
    // its own `a.txt` in it. The path of that file reads `docs/a.txt`
    // by the names above it, and it is not the object at that path.
    let transport = Arc::new(ScriptedHttpTransport::new());
    // No check of a create runs in this test.
    let provider = ensured_provider(transport.clone());
    make_file(
        &provider,
        &transport,
        "docs/a.txt",
        b"content of a",
        "dev-x-op1",
        "xa",
        &[
            nothing_listed(),
            nothing_listed(),
            r#"{"id":"fx"}"#.to_string(),
        ],
    );
    some_seconds_later(&provider);
    transport.push_response(
        200,
        listed(&[folder("fx", "docs", ROOT, "token-x", &FIRST)]),
    );
    transport.push_response(200, listed(&[own_a()]));
    provider
        .stat(&RemotePath::new("docs/a.txt").expect("path"))
        .expect("stat")
        .expect("present");

    let their_file = file("ya", "a.txt", "fy", b"other content", "dev-y-op1", &LATER);
    let their_folder = format!(
        r#"{{"id":"fy","name":"docs","mimeType":"application/vnd.google-apps.folder","parents":["{ROOT}"]}}"#
    );
    let changes = poll(
        &provider,
        &transport,
        &[],
        &format!(r#"{{"fileId":"ya","file":{their_file}}}"#),
        // The folder of the changed file is read to know its path.
        &[their_folder],
    );
    assert!(
        changes.is_empty(),
        "no change of `docs/a.txt` with the content of the other file: {changes:?}"
    );

    // The path still is the own file. A removal of the other file is
    // no removal of the path.
    let changes = poll(
        &provider,
        &transport,
        &[],
        r#"{"fileId":"ya","removed":true}"#,
        &[],
    );
    assert!(changes.is_empty(), "{changes:?}");
    let changes = poll(
        &provider,
        &transport,
        &[],
        &format!(r#"{{"fileId":"xa","file":{}}}"#, own_a()),
        &[],
    );
    assert_eq!(
        changes,
        vec![(
            "docs/a.txt".to_string(),
            RemoteChangeKind::CreatedOrModified
        )]
    );
}
#[test]
fn a_create_that_ends_with_no_outcome_is_checked_all_the_same() {
    // A request that never came to an outcome (a panic in it) leaves
    // its record with the daemon. The object can be there, so the
    // check is owed in this run, and it ends the record.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    let report = super::super::twins::NewObjectReport::of_a_folder(
        &provider.twins,
        ROOT,
        ROOT,
        "docs",
        "token-x",
    );
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 1);
    assert!(
        poll(&provider, &transport, &[], "", &[]).is_empty(),
        "no check while the request is on its way"
    );
    drop(report);
    // The name, and then the trash of the folder: no folder of this
    // create is in either.
    let changes = poll(
        &provider,
        &transport,
        &[ok(nothing_listed()), ok(nothing_listed())],
        "",
        &[],
    );
    assert!(changes.is_empty());
    assert_eq!(stored_after(&provider, stored).len(), 1);
    assert_eq!(provider.how_many_can_come_late(), 1);
}

/// The records of folders in the cloud root whose creates got no answer.
fn folders_with_no_answer(provider: &GoogleDriveProvider, names: &[&str]) -> Vec<String> {
    for name in names {
        let token = format!("token-{name}");
        let twins = &provider.twins;
        drop(super::super::twins::NewObjectReport::of_a_folder(
            twins, ROOT, ROOT, name, &token,
        ));
    }
    let stored = stored_after(provider, Vec::new());
    assert_eq!(stored.len(), names.len());
    stored
}

/// Two tries to make the folder got no answer, Drive never made it, and the daemon
/// starts again. The next upload looks for the folder under its name and one time in
/// the trash, and makes it. It waits for no poll.
#[test]
fn a_folder_that_drive_never_made_is_made_right_after_a_restart() {
    for is_checked in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let stored = folders_with_no_answer(&checking_provider(&transport), &["docs", "docs"]);
        let provider = provider_after_a_stop(&transport, &stored);
        check_at_the_next_poll(&provider);
        let mut looks = vec![nothing_listed(), nothing_listed(), nothing_listed()];
        if is_checked {
            let nothing = [
                ok(nothing_listed()),
                ok(nothing_listed()),
                ok(nothing_listed()),
            ];
            assert!(poll(&provider, &transport, &nothing, "", &[]).is_empty());
            assert_eq!(provider.how_many_can_come_late(), 2);
            looks.pop();
        }
        looks.push(r#"{"id":"fx"}"#.to_string());
        let (body, op_id): (&[u8], _) = (b"content", "dev-x-op1");
        make_file(
            &provider,
            &transport,
            "docs/a.txt",
            body,
            op_id,
            "xa",
            &looks,
        );
    }
}

/// One such record, and the stop came in the middle of a join: the own folder is still
/// under its name with the note of the join, or in the trash as the later one of two. A
/// check that runs at this moment can be at it too. What the join moved comes back
/// first, so no read says that something is gone.
#[test]
fn a_join_that_a_stop_cut_before_its_record_holds_the_reads_of_its_name() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let stored = folders_with_no_answer(&checking_provider(&transport), &["docs"]);
    let provider = provider_after_a_stop(&transport, &stored);
    let own = |more: &str| {
        format!(
            r#"{{"id":"fx","name":"docs","mimeType":"application/vnd.google-apps.folder",
            "parents":["root-folder"],"appProperties":{{"vaporMade":"token-docs",{more}}}}}"#
        )
    };
    transport.push_response(200, listed(&[own(r#""vaporJoins":"f0""#)]));
    assert_the_join_comes_first(&provider);

    let check = provider.twins_running.lock().expect("lock");
    transport.push_response(200, nothing_listed());
    assert_the_join_comes_first(&provider);
    drop(check);

    transport.push_response(200, nothing_listed());
    transport.push_response(200, listed(&[own(r#""vaporTwin":"f0""#)]));
    assert_the_join_comes_first(&provider);
    // The trash is read one time only.
    transport.push_response(200, nothing_listed());
    assert_the_join_comes_first(&provider);
}

fn assert_the_join_comes_first(provider: &GoogleDriveProvider) {
    let path = RemotePath::new("docs/a.txt").expect("path");
    let error = provider.stat(&path).expect_err("the join comes first");
    assert_eq!(error.kind, vapor_shared::ProviderErrorKind::Transient);
    assert!(
        error.message.contains("joined another one"),
        "{}",
        error.message
    );
}

/// Two creates in one folder had no answer. One poll checks both.
#[test]
fn creates_next_to_each_other_are_checked_in_one_poll() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    folders_with_no_answer(&provider, &["docs", "more"]);
    let nothing = [
        ok(nothing_listed()),
        ok(nothing_listed()),
        ok(nothing_listed()),
    ];
    assert!(poll(&provider, &transport, &nothing, "", &[]).is_empty());
    assert_eq!(provider.how_many_can_come_late(), 2);
}

/// The feed starts again, and the entry of the late folder is in the part that nobody
/// reads. The name is checked at the next poll.
#[test]
fn a_late_create_is_looked_for_again_when_the_feed_lost_its_place() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    folders_with_no_answer(&provider, &["docs"]);
    let nothing = [ok(nothing_listed()), ok(nothing_listed())];
    assert!(poll(&provider, &transport, &nothing, "", &[]).is_empty());
    // Nothing is due.
    assert!(poll(&provider, &transport, &[], "", &[]).is_empty());
    provider.the_feed_lost_its_place();
    assert!(poll(&provider, &transport, &nothing, "", &[]).is_empty());
    assert_eq!(provider.how_many_can_come_late(), 1);
}

/// A look found the late folder at its path before the feed told of it. Its name is
/// checked all the same: another folder can have the name too, or get it later.
#[test]
fn a_late_folder_that_a_look_found_first_is_checked_too() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    folders_with_no_answer(&provider, &["docs"]);
    let nothing = [ok(nothing_listed()), ok(nothing_listed())];
    assert!(poll(&provider, &transport, &nothing, "", &[]).is_empty());
    assert_eq!(provider.how_many_can_come_late(), 1);
    provider.cache_mapping("docs", "fx");
    let late = folder("fx", "docs", ROOT, "token-docs", &LATER);
    let entry = format!(r#"{{"fileId":"fx","file":{late}}}"#);
    poll(&provider, &transport, &[], &entry, &[]);
    assert_eq!(provider.how_many_can_come_late(), 0);
}

/// A look found the folder of another device at the name while the own one was on its way,
/// so the path stands for that one. Then the other device removed it, and the feed did not
/// tell of that yet. The check finds the own folder alone, and the path gets no trust.
#[test]
fn a_path_of_a_folder_that_left_has_no_trust_after_the_check() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    provider.cache_mapping("docs", "fp");
    let seen = provider.trust_changes_so_far();
    assert!(provider.trust_folder(seen, "docs", "fp", crate::time::instant()));
    let alone = listed(&[folder("fx", "docs", ROOT, &token, &LATER)]);
    poll(&provider, &transport, &[ok(alone)], "", &[]);
    assert_eq!(provider.trusted_folder_id("docs"), None);
}

/// The create of a folder had no answer, and the folder that holds it joins another one.
/// The join looks for the new folder, finds nothing, and its record waits for the feed.
#[test]
fn a_late_create_in_a_folder_that_joins_another_one_waits_too() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _stored) = after_a_new_folder(&transport);
    drop(super::super::twins::NewObjectReport::of_a_folder(
        &provider.twins,
        ROOT,
        "fx",
        "sub",
        "token-sub",
    ));
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                // The trash of `sub`. Then Drive is busy, and the join waits.
                ok(nothing_listed()),
                (503, String::new()),
            ],
        ]),
        "",
        &[],
    );
    assert_eq!(provider.how_many_can_come_late(), 1);
}

/// A create waits a day for its object, and the newest ones only.
#[test]
fn the_wait_for_a_late_create_has_an_end() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    let names: Vec<String> = (0..257).map(|number| format!("n{number}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let stored = folders_with_no_answer(&provider, &names);
    for record in &stored {
        provider
            .twins
            .lock()
            .expect("lock")
            .end_with_no_object(record);
    }
    let left = stored_after(&provider, stored.clone());
    assert_eq!(left, stored[1..], "the oldest one ends");
    assert_eq!(provider.how_many_can_come_late(), 256);

    let mut record: serde_json::Value = serde_json::from_str(&stored[1]).expect("a record");
    let made_at = record["newFolder"]["madeAtMs"].as_u64().expect("a time");
    record["newFolder"]["madeAtMs"] = (made_at - 24 * 60 * 60 * 1_000 - 1_000).into();
    let old = vec![record.to_string()];
    let provider = provider_after_a_stop(&transport, &old);
    check_at_the_next_poll(&provider);
    let nothing = [ok(nothing_listed()), ok(nothing_listed())];
    assert!(poll(&provider, &transport, &nothing, "", &[]).is_empty());
    assert_eq!(stored_after(&provider, old.clone()), old);
    assert!(poll(&provider, &transport, &[], "", &[]).is_empty());
    assert_eq!(stored_after(&provider, old), Vec::<String>::new());
}

#[test]
fn a_file_that_goes_in_chunks_reports_its_create_with_the_last_chunk() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("large");
    let content = vec![7_u8; (SIMPLE_UPLOAD_MAX_BYTES + 1) as usize];
    std::fs::write(&source, &content).expect("seed");
    transport.push_response(200, nothing_listed());
    transport.push_response_with_headers(
        200,
        "",
        vec![(
            "Location".to_string(),
            "https://upload.example/session".to_string(),
        )],
    );
    let mut session = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("large.bin").expect("path"),
            op_id: "dev-x-op1".to_string(),
            precondition: RemotePrecondition::Absent,
        })
        .expect("session");
    session.step(u64::MAX).expect("the session opens");
    assert!(
        stored_after(&provider, Vec::new()).is_empty(),
        "no record before the request that makes the file"
    );

    // Drive takes a part of the last chunk and makes no file: the
    // record of that try ends.
    transport.push_response_with_headers(
        308,
        "",
        vec![("Range".to_string(), "bytes=0-262143".to_string())],
    );
    session.step(u64::MAX).expect("a part of the chunk");
    assert!(
        stored_after(&provider, Vec::new()).is_empty(),
        "started and ended: no file was made"
    );

    // The rest is the last chunk again, and its answer does not come:
    // the file can be there, so the record stays.
    transport.push_transport_error("the connection broke");
    session.step(u64::MAX).expect_err("no answer");
    drop(session);
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert!(stored[0].contains(&md5_hex_of_bytes(&content)));
    assert!(stored[0].contains("large.bin"));
}

#[test]
fn a_removal_whose_answer_did_not_come_finds_its_object_by_its_id() {
    // A person renamed the own object between the read and the request
    // that put it in the trash, and the answer of that request did not
    // come. The object is not under its name, and not in the trash
    // under it either: it is found by its id, and comes back.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    transport.push_response(
        200,
        listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)]),
    );
    transport.push_transport_error("the connection broke");
    transport.push_response(200, r#"{"newStartPageToken":"next","changes":[]}"#);
    provider.poll_changes(Some("token"), 100).expect("poll");
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 1);
    assert!(
        stored[0].contains(r#""id":"x-own""#),
        "the record holds the id"
    );
    drop(provider);

    let provider = provider_after_a_stop(&transport, &stored);
    let renamed_in_the_trash =
        own_in_the_trash("x-own", "a-theirs").replace(r#""name":"n.txt""#, r#""name":"m.txt""#);
    let before = transport.recorded_requests().len();
    let changes = poll(
        &provider,
        &transport,
        &[
            ok(listed(&[theirs("a-theirs", &FIRST)])),
            ok(renamed_in_the_trash),
            ok(r#"{"id":"x-own","trashed":false}"#.to_string()),
        ],
        "",
        &[],
    );
    assert!(changes.is_empty());
    let sent = requests_from(&transport, before);
    assert!(sent[1].url.contains("/files/x-own?"));
    assert_eq!(body_of(&sent[2])["trashed"], false);
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_save_after_a_restart_settles_the_name_of_its_new_object() {
    // The daemon stopped before the check of a new file ran. After the
    // start the record gives the id of the file, so a save into it
    // still reads the name first.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    drop(provider);
    let provider = provider_with(transport.clone());
    assert!(provider.resume_follow_ups(stored.clone()).is_empty());
    provider.restore_remote_ids(vec![identity("n.txt", RemoteEntryKind::File, "x-own")]);
    transport.push_response(200, ROOT_LISTING);
    provider.ensure_cloud_root("/Vapor").expect("ensure");

    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("source");
    std::fs::write(&source, b"a newer save").expect("seed");
    for answer in [
        // The lookup of the path: the object that the maps hold.
        own("x-own", &LATER),
        // The name: the other device made it first, with one content.
        listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)]),
        own_in_the_trash("x-own", "a-theirs"),
        listed(&[theirs("a-theirs", &FIRST)]),
        // The object that the name stands for now.
        listed(&[theirs("a-theirs", &FIRST)]),
    ] {
        transport.push_response(200, answer);
    }
    let before = transport.recorded_requests().len();
    provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("n.txt").expect("path"),
            op_id: "dev-x-op2".to_string(),
            precondition: RemotePrecondition::HashEquals(md5_hex_of_bytes(b"same bytes")),
        })
        .expect("a session over the object that keeps the name");
    let sent = requests_from(&transport, before);
    assert_eq!(sent[2].method, "PATCH");
    assert!(sent[2].url.contains("/files/x-own?"));
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_save_two_folders_deep_settles_the_folder_at_the_top_first() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, docs_token, sub_token, _stored) = after_a_new_folder_in_a_new_folder(&transport);
    provider.twins.lock().expect("lock").wait = Some(Duration::from_secs(3_600));
    // A lookup binds the path to the own file.
    transport.push_response(200, listed(&[own_folder_with_no_note(&docs_token)]));
    transport.push_response(200, listed(&[own_sub(&sub_token)]));
    transport.push_response(
        200,
        listed(&[file(
            "xa",
            "a.txt",
            "sx",
            b"content of a",
            "dev-x-op1",
            &LATER,
        )]),
    );
    provider
        .stat(&RemotePath::new("docs/sub/a.txt").expect("path"))
        .expect("stat")
        .expect("present");
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("source");
    std::fs::write(&source, b"a newer save").expect("seed");
    // The lookup of the path, and the name of `docs`: the other device
    // made it first.
    transport.push_response(
        200,
        file("xa", "a.txt", "sx", b"content of a", "dev-x-op1", &LATER),
    );
    transport.push_response(200, two_folders(&docs_token));
    let before = transport.recorded_requests().len();
    let error = provider
        .begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash(&source),
            local_source: source,
            remote_path: RemotePath::new("docs/sub/a.txt").expect("path"),
            op_id: "dev-x-op9".to_string(),
            precondition: RemotePrecondition::HashEquals(md5_hex_of_bytes(b"content of a")),
        })
        .err()
        .expect("the folder at the top is merged first");
    assert_eq!(error.kind, ProviderErrorKind::Transient);
    let sent = requests_from(&transport, before);
    assert_eq!(sent.len(), 2);
    assert!(sent[1].url.contains("name%20%3D%20%27docs%27"));
}

#[test]
fn an_upload_is_refused_into_an_object_that_this_device_put_in_the_trash() {
    // A lookup of an upload found the own object a moment before a
    // check put it in the trash. The upload must not write into it:
    // it is tried again, and its next lookup finds the other object.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _stored) = after_a_create(&transport, "x-own");
    poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
            ok(own_in_the_trash("x-own", "a-theirs")),
            ok(listed(&[theirs("a-theirs", &FIRST)])),
        ],
        "",
        &[],
    );
    let refused = super::super::twins::OpenUpload::begin(&provider.twins, Some("x-own"), None)
        .err()
        .expect("refused");
    assert_eq!(refused.kind, ProviderErrorKind::Transient);
    assert!(
        super::super::twins::OpenUpload::begin(&provider.twins, Some("a-theirs"), None).is_ok(),
        "the object that keeps the name takes uploads"
    );
    // A person takes it back out of the trash. The feed shows it, and
    // uploads go to it again.
    let back_out = own("x-own", &LATER);
    poll(
        &provider,
        &transport,
        &[],
        &format!(r#"{{"fileId":"x-own","file":{back_out}}}"#),
        &[listed(&[theirs("a-theirs", &FIRST), back_out.clone()])],
    );
    assert!(super::super::twins::OpenUpload::begin(&provider.twins, Some("x-own"), None).is_ok());
}

#[test]
fn a_request_that_fails_for_one_name_does_not_stop_the_check_of_another() {
    // Two files of this device in one folder. The removal of the later
    // `a.txt` is refused for good; `b.txt` went to the trash in an
    // earlier poll, and its removal is finished all the same.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = checking_provider(&transport);
    for (name, op_id, id) in [("a.txt", "dev-x-opa", "xa"), ("b.txt", "dev-x-opb", "xb")] {
        make_file(
            &provider,
            &transport,
            name,
            name.as_bytes(),
            op_id,
            id,
            &[nothing_listed()],
        );
    }
    let stored = stored_after(&provider, Vec::new());
    let a_own = file("xa", "a.txt", ROOT, b"a.txt", "dev-x-opa", &LATER);
    let a_theirs = file("ya", "a.txt", ROOT, b"a.txt", "dev-y-opa", &FIRST);
    let b_theirs = file("yb", "b.txt", ROOT, b"b.txt", "dev-y-opb", &FIRST);
    let b_in_the_trash = file_in_the_trash("xb", "b.txt", ROOT, b"b.txt", "dev-x-opb", "yb");
    poll(
        &provider,
        &transport,
        &[
            ok(listed(&[a_own, a_theirs, b_theirs.clone()])),
            (
                403,
                r#"{"error":{"errors":[{"reason":"insufficientFilePermissions"}]}}"#.to_string(),
            ),
            ok(b_in_the_trash),
            ok(b_theirs),
        ],
        "",
        &[],
    );
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert!(
        stored[0].contains("a.txt"),
        "the check of `b.txt` ended, and the one of `a.txt` is still owed"
    );
}

#[test]
fn two_creates_of_one_name_each_keep_their_check() {
    // The first create put `n.txt` (`x1`) in the trash as the later
    // one of two, and the read after it failed. The other object left
    // the name, and this device made `n.txt` again (`x2`). The record
    // of `x1` is not ended by the new create: its removal is finished,
    // and `x1` comes back because the other object is gone.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x1");
    poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x1", &LATER), theirs("a-theirs", &FIRST)])),
            ok(own_in_the_trash("x1", "a-theirs")),
            (500, String::new()),
        ],
        "",
        &[],
    );
    make_file(
        &provider,
        &transport,
        "n.txt",
        b"same bytes",
        "dev-x-op2",
        "x2",
        &[nothing_listed()],
    );
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 2, "one record for each create: {stored:?}");

    let x2 = file("x2", "n.txt", ROOT, b"same bytes", "dev-x-op2", &LATER);
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &[
            ok(listed(std::slice::from_ref(&x2))),
            ok(own_in_the_trash("x1", "a-theirs")),
            (404, String::new()),
            ok(r#"{"id":"x1","trashed":false}"#.to_string()),
        ],
        "",
        &[],
    );
    let sent = requests_from(&transport, before);
    assert!(sent[3].url.contains("/files/x1?"));
    assert_eq!(body_of(&sent[3])["trashed"], false);
    // The read of the name is out of date now: `x2` is checked at the
    // next poll, with both objects under the name. `x1` was made first
    // and has the same content, so `x2` goes.
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 1, "{stored:?}");
    let x2_in_the_trash = file_in_the_trash("x2", "n.txt", ROOT, b"same bytes", "dev-x-op2", "x1");
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x1", &LATER), x2])),
            ok(x2_in_the_trash),
            ok(listed(&[own("x1", &LATER)])),
        ],
        "",
        &[],
    );
    let sent = requests_from(&transport, before);
    assert!(sent[1].url.contains("/files/x2?"));
    assert_eq!(body_of(&sent[1])["trashed"], true);
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_merge_ends_when_the_read_after_a_removal_finds_the_folder_that_stays_gone() {
    // A person removes the folder that stays in the moment of a pass.
    // The read after the removal of the own `a.txt` finds it gone: the
    // own `a.txt` comes back, and so does what moved in that pass.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    let gone = first_folder().replace(r#""parents""#, r#""trashed":true,"parents""#);
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &answers(&[
            vec![ok(two_folders(&token))],
            a_pass(&token),
            vec![
                ok(listed(&[own_a(), own_z()])),
                ok(listed(&[their_a()])),
                ok(own_a_in_the_trash()),
                ok(moved()),
                ok(listed(&[their_a()])),
                ok(gone.clone()),
                ok(r#"{"id":"xa","trashed":false}"#.to_string()),
                ok(gone),
                ok(listed(&[joined_and_gone("xz", "z.txt", "fx", false)])),
                ok(moved()),
                ok(listed(&[own_a()])),
            ],
        ]),
        "",
        &[],
    );
    let writes: Vec<HttpRequest> = requests_from(&transport, before)
        .into_iter()
        .filter(|request| request.method != "GET")
        .collect();
    assert_eq!(writes.len(), 4, "the removal, one move, and two ways back");
    assert!(writes[2].url.contains("/files/xa?"));
    assert_eq!(body_of(&writes[2])["trashed"], false);
    assert!(writes[3].url.contains("/files/xz?") && writes[3].url.contains("addParents=fx"));
    let stored = stored_after(&provider, stored);
    assert!(
        !stored.iter().any(|record| record.contains("newFolder")),
        "the merge ended: {stored:?}"
    );
}

#[test]
fn a_move_whose_answer_did_not_come_keeps_the_check_of_its_file() {
    // The move of the own `a.txt` into the folder that stays landed,
    // and its answer did not come. The next pass finds the file there,
    // and its check moves with it.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, stored) = after_a_new_folder(&transport);
    for answer in [
        two_folders(&token),
        own_folder(&token),
        first_folder(),
        listed(&[own_a(), own_z()]),
        nothing_listed(),
    ] {
        transport.push_response(200, answer);
    }
    transport.push_transport_error("the connection broke");
    transport.push_response(200, r#"{"newStartPageToken":"next","changes":[]}"#);
    provider.poll_changes(Some("token"), 100).expect("poll");
    let stored = stored_after(&provider, stored);

    let a_in_the_first_folder = in_the_first_folder("xa", "a.txt", b"content of a", "dev-x-op1");
    poll(
        &provider,
        &transport,
        &answers(&[
            a_pass(&token),
            vec![
                ok(listed(&[own_z()])),
                // `a.txt` by its id: in the folder that stays.
                ok(a_in_the_first_folder.clone()),
                ok(first_folder()),
                ok(listed(&[own_z()])),
                ok(listed(&[a_in_the_first_folder])),
                ok(moved()),
                ok(first_folder()),
                ok(nothing_listed()),
            ],
            the_folder_goes(&token, &[]),
        ]),
        "",
        &[],
    );
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 2, "{stored:?}");
    assert!(
        stored
            .iter()
            .all(|record| record.contains(r#""parentId":"fy""#)),
        "both files are checked in the folder that stays: {stored:?}"
    );
    assert!(stored.iter().any(|record| record.contains("a.txt")));
}

#[test]
fn a_check_that_fails_twenty_times_takes_its_object_out_of_the_trash_and_ends() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_a_create(&transport, "x-own");
    let refused = || {
        (
            403,
            r#"{"error":{"errors":[{"reason":"insufficientFilePermissions"}]}}"#.to_string(),
        )
    };
    // The own object went to the trash, and the read after it is
    // refused for good.
    poll(
        &provider,
        &transport,
        &[
            ok(listed(&[own("x-own", &LATER), theirs("a-theirs", &FIRST)])),
            ok(own_in_the_trash("x-own", "a-theirs")),
            refused(),
        ],
        "",
        &[],
    );
    for _ in 1..19 {
        poll(
            &provider,
            &transport,
            &[
                ok(listed(&[theirs("a-theirs", &FIRST)])),
                ok(own_in_the_trash("x-own", "a-theirs")),
                refused(),
            ],
            "",
            &[],
        );
    }
    let stored = stored_after(&provider, stored);
    assert_eq!(
        stored.len(),
        1,
        "nineteen failures: the check is still owed"
    );
    let before = transport.recorded_requests().len();
    poll(
        &provider,
        &transport,
        &[
            ok(listed(&[theirs("a-theirs", &FIRST)])),
            ok(own_in_the_trash("x-own", "a-theirs")),
            refused(),
            // The twentieth: the object is read, and taken back out.
            ok(own_in_the_trash("x-own", "a-theirs")),
            ok(r#"{"id":"x-own","trashed":false}"#.to_string()),
        ],
        "",
        &[],
    );
    let sent = requests_from(&transport, before);
    assert!(sent[4].url.contains("/files/x-own?"));
    assert_eq!(body_of(&sent[4])["trashed"], false);
    assert!(stored_after(&provider, stored).is_empty());
}

/// An upload into a folder that this device just made lands, and the check after it finds
/// the folder. That makes the few seconds of its trust no longer: only a walk finds a
/// second folder of the name.
#[test]
fn an_upload_that_lands_in_a_new_folder_makes_its_trust_no_longer() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token, _) = after_a_new_folder(&transport);
    provider.landings.ask(true);
    let scratch = tempfile::TempDir::new().expect("scratch");
    let request = an_upload_into(&scratch, "docs/b.txt", None, RemotePrecondition::Absent);
    let own = folder("fx", "docs", ROOT, &token, &LATER);
    transport.push_response(200, listed(std::slice::from_ref(&own)));
    transport.push_response(200, nothing_listed());
    let mut session = provider.begin_upload(request).expect("the upload begins");
    let the_time_is = |seconds| {
        crate::time::run_ahead_by(crate::time::Ahead {
            by: Duration::from_secs(seconds),
            asleep: Duration::ZERO,
        });
    };
    the_time_is(4);
    assert!(
        provider.trusted_folder_id("docs").is_some(),
        "the walk found it"
    );
    let content = md5_hex_of_bytes(b"payload");
    transport.push_response(200, format!(r#"{{"id":"xb","md5Checksum":"{content}"}}"#));
    transport.push_response(200, listed(&[own]));
    let ended = session.step(u64::MAX).expect("the file landed");
    assert!(matches!(ended, TransferStep::Completed(_)));
    the_time_is(6);
    provider.take_in_what_landings_found();
    assert_eq!(provider.trusted_folder_id("docs"), None);
    the_time_is(0);
}

/// This device made `docs` a moment ago, and its check for a second folder of the
/// name is owed. That folder has the trust of a few seconds. Another `docs`, in
/// another folder, has the usual one.
#[test]
fn only_the_new_folder_itself_is_trusted_for_a_shorter_time() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, ..) = after_a_new_folder(&transport);
    let the_time_is = |seconds| {
        crate::time::run_ahead_by(crate::time::Ahead {
            by: Duration::from_secs(seconds),
            asleep: Duration::ZERO,
        });
    };
    let name = "docs";
    let elsewhere = format!("other/{name}");
    provider.cache_mapping("other", "id-other");
    provider.cache_mapping(&elsewhere, "id-elsewhere");
    let below = format!("{name}/deep");
    provider.cache_mapping(&below, "id-deep");
    let now = crate::time::instant();
    let seen = provider.trust_changes_so_far();
    let id = provider.id_by_path.lock().expect("lock")[name].clone();
    for (path, id) in [
        (name, id.as_str()),
        ("other", "id-other"),
        (&elsewhere, "id-elsewhere"),
        (&below, "id-deep"),
    ] {
        assert!(provider.trust_folder(seen, path, id, now), "{path}");
    }
    for (seconds, is_new_one_trusted) in [(4, true), (6, false), (59, false)] {
        the_time_is(seconds);
        let trusted = |path: &str| provider.trusted_folder_id(path).is_some();
        assert_eq!(trusted(name), is_new_one_trusted, "after {seconds} s");
        assert_eq!(trusted(&below), is_new_one_trusted, "after {seconds} s");
        assert!(trusted(&elsewhere), "after {seconds} s");
    }
    the_time_is(0);
}
