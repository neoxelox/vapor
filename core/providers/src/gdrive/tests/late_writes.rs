//! An upload that got no answer, and whose write Drive makes long after the upload
//! was given up.

use super::*;

/// A change of `doc.txt` in the feed.
const FEED_WITH_THE_DOC: &str = r#"{"changes":[{"fileId":"doc-id","file":{"id":"doc-id","name":"doc.txt","mimeType":"text/plain","md5Checksum":"new-md5","size":"4","parents":["root-folder"]}}],"newStartPageToken":"t2"}"#;

const BASE: (&str, &str, &str) = ("r0", "base-md5", "2026-11-23T10:00:00.000Z");

/// The list of the versions of `doc.txt`: the id, the content, and the time of each.
fn versions(listed: &[(&str, &str, &str)]) -> String {
    let versions: Vec<String> = listed
        .iter()
        .map(|(id, md5, at)| {
            format!(r#"{{"id":"{id}","md5Checksum":"{md5}","modifiedTime":"{at}","size":"10"}}"#)
        })
        .collect();
    format!(r#"{{"revisions":[{}]}}"#, versions.join(","))
}

fn md5(content: &str) -> String {
    md5_hex_of_bytes(content.as_bytes())
}

/// What the daemon stores after `changes`, when it had `stored`.
fn stored_after(stored: Vec<String>, provider: &GoogleDriveProvider) -> Vec<String> {
    let mut stored = stored;
    for change in provider.take_follow_up_changes() {
        match change {
            FollowUpChange::Started(record) => stored.push(record),
            FollowUpChange::Finished(record) => {
                assert!(stored.contains(&record), "no such record: {record}");
                stored.retain(|held| held != &record);
            }
        }
    }
    stored
}

/// Reads the feed one time, with `answers` for the requests before the feed.
/// Returns how many requests that made.
fn poll(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    answers: &[String],
    feed: &str,
) -> usize {
    for answer in answers {
        transport.push_response(200, answer.clone());
    }
    transport.push_response(200, feed);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    transport.recorded_requests().len() - before
}

/// How often the provider read the versions of a file.
fn version_lists(transport: &ScriptedHttpTransport) -> usize {
    let requests = transport.recorded_requests();
    let lists = requests
        .iter()
        .filter(|request| request.url.contains("/revisions"));
    lists.count()
}

fn with_no_waits(mut provider: GoogleDriveProvider) -> GoogleDriveProvider {
    provider.own_version_listed_within = Duration::ZERO;
    provider.engine_repairs_within = Duration::ZERO;
    provider
}

/// A provider after an upload of `our edit` into `doc.txt` that got no answer and
/// that the versions of the file do not show, and what the daemon stores for it.
fn after_an_upload_with_no_answer(
    transport: &Arc<ScriptedHttpTransport>,
) -> (Arc<GoogleDriveProvider>, Vec<String>) {
    let provider = Arc::new(with_no_waits(ensured_provider(transport.clone())));
    let unsent = overwrite_with_a_dated_look(&provider, transport, (503, String::new()));
    assert!(unsent.is_err());
    let mut stored = started_records(&provider);
    for _ in 0..2 {
        poll(&provider, transport, &[versions(&[BASE])], FEED);
        stored = stored_after(stored, &provider);
    }
    (provider, stored)
}

/// The two times that the version of a late write can have: the one at which Drive
/// made it, and the one at which Drive had its bytes.
const TIMES_OF_A_LATE_WRITE: [&str; 2] = ["2026-11-23T10:20:30.000Z", "2026-11-23T10:00:06.000Z"];

fn by_their_times<'a>(
    mut listed: Vec<(&'a str, &'a str, &'a str)>,
) -> Vec<(&'a str, &'a str, &'a str)> {
    listed.sort_by_key(|(_, _, at)| *at);
    listed
}

#[test]
fn a_version_that_a_late_write_went_over_is_kept() {
    let (ours, theirs) = (md5("our edit"), md5("their edit"));
    for late_at in TIMES_OF_A_LATE_WRITE {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, _) = after_an_upload_with_no_answer(&transport);
        // Another device saves. Then Drive makes the write that this device gave up.
        poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
        let listed = by_their_times(vec![
            BASE,
            ("r1", &theirs, "2026-11-23T10:20:00.000Z"),
            ("r2", &ours, late_at),
        ]);
        transport.push_response(200, versions(&listed));
        answers_of_a_check_that_copies(&transport, &ours);
        provider.poll_changes(Some("t1"), 100).expect("poll");
        assert_eq!(run_owed_copies(&provider), 1, "late at {late_at}");
        assert_eq!(copies_of_their_edit(&transport), 1);
    }
}

#[test]
fn a_check_for_a_late_write_asks_for_nothing_until_the_feed_names_its_file() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_an_upload_with_no_answer(&transport);
    assert_eq!(stored.len(), 1, "the daemon holds the check");
    assert_eq!(poll(&provider, &transport, &[], FEED), 1, "the feed alone");
    let lists = version_lists(&transport);
    let another = FEED_WITH_THE_DOC.replace("doc", "other");
    poll(&provider, &transport, &[], &another);
    poll(&provider, &transport, &[], FEED);
    assert_eq!(version_lists(&transport), lists, "it is another file");
    drop(provider);

    // A start asks for nothing either.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = with_no_waits(provider_after_a_stop(&transport, &stored));
    assert_eq!(poll(&provider, &transport, &[], FEED), 1, "the feed alone");
    poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
    assert_eq!(version_lists(&transport), 0);
    // The feed named the file for a save of another device. The check waits on.
    let listed = [BASE, ("r1", "their-md5", "2026-11-23T10:20:00.000Z")];
    poll(&provider, &transport, &[versions(&listed)], FEED);
    assert_eq!(version_lists(&transport), 1);
    assert_eq!(poll(&provider, &transport, &[], FEED), 1, "the feed alone");
    let stored = stored_after(stored, &provider);
    assert_eq!(stored.len(), 1, "the daemon holds the check: {stored:?}");
}

#[test]
fn a_feed_that_lost_its_place_wakes_the_checks_for_late_writes() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _) = after_an_upload_with_no_answer(&transport);
    transport.push_response(410, "");
    let expired = provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(expired, ChangesPoll::CursorExpired);
    let requests = poll(&provider, &transport, &[versions(&[BASE])], FEED);
    assert_eq!(requests, 2, "the versions and the feed");
}

#[test]
fn a_check_for_a_late_write_knows_the_later_saves_of_this_device() {
    let (ours, theirs) = (md5("our edit"), md5("their edit"));
    let newer = md5("newer edit");
    let seen = ("r1", "seen-md5", "2026-11-23T10:10:00.000Z");
    let own_newer = ("own-v2", newer.as_str(), "2026-11-23T10:11:00.000Z");
    for (late_at, stops) in TIMES_OF_A_LATE_WRITE
        .into_iter()
        .flat_map(|at| [(at, false), (at, true)])
    {
        let mut transport = Arc::new(ScriptedHttpTransport::new());
        let (mut provider, mut stored) = after_an_upload_with_no_answer(&transport);
        // Another device saved, this device has that text, and it saves again. The
        // check of that save ends, and the one for the late write waits.
        let answer =
            format!(r#"{{"id":"doc-id","md5Checksum":"{newer}","headRevisionId":"own-v2"}}"#);
        let step = overwrite_again(
            &provider,
            &transport,
            "seen-md5",
            b"newer edit",
            "dev-op-newer",
            (200, answer),
        );
        assert!(matches!(step, Ok(TransferStep::Completed(_))));
        let list = versions(&[BASE, seen, own_newer]);
        assert_eq!(
            poll(
                &provider,
                &transport,
                std::slice::from_ref(&list),
                FEED_WITH_THE_DOC
            ),
            2
        );
        assert_eq!(poll(&provider, &transport, &[list], FEED), 2);
        stored = stored_after(stored, &provider);
        assert_eq!(stored.len(), 1, "the check for the late write: {stored:?}");
        if stops {
            drop(provider);
            transport = Arc::new(ScriptedHttpTransport::new());
            provider = Arc::new(with_no_waits(provider_after_a_stop(&transport, &stored)));
        }

        // Another device saves over it, the late write goes over that one, and the
        // engine puts the newer save of this device back.
        poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
        let listed = by_their_times(vec![
            BASE,
            seen,
            own_newer,
            ("r4", &theirs, "2026-11-23T10:20:00.000Z"),
            ("r5", &ours, late_at),
            ("own-v6", &newer, "2026-11-23T10:21:00.000Z"),
        ]);
        transport.push_response(200, versions(&listed));
        answers_of_a_check_that_copies(&transport, &newer);
        provider.poll_changes(Some("t1"), 100).expect("poll");
        let copies = run_owed_copies(&provider);
        assert_eq!(copies, 1, "late at {late_at}, stops: {stops}");
        assert_eq!(copies_of_their_edit(&transport), 1);
        assert_eq!(stored_after(stored, &provider), Vec::<String>::new());
    }
}

/// The late write went over a save of this device, the user saved once more, and the
/// daemon stopped. The first of the two saves is no version of another device.
#[test]
fn a_save_from_before_a_stop_is_no_version_of_another_device() {
    let (ours, newer, last) = (md5("our edit"), md5("newer edit"), md5("last edit"));
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_an_upload_with_no_answer(&transport);
    let mut base = "base-md5".to_string();
    for (text, id) in [("newer edit", "own-v2"), ("last edit", "own-v4")] {
        let text_md5 = md5(text);
        let answer =
            format!(r#"{{"id":"doc-id","md5Checksum":"{text_md5}","headRevisionId":"{id}"}}"#);
        let step = overwrite_again(
            &provider,
            &transport,
            &base,
            text.as_bytes(),
            id,
            (200, answer),
        );
        assert!(matches!(step, Ok(TransferStep::Completed(_))));
        base = text_md5;
    }
    let mut stored = stored_after(stored, &provider);
    // The checks of the two saves have ended by the stop.
    stored.retain(|record| check_of(record).late.is_some());
    assert_eq!(stored.len(), 1);
    // Drive said when it gave the last list, so the write is dated when it was made.
    let mut check = check_of(&stored[0]);
    let late = check.late.as_mut().expect("it waits");
    late.listed_at_ms = Some(ms("2026-11-23T10:01:00.000Z"));
    let stored = serde_json::to_string(&FollowUpRecord::ReplacedCheck(check)).expect("a record");

    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(with_no_waits(provider_after_a_stop(
        &transport,
        std::slice::from_ref(&stored),
    )));
    poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
    let listed = versions(&[
        BASE,
        ("own-v2", &newer, "2026-11-23T10:11:00.000Z"),
        ("r3", &ours, "2026-11-23T10:20:30.000Z"),
        ("own-v4", &last, "2026-11-23T10:21:00.000Z"),
    ]);
    let requests = poll(&provider, &transport, &[listed], FEED);
    assert_eq!(requests, 2, "the versions and the feed");
    assert_eq!(run_owed_copies(&provider), 0);
}

#[test]
fn a_second_try_with_the_same_text_is_not_the_late_write_of_the_first() {
    let (ours, theirs) = (md5("our edit"), md5("their edit"));
    for late_at in TIMES_OF_A_LATE_WRITE {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, _) = after_an_upload_with_no_answer(&transport);
        let answer =
            format!(r#"{{"id":"doc-id","md5Checksum":"{ours}","headRevisionId":"own-v2"}}"#);
        let step = overwrite_again(
            &provider,
            &transport,
            "base-md5",
            b"our edit",
            "dev-op-doc-2",
            (200, answer),
        );
        assert!(matches!(step, Ok(TransferStep::Completed(_))));
        let own = ("own-v2", ours.as_str(), "2026-11-23T10:01:00.000Z");
        let list = versions(&[BASE, own]);
        poll(
            &provider,
            &transport,
            std::slice::from_ref(&list),
            FEED_WITH_THE_DOC,
        );
        poll(&provider, &transport, &[list], FEED);

        poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
        let listed = by_their_times(vec![
            BASE,
            own,
            ("r3", &theirs, "2026-11-23T10:20:00.000Z"),
            ("r4", &ours, late_at),
        ]);
        transport.push_response(200, versions(&listed));
        answers_of_a_check_that_copies(&transport, &ours);
        provider.poll_changes(Some("t1"), 100).expect("poll");
        assert_eq!(run_owed_copies(&provider), 1, "late at {late_at}");
        assert_eq!(copies_of_their_edit(&transport), 1);
    }
}

#[test]
fn the_text_from_before_that_the_engine_put_back_hides_no_version() {
    let (ours, theirs) = (md5("our edit"), md5("their edit"));
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _) = after_an_upload_with_no_answer(&transport);
    // The user took the edit back, so the engine has the text from before.
    poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
    let listed = [
        BASE,
        ("r1", &theirs, "2026-11-23T10:20:00.000Z"),
        ("r2", &ours, "2026-11-23T10:20:30.000Z"),
        ("r3", "base-md5", "2026-11-23T10:21:00.000Z"),
    ];
    transport.push_response(200, versions(&listed));
    answers_of_a_check_that_copies(&transport, "base-md5");
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(run_owed_copies(&provider), 1);
    assert_eq!(copies_of_their_edit(&transport), 1);
}

#[test]
fn two_late_writes_of_this_device_are_no_versions_of_another_one() {
    let (first, second) = (md5("our edit"), md5("second edit"));
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _) = after_an_upload_with_no_answer(&transport);
    let step = overwrite_again(
        &provider,
        &transport,
        "base-md5",
        b"second edit",
        "dev-op-second",
        (503, String::new()),
    );
    assert!(step.is_err());
    for _ in 0..2 {
        poll(&provider, &transport, &[versions(&[BASE])], FEED);
    }
    // Many saves of other files went up since.
    provider.own_writes.lock().expect("lock").clear();
    poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
    let listed = versions(&[
        BASE,
        ("r1", &first, "2026-11-23T10:20:00.000Z"),
        ("r2", &second, "2026-11-23T10:20:30.000Z"),
    ]);
    let requests = poll(&provider, &transport, &[listed.clone(), listed], FEED);
    assert_eq!(requests, 3, "the versions for each check, and the feed");
    assert_eq!(run_owed_copies(&provider), 0);
}

#[test]
fn a_late_write_that_the_engine_sees_wakes_its_check() {
    let (ours, theirs) = (md5("our edit"), md5("their edit"));
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_an_upload_with_no_answer(&transport);
    // A scan shows the engine the write before the feed names the file.
    let path = RemotePath::new("doc.txt").expect("path");
    provider.note_unrecorded_write(&path, None, "base-md5", &ours, "dev-op-doc", None);
    let stored = stored_after(stored, &provider);
    assert_eq!(stored.len(), 1, "one check for one write: {stored:?}");
    let listed = [
        BASE,
        ("r1", &theirs, "2026-11-23T10:20:00.000Z"),
        ("r2", &ours, "2026-11-23T10:20:30.000Z"),
    ];
    transport.push_response(200, versions(&listed));
    answers_of_a_check_that_copies(&transport, &ours);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(run_owed_copies(&provider), 1);
    assert_eq!(copies_of_their_edit(&transport), 1);
}

#[test]
fn a_check_for_a_late_write_gives_the_engine_its_time() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (_, stored) = after_an_upload_with_no_answer(&transport);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let mut provider = with_no_waits(provider_after_a_stop(&transport, &stored));
    provider.engine_repairs_within = Duration::from_secs(3_600);
    poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
    assert_eq!(poll(&provider, &transport, &[], FEED), 1, "the feed alone");
    provider.engine_repairs_within = Duration::ZERO;
    let answers = [versions(&[BASE])];
    assert_eq!(poll(&provider, &transport, &answers, FEED), 2);
}

/// A provider that starts long after `record` was written.
fn a_day_later(
    transport: &Arc<ScriptedHttpTransport>,
    record: &str,
) -> (Arc<GoogleDriveProvider>, String) {
    let record = older(record, LATE_WRITE_WITHIN + Duration::from_secs(60));
    let provider = provider_after_a_stop(transport, std::slice::from_ref(&record));
    (Arc::new(with_no_waits(provider)), record)
}

#[test]
fn a_check_for_a_late_write_looks_one_last_time_after_a_day() {
    let (ours, theirs) = (md5("our edit"), md5("their edit"));
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (_, stored) = after_an_upload_with_no_answer(&transport);
    // Nothing came, and the check ends.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, record) = a_day_later(&transport, &stored[0]);
    assert_eq!(poll(&provider, &transport, &[versions(&[BASE])], FEED), 2);
    let ended = vec![FollowUpChange::Finished(record)];
    assert_eq!(provider.take_follow_up_changes(), ended);
    assert_eq!(poll(&provider, &transport, &[], FEED), 1, "the feed alone");

    // The write came while this device was away, and the feed did not say so yet.
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _) = a_day_later(&transport, &stored[0]);
    let listed = [
        BASE,
        ("r1", &theirs, "2026-11-23T10:20:00.000Z"),
        ("r2", &ours, "2026-11-23T10:20:30.000Z"),
    ];
    transport.push_response(200, versions(&listed));
    answers_of_a_check_that_copies(&transport, &ours);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(run_owed_copies(&provider), 1);
}

#[test]
fn a_clock_that_was_ahead_gives_a_check_for_a_late_write_no_more_time() {
    let check = check_of(&record_from_before_the_commit());
    let at = SystemTime::UNIX_EPOCH + Duration::from_millis(check.landed_at_ms);
    assert!(!check.is_too_old_to_wait(at + Duration::from_secs(60)));
    assert!(!check.is_too_old_to_wait(at - Duration::from_secs(60)));
    assert!(check.is_too_old_to_wait(at + LATE_WRITE_WITHIN + Duration::from_secs(60)));
    assert!(check.is_too_old_to_wait(at - LATE_WRITE_WITHIN - Duration::from_secs(60)));
}

#[test]
fn the_oldest_check_for_a_late_write_ends_when_there_are_too_many() {
    let check = check_of(&record_from_before_the_commit());
    let mut state = ReplacedState::default();
    // The last one to come here is the oldest one, but for the one that the feed
    // named.
    for nth in 0..=WAITING_CHECKS_MAX {
        let check = ReplacedCheck {
            op_id: format!("op-{nth}"),
            file_id: format!("file-{nth}"),
            landed_at_ms: check.landed_at_ms - nth as u64,
            ..check.clone()
        };
        state.wait_for_the_feed(check, "the record before");
        let last = format!("file-{}", WAITING_CHECKS_MAX - 1);
        state.change_waiting(|check| check.file_id == last, WaitingCheck::is_named);
    }
    assert_eq!(state.waiting.len(), WAITING_CHECKS_MAX);
    let ends = |op_id: String| state.waiting.iter().all(|entry| entry.check.op_id != op_id);
    assert!(ends(format!("op-{WAITING_CHECKS_MAX}")));
    let Some(FollowUpChange::Finished(ended)) = state.changes.last() else {
        panic!("the daemon forgets the oldest");
    };
    assert_eq!(check_of(ended).op_id, format!("op-{WAITING_CHECKS_MAX}"));

    // The next one is no older, and the named one is.
    let check = ReplacedCheck {
        op_id: "op-new".to_string(),
        ..check
    };
    state.wait_for_the_feed(check, "the record before");
    let ends = |op_id: String| state.waiting.iter().all(|entry| entry.check.op_id != op_id);
    assert!(
        !ends(format!("op-{}", WAITING_CHECKS_MAX - 1)),
        "the feed named it"
    );
    assert!(ends(format!("op-{}", WAITING_CHECKS_MAX - 2)));
}

/// A device with no connection asks for the versions for the first time when all has
/// happened. The write is dated when Drive made it, or when it had the bytes.
#[test]
fn a_late_write_that_is_there_at_the_first_look_keeps_what_it_went_over() {
    let (ours, theirs) = (md5("our edit"), md5("their edit"));
    let before = ("r1", "earlier-md5", "2026-11-23T10:03:00.000Z");
    let under = ("r2", theirs.as_str(), "2026-11-23T10:04:00.000Z");
    let made = |at| ("r3", ours.as_str(), at);
    let after = ("r4", "later-md5", "2026-11-23T10:09:00.000Z");
    let [when_made, when_sent] = TIMES_OF_A_LATE_WRITE;
    // The list, the version that has the name, and how many copies there are.
    let cases = [
        // Drive made it over the last version of the other device.
        (vec![BASE, before, under, made(when_made)], "r3", 1),
        (vec![BASE, made(when_sent), before, under], "r3", 1),
        // Drive made it in time, and the other device went on from there.
        (vec![BASE, made(when_sent), before, under, after], "r4", 0),
    ];
    for (listed, name, copies) in cases {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = Arc::new(with_no_waits(ensured_provider(transport.clone())));
        let unsent = overwrite_with_a_dated_look(&provider, &transport, (503, String::new()));
        assert!(unsent.is_err());
        let (_, md5, _) = listed
            .iter()
            .find(|(id, ..)| *id == name)
            .expect("a version");
        transport.push_response(200, versions(&listed));
        transport.push_response(200, doc_under_the_name(name, md5, "some-tag"));
        transport.push_response(200, FEED);
        transport.push_response(200, r#"{"files":[]}"#);
        transport.push_response(200, "their edit");
        transport.push_response(200, r#"{"id":"copy-id"}"#);
        provider.poll_changes(Some("t1"), 100).expect("poll");
        assert_eq!(run_owed_copies(&provider), copies, "{listed:?}");
        assert_eq!(copies_of_their_edit(&transport), copies);
    }
}

/// Two uploads of one text got no answer. One of them is in, and the other one comes
/// later.
#[test]
fn one_version_ends_the_check_of_one_upload() {
    let (ours, theirs) = (md5("our edit"), md5("their edit"));
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(with_no_waits(ensured_provider(transport.clone())));
    let first = overwrite_with_a_dated_look(&provider, &transport, (503, String::new()));
    assert!(first.is_err());
    let second = overwrite_again(
        &provider,
        &transport,
        "base-md5",
        b"our edit",
        "dev-op-doc-2",
        (503, String::new()),
    );
    assert!(second.is_err());
    let mut stored = started_records(&provider);
    assert_eq!(stored.len(), 2);
    let first = ("r1", ours.as_str(), "2026-11-23T10:00:06.000Z");
    let list = versions(&[BASE, first]);
    // The version ends the first check. The second one asks again, and waits.
    let lists = [list.clone(), list.clone()];
    assert_eq!(poll(&provider, &transport, &lists, FEED), 3);
    assert_eq!(poll(&provider, &transport, &[list], FEED), 2);
    stored = stored_after(stored, &provider);
    assert_eq!(stored.len(), 1, "one check waits: {stored:?}");

    poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
    let listed = [
        BASE,
        first,
        ("r2", &theirs, "2026-11-23T10:20:00.000Z"),
        ("r3", &ours, "2026-11-23T10:20:30.000Z"),
    ];
    transport.push_response(200, versions(&listed));
    answers_of_a_check_that_copies(&transport, &ours);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(run_owed_copies(&provider), 1);
}

/// A write goes over one version. The ones before that one were replaced by a writer
/// that knew them.
#[test]
fn a_late_write_makes_one_copy_of_many_versions() {
    let (ours, theirs) = (md5("our edit"), md5("their edit"));
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (_, stored) = after_an_upload_with_no_answer(&transport);
    // Drive said when it gave the last list, so the write is dated when it was made.
    let mut check = check_of(&stored[0]);
    let late = check.late.as_mut().expect("it waits");
    late.listed_at_ms = Some(ms("2026-11-23T10:01:00.000Z"));
    let stored = serde_json::to_string(&FollowUpRecord::ReplacedCheck(check)).expect("a record");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_after_a_stop(&transport, std::slice::from_ref(&stored));
    let provider = Arc::new(with_no_waits(provider));
    poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
    let listed = [
        BASE,
        ("r1", "a-md5", "2026-11-23T10:17:00.000Z"),
        ("r2", "b-md5", "2026-11-23T10:18:00.000Z"),
        ("r3", "c-md5", "2026-11-23T10:19:00.000Z"),
        ("r4", &theirs, "2026-11-23T10:20:00.000Z"),
        ("r5", &ours, "2026-11-23T10:22:30.000Z"),
    ];
    transport.push_response(200, versions(&listed));
    transport.push_response(200, doc_under_the_name("r5", &ours, "dev-op-doc"));
    transport.push_response(200, FEED);
    transport.push_response(200, r#"{"files":[]}"#);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(run_owed_copies(&provider), 1);
    assert_eq!(copies_of_their_edit(&transport), 1);
}

/// Another device takes the edit back, or makes the same edit, and the late write goes
/// over that. The content is one that this device knows, and the save is of another
/// device.
#[test]
fn a_late_write_over_a_text_that_this_device_knows_keeps_that_version() {
    let ours = md5("our edit");
    for theirs in ["base text", "our edit"] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (_, stored) = after_an_upload_with_no_answer(&transport);
        let mut check = check_of(&stored[0]);
        check.base_md5 = md5("base text");
        check.base_revision_id = Some("r0".to_string());
        let record = FollowUpRecord::ReplacedCheck(check);
        let record = serde_json::to_string(&record).expect("a record");
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_after_a_stop(&transport, std::slice::from_ref(&record));
        let provider = Arc::new(with_no_waits(provider));
        poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
        let under = md5(theirs);
        let listed = [
            ("r0", md5("base text"), "2026-11-23T10:00:00.000Z"),
            ("r1", under, "2026-11-23T10:20:00.000Z"),
            ("r2", ours.clone(), "2026-11-23T10:20:30.000Z"),
            ("own-v3", md5("newer edit"), "2026-11-23T10:21:00.000Z"),
        ];
        let listed: Vec<_> = (listed.iter())
            .map(|(id, md5, at)| (*id, md5.as_str(), *at))
            .collect();
        transport.push_response(200, versions(&listed));
        let head = doc_under_the_name("own-v3", &md5("newer edit"), "dev-op-newer");
        transport.push_response(200, head);
        transport.push_response(200, FEED);
        transport.push_response(200, r#"{"files":[]}"#);
        transport.push_response(200, theirs);
        transport.push_response(200, r#"{"id":"copy-id"}"#);
        provider.poll_changes(Some("t1"), 100).expect("poll");
        assert_eq!(run_owed_copies(&provider), 1, "{theirs}");
    }
}

/// The first try of a save got no answer, and the second one with the same text did.
/// The user saves on, the daemon stops, and another device saves.
#[test]
fn many_saves_do_not_hide_which_try_got_its_answer() {
    let ours = md5("our edit");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_an_upload_with_no_answer(&transport);
    let mut listed = vec![(BASE.0.to_string(), BASE.1.to_string(), BASE.2.to_string())];
    let mut base = "base-md5".to_string();
    for nth in 0..6 {
        let text = match nth {
            0 => "our edit".to_string(),
            _ => format!("save {nth}"),
        };
        let (id, text_md5) = (format!("own-v{nth}"), md5(&text));
        let answer =
            format!(r#"{{"id":"doc-id","md5Checksum":"{text_md5}","headRevisionId":"{id}"}}"#);
        let op_id = format!("dev-op-{nth}");
        let step = overwrite_again(
            &provider,
            &transport,
            &base,
            text.as_bytes(),
            &op_id,
            (200, answer),
        );
        assert!(matches!(step, Ok(TransferStep::Completed(_))));
        listed.push((
            id,
            text_md5.clone(),
            format!("2026-11-23T10:1{nth}:00.000Z"),
        ));
        base = text_md5;
    }
    let mut stored = stored_after(stored, &provider);
    stored.retain(|record| check_of(record).late.is_some());
    assert_eq!(stored.len(), 1);

    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(with_no_waits(provider_after_a_stop(&transport, &stored)));
    poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
    for (id, at) in [("r1", "10:20"), ("r2", "10:30"), ("r3", "10:40")] {
        listed.push((
            id.to_string(),
            format!("{id}-md5"),
            format!("2026-11-23T{at}:00.000Z"),
        ));
    }
    assert!(listed.iter().any(|(_, md5, _)| *md5 == ours));
    let listed: Vec<_> = (listed.iter())
        .map(|(id, md5, at)| (id.as_str(), md5.as_str(), at.as_str()))
        .collect();
    assert_eq!(poll(&provider, &transport, &[versions(&listed)], FEED), 2);
    assert_eq!(run_owed_copies(&provider), 0);
    let stored = stored_after(stored, &provider);
    assert_eq!(stored.len(), 1, "the check waits on: {stored:?}");
}

/// The daemon stopped in the moment of the upload, and starts a day later. No answer
/// of Drive carries a time, so nothing says when the upload left. The version of the
/// base says what is older.
#[test]
fn a_late_write_with_no_time_of_drive_keeps_the_version_right_before_it() {
    let (ours, theirs) = (md5("our edit"), md5("their edit"));
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(with_no_waits(provider_after_a_stop(&transport, &[])));
    let a_day_ago = SystemTime::now() - Duration::from_secs(30 * 60 * 60);
    let (_, _) = the_daemon_tells_the_record(&provider, &transport, a_day_ago);
    let listed = [
        ("h1", "history-md5", "2026-11-23T09:59:00.000Z"),
        BASE,
        ("r1", &theirs, "2026-11-23T10:20:00.000Z"),
        ("r2", &ours, "2026-11-23T22:00:00.000Z"),
    ];
    transport.push_response(200, versions(&listed));
    answers_of_a_check_that_copies(&transport, &ours);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(run_owed_copies(&provider), 1);
    assert_eq!(copies_of_their_edit(&transport), 1);
}

/// The usual course: a save, the next one with no answer that landed in time, and
/// another device that goes on from there. Nothing is lost, so nothing is copied.
#[test]
fn the_save_that_an_upload_with_no_answer_replaced_gets_no_copy() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(with_no_waits(ensured_provider(transport.clone())));
    provider.push_own_write(OwnWrite {
        file_id: "doc-id".to_string(),
        md5: BASE.1.to_string(),
        revision_id: Some(BASE.0.to_string()),
        found_for: None,
    });
    let unsent = overwrite_with_a_dated_look(&provider, &transport, (503, String::new()));
    assert!(unsent.is_err());
    let listed = versions(&[
        BASE,
        ("r1", &md5("our edit"), "2026-11-23T10:00:06.000Z"),
        ("r2", "their-md5", "2026-11-23T10:09:00.000Z"),
    ]);
    let head = doc_under_the_name("r2", "their-md5", "op-of-another-device");
    let requests = poll(&provider, &transport, &[listed, head], FEED);
    assert_eq!(
        requests, 3,
        "the versions, the version with the name, the feed"
    );
    assert_eq!(run_owed_copies(&provider), 0);
}

/// A save of `text` into `doc.txt` that gets an answer, as the version `id`.
fn a_save_lands(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    base: &str,
    text: &str,
    id: &str,
) {
    let text_md5 = md5(text);
    let answer = format!(r#"{{"id":"doc-id","md5Checksum":"{text_md5}","headRevisionId":"{id}"}}"#);
    let answer = (200, answer);
    let step = overwrite_again(provider, transport, base, text.as_bytes(), id, answer);
    assert!(matches!(step, Ok(TransferStep::Completed(_))));
}

/// The late write lies over the newer save of this device, and nobody wrote over it.
/// The engine puts the newer save back, also when that takes longer than its minute.
#[test]
fn a_newer_save_that_the_engine_puts_back_gets_no_copy() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, _) = after_an_upload_with_no_answer(&transport);
    a_save_lands(&provider, &transport, "base-md5", "newer edit", "own-v2");
    let newer = ("own-v2", md5("newer edit"), "2026-11-23T10:11:00.000Z");
    let newer = (newer.0, newer.1.as_str(), newer.2);
    let list = versions(&[BASE, newer]);
    poll(&provider, &transport, &[list], FEED_WITH_THE_DOC);
    let ours = md5("our edit");
    let listed = versions(&[BASE, newer, ("r3", &ours, "2026-11-23T10:20:00.000Z")]);
    let head = doc_under_the_name("r3", &ours, "dev-op-doc");
    let requests = poll(&provider, &transport, &[listed, head], FEED);
    assert_eq!(
        requests, 3,
        "the versions, the version with the name, the feed"
    );
    assert_eq!(run_owed_copies(&provider), 0);
}

/// Two tries of one save got no answer, both are in, and the user saved on.
#[test]
fn two_tries_with_the_same_text_are_no_versions_of_another_device() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(with_no_waits(ensured_provider(transport.clone())));
    let no_answer = || (503, String::new());
    let first = overwrite_with_a_dated_look(&provider, &transport, no_answer());
    assert!(first.is_err());
    let second = overwrite_again(
        &provider,
        &transport,
        "base-md5",
        b"our edit",
        "dev-op-doc-2",
        no_answer(),
    );
    assert!(second.is_err());
    let ours = md5("our edit");
    a_save_lands(&provider, &transport, &ours, "newer edit", "own-v3");
    let list = versions(&[
        BASE,
        ("r1", &ours, "2026-11-23T10:00:06.000Z"),
        ("r2", &ours, "2026-11-23T10:00:20.000Z"),
        ("own-v3", &md5("newer edit"), "2026-11-23T10:01:00.000Z"),
    ]);
    let answers = [list.clone(), list.clone(), list];
    assert_eq!(poll(&provider, &transport, &answers, FEED), 4);
    assert_eq!(run_owed_copies(&provider), 0);
}

/// A setting was on, then off, and the save that sets it on again got no answer. The
/// version from the first time is not that save.
#[test]
fn an_older_version_with_the_same_text_is_not_the_late_write() {
    let (ours, theirs) = (md5("our edit"), md5("their edit"));
    let older = ("r-on", ours.as_str(), "2026-11-23T09:00:00.000Z");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(with_no_waits(ensured_provider(transport.clone())));
    let unsent = overwrite_with_a_dated_look(&provider, &transport, (503, String::new()));
    assert!(unsent.is_err());
    let mut stored = started_records(&provider);
    for _ in 0..2 {
        poll(&provider, &transport, &[versions(&[older, BASE])], FEED);
        stored = stored_after(stored, &provider);
    }
    assert_eq!(stored.len(), 1, "the check waits");

    poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
    let listed = [
        older,
        BASE,
        ("r1", &theirs, "2026-11-23T10:20:00.000Z"),
        ("r2", &ours, "2026-11-23T10:20:30.000Z"),
    ];
    transport.push_response(200, versions(&listed));
    answers_of_a_check_that_copies(&transport, &ours);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(run_owed_copies(&provider), 1);
}

/// An upload waited two minutes for its answer. Drive for desktop sent a version in
/// that time, dated when its file was saved, which is before the look of the upload.
#[test]
fn a_version_from_the_time_that_an_upload_waited_is_kept() {
    let (ours, theirs) = (md5("our edit"), md5("their edit"));
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    let unsent = overwrite_with_a_dated_look(&provider, &transport, (503, String::new()));
    assert!(unsent.is_err());
    let mut check = check_of(&started_records(&provider)[0]);
    check.commit_took_ms = 120_000;
    let record = serde_json::to_string(&FollowUpRecord::ReplacedCheck(check)).expect("a record");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_after_a_stop(
        &transport,
        std::slice::from_ref(&record),
    ));
    let listed = [
        ("r0", "base-md5", "2026-11-23T09:50:00.000Z"),
        ("r1", &theirs, "2026-11-23T09:59:20.000Z"),
        ("r2", &ours, "2026-11-23T10:00:50.000Z"),
    ];
    transport.push_response(200, versions(&listed));
    answers_of_a_check_that_copies(&transport, &ours);
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(run_owed_copies(&provider), 1);
}

/// A Mac that came back from a backup finds a version with the tag of its own device
/// id, and has no record of that upload. The device that made it knew what it
/// replaced.
#[test]
fn a_write_with_no_record_makes_no_copy_of_what_it_replaced() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(provider_after_a_stop(&transport, &[]));
    let ours = the_daemon_finds_its_content_in_the_cloud(&provider, &transport);
    let listed = versions(&[
        BASE,
        ("r1", "second-md5", "2026-11-23T10:20:00.000Z"),
        ("r2", &ours, "2026-11-23T11:00:00.000Z"),
    ]);
    assert_eq!(poll(&provider, &transport, &[listed], FEED), 2);
    assert_eq!(run_owed_copies(&provider), 0);
}

/// The daemon stopped, and the first check of a late save has ended. The engine sees
/// the tag of that save one more time, because the program that saved over it left
/// the tag. The text that this device gave up gets no copy.
#[test]
fn a_second_word_of_a_late_save_keeps_no_text_that_was_given_up() {
    let (ours, newer) = (md5("our edit"), md5("newer edit"));
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, stored) = after_an_upload_with_no_answer(&transport);
    a_save_lands(&provider, &transport, "base-md5", "newer edit", "own-v2");
    let mut stored = stored_after(stored, &provider);
    stored.retain(|record| check_of(record).late.is_some());

    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(with_no_waits(provider_after_a_stop(&transport, &stored)));
    poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
    let listed = versions(&[
        BASE,
        ("own-v2", &newer, "2026-11-23T10:00:20.000Z"),
        ("r3", &ours, "2026-11-23T10:01:00.000Z"),
        ("r4", "their-md5", "2026-11-23T10:01:30.000Z"),
    ]);
    let head = doc_under_the_name("r4", "their-md5", "dev-op-doc");
    dated_versions(&transport, "10:03:00", &listed);
    for answer in [
        &head,
        FEED,
        r#"{"files":[]}"#,
        "newer edit",
        r#"{"id":"copy-id"}"#,
    ] {
        transport.push_response(200, answer);
    }
    provider.poll_changes(Some("t1"), 100).expect("poll");
    assert_eq!(run_owed_copies(&provider), 1, "the newer save");

    let path = RemotePath::new("doc.txt").expect("path");
    let sent_after = SystemTime::now() - Duration::from_secs(180);
    provider.note_unrecorded_write(&path, None, &newer, &ours, "dev-op-doc", Some(sent_after));
    dated_versions(&transport, "10:03:00", &listed);
    transport.push_response(200, FEED);
    let before = transport.recorded_requests().len();
    provider.poll_changes(Some("t1"), 100).expect("poll");
    let requests = transport.recorded_requests().len() - before;
    assert_eq!(requests, 2, "the versions and the feed: the check ends");
    assert_eq!(run_owed_copies(&provider), 0, "the text that was given up");
}

/// The versions of a file, with the time `at` of Drive in the answer.
fn dated_versions(transport: &ScriptedHttpTransport, at: &str, listed: &str) {
    let date = format!("Mon, 23 Nov 2026 {at} GMT");
    transport.push_response_with_headers(200, listed.to_string(), vec![("Date".to_string(), date)]);
}

/// Another device saves the text of an upload with no answer on purpose, and the check
/// of that upload takes its version for the late one. Then the late write comes over a
/// third text of that device. The engine names the upload, and that text gets a copy,
/// whichever of its two dates Drive gives the late write. With the early one, the text
/// from before all of them can get a copy too: the list cannot tell it apart.
#[test]
fn a_late_write_after_the_same_text_by_another_device_keeps_what_it_went_over() {
    let (ours, last, theirs) = (md5("our edit"), md5("last edit"), md5("their edit"));
    let before = md5("the text before");
    for (late_at, texts) in [
        ("2026-11-23T10:15:20.000Z", vec!["their edit"]),
        (
            "2026-11-23T10:00:06.000Z",
            vec!["the text before", "their edit"],
        ),
    ] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, _) = after_an_upload_with_no_answer(&transport);
        let the_same_text = ("r1", ours.as_str(), "2026-11-23T10:10:00.000Z");
        poll(&provider, &transport, &[], FEED_WITH_THE_DOC);
        let listed = versions(&[BASE, the_same_text]);
        let requests = poll(&provider, &transport, &[listed], FEED);
        assert_eq!(requests, 2, "the versions and the feed: the check ends");

        a_save_lands(&provider, &transport, &ours, "last edit", "own-v2");
        let own = ("own-v2", last.as_str(), "2026-11-23T10:11:00.000Z");
        let listed = versions(&[BASE, the_same_text, own]);
        let requests = poll(&provider, &transport, &[listed], FEED);
        assert_eq!(requests, 2, "the check of that save");
        provider.take_follow_up_changes();

        // The upload left at 10:00:03, and the versions are read at 10:16:03.
        let listed = by_their_times(vec![
            (BASE.0, &before, BASE.2),
            the_same_text,
            own,
            ("r3", &theirs, "2026-11-23T10:15:00.000Z"),
            ("r4", &ours, late_at),
        ]);
        let path = RemotePath::new("doc.txt").expect("path");
        let sent_after = SystemTime::now() - Duration::from_secs(16 * 60);
        provider.note_unrecorded_write(&path, None, &last, &ours, "dev-op-doc", Some(sent_after));
        let started = started_records(&provider).len();
        assert_eq!(started, 1, "the upload has a check again");
        dated_versions(&transport, "10:16:03", &versions(&listed));
        transport.push_response(200, doc_under_the_name("r4", &ours, "dev-op-doc"));
        transport.push_response(200, FEED);
        for text in &texts {
            transport.push_response(200, r#"{"files":[]}"#);
            transport.push_response(200, *text);
            transport.push_response(200, r#"{"id":"copy-id"}"#);
        }
        provider.poll_changes(Some("t1"), 100).expect("poll");
        let copies = run_owed_copies(&provider);
        assert_eq!(copies, texts.len(), "late at {late_at}");
        assert_eq!(copies_of_their_edit(&transport), 1, "late at {late_at}");
    }
}
