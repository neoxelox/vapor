//! The end of a compared deletion whose comparison did not end in the
//! deletion.

use super::*;

fn gone_txt() -> RemotePath {
    RemotePath::new("gone.txt").expect("path")
}

/// The file `victim` with the content `md5`, as a read by its id
/// answers when a request put it in the trash.
fn in_the_trash(md5: &str) -> String {
    format!(
        r#"{{"id":"victim","name":"gone.txt","mimeType":"text/plain","size":"3","md5Checksum":"{md5}","parents":["root-folder"],"trashed":true,"explicitlyTrashed":true,"modifiedTime":"2026-12-01T10:00:00.000Z"}}"#
    )
}

/// The name of the copy of `gone.txt` from 2026-12-01T10:00:00Z.
const COPY_NAME: &str = "gone~conflict-replaced-1796119200000.txt";

/// The requests that take an object out of the trash in its folder:
/// the object, and the name that the request gives it.
fn put_backs(transport: &ScriptedHttpTransport) -> Vec<(String, Option<String>)> {
    transport
        .recorded_requests()
        .iter()
        .filter(|request| request.method == "PATCH" && !request.url.contains("addParents"))
        .filter(|request| sets_for_the_trash(request) == Some(false))
        .map(|request| {
            let object = request
                .url
                .rsplit("/files/")
                .next()
                .and_then(|rest| rest.split('?').next())
                .unwrap_or_default()
                .to_string();
            let body: serde_json::Value = serde_json::from_slice(&request.body).expect("json");
            (object, body["name"].as_str().map(str::to_string))
        })
        .collect()
}

/// Deletes `gone.txt`, which the caller saw as `victim` with the
/// content `aaa`. The lookup finds it so, and `answers` scripts what
/// comes after it.
fn delete_what_was_seen(
    transport: &ScriptedHttpTransport,
    provider: &GoogleDriveProvider,
    answers: impl FnOnce(&ScriptedHttpTransport),
) -> Result<DeleteOutcome, ProviderError> {
    transport.push_response(
        200,
        format!(r#"{{"files":[{}]}}"#, file_object("victim", "aaa")),
    );
    answers(transport);
    provider.delete(&gone_txt(), "op-del", Some(&seen_file("victim", "aaa")))
}

/// Deletes `gone.txt` as [`delete_what_was_seen`] does, and loses the
/// answer of the trash request. The answer is the record it left.
fn lose_the_answer(transport: &ScriptedHttpTransport, provider: &GoogleDriveProvider) -> String {
    let failed = delete_what_was_seen(transport, provider, |transport| {
        transport.push_transport_error("connection reset");
    });
    assert!(failed.is_err(), "{failed:?}");
    let mut records = started_records(provider);
    assert_eq!(records.len(), 1, "the deletion keeps its record");
    records.remove(0)
}

/// A poll with no cursor: the follow-up work that the test scripted,
/// then the read of the start of the feed.
fn poll(transport: &ScriptedHttpTransport, provider: &GoogleDriveProvider) {
    transport.push_response(200, r#"{"startPageToken":"t1"}"#);
    provider.poll_changes(None, 100).expect("poll");
}

#[test]
fn a_version_whose_name_another_object_holds_comes_back_as_a_copy_in_one_request() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    // Another device wrote the file before the request landed, and
    // made a new file under the name after it.
    let outcome = delete_what_was_seen(&transport, &provider, |transport| {
        transport.push_response(200, in_the_trash("bbb"));
        transport.push_response(
            200,
            format!(r#"{{"files":[{}]}}"#, file_object("newer", "ccc")),
        );
        transport.push_response(200, NO_ENTRY);
        transport.push_response(200, r#"{"id":"victim"}"#);
    })
    .expect("delete");

    assert_eq!(outcome, DeleteOutcome::NotAsSeen);
    assert_eq!(
        put_backs(&transport),
        vec![("victim".to_string(), Some(COPY_NAME.to_string()))],
        "the new name goes in the request that takes the version out of the trash"
    );
    assert!(
        started_records(&provider).is_empty(),
        "the comparison ended in the deletion"
    );
}

#[test]
fn a_put_back_that_fails_is_made_by_the_next_poll() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let failed = delete_what_was_seen(&transport, &provider, |transport| {
        transport.push_response(200, in_the_trash("bbb"));
        transport.push_response(200, NO_ENTRY);
        transport.push_transport_error("connection reset");
    });
    assert!(failed.is_err(), "{failed:?}");
    let records = started_records(&provider);
    assert_eq!(records.len(), 1, "the deletion keeps its record");

    // The poll reads the object by its id and puts it back.
    transport.push_response(200, in_the_trash("bbb"));
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"victim"}"#);
    poll(&transport, &provider);

    assert_eq!(
        put_backs(&transport),
        vec![("victim".to_string(), None), ("victim".to_string(), None)],
        "the try of the deletion, then the one of the poll"
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );
}

#[test]
fn a_trash_request_whose_answer_is_lost_is_compared_after_a_stop() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let records = vec![lose_the_answer(&transport, &provider)];

    // The request landed, and another device had written the file.
    let provider = provider_after_a_stop(&transport, &records);
    transport.push_response(200, in_the_trash("bbb"));
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"victim"}"#);
    poll(&transport, &provider);

    assert_eq!(put_backs(&transport), vec![("victim".to_string(), None)]);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(records[0].clone())]
    );
}

#[test]
fn a_record_ends_with_no_request_that_changes_anything_when_the_object_needs_nothing() {
    let cases = [
        // The request landed, and the object is the one compared.
        (200, in_the_trash("aaa")),
        // The request did not land, or someone took the object out.
        (
            200,
            in_the_trash("bbb")
                .replace(r#""trashed":true"#, r#""trashed":false"#)
                .replace(
                    r#""explicitlyTrashed":true"#,
                    r#""explicitlyTrashed":false"#,
                ),
        ),
        // Gone for good: the trash was emptied.
        (
            404,
            r#"{"error":{"code":404,"message":"File not found"}}"#.to_string(),
        ),
    ];
    for (status, answer) in cases {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let record = lose_the_answer(&transport, &provider);

        transport.push_response(status, answer.clone());
        poll(&transport, &provider);

        assert_eq!(put_backs(&transport), Vec::new(), "{answer}");
        assert_eq!(
            provider.take_follow_up_changes(),
            vec![FollowUpChange::Finished(record.clone())],
            "{answer}"
        );
    }
}

#[test]
fn a_check_that_cannot_reach_the_cloud_stays_and_spends_no_try() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let record = lose_the_answer(&transport, &provider);

    for _ in 0..25 {
        transport.push_transport_error("no route to host");
        poll(&transport, &provider);
    }
    assert!(
        provider.take_follow_up_changes().is_empty(),
        "the record stays while the cloud cannot be reached"
    );

    transport.push_response(200, in_the_trash("aaa"));
    poll(&transport, &provider);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record.clone())]
    );
}

#[test]
fn a_mirror_deletion_leaves_no_record() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(
        200,
        format!(r#"{{"files":[{}]}}"#, file_object("victim", "aaa")),
    );
    transport.push_transport_error("connection reset");

    let failed = provider.delete(&gone_txt(), "op-del", None);

    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(provider.take_follow_up_changes(), Vec::new());
}

#[test]
fn a_record_of_another_cloud_folder_ends_with_no_request() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let record = lose_the_answer(&transport, &provider);
    let elsewhere = record.replace(r#""rootId":"root-folder""#, r#""rootId":"another-root""#);
    assert_ne!(elsewhere, record);

    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&elsewhere));
    let before = transport.recorded_requests().len();
    poll(&transport, &provider);

    assert_eq!(
        transport.recorded_requests().len() - before,
        1,
        "only the read of the feed"
    );
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(elsewhere)]
    );
}

#[test]
fn a_record_of_thirty_days_is_not_taken_back() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let record = lose_the_answer(&transport, &provider);
    let noted = serde_json::from_str::<serde_json::Value>(&record).expect("json")["deletionCheck"]
        ["notedAtMs"]
        .as_u64()
        .expect("a time");
    let old = record.replace(
        &format!(r#""notedAtMs":{noted}"#),
        &format!(r#""notedAtMs":{}"#, noted - 31 * 24 * 60 * 60 * 1000),
    );

    let fresh = provider_with(transport.clone());
    assert_eq!(fresh.resume_follow_ups(vec![old.clone()]), vec![old]);
}

#[test]
fn a_folder_whose_trash_request_lost_its_answer_lets_out_what_came_in() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
    // The folder is empty when the deletion looks.
    transport.push_response(200, NO_ENTRY);
    transport.push_transport_error("connection reset");
    let look = RemoteEntry {
        path: RemotePath::new("Reports").expect("path"),
        kind: RemoteEntryKind::Directory,
        size_bytes: 0,
        modified_at: SystemTime::UNIX_EPOCH,
        content_hash: None,
        op_id: None,
        id: Some("d1".to_string()),
    };
    let failed = provider.delete(
        &RemotePath::new("Reports").expect("path"),
        "op-del",
        Some(&look),
    );
    assert!(failed.is_err(), "{failed:?}");
    let records = started_records(&provider);
    assert_eq!(records.len(), 1);

    // The request landed, and a file came in before it.
    transport.push_response(
        200,
        FOLDER_OBJECT.replace(
            r#""parents""#,
            r#""trashed":true,"explicitlyTrashed":true,"parents""#,
        ),
    );
    transport.push_response(200, entries(&[REMOVED_BEFORE, CAME_IN]));
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"d2"}"#);
    transport.push_response(200, r#"{"id":"f2"}"#);
    poll(&transport, &provider);

    assert_eq!(
        moves(&transport),
        vec!["f2?fields=id&addParents=d2&removeParents=d1"]
    );
    // The new folder has the check of a create of its own.
    assert!(
        provider
            .take_follow_up_changes()
            .contains(&FollowUpChange::Finished(records[0].clone()))
    );
}

/// The record of a deletion of `Reports/gone.txt` whose answer was
/// lost: the deletion saw `victim` with the content `aaa`.
fn record_in_reports() -> String {
    format!(
        r#"{{"deletionCheck":{{"rootId":"root-folder","id":"victim","path":"Reports/gone.txt","folder":false,"size":3,"md5":"aaa","notedAtMs":{}}}}}"#,
        epoch_millis_now()
    )
}

/// `victim` in the trash with the content `bbb`, in the folder `d1`.
fn in_the_trash_in_reports() -> String {
    in_the_trash("bbb").replace(r#""parents":["root-folder"]"#, r#""parents":["d1"]"#)
}

#[test]
fn a_version_whose_folder_is_live_comes_back_in_it() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let record = record_in_reports();
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    transport.push_response(200, in_the_trash_in_reports());
    transport.push_response(
        200,
        r#"{"id":"d1","name":"Reports","parents":["root-folder"],"trashed":false}"#,
    );
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"victim"}"#);
    poll(&transport, &provider);

    assert_eq!(put_backs(&transport), vec![("victim".to_string(), None)]);
    assert_eq!(moves(&transport), Vec::<String>::new());
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn a_version_whose_folder_went_to_the_trash_comes_back_in_a_folder_of_its_path() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let record = record_in_reports();
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    // A request confirmed the folder a moment ago, and the cache
    // trusts it.
    provider.cache_mapping("Reports", "d1");
    provider.trust_folder(
        provider.trust_changes_so_far(),
        "Reports",
        "d1",
        std::time::Instant::now(),
    );
    // A deletion of the folder found it with no entry that a listing
    // shows, and sent it to the trash.
    transport.push_response(200, in_the_trash_in_reports());
    transport.push_response(
        200,
        r#"{"id":"d1","name":"Reports","parents":["root-folder"],"trashed":true}"#,
    );
    // The path has no folder now: a new one is made.
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"d2"}"#);
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"victim"}"#);
    poll(&transport, &provider);

    assert_eq!(
        moves(&transport),
        vec!["victim?fields=id&addParents=d2&removeParents=d1"],
        "the request that takes the version out of the trash moves it"
    );
    let moved = transport
        .recorded_requests()
        .into_iter()
        .find(|request| request.method == "PATCH")
        .expect("the request");
    assert_eq!(sets_for_the_trash(&moved), Some(false));
    assert!(
        provider
            .take_follow_up_changes()
            .contains(&FollowUpChange::Finished(record))
    );
}

#[test]
fn a_folder_taken_back_out_of_the_trash_since_its_read_keeps_the_version_with_no_move() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let record = record_in_reports();
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    transport.push_response(200, in_the_trash_in_reports());
    transport.push_response(
        200,
        r#"{"id":"d1","name":"Reports","parents":["root-folder"],"trashed":true}"#,
    );
    // A person took the folder back out of the trash.
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"victim"}"#);
    poll(&transport, &provider);

    assert_eq!(moves(&transport), Vec::<String>::new());
    assert_eq!(put_backs(&transport), vec![("victim".to_string(), None)]);
    assert_eq!(
        provider.take_follow_up_changes(),
        vec![FollowUpChange::Finished(record)]
    );
}

#[test]
fn a_move_out_of_the_trash_that_names_a_folder_drive_does_not_find_keeps_the_record() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let record = record_in_reports();
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
    transport.push_response(200, in_the_trash_in_reports());
    transport.push_response(
        200,
        r#"{"id":"d1","name":"Reports","parents":["root-folder"],"trashed":true}"#,
    );
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"d2"}"#);
    transport.push_response(200, NO_ENTRY);
    // The answer of the move names no object: the version is there.
    transport.push_response(
        404,
        r#"{"error":{"code":404,"message":"File not found: d2."}}"#,
    );
    transport.push_response(200, r#"{"id":"victim"}"#);
    poll(&transport, &provider);

    assert!(
        !provider
            .take_follow_up_changes()
            .contains(&FollowUpChange::Finished(record)),
        "the record stays for the next poll"
    );
}
