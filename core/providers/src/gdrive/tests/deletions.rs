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
        tag_is_of_a_move: false,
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

/// `victim` at its place, with the content `md5`.
fn at_its_place(md5: &str) -> String {
    in_the_trash(md5)
        .replace(r#""trashed":true"#, r#""trashed":false"#)
        .replace(
            r#""explicitlyTrashed":true"#,
            r#""explicitlyTrashed":false"#,
        )
}

/// A page of the feed with a change of each object: its id and the object.
fn feed_with(changes: &[(&str, String)]) -> String {
    let changes: Vec<String> = (changes.iter())
        .map(|(id, file)| format!(r#"{{"fileId":"{id}","removed":false,"file":{file}}}"#))
        .collect();
    format!(
        r#"{{"changes":[{}],"newStartPageToken":"t2"}}"#,
        changes.join(",")
    )
}

/// Reads a page of the feed. How many requests that took.
fn read_the_feed(transport: &ScriptedHttpTransport, provider: &GoogleDriveProvider) -> usize {
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    transport.recorded_requests().len() - before
}

/// The record of a deletion of `gone.txt`, made that long ago.
fn made_before(record: &str, age: Duration) -> String {
    let value: serde_json::Value = serde_json::from_str(record).expect("json");
    let noted = value["deletionCheck"]["notedAtMs"].as_u64();
    let noted = noted.expect("a time");
    record.replace(
        &format!(r#""notedAtMs":{noted}"#),
        &format!(r#""notedAtMs":{}"#, noted - age.as_millis() as u64),
    )
}

/// The first look finds the object at its place, and the request lands after it, on
/// a version that nobody compared. The feed names the object, and the version comes
/// back: under its name, or next to it when a new object has the name by then.
#[test]
fn a_removal_that_lands_after_the_first_look_is_compared_too() {
    for name_is_taken in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let record = lose_the_answer(&transport, &provider);

        transport.push_response(200, at_its_place("aaa"));
        transport.push_response(200, feed_with(&[]));
        assert_eq!(read_the_feed(&transport, &provider), 2, "the first look");
        // Another device saves the file: the look finds it at its place still.
        transport.push_response(200, feed_with(&[("victim", at_its_place("bbb"))]));
        transport.push_response(200, at_its_place("bbb"));
        assert_eq!(read_the_feed(&transport, &provider), 2, "the save");
        transport.push_response(200, feed_with(&[]));
        assert_eq!(read_the_feed(&transport, &provider), 1, "nothing named it");
        assert_eq!(provider.take_follow_up_changes(), Vec::new());

        transport.push_response(200, feed_with(&[("victim", in_the_trash("bbb"))]));
        transport.push_response(200, in_the_trash("bbb"));
        if name_is_taken {
            transport.push_response(
                200,
                format!(r#"{{"files":[{}]}}"#, file_object("newer", "bbb")),
            );
        }
        transport.push_response(200, NO_ENTRY);
        transport.push_response(200, r#"{"id":"victim"}"#);
        read_the_feed(&transport, &provider);

        let name = name_is_taken.then(|| COPY_NAME.to_string());
        assert_eq!(put_backs(&transport), [("victim".to_string(), name)]);
        assert_eq!(
            provider.take_follow_up_changes(),
            [FollowUpChange::Finished(record)]
        );
    }
}

/// A check waits for a day after its deletion, also over a stop of the daemon. The
/// engine keeps its record of the deletion for the same time.
#[test]
fn a_check_waits_for_a_day_also_over_a_stop() {
    let hours = |hours: u64| Duration::from_secs(hours * 60 * 60);
    for (age, waits) in [(hours(23), true), (hours(25), false)] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let record = made_before(&lose_the_answer(&transport, &provider), age);

        let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
        transport.push_response(200, at_its_place("aaa"));
        transport.push_response(200, feed_with(&[]));
        assert_eq!(read_the_feed(&transport, &provider), 2, "one look");
        let ended = provider.take_follow_up_changes();
        assert_eq!(ended.is_empty(), waits, "{age:?}: {ended:?}");
    }
}

/// Some hundred deletions got no answer, as on a bad link. Each check looks one
/// time, a few in each poll. After that a poll reads the feed only.
#[test]
fn checks_that_wait_cost_no_request() {
    const CHECKS: usize = 300;
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let record = lose_the_answer(&transport, &provider);
    let records: Vec<String> = (0..CHECKS)
        .map(|number| record.replace(r#""id":"victim""#, &format!(r#""id":"v{number}""#)))
        .collect();
    let provider = provider_after_a_stop(&transport, &records);
    let mut looks = 0;
    while looks < CHECKS {
        let now = (CHECKS - looks).min(crate::deletion_checks::PER_POLL);
        for _ in 0..now {
            transport.push_response(200, at_its_place("aaa"));
        }
        transport.push_response(200, feed_with(&[]));
        assert_eq!(read_the_feed(&transport, &provider), now + 1);
        looks += now;
    }
    for _ in 0..3 {
        transport.push_response(200, feed_with(&[]));
        assert_eq!(read_the_feed(&transport, &provider), 1, "only the feed");
    }
    assert_eq!(provider.take_follow_up_changes(), Vec::new());
}

/// The answer to a deletion ends its check: Drive put the object back that nobody
/// compared, or it refused the request. The request of an earlier deletion that got
/// no answer can still land, so its check stays. It ends when the object is gone for
/// good. An answer with no reason of Drive ends nothing: something between here and
/// Drive can have made it.
#[test]
fn a_check_stays_for_each_deletion_that_drive_did_not_answer() {
    let refused = r#"{"error":{"errors":[{"reason":"insufficientFilePermissions"}]}}"#;
    let too_many = r#"{"error":{"errors":[{"reason":"rateLimitExceeded"}]}}"#;
    let gone = r#"{"error":{"errors":[{"reason":"notFound"}]}}"#;
    for (answer, an_earlier_one, stay) in [
        (None, false, 0),
        (None, true, 1),
        (Some((403, refused)), false, 0),
        (Some((403, refused)), true, 1),
        (Some((429, too_many)), false, 0),
        (Some((404, gone)), true, 0),
        (Some((404, "")), true, 1),
        (Some((403, "<html>blocked</html>")), false, 1),
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let mut provider = ensured_provider(transport.clone());
        if an_earlier_one {
            let record = lose_the_answer(&transport, &provider);
            provider = provider_after_a_stop(&transport, &[record]);
        }
        let outcome = delete_what_was_seen(&transport, &provider, |transport| match answer {
            Some((status, body)) => transport.push_response(status, body),
            None => {
                transport.push_response(200, in_the_trash("bbb"));
                transport.push_response(200, NO_ENTRY);
                transport.push_response(200, r#"{"id":"victim"}"#);
            }
        });
        let case = format!("{answer:?}, an earlier one: {an_earlier_one}");
        assert_eq!(outcome.is_err(), answer.is_some(), "{case}: {outcome:?}");
        let open = started_records_of(provider.take_follow_up_changes());
        assert_eq!(open.len(), stay, "{case}: {open:?}");
    }
}

/// Two deletions of one object got no answer, and both requests land late, one after
/// the other, on a version that nobody compared. It comes back each time, also when
/// the daemon stops in between. After that nothing of this device is on its way, and
/// a removal is one by somebody else.
#[test]
fn a_version_comes_back_from_each_request_that_lands_late() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let first = lose_the_answer(&transport, &provider);
    let mut provider = provider_after_a_stop(&transport, &[first]);
    let failed = delete_what_was_seen(&transport, &provider, |transport| {
        transport.push_transport_error("connection reset");
    });
    assert!(failed.is_err(), "{failed:?}");
    for requests_left in [1, 0] {
        let open = started_records_of(provider.take_follow_up_changes());
        assert_eq!(open.len(), 1, "{requests_left}: {open:?}");
        provider = provider_after_a_stop(&transport, &open);
        transport.push_response(200, at_its_place("bbb"));
        transport.push_response(200, feed_with(&[]));
        assert_eq!(read_the_feed(&transport, &provider), 2, "the first look");

        transport.push_response(200, feed_with(&[("victim", in_the_trash("bbb"))]));
        transport.push_response(200, in_the_trash("bbb"));
        transport.push_response(200, NO_ENTRY);
        transport.push_response(200, r#"{"id":"victim"}"#);
        read_the_feed(&transport, &provider);
        assert_eq!(put_backs(&transport).len(), 2 - requests_left);
    }
    let open = started_records_of(provider.take_follow_up_changes());
    assert_eq!(open, Vec::<String>::new());
    transport.push_response(200, feed_with(&[("victim", in_the_trash("bbb"))]));
    read_the_feed(&transport, &provider);
    assert_eq!(put_backs(&transport).len(), 2, "somebody else removed it");
}

/// The removal of an empty folder lands late, and another device put a file into the
/// folder in that time. The file comes out of the folder in the trash.
#[test]
fn a_folder_that_goes_late_lets_out_what_came_in() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    transport.push_response(200, format!(r#"{{"files":[{FOLDER_OBJECT}]}}"#));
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
        tag_is_of_a_move: false,
    };
    let reports = RemotePath::new("Reports").expect("path");
    let failed = provider.delete(&reports, "op-del", Some(&look));
    assert!(failed.is_err(), "{failed:?}");
    transport.push_response(200, FOLDER_OBJECT);
    transport.push_response(200, feed_with(&[]));
    read_the_feed(&transport, &provider);

    let gone = FOLDER_OBJECT.replace(
        r#""parents""#,
        r#""trashed":true,"explicitlyTrashed":true,"parents""#,
    );
    transport.push_response(200, feed_with(&[("d1", gone.clone())]));
    transport.push_response(200, gone);
    transport.push_response(200, entries(&[REMOVED_BEFORE, CAME_IN]));
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"d2"}"#);
    transport.push_response(200, r#"{"id":"f2"}"#);
    read_the_feed(&transport, &provider);
    assert_eq!(
        moves(&transport),
        vec!["f2?fields=id&addParents=d2&removeParents=d1"]
    );
}
