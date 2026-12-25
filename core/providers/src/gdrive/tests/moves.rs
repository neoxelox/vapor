//! A move whose outcome nobody heard, and that took its object into the trash.

use super::*;

/// The name of a device can hold what marks a way home.
const OP: &str = "my-home-mac-op-move";

fn doc() -> RemotePath {
    RemotePath::new("doc.txt").expect("path")
}

/// The object `x` as a read by its id answers.
fn x_in(folder: &str, name: &str, tag: &str, more: &str) -> String {
    let mark = moved_mark(tag);
    format!(
        r#"{{"id":"x","name":"{name}","mimeType":"text/plain","size":"3","md5Checksum":"aaa","parents":["{folder}"],"modifiedTime":"2026-12-01T10:00:00.000Z","appProperties":{{"vaporOpId":"{tag}","vaporMoved":"{mark}"}}{more}}}"#
    )
}

fn folder_t(trashed: bool) -> String {
    format!(r#"{{"id":"id-t","name":"t","parents":["root-folder"],"trashed":{trashed}}}"#)
}

/// The answers of the looks before a move of `doc.txt` into the folder `t`.
fn look_and_move(transport: &ScriptedHttpTransport) {
    transport.push_response(
        200,
        r#"{"files":[{"id":"x","name":"doc.txt","mimeType":"text/plain","size":"3","md5Checksum":"aaa","parents":["root-folder"]}]}"#,
    );
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-t","name":"t","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}]}"#,
    );
    transport.push_response(200, NO_ENTRY);
}

/// Moves `doc.txt` into the folder `t`, and loses the answer.
fn lose_the_answer(transport: &ScriptedHttpTransport, provider: &GoogleDriveProvider) {
    look_and_move(transport);
    transport.push_transport_error("the connection broke");
    let to = RemotePath::new("t/doc.txt").expect("path");
    provider
        .move_object(&doc(), &to, OP, None, None)
        .expect_err("no answer");
}

fn after_a_lost_answer() -> (Arc<ScriptedHttpTransport>, GoogleDriveProvider) {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = ensured_provider(transport.clone());
    lose_the_answer(&transport, &provider);
    (transport, provider)
}

/// The requests since `since` that change something: the address and the body.
fn changes_since(transport: &ScriptedHttpTransport, since: usize) -> Vec<(String, String)> {
    transport.recorded_requests()[since..]
        .iter()
        .filter(|request| request.method == "PATCH")
        .map(|request| {
            let body = String::from_utf8_lossy(&request.body).into_owned();
            (request.url.clone(), body)
        })
        .collect()
}

fn poll(transport: &ScriptedHttpTransport, provider: &GoogleDriveProvider) {
    transport.push_response(200, r#"{"startPageToken":"t1"}"#);
    provider.poll_changes(None, 100).expect("poll");
}

/// The answers of a look that finds `x` in the folder `t`, which is in the trash, and
/// that brings it home.
fn it_goes_home(transport: &ScriptedHttpTransport) {
    transport.push_response(200, x_in("id-t", "doc.txt", OP, ""));
    transport.push_response(200, folder_t(true));
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"x"}"#);
}

#[test]
fn an_object_goes_home_only_when_the_move_of_this_device_took_it_into_the_trash() {
    let mine = |more: &str| x_in("id-t", "doc.txt", OP, more);
    let another = x_in("id-t", "doc.txt", "another-op", "");
    let written = r#"{"id":"x","name":"doc.txt","mimeType":"text/plain","parents":["id-t"],"appProperties":{"vaporOpId":"my-home-mac-op-move"}}"#;
    for (case, object, folder, looks_at_the_name, goes_home) in [
        ("it did", mine(""), Some(folder_t(true)), true, true),
        (
            "the folder is there",
            mine(""),
            Some(folder_t(false)),
            true,
            false,
        ),
        (
            "somebody removed the object itself",
            mine(r#","trashed":true,"explicitlyTrashed":true"#),
            None,
            false,
            false,
        ),
        (
            "another device moved it last",
            another,
            Some(folder_t(true)),
            false,
            false,
        ),
        (
            "an upload has the tag",
            written.to_string(),
            Some(folder_t(true)),
            false,
            false,
        ),
        (
            "it is in another folder than the one of the move",
            x_in("id-z", "doc.txt", OP, ""),
            Some(
                r#"{"id":"id-z","name":"z","parents":["root-folder"],"trashed":true}"#.to_string(),
            ),
            false,
            false,
        ),
        (
            "somebody took the folder out of the cloud folder",
            mine(""),
            Some(r#"{"id":"id-t","name":"t","trashed":false}"#.to_string()),
            false,
            false,
        ),
        (
            "the folder only has another name now",
            mine(""),
            Some(folder_t(false).replace(r#""name":"t""#, r#""name":"t.new""#)),
            true,
            false,
        ),
    ] {
        let (transport, provider) = after_a_lost_answer();
        let since = transport.recorded_requests().len();
        transport.push_response(200, object);
        if let Some(folder) = folder {
            transport.push_response(200, folder);
        }
        if looks_at_the_name {
            transport.push_response(200, NO_ENTRY);
        }
        if goes_home {
            transport.push_response(200, r#"{"id":"x"}"#);
        }
        poll(&transport, &provider);
        let changed = changes_since(&transport, since);
        assert_eq!(changed.len(), usize::from(goes_home), "{case}: {changed:?}");
        for (url, body) in changed {
            assert!(
                url.contains("addParents=root-folder") && url.contains("removeParents=id-t"),
                "{case}: {url}"
            );
            let body: serde_json::Value = serde_json::from_str(&body).expect("JSON");
            assert_eq!(body["trashed"], false, "{case}");
            assert_eq!(body["name"], "doc.txt", "{case}");
            let tag = body["appProperties"]["vaporOpId"].as_str().expect("a tag");
            assert!(tag.starts_with(&format!("{OP}-home")), "{case}: {tag}");
        }
    }
}

/// The answer of the move came. The question about its folder gets none, or the object
/// cannot go back. The next poll brings it home.
#[test]
fn a_move_whose_end_fails_after_its_answer_is_ended_by_the_next_poll() {
    for the_way_back_fails in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        provider.landings.ask(true);
        look_and_move(&transport);
        transport.push_response(200, r#"{"id":"x"}"#);
        if the_way_back_fails {
            transport.push_response(200, NO_ENTRY);
            transport.push_response(200, folder_t(true));
        }
        transport.push_transport_error("the connection broke");
        let to = RemotePath::new("t/doc.txt").expect("path");
        provider
            .move_object(&doc(), &to, OP, None, None)
            .expect_err("it did not land");
        assert_eq!(started_records(&provider).len(), 1, "{the_way_back_fails}");

        let since = transport.recorded_requests().len();
        it_goes_home(&transport);
        poll(&transport, &provider);
        let changed = changes_since(&transport, since);
        assert_eq!(changed.len(), 1, "{the_way_back_fails}: {changed:?}");
        assert!(changed[0].0.contains("addParents=root-folder"));
    }
}

#[test]
fn an_object_that_goes_home_takes_no_name_that_another_one_has() {
    let (transport, provider) = after_a_lost_answer();
    let since = transport.recorded_requests().len();
    transport.push_response(200, x_in("id-t", "doc.txt", OP, ""));
    transport.push_response(200, folder_t(true));
    let newer = file_object("newer", "ccc").replace("gone.txt", "doc.txt");
    transport.push_response(200, format!(r#"{{"files":[{newer}]}}"#));
    transport.push_response(200, NO_ENTRY);
    transport.push_response(200, r#"{"id":"x"}"#);
    poll(&transport, &provider);

    let changed = changes_since(&transport, since);
    let (_, body) = changed.first().expect("it goes home");
    assert!(
        body.contains("doc~conflict-replaced-1796119200000.txt"),
        "one request takes it out and names it: {body}"
    );
}

/// Google Drive makes the move after a first look found the object at home. The feed
/// names the object then. It goes home before the engine hears of the page, and the
/// page says nothing of it.
#[test]
fn a_move_that_lands_late_is_undone_before_the_engine_hears_of_it() {
    let (transport, provider) = after_a_lost_answer();
    transport.push_response(200, x_in("root-folder", "doc.txt", "an-older-op", ""));
    transport.push_response(200, r#"{"newStartPageToken":"t1","changes":[]}"#);
    provider.poll_changes(Some("t0"), 100).expect("poll");

    let since = transport.recorded_requests().len();
    let entry = x_in("id-t", "doc.txt", OP, "");
    transport.push_response(
        200,
        format!(
            r#"{{"newStartPageToken":"t2","changes":[{{"fileId":"x","removed":false,"file":{entry}}}]}}"#
        ),
    );
    it_goes_home(&transport);
    let ChangesPoll::Page(page) = provider.poll_changes(Some("t1"), 100).expect("poll") else {
        panic!("a page");
    };
    assert_eq!(page.changes, Vec::new());
    assert_eq!(changes_since(&transport, since).len(), 1);
}

/// A look that finds the object at its new place ends the record. One that finds it in the
/// trash by somebody's request does not: the move can still take it out again. Until the
/// feed shows the tag of the move, nothing asks for the object, however often it changes.
#[test]
fn the_record_of_a_move_ends_with_the_move_and_costs_no_look_before_that() {
    let (transport, provider) = after_a_lost_answer();
    let records = started_records(&provider);
    assert_eq!(records.len(), 1);
    transport.push_response(
        200,
        x_in(
            "root-folder",
            "doc.txt",
            "an-older-op",
            r#","trashed":true,"explicitlyTrashed":true"#,
        ),
    );
    poll(&transport, &provider);
    assert_eq!(provider.take_follow_up_changes(), Vec::new());

    let page = |folder: &str, tag: &str| {
        let entry = x_in(folder, "doc.txt", tag, "");
        format!(
            r#"{{"newStartPageToken":"t1","changes":[{{"fileId":"x","removed":false,"file":{entry}}}]}}"#
        )
    };
    let looks_at_it = |transport: &ScriptedHttpTransport, since: usize| {
        let asked = &transport.recorded_requests()[since..];
        (asked.iter())
            .filter(|request| request.url.contains("/files/x?"))
            .count()
    };
    // The start of the feed made one look due.
    let since = transport.recorded_requests().len();
    transport.push_response(200, x_in("root-folder", "doc.txt", "an-older-op", ""));
    for _ in 0..20 {
        transport.push_response(200, page("root-folder", "another-op"));
        provider.poll_changes(Some("t0"), 100).expect("poll");
    }
    assert_eq!(looks_at_it(&transport, since), 1);

    let since = transport.recorded_requests().len();
    transport.push_response(200, page("id-t", OP));
    transport.push_response(200, x_in("id-t", "doc.txt", OP, ""));
    transport.push_response(200, folder_t(false));
    transport.push_response(200, NO_ENTRY);
    // What the page itself asks about the folder of the object.
    transport.push_response(200, folder_t(false));
    provider.poll_changes(Some("t0"), 100).expect("poll");
    assert_eq!(looks_at_it(&transport, since), 1);
    let ended = FollowUpChange::Finished(records[0].clone());
    assert!(provider.take_follow_up_changes().contains(&ended));
}

/// Answers each look at `x`, which is in the folder `t` in the trash, and refuses the
/// request to `refuses`. It counts the looks.
struct RefusesTheWayHome {
    refuses: &'static str,
    works_again: std::sync::atomic::AtomicBool,
    /// The name of `x`, and the tag of the move that took it.
    named: (String, String),
    looks: std::sync::atomic::AtomicUsize,
}

impl HttpTransport for RefusesTheWayHome {
    fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
        let root = r#"{"files":[{"id":"root-folder","name":"Vapor","mimeType":"application/vnd.google-apps.folder"}]}"#;
        let refuses = !self.works_again.load(std::sync::atomic::Ordering::Relaxed);
        let (status, body) = match (request.method, &request.url) {
            (_, url) if url.contains("Vapor") => (200, root.to_string()),
            (_, url) if refuses && url.contains(self.refuses) => (503, "{}".to_string()),
            ("GET", url) if url.contains("/files/x?") => {
                self.looks
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (200, x_in("id-t", &self.named.0, &self.named.1, ""))
            }
            ("GET", url) if url.contains("/files/id-t?") => (200, folder_t(true)),
            ("GET", url) if url.contains("/files?") => (200, NO_ENTRY.to_string()),
            _ => (200, r#"{"startPageToken":"t1"}"#.to_string()),
        };
        Ok(HttpResponse {
            status,
            headers: Vec::new(),
            body: body.into_bytes(),
        })
    }
}

/// Google Drive answers each look, and fails what brings the object home. A request home
/// that fails counts as a try. The tries last for a day, so Drive can work again by then,
/// and their number is fixed. A read before that request counts for nothing, so a bad
/// connection spends no tries, and the object goes home after days. There is one look in
/// an hour then, and none after 30 days. All that time the record fits into the store of
/// the daemon, and it has the move that took the object: with a name as long as a disk
/// takes a path, and with the longest op-id for Drive.
#[test]
fn a_way_home_that_fails_is_tried_for_a_day_and_after_a_bad_connection() {
    use std::sync::atomic::Ordering::Relaxed;
    let name = format!("{}.txt", "n".repeat(1_000));
    let longest = 124 - OP_ID_PROPERTY.len() - "-home1766666666666".len();
    let op_id = format!("{OP}-{}", "d".repeat(longest - OP.len() - 1));
    let day = 24 * 60;
    for (refuses, days, still_open, most) in [
        ("addParents", 4, false, 33),
        ("/files?", 4, true, 10 + 4 * 24),
        ("/files?", 31, false, 10 + 30 * 24),
    ] {
        let case = format!("{refuses} for {days} days");
        let transport = Arc::new(RefusesTheWayHome {
            refuses,
            works_again: Default::default(),
            named: (name.clone(), op_id.clone()),
            looks: Default::default(),
        });
        let provider = provider_with(transport.clone());
        provider.ensure_cloud_root("/Vapor").expect("ensure");
        let to = RemotePath::new("t/doc.txt").expect("path");
        let from = RemotePath::new(&name).expect("path");
        provider.note_unrecorded_move("x", &from, &to, &op_id);
        let poll_after = |minute: u64| {
            let by = Duration::from_secs(minute * 60);
            let asleep = Duration::ZERO;
            crate::time::run_ahead_by(crate::time::Ahead { by, asleep });
            provider.poll_changes(None, 100).expect("poll");
            let moves = crate::deletion_checks::lock(&provider.moves);
            moves.records().count()
        };
        let (mut looked_after, mut looks, mut open) = (Vec::new(), 0, 0);
        for minute in (0..days * day).step_by(4) {
            open = poll_after(minute);
            for change in provider.take_follow_up_changes() {
                let FollowUpChange::Started(record) = change else {
                    continue;
                };
                let limit = vapor_shared::constants::state::MAX_STATE_VALUE_LENGTH;
                assert!(record.len() <= limit, "{case}: {}", record.len());
                let has_the_move = record.contains(&format!("\"{op_id}\""));
                assert!(has_the_move, "{case}: {record}");
            }
            if transport.looks.load(Relaxed) > looks {
                looks = transport.looks.load(Relaxed);
                looked_after.push(minute);
            }
        }
        assert_eq!(open, usize::from(still_open), "{case}");
        assert!(looks <= most, "{case}: {looked_after:?}");
        let last = looked_after.last().copied().expect("a look");
        assert!(last >= 20 * 60, "{case}: {looked_after:?}");
        let later = looked_after.iter().filter(|minute| **minute >= 3 * 60);
        let later: Vec<u64> = later.copied().collect();
        let one_an_hour = later.windows(2).all(|two| two[1] - two[0] >= 60);
        assert!(one_an_hour, "{case}: {looked_after:?}");

        transport.works_again.store(true, Relaxed);
        assert_eq!(
            poll_after(days * day + 61),
            0,
            "{case}: it is home, or given up"
        );
        crate::time::run_ahead_by(crate::time::Ahead::default());
    }
}

/// The engine tells of a move that was out when the daemon stopped. The record of the
/// provider can be stored by then or not.
#[test]
fn a_start_after_a_stop_goes_on_with_one_record_of_a_move() {
    let (transport, provider) = after_a_lost_answer();
    let stored = started_records(&provider);
    let next = ensured_provider(transport.clone());
    assert_eq!(next.resume_follow_ups(stored), Vec::<String>::new());
    let of_a_stop = GoogleDriveProvider::note_unrecorded_move;
    let to = RemotePath::new("t/doc.txt").expect("path");
    of_a_stop(&next, "x", &doc(), &to, OP);
    assert_eq!(
        crate::deletion_checks::lock(&next.moves).records().count(),
        1
    );

    // With nothing stored, the tag alone names the move. The object can be where a
    // person put it since: outside the cloud folder it stays. Either way the move landed.
    for goes_home in [true, false] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let next = ensured_provider(transport.clone());
        of_a_stop(&next, "x", &doc(), &to, OP);
        let since = transport.recorded_requests().len();
        if goes_home {
            it_goes_home(&transport);
        } else {
            transport.push_response(200, x_in("id-p", "doc.txt", OP, ""));
            transport.push_response(200, r#"{"id":"id-p","name":"private","trashed":false}"#);
        }
        poll(&transport, &next);
        let changed = changes_since(&transport, since).len();
        assert_eq!(changed, usize::from(goes_home));
        let open = crate::deletion_checks::lock(&next.moves).records().count();
        assert_eq!(open, 0, "goes home: {goes_home}");
    }
}

/// Finds `x`, which has the tag [`OP`], and the folder `t`, and answers no move.
struct AnswersNoMove;

impl HttpTransport for AnswersNoMove {
    fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
        let folder = |id: &str, name: &str| {
            format!(
                r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}}]}}"#
            )
        };
        let body = match (request.method, &request.url) {
            ("PATCH", _) => {
                return Err(HttpTransportError {
                    message: "the connection broke".to_string(),
                    class: "a test".to_string(),
                    lasting: false,
                });
            }
            (_, url) if url.contains("Vapor") => folder("root-folder", "Vapor"),
            (_, url) if url.contains("id-t") => NO_ENTRY.to_string(),
            (_, url) if url.contains("doc.txt") => {
                format!(
                    r#"{{"files":[{}]}}"#,
                    x_in("root-folder", "doc.txt", OP, "")
                )
            }
            _ => folder("id-t", "t"),
        };
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: body.into_bytes(),
        })
    }
}

/// Each try of the engine after a lost answer is a move with a tag of its own. The record
/// keeps the newest ones, and the one whose tag the object has.
#[test]
fn a_record_keeps_a_fixed_number_of_moves_and_the_one_that_the_object_has() {
    let provider = provider_with(Arc::new(AnswersNoMove));
    provider.ensure_cloud_root("/Vapor").expect("ensure");
    let to = RemotePath::new("t/doc.txt").expect("path");
    let tries: Vec<String> = (0..40).map(|number| format!("{OP}-{number}")).collect();
    for op_id in std::iter::once(OP).chain(tries.iter().map(String::as_str)) {
        let answer = provider.move_object(&doc(), &to, op_id, None, None);
        answer.expect_err("no answer");
    }
    let started = |change| match change {
        FollowUpChange::Started(record) => Some(record),
        FollowUpChange::Finished(_) => None,
    };
    let records = provider.take_follow_up_changes().into_iter();
    let last = records.filter_map(started).next_back().expect("a record");
    let last: serde_json::Value = serde_json::from_str(&last).expect("JSON");
    let moves = last["moveCheck"]["moves"].as_array().expect("its moves");
    let kept: Vec<&str> = (moves.iter())
        .map(|asked| asked["opId"].as_str().expect("a tag"))
        .collect();
    assert_eq!(kept[0], OP);
    assert_eq!(kept[1..], tries[25..]);
}

/// The folder `x` as a read by its id answers.
fn folder_x_in(folder: &str, tag: &str, more: &str) -> String {
    let mark = moved_mark(tag);
    format!(
        r#"{{"id":"x","name":"d","mimeType":"application/vnd.google-apps.folder","parents":["{folder}"],"appProperties":{{"vaporOpId":"{tag}","vaporMoved":"{mark}"}}{more}}}"#
    )
}

/// A late move brings a folder back that somebody removed. When another live object has
/// its name by now, it gets the name of a copy, and it goes nowhere else.
#[test]
fn an_object_that_comes_back_leaves_its_name_to_the_other_one() {
    for another_has_the_name in [true, false] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = ensured_provider(transport.clone());
        let listed = |id: &str, name: &str| {
            format!(
                r#"{{"files":[{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}}]}}"#
            )
        };
        transport.push_response(200, listed("x", "d"));
        transport.push_response(200, listed("id-t", "t"));
        transport.push_response(200, NO_ENTRY);
        transport.push_transport_error("the connection broke");
        let path = |name: &str| RemotePath::new(name).expect("path");
        provider
            .move_object(&path("d"), &path("t/d"), OP, None, None)
            .expect_err("no answer");

        let since = transport.recorded_requests().len();
        transport.push_response(200, folder_x_in("id-t", OP, ""));
        transport.push_response(200, folder_t(false));
        let holder = listed("newer", "d").replace("root-folder", "id-t");
        if another_has_the_name {
            transport.push_response(200, holder.clone());
            transport.push_response(200, NO_ENTRY);
            // Where it belongs: the same folder, and its own name is in use.
            transport.push_response(200, folder_t(false));
            transport.push_response(200, holder);
        }
        transport.push_response(200, NO_ENTRY);
        transport.push_response(200, r#"{"id":"x"}"#);
        poll(&transport, &provider);
        let changed = changes_since(&transport, since);
        let names: Vec<_> = (changed.iter())
            .map(|(url, body)| {
                assert!(!url.contains("Parents"), "{url}");
                let body: serde_json::Value = serde_json::from_str(body).expect("JSON");
                body["name"].as_str().expect("a name").to_string()
            })
            .collect();
        match another_has_the_name {
            true => assert_eq!(names, ["d~conflict-replaced-0"]),
            false => assert_eq!(names, Vec::<String>::new()),
        }
        let open = crate::deletion_checks::lock(&provider.moves)
            .records()
            .count();
        assert_eq!(open, 0, "its outcome is known");
    }
}
