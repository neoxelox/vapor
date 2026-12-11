//! A cloud root that two devices made at the same moment
//! (`gdrive::twins::root`), over the scripted transport. The device
//! under test always made the later folder: Drive made the other one
//! first.

use std::sync::LazyLock;

use super::twins::made_ago;
use super::*;
use crate::http::HttpRequest;

static FIRST: LazyLock<String> = LazyLock::new(|| made_ago(120));
static LATER: LazyLock<String> = LazyLock::new(|| made_ago(60));
/// The id of the top of My Drive, which a walk names by its alias.
const MY_DRIVE_ID: &str = "my-drive";

/// A folder as Drive shows it.
fn folder(id: &str, name: &str, parent: &str, made: &str, marks: serde_json::Value) -> String {
    serde_json::json!({
        "id": id,
        "name": name,
        "mimeType": "application/vnd.google-apps.folder",
        "parents": [parent],
        "appProperties": marks,
        "createdTime": made,
    })
    .to_string()
}

fn file(id: &str, name: &str, parent: &str, op_id: &str) -> String {
    serde_json::json!({
        "id": id,
        "name": name,
        "mimeType": "text/plain",
        "size": "5",
        "md5Checksum": md5_hex_of_bytes(b"bytes"),
        "parents": [parent],
        "appProperties": { "vaporOpId": op_id },
        "createdTime": *LATER,
    })
    .to_string()
}

fn listed(objects: &[String]) -> String {
    format!(r#"{{"files":[{}]}}"#, objects.join(","))
}

fn body_of(request: &HttpRequest) -> serde_json::Value {
    serde_json::from_slice(&request.body).expect("a JSON body")
}

/// Answers each request that `call` sends with the next of `answers`,
/// and checks that it sent no other. The answer is what it sent.
fn answered<T>(
    transport: &ScriptedHttpTransport,
    answers: &[String],
    call: impl FnOnce() -> T,
) -> (T, Vec<HttpRequest>) {
    let answers: Vec<(u16, String)> = answers.iter().map(|answer| (200, answer.clone())).collect();
    answered_with(transport, &answers, call)
}

/// [`answered`], and Drive refuses the request after the last one of
/// `answers`.
fn refused_after<T>(
    transport: &ScriptedHttpTransport,
    answers: &[String],
    call: impl FnOnce() -> T,
) -> (T, Vec<HttpRequest>) {
    let mut answers: Vec<(u16, String)> =
        answers.iter().map(|answer| (200, answer.clone())).collect();
    answers.push((
        403,
        r#"{"error":{"code":403,"errors":[{"reason":"insufficientFilePermissions"}]}}"#.to_string(),
    ));
    answered_with(transport, &answers, call)
}

fn answered_with<T>(
    transport: &ScriptedHttpTransport,
    answers: &[(u16, String)],
    call: impl FnOnce() -> T,
) -> (T, Vec<HttpRequest>) {
    let before = transport.recorded_requests().len();
    for (status, answer) in answers {
        transport.push_response(*status, answer.clone());
    }
    let result = call();
    let sent = transport.recorded_requests().split_off(before);
    assert_eq!(
        sent.len(),
        answers.len(),
        "other requests than the test answers: {:#?}",
        sent.iter()
            .map(|request| format!("{} {}", request.method, request.url))
            .collect::<Vec<_>>()
    );
    (result, sent)
}

const EMPTY_PAGE: &str = r#"{"newStartPageToken":"next","changes":[]}"#;

/// One changes poll with an empty feed. `answers` are for the checks
/// that run before the feed is read. The answer says whether the
/// poll reported a change of the cloud root.
fn poll(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    answers: &[String],
) -> (bool, Vec<HttpRequest>) {
    let mut answers = answers.to_vec();
    answers.push(EMPTY_PAGE.to_string());
    let (page, sent) = answered(transport, &answers, || {
        provider.poll_changes(Some("token"), 100).expect("poll")
    });
    let ChangesPoll::Page(page) = page else {
        panic!("expected a page");
    };
    (page.root_changed, sent)
}

/// A poll whose checks get `answers`, and whose next request of a check
/// Drive refuses.
fn poll_that_ends_after(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    answers: &[String],
) {
    let mut answers: Vec<(u16, String)> =
        answers.iter().map(|answer| (200, answer.clone())).collect();
    answers.extend([(403, "{}".to_string()), (200, EMPTY_PAGE.to_string())]);
    answered_with(transport, &answers, || {
        provider.poll_changes(Some("token"), 100).expect("poll")
    });
}

/// [`poll`], with `change` as the one entry of the feed.
fn poll_with_a_change(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    change: &str,
) {
    let page = format!(
        r#"{{"newStartPageToken":"next","changes":[{{"fileId":"another","removed":false,"file":{change}}}]}}"#
    );
    answered(transport, &[page], || {
        provider.poll_changes(Some("token"), 100).expect("poll")
    });
}

/// The run after a stop: a new provider that took no cloud root yet,
/// with the records that the daemon `stored`.
fn the_next_run(transport: &Arc<ScriptedHttpTransport>, stored: &[String]) -> GoogleDriveProvider {
    let provider = provider_with(transport.clone());
    assert!(provider.resume_follow_ups(stored.to_vec()).is_empty());
    provider
}

fn make_the_walk_older(provider: &GoogleDriveProvider, by: Duration) {
    provider
        .twins
        .lock()
        .expect("lock")
        .age_the_root_records(by);
}

/// More than the time that a merge has.
const PAST_THE_TIME_OF_A_MERGE: Duration = Duration::from_secs(21 * 60);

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

/// A provider whose walk made each folder of `path` at the top of My
/// Drive, with the ids `ids`, and the token of the walk. The check of
/// the walk runs at the first poll after it, as outside a test.
fn after_a_new_root(
    transport: &Arc<ScriptedHttpTransport>,
    path: &str,
    ids: &[&str],
) -> (GoogleDriveProvider, String) {
    let provider = provider_with(transport.clone());
    provider.twins.lock().expect("lock").wait = Some(Duration::ZERO);
    let mut answers = Vec::new();
    let mut parent = MY_DRIVE_ID;
    for id in ids {
        answers.push(listed(&[]));
        answers.push(serde_json::json!({ "id": id, "parents": [parent] }).to_string());
        parent = id;
    }
    let ((), sent) = answered(transport, &answers, || {
        provider
            .ensure_cloud_root(path)
            .expect("the walk makes the root")
    });
    let token = body_of(&sent[1])["appProperties"]["vaporMade"]
        .as_str()
        .expect("a token")
        .to_string();
    assert!(
        sent.iter()
            .filter(|request| request.method == "POST")
            .all(|create| body_of(create)["appProperties"]["vaporMade"] == token.as_str()),
        "each folder of the walk carries its token"
    );
    (provider, token)
}

/// `Vapor` as this device made it, under the top of My Drive.
fn own_vapor(token: &str) -> String {
    folder(
        "later",
        "Vapor",
        MY_DRIVE_ID,
        &LATER,
        serde_json::json!({ "vaporMade": token }),
    )
}

/// `Vapor` as the other device made it, a minute before.
fn first_vapor() -> String {
    folder(
        "first",
        "Vapor",
        MY_DRIVE_ID,
        &FIRST,
        serde_json::json!({ "vaporMade": "token-y" }),
    )
}

fn both_vapors(token: &str) -> String {
    listed(&[own_vapor(token), first_vapor()])
}

fn own_vapor_in_the_trash(token: &str) -> String {
    serde_json::json!({
        "id": "later",
        "name": "Vapor",
        "mimeType": "application/vnd.google-apps.folder",
        "parents": [MY_DRIVE_ID],
        "trashed": true,
        "appProperties": { "vaporMade": token, "vaporTwin": "first" },
    })
    .to_string()
}

fn moved() -> String {
    r#"{"id":"moved"}"#.to_string()
}

fn is_the_trash_of(request: &HttpRequest, id: &str, twin_of: &str) -> bool {
    request.method == "PATCH"
        && request.url.contains(&format!("/files/{id}?"))
        && body_of(request)
            == serde_json::json!({ "trashed": true, "appProperties": { "vaporTwin": twin_of } })
}

fn is_the_way_back_of(request: &HttpRequest, id: &str) -> bool {
    request.method == "PATCH"
        && request.url.contains(&format!("/files/{id}?"))
        && body_of(request)
            == serde_json::json!({ "trashed": false, "appProperties": { "vaporTwin": null } })
}

fn only_reads(sent: &[HttpRequest]) -> bool {
    sent.iter().all(|request| request.method == "GET")
}

fn is_a_move(request: &HttpRequest, id: &str, from: &str, into: &str) -> bool {
    request.method == "PATCH"
        && request.url.contains(&format!("/files/{id}?"))
        && request.url.contains(&format!("addParents={into}"))
        && request.url.contains(&format!("removeParents={from}"))
}

/// The poll whose check finds the folder made first next to the own
/// one, as the listing `named` shows them. It starts the merge and does
/// nothing else: the daemon stores the record before the merge acts.
fn the_merge_starts(
    provider: &GoogleDriveProvider,
    transport: &ScriptedHttpTransport,
    named: String,
) {
    let (root_changed, sent) = poll(provider, transport, &[named]);
    assert!(!root_changed);
    assert!(only_reads(&sent));
}

/// A device that read the path after its walk took the folder that
/// Drive made first. The poll after the check reads the two folders and
/// what its own one holds, and puts the empty folder into the trash.
fn the_common_case_after_the_check(token: &str) -> Vec<String> {
    vec![
        own_vapor(token),
        first_vapor(),
        listed(&[]),
        own_vapor_in_the_trash(token),
        // The read after the removal: nothing came in.
        first_vapor(),
        listed(&[]),
    ]
}

#[test]
fn a_device_that_took_the_first_cloud_root_puts_its_own_empty_one_in_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token) = after_a_new_root(&transport, "/Vapor", &["later"]);
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 1, "one record for the walk");
    answered(&transport, &[both_vapors(&token)], || {
        provider
            .take_cloud_root("/Vapor", Some("first"))
            .expect("take")
    });

    the_merge_starts(&provider, &transport, both_vapors(&token));
    let (root_changed, sent) = poll(
        &provider,
        &transport,
        &the_common_case_after_the_check(&token),
    );
    assert!(!root_changed, "the root that the provider works in stays");
    assert!(is_the_trash_of(&sent[3], "later", "first"), "{:?}", sent[3]);
    assert!(
        sent[5].url.contains("explicitlyTrashed"),
        "the read after the removal sees what came in: {}",
        sent[5].url
    );
    assert!(
        stored_after(&provider, stored).is_empty(),
        "the record ended"
    );
    let (_, sent) = poll(&provider, &transport, &[]);
    assert_eq!(sent.len(), 1, "nothing is left to check");
}

#[test]
fn a_stop_right_after_the_trash_of_the_own_folder_leaves_nothing_in_it() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token) = after_a_new_root(&transport, "/Vapor", &["later"]);
    let take = |provider: &GoogleDriveProvider| {
        answered(&transport, &[both_vapors(&token)], || {
            provider
                .take_cloud_root("/Vapor", Some("first"))
                .expect("take")
        });
    };
    take(&provider);
    the_merge_starts(&provider, &transport, both_vapors(&token));
    // The daemon stored the merge before the poll that puts the folder
    // in the trash. The stop comes right after that request, and the
    // next start comes when no check of the walk would run any more.
    let stored = stored_after(&provider, Vec::new());
    let mut answers = the_common_case_after_the_check(&token);
    answers.truncate(4);
    poll_that_ends_after(&provider, &transport, &answers);
    drop(provider);

    let stored = vec![older(&stored[0], Duration::from_secs(11 * 60))];
    let provider = the_next_run(&transport, &stored);
    take(&provider);
    let late = file("late", "late.txt", "later", "dev-y-op3");
    let (_, sent) = poll(
        &provider,
        &transport,
        &[
            own_vapor_in_the_trash(&token),
            first_vapor(),
            listed(&[late]),
            listed(&[]),
            moved(),
            first_vapor(),
            listed(&[]),
        ],
    );
    assert!(
        is_a_move(&sent[4], "late", "later", "first"),
        "{:?}",
        sent[4]
    );
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_file_that_came_into_the_folder_in_the_trash_moves_into_the_first_one() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token) = after_a_new_root(&transport, "/Vapor", &["later"]);
    answered(&transport, &[both_vapors(&token)], || {
        provider
            .take_cloud_root("/Vapor", Some("first"))
            .expect("take")
    });
    the_merge_starts(&provider, &transport, both_vapors(&token));
    let late = file("late", "late.txt", "later", "dev-y-op3");

    // Another writer put a file into the folder after the listing: it
    // comes out of the trash into the first one.
    let mut answers = the_common_case_after_the_check(&token);
    answers.pop();
    answers.extend([
        listed(&[late]),
        listed(&[]),
        moved(),
        // The folders are read again, and what came in after the move.
        first_vapor(),
        listed(&[]),
    ]);
    let (_, sent) = poll(&provider, &transport, &answers);
    assert!(is_the_trash_of(&sent[3], "later", "first"));
    assert!(
        is_a_move(&sent[7], "late", "later", "first"),
        "{:?}",
        sent[7]
    );
    assert_eq!(body_of(&sent[7]), serde_json::json!({ "trashed": false }));
    assert!(sent[9].url.contains("explicitlyTrashed"));
    let (_, sent) = poll(&provider, &transport, &[]);
    assert_eq!(sent.len(), 1, "the merge ended");
}

/// The first pass of the merge of a device that took its own folder,
/// which holds `held`, against a first folder that holds `there`.
fn the_first_pass(token: &str, held: &[String], there: &[String]) -> Vec<String> {
    vec![own_vapor(token), first_vapor(), listed(held), listed(there)]
}

#[test]
fn a_device_that_took_its_own_later_cloud_root_merges_it_only_while_the_engine_holds() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token) = after_a_new_root(&transport, "/Vapor", &["later"]);
    let stored = stored_after(&provider, Vec::new());
    // The engine took the folder that the walk made, and put a file
    // into it.
    let a = file("xa", "a.txt", "later", "dev-x-op1");

    the_merge_starts(&provider, &transport, both_vapors(&token));
    let first_pass = the_first_pass(&token, std::slice::from_ref(&a), &[]);
    let (root_changed, sent) = poll(&provider, &transport, &first_pass);
    assert!(root_changed, "the engine hears that the root changes");
    assert!(sent.iter().all(|request| request.method == "GET"));

    // The engine asks before it holds the profile: nothing moves.
    let (answer, sent) = answered(&transport, &first_pass, || {
        provider.root_merge("later", "first", false).expect("merge")
    });
    assert_eq!(answer, RootMerge::UnderWay);
    assert!(sent.iter().all(|request| request.method == "GET"));

    // The engine holds the profile and no work of it runs: the file
    // moves, the folder goes to the trash, and Drive holds the end.
    let mut answers = first_pass;
    answers.extend([
        moved(),
        first_vapor(),
        listed(&[]),
        own_vapor_in_the_trash(&token),
        first_vapor(),
        listed(&[]),
        own_vapor_in_the_trash(&token),
    ]);
    let (answer, sent) = answered(&transport, &answers, || {
        provider.root_merge("later", "first", true).expect("merge")
    });
    assert_eq!(answer, RootMerge::Done);
    assert!(is_a_move(&sent[4], "xa", "later", "first"), "{:?}", sent[4]);
    assert_eq!(
        body_of(&sent[4]),
        serde_json::json!({}),
        "a move writes no content"
    );
    assert!(is_the_trash_of(&sent[7], "later", "first"));
    assert!(
        stored_after(&provider, stored).is_empty(),
        "the record ended"
    );

    // With no record, what Drive holds answers: the engine that asks
    // again after a stop adopts the first folder.
    let (answer, _) = answered(&transport, &[own_vapor_in_the_trash(&token)], || {
        provider.root_merge("later", "first", false).expect("merge")
    });
    assert_eq!(answer, RootMerge::Done);
}

#[test]
fn a_merge_whose_time_is_over_ends_and_moves_nothing() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token) = after_a_new_root(&transport, "/Vapor", &["later"]);
    let stored = stored_after(&provider, Vec::new());
    let a = file("xa", "a.txt", "later", "dev-x-op1");
    the_merge_starts(&provider, &transport, both_vapors(&token));
    let (root_changed, _) = poll(&provider, &transport, &the_first_pass(&token, &[a], &[]));
    assert!(root_changed);

    make_the_walk_older(&provider, PAST_THE_TIME_OF_A_MERGE);
    // The folder is not in the trash, so the record ends. Drive holds
    // no end of a merge: the engine asks about the root as for any
    // other folder at the path.
    let (answer, sent) = answered(&transport, &[own_vapor(&token), own_vapor(&token)], || {
        provider.root_merge("later", "first", true).expect("merge")
    });
    assert_eq!(answer, RootMerge::None);
    assert!(only_reads(&sent));
    assert!(
        stored_after(&provider, stored).is_empty(),
        "the record ended"
    );
}

#[test]
fn a_file_that_this_device_did_not_send_stops_the_merge() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token) = after_a_new_root(&transport, "/Vapor", &["later"]);
    let stored = stored_after(&provider, Vec::new());
    // Both folders hold `a.txt`, and no record says that this device
    // sent the one in its folder.
    let ours = file("xa", "a.txt", "later", "dev-y-op1");
    let theirs = file("ya", "a.txt", "first", "dev-y-op2");

    the_merge_starts(&provider, &transport, both_vapors(&token));
    let (root_changed, sent) = poll(
        &provider,
        &transport,
        &the_first_pass(&token, &[ours], &[theirs]),
    );
    assert!(!root_changed, "no merge waits for the engine");
    assert!(sent.iter().all(|request| request.method == "GET"));
    assert!(
        stored_after(&provider, stored).is_empty(),
        "the record ended"
    );
    let (answer, _) = answered(&transport, &[own_vapor(&token)], || {
        provider.root_merge("later", "first", true).expect("merge")
    });
    assert_eq!(answer, RootMerge::None, "the engine asks about the root");
}

#[test]
fn a_later_cloud_root_that_holds_more_than_one_page_is_not_merged() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token) = after_a_new_root(&transport, "/Vapor", &["later"]);
    let stored = stored_after(&provider, Vec::new());
    let a = file("xa", "a.txt", "later", "dev-x-op1");

    the_merge_starts(&provider, &transport, both_vapors(&token));
    let (root_changed, sent) = poll(
        &provider,
        &transport,
        &[
            own_vapor(&token),
            first_vapor(),
            format!(r#"{{"files":[{a}],"nextPageToken":"more"}}"#),
        ],
    );
    assert!(!root_changed);
    assert!(sent.iter().all(|request| request.method == "GET"));
    assert!(
        stored_after(&provider, stored).is_empty(),
        "the record ended"
    );
}

/// Two devices made `/Vapor/Docs`, and the cloud root is the inner
/// folder. The objects as Drive shows them, for the token of this
/// device.
struct Nested {
    own_v: String,
    own_d: String,
    first_v: String,
    first_d: String,
    /// `own_v` in the trash with the mark of a later twin.
    own_v_in_the_trash: String,
    /// `own_d` with the mark: Drive can read a folder in a folder in the
    /// trash as not in it.
    own_d_marked: String,
    /// A file that this device put into its cloud root.
    a: String,
}

impl Nested {
    const PATH: &str = "/Vapor/Docs";
    const IDS: [&str; 2] = ["later-v", "later-d"];

    fn of(token: &str) -> Self {
        let made = serde_json::json!({ "vaporMade": token });
        let marked = |into: &str| serde_json::json!({ "vaporMade": token, "vaporTwin": into });
        let theirs = serde_json::json!({ "vaporMade": "token-y" });
        let in_the_trash = |entry: String| {
            let mut entry: serde_json::Value = serde_json::from_str(&entry).expect("an object");
            entry["trashed"] = true.into();
            entry.to_string()
        };
        Self {
            own_v: folder("later-v", "Vapor", MY_DRIVE_ID, &LATER, made.clone()),
            own_d: folder("later-d", "Docs", "later-v", &LATER, made),
            first_v: folder("first-v", "Vapor", MY_DRIVE_ID, &FIRST, theirs.clone()),
            first_d: folder("first-d", "Docs", "first-v", &FIRST, theirs),
            own_v_in_the_trash: in_the_trash(folder(
                "later-v",
                "Vapor",
                MY_DRIVE_ID,
                &LATER,
                marked("first-v"),
            )),
            own_d_marked: folder("later-d", "Docs", "later-v", &LATER, marked("first-d")),
            a: file("xa", "a.txt", "later-d", "dev-x-op1"),
        }
    }

    /// The answers to the reads of one pass, with `held` in the cloud
    /// root of this device.
    fn one_pass(&self, held: &[String]) -> Vec<String> {
        let mut answers = vec![
            listed(std::slice::from_ref(&self.own_d)),
            listed(std::slice::from_ref(&self.first_d)),
            listed(held),
        ];
        if !held.is_empty() {
            answers.push(listed(&[]));
        }
        answers
    }

    /// The answers to the requests of a merge up to the request that
    /// puts the highest folder in the trash, and not to that one.
    fn up_to_the_trash(&self) -> Vec<String> {
        let mut answers = vec![self.own_v.clone(), self.first_v.clone()];
        answers.extend(self.one_pass(std::slice::from_ref(&self.a)));
        answers.extend([moved(), self.first_v.clone()]);
        answers.extend(self.one_pass(&[]));
        answers.push(r#"{"id":"later-d"}"#.to_string());
        answers
    }
}

/// A device whose walk made both folders of [`Nested`] and whose
/// profile works in its own. The check found the merge: the daemon
/// `stored` its record.
fn a_nested_root_in_question(
    transport: &Arc<ScriptedHttpTransport>,
) -> (GoogleDriveProvider, Nested, Vec<String>) {
    let (provider, token) = after_a_new_root(transport, Nested::PATH, &Nested::IDS);
    let nested = Nested::of(&token);
    // The pair is at the top; the root is the folder under it.
    the_merge_starts(
        &provider,
        transport,
        listed(&[nested.own_v.clone(), nested.first_v.clone()]),
    );
    let mut answers = vec![nested.own_v.clone(), nested.first_v.clone()];
    answers.extend(nested.one_pass(std::slice::from_ref(&nested.a)));
    let (root_changed, _) = poll(&provider, transport, &answers);
    assert!(
        root_changed,
        "the merge changes the root: the engine holds first"
    );
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 1);
    (provider, nested, stored)
}

fn merge_of_the_nested_root(
    provider: &GoogleDriveProvider,
    may_act: bool,
) -> Result<RootMerge, ProviderError> {
    provider.root_merge("later-d", "first-d", may_act)
}

fn is_the_mark_of(request: &HttpRequest, id: &str, into: serde_json::Value) -> bool {
    request.method == "PATCH"
        && request.url.contains(&format!("/files/{id}?"))
        && body_of(request) == serde_json::json!({ "appProperties": { "vaporTwin": into } })
}

#[test]
fn a_cloud_root_under_a_later_folder_is_merged_into_the_first_one_and_marked() {
    // The run that found the merge, and one that starts while the merge
    // is owed: that one works in no cloud root yet, and the rules are
    // the same.
    for after_a_stop in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (mut provider, nested, stored) = a_nested_root_in_question(&transport);
        if after_a_stop {
            provider = the_next_run(&transport, &stored);
        }

        let mut answers = vec![nested.own_v.clone(), nested.first_v.clone()];
        answers.extend(nested.one_pass(std::slice::from_ref(&nested.a)));
        let (answer, sent) = answered(&transport, &answers, || {
            merge_of_the_nested_root(&provider, false).expect("merge")
        });
        assert_eq!(answer, RootMerge::UnderWay);
        assert!(
            only_reads(&sent),
            "nothing moves out of the root while the engine does not hold the profile"
        );

        let mut answers = nested.up_to_the_trash();
        answers.extend([nested.own_v_in_the_trash.clone(), nested.first_v.clone()]);
        // The read after the removal: the root went with the top.
        answers.extend(nested.one_pass(&[]));
        answers.extend([
            nested.own_d_marked.clone(),
            nested.own_v_in_the_trash.clone(),
        ]);
        let (answer, sent) = answered(&transport, &answers, || {
            merge_of_the_nested_root(&provider, true).expect("merge")
        });
        assert_eq!(answer, RootMerge::Done);
        assert!(
            is_a_move(&sent[6], "xa", "later-d", "first-d"),
            "{:?}",
            sent[6]
        );
        assert!(
            is_the_mark_of(&sent[11], "later-d", "first-d".into()),
            "the root says where it went: {:?}",
            sent[11]
        );
        assert!(is_the_trash_of(&sent[12], "later-v", "first-v"));
        assert!(stored_after(&provider, stored).is_empty());
    }
}

#[test]
fn a_merge_that_stops_leaves_no_mark_on_the_cloud_root() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, nested, stored) = a_nested_root_in_question(&transport);
    // The root has its mark, and Drive refuses the trash of the folder
    // above it.
    let (answer, sent) = refused_after(&transport, &nested.up_to_the_trash(), || {
        merge_of_the_nested_root(&provider, true)
    });
    answer.expect_err("the refusal reaches the engine");
    assert!(is_the_mark_of(&sent[11], "later-d", "first-d".into()));

    // A person removes the folder made first: no merge, and the mark
    // would say that the root went into it.
    let (answer, sent) = answered(
        &transport,
        &[
            nested.own_v.clone(),
            serde_json::json!({ "id": "first-v", "name": "Vapor", "trashed": true }).to_string(),
            nested.own_d_marked.clone(),
            r#"{"id":"later-d"}"#.to_string(),
            nested.own_d.clone(),
        ],
        || merge_of_the_nested_root(&provider, true).expect("merge"),
    );
    assert_eq!(answer, RootMerge::None);
    assert!(
        is_the_mark_of(&sent[3], "later-d", serde_json::Value::Null),
        "{:?}",
        sent[3]
    );
    assert!(stored_after(&provider, stored).is_empty());
}

/// [`a_nested_root_in_question`] whose folder the merge put in the
/// trash. The request after that one failed, and the time of the merge
/// is over.
fn a_nested_root_in_the_trash(
    transport: &Arc<ScriptedHttpTransport>,
) -> (GoogleDriveProvider, Nested, Vec<String>) {
    let (provider, nested, stored) = a_nested_root_in_question(transport);
    let mut answers = nested.up_to_the_trash();
    answers.push(nested.own_v_in_the_trash.clone());
    refused_after(transport, &answers, || {
        merge_of_the_nested_root(&provider, true)
    })
    .0
    .expect_err("the refusal reaches the engine");
    assert_eq!(uploads_may_start(&provider), [false, false]);
    make_the_walk_older(&provider, PAST_THE_TIME_OF_A_MERGE);
    (provider, nested, stored)
}

/// Whether an upload may start into each own folder of [`Nested`].
fn uploads_may_start(provider: &GoogleDriveProvider) -> Vec<bool> {
    Nested::IDS
        .iter()
        .map(|id| crate::gdrive::twins::OpenUpload::begin(&provider.twins, None, Some(id)).is_ok())
        .collect()
}

#[test]
fn a_merge_whose_time_is_over_takes_its_folder_back_out_of_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, nested, stored) = a_nested_root_in_the_trash(&transport);

    // A file that came in late waits in the folder. Nothing moves, and
    // the folder comes back with it.
    let late = file("late", "late.txt", "later-d", "dev-x-op9");
    let mut last_step = vec![nested.own_v_in_the_trash.clone(), nested.first_v.clone()];
    last_step.extend(nested.one_pass(std::slice::from_ref(&late)));
    // Drive refuses the way back: the record stays, and the engine gets
    // the cause.
    let (answer, sent) = refused_after(&transport, &last_step, || {
        merge_of_the_nested_root(&provider, false)
    });
    let error = answer.expect_err("the refusal reaches the engine");
    assert!(error.message.contains("denied"), "{}", error.message);
    assert!(
        is_the_way_back_of(sent.last().expect("a request"), "later-v"),
        "{:?}",
        sent.last()
    );
    assert_eq!(
        stored_after(&provider, stored.clone()),
        stored,
        "the record stays until the folder is back"
    );

    last_step.extend([
        nested.own_v.clone(),
        nested.own_d_marked.clone(),
        r#"{"id":"later-d"}"#.to_string(),
        nested.own_d.clone(),
    ]);
    let (answer, sent) = answered(&transport, &last_step, || {
        merge_of_the_nested_root(&provider, false).expect("merge")
    });
    assert_eq!(answer, RootMerge::None, "the engine asks about the root");
    // The root keeps its mark until the folder above it is back: with
    // no mark, nothing says where a root in the trash went.
    assert!(is_the_way_back_of(&sent[6], "later-v"));
    assert!(is_the_mark_of(&sent[8], "later-d", serde_json::Value::Null));
    assert!(stored_after(&provider, stored).is_empty());
    assert_eq!(
        uploads_may_start(&provider),
        [true, true],
        "uploads go into the folders that came back"
    );
}

#[test]
fn a_way_back_whose_answer_got_lost_lets_uploads_start_again() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, nested, stored) = a_nested_root_in_the_trash(&transport);
    // Drive took the folder back out of the trash, and the answer did
    // not arrive.
    let late = file("late", "late.txt", "later-d", "dev-x-op9");
    let mut answers = vec![nested.own_v_in_the_trash.clone(), nested.first_v.clone()];
    answers.extend(nested.one_pass(&[late]));
    let (answer, sent) = refused_after(&transport, &answers, || {
        merge_of_the_nested_root(&provider, false)
    });
    answer.expect_err("the lost answer reaches the engine");
    assert!(is_the_way_back_of(&sent[6], "later-v"));

    let (answer, sent) = answered(
        &transport,
        &[
            nested.own_v.clone(),
            nested.own_d_marked.clone(),
            r#"{"id":"later-d"}"#.to_string(),
            nested.own_d.clone(),
        ],
        || merge_of_the_nested_root(&provider, false).expect("merge"),
    );
    assert_eq!(answer, RootMerge::None, "the engine asks about the root");
    assert!(is_the_mark_of(&sent[2], "later-d", serde_json::Value::Null));
    assert!(stored_after(&provider, stored).is_empty());
    assert_eq!(uploads_may_start(&provider), [true, true]);
}

#[test]
fn a_folder_that_a_person_took_out_of_the_trash_keeps_no_mark() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, nested, stored) = a_nested_root_in_the_trash(&transport);
    let mut back: serde_json::Value =
        serde_json::from_str(&nested.own_v_in_the_trash).expect("an object");
    back["trashed"] = false.into();

    let (answer, sent) = answered(
        &transport,
        &[
            back.to_string(),
            r#"{"id":"later-v"}"#.to_string(),
            nested.own_d_marked.clone(),
            r#"{"id":"later-d"}"#.to_string(),
            nested.own_d.clone(),
        ],
        || merge_of_the_nested_root(&provider, true).expect("merge"),
    );
    assert_eq!(answer, RootMerge::None);
    assert!(is_the_mark_of(&sent[1], "later-v", serde_json::Value::Null));
    assert!(is_the_mark_of(&sent[3], "later-d", serde_json::Value::Null));
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_folder_of_the_path_that_is_no_twin_stops_the_merge() {
    // The other device made `Vapor` at the same moment. The `Docs` in it
    // is of a person, or Vapor made it at another time.
    let made_by_a_person = folder("old-d", "Docs", "first-v", &FIRST, serde_json::json!({}));
    let of_another_time = folder(
        "old-d",
        "Docs",
        "first-v",
        &made_ago(60 + 11 * 60),
        serde_json::json!({ "vaporMade": "token-z" }),
    );
    for old in [made_by_a_person, of_another_time] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, token) = after_a_new_root(&transport, Nested::PATH, &Nested::IDS);
        let nested = Nested::of(&token);
        the_merge_starts(
            &provider,
            &transport,
            listed(&[nested.own_v.clone(), nested.first_v.clone()]),
        );
        let (root_changed, sent) = poll(
            &provider,
            &transport,
            &[
                nested.own_v.clone(),
                nested.first_v.clone(),
                listed(std::slice::from_ref(&nested.own_d)),
                listed(&[old]),
                // The root carries no mark to take off.
                nested.own_d.clone(),
            ],
        );
        assert!(!root_changed, "no merge waits for the engine");
        assert!(only_reads(&sent));
        assert!(stored_after(&provider, Vec::new()).is_empty());
    }
}

#[test]
fn a_listing_that_is_behind_does_not_send_the_cloud_root_to_the_trash() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, nested, stored) = a_nested_root_in_question(&transport);
    // The listing of the highest folder does not show the root in it,
    // and a read of the root by its id does.
    let (answer, sent) = answered(
        &transport,
        &[
            nested.own_v.clone(),
            nested.first_v.clone(),
            listed(&[]),
            nested.own_d.clone(),
        ],
        || merge_of_the_nested_root(&provider, true).expect("merge"),
    );
    assert_eq!(answer, RootMerge::UnderWay);
    assert!(only_reads(&sent), "{sent:?}");
    assert_eq!(stored_after(&provider, stored.clone()), stored);
}

#[test]
fn a_merge_ends_when_the_folder_made_first_goes_while_it_runs() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, nested, stored) = a_nested_root_in_question(&transport);
    // A person removes the folder made first after the first file moved.
    let mut answers = vec![nested.own_v.clone(), nested.first_v.clone()];
    answers.extend(nested.one_pass(std::slice::from_ref(&nested.a)));
    answers.extend([
        moved(),
        serde_json::json!({ "id": "first-v", "name": "Vapor", "trashed": true }).to_string(),
        // The root carries no mark, and Drive holds no end of a merge.
        nested.own_d.clone(),
        nested.own_d.clone(),
    ]);
    let (answer, sent) = answered(&transport, &answers, || {
        merge_of_the_nested_root(&provider, true).expect("merge")
    });
    assert_eq!(answer, RootMerge::None, "the engine asks about the root");
    assert!(only_reads(&sent[7..]), "nothing goes to the trash");
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_path_of_four_new_folders_is_merged_in_one_poll() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let names = ["A", "B", "C", "D"];
    let own_ids = ["own-a", "own-b", "own-c", "own-d"];
    let first_ids = ["first-a", "first-b", "first-c", "first-d"];
    let (provider, token) = after_a_new_root(&transport, "/A/B/C/D", &own_ids);
    let of = |ids: [&str; 4], made: &str, token: &str| -> Vec<String> {
        (0..names.len())
            .map(|level| {
                let parent = match level {
                    0 => MY_DRIVE_ID,
                    level => ids[level - 1],
                };
                let marks = serde_json::json!({ "vaporMade": token });
                folder(ids[level], names[level], parent, made, marks)
            })
            .collect()
    };
    let own = of(own_ids, &LATER, &token);
    let first = of(first_ids, &FIRST, "token-y");
    // This device took the folder that Drive made first as its root.
    let both_tops = listed(&[own[0].clone(), first[0].clone()]);
    let mut path = vec![both_tops.clone()];
    path.extend(
        first[1..]
            .iter()
            .map(|entry| listed(std::slice::from_ref(entry))),
    );
    answered(&transport, &path, || {
        provider
            .take_cloud_root("/A/B/C/D", Some("first-d"))
            .expect("take")
    });

    the_merge_starts(&provider, &transport, both_tops);
    // One pass reads each folder of the two paths; the last own one
    // holds nothing.
    let mut one_pass = Vec::new();
    for level in 1..names.len() {
        one_pass.push(listed(std::slice::from_ref(&own[level])));
        one_pass.push(listed(std::slice::from_ref(&first[level])));
    }
    one_pass.push(listed(&[]));
    let mut answers = vec![own[0].clone(), first[0].clone()];
    answers.extend(one_pass.clone());
    answers.extend([own[0].clone(), first[0].clone()]);
    answers.extend(one_pass);
    let (root_changed, sent) = poll(&provider, &transport, &answers);
    assert!(!root_changed);
    assert!(
        is_the_trash_of(&sent[9], "own-a", "first-a"),
        "{:?}",
        sent[9]
    );
    assert!(stored_after(&provider, Vec::new()).is_empty());
}

#[test]
fn the_engine_that_asks_before_a_check_starts_the_merge_and_nothing_else() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token) = after_a_new_root(&transport, "/Vapor", &["later"]);
    let (answer, sent) = answered(&transport, &[both_vapors(&token)], || {
        provider.root_merge("later", "first", true).expect("merge")
    });
    assert_eq!(answer, RootMerge::UnderWay);
    assert!(
        only_reads(&sent),
        "the daemon stores the record of the merge before it acts"
    );
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 1);
    assert!(stored[0].contains(r#""into":"first""#), "{}", stored[0]);
}

/// The record `stored`, of a walk that ran `by` earlier.
fn older(stored: &str, by: Duration) -> String {
    let mut record: serde_json::Value = serde_json::from_str(stored).expect("a record");
    let made_at = record["newRoot"]["madeAtMs"].as_u64().expect("a time");
    let by = u64::try_from(by.as_millis()).expect("a number");
    record["newRoot"]["madeAtMs"] = (made_at - by).into();
    record.to_string()
}

#[test]
fn a_merge_that_a_stop_cut_goes_on_whatever_the_age_of_its_record() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, nested, stored) = a_nested_root_in_question(&transport);
    drop(provider);

    // The time to find a twin is over, and the one to merge is not.
    let provider = the_next_run(
        &transport,
        &[older(&stored[0], Duration::from_secs(11 * 60))],
    );
    let mut answers = vec![nested.own_v.clone(), nested.first_v.clone()];
    answers.extend(nested.one_pass(std::slice::from_ref(&nested.a)));
    let (answer, _) = answered(&transport, &answers, || {
        merge_of_the_nested_root(&provider, false).expect("merge")
    });
    assert_eq!(answer, RootMerge::UnderWay);

    // The daemon was off for a day: the merge gets its last step, which
    // takes the folder out of the trash with the file that came in.
    let stored = vec![older(&stored[0], Duration::from_secs(86_400))];
    let provider = the_next_run(&transport, &stored);
    let mut answers = vec![nested.own_v_in_the_trash.clone(), nested.first_v.clone()];
    answers.extend(nested.one_pass(std::slice::from_ref(&nested.a)));
    answers.extend([
        nested.own_v.clone(),
        nested.own_d_marked.clone(),
        r#"{"id":"later-d"}"#.to_string(),
        nested.own_d.clone(),
    ]);
    let (answer, sent) = answered(&transport, &answers, || {
        merge_of_the_nested_root(&provider, false).expect("merge")
    });
    assert_eq!(answer, RootMerge::None);
    assert!(is_the_way_back_of(&sent[6], "later-v"), "{:?}", sent[6]);
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn the_last_step_of_a_merge_takes_more_requests_than_a_poll_has() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token) = after_a_new_root(&transport, "/Vapor", &["later"]);
    answered(&transport, &[both_vapors(&token)], || {
        provider
            .take_cloud_root("/Vapor", Some("first"))
            .expect("take")
    });
    // The folder went to the trash, and Drive refused the read after it.
    the_merge_starts(&provider, &transport, both_vapors(&token));
    let mut answers = the_common_case_after_the_check(&token);
    answers.truncate(4);
    poll_that_ends_after(&provider, &transport, &answers);
    let stored = stored_after(&provider, Vec::new());
    assert_eq!(stored.len(), 1);

    // Ten files came in late, and the folder made first holds more than
    // one page: each name is a request.
    make_the_walk_older(&provider, PAST_THE_TIME_OF_A_MERGE);
    let late: Vec<String> = (0..10)
        .map(|n| {
            file(
                &format!("late-{n}"),
                &format!("late-{n}.txt"),
                "later",
                "dev-y-op3",
            )
        })
        .collect();
    let mut answers = vec![
        own_vapor_in_the_trash(&token),
        first_vapor(),
        listed(&late),
        r#"{"files":[],"nextPageToken":"more"}"#.to_string(),
    ];
    answers.extend(late.iter().map(|_| listed(&[])));
    answers.push(own_vapor(&token));
    let (_, sent) = poll(&provider, &transport, &answers);
    assert!(is_the_way_back_of(&sent[14], "later"), "{:?}", sent[14]);
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_folder_that_was_there_before_is_not_the_first_one_of_two() {
    let made_by_a_person = folder("old", "Vapor", MY_DRIVE_ID, &FIRST, serde_json::json!({}));
    // Vapor made this one in another place, long before, and a person
    // moved it to the path.
    let of_another_time = folder(
        "old",
        "Vapor",
        MY_DRIVE_ID,
        &made_ago(60 + 11 * 60),
        serde_json::json!({ "vaporMade": "token-y" }),
    );
    for old in [made_by_a_person, of_another_time] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let (provider, token) = after_a_new_root(&transport, "/Vapor", &["later"]);
        let stored = stored_after(&provider, Vec::new());

        let (root_changed, _) = poll(&provider, &transport, &[listed(&[own_vapor(&token), old])]);
        assert!(!root_changed, "no merge waits for the engine");
        assert!(stored_after(&provider, stored).is_empty());
        let (answer, _) = answered(&transport, &[own_vapor(&token)], || {
            provider.root_merge("later", "old", true).expect("merge")
        });
        assert_eq!(answer, RootMerge::None, "the engine asks about the root");
    }
}

#[test]
fn the_check_of_the_device_that_made_the_first_folder_ends_at_the_later_one() {
    // The later folder of the other device, as a listing shows it, and
    // as the feed shows it once that device put it in the trash.
    let theirs =
        |marks: serde_json::Value| folder("another", "Vapor", MY_DRIVE_ID, &made_ago(30), marks);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token) = after_a_new_root(&transport, "/Vapor", &["later"]);
    let stored = stored_after(&provider, Vec::new());
    let live = theirs(serde_json::json!({ "vaporMade": "token-y" }));
    poll(&provider, &transport, &[listed(&[own_vapor(&token), live])]);
    assert!(
        stored_after(&provider, stored).is_empty(),
        "the checks of the files in the folder wait no longer"
    );

    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token) = after_a_new_root(&transport, "/Vapor", &["later"]);
    let stored = stored_after(&provider, Vec::new());
    let (_, _) = poll(&provider, &transport, &[listed(&[own_vapor(&token)])]);
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 1, "no other folder came under the name yet");
    let mut gone: serde_json::Value = serde_json::from_str(&theirs(
        serde_json::json!({ "vaporMade": "token-y", "vaporTwin": "later" }),
    ))
    .expect("an object");
    gone["trashed"] = true.into();
    poll_with_a_change(&provider, &transport, &gone.to_string());
    assert!(stored_after(&provider, stored).is_empty());
}

#[test]
fn a_device_that_made_the_first_top_folder_merges_its_later_one_below_it() {
    // This device made `Vapor` first and its `Docs` second: each device
    // went on in its own `Vapor`, and the other one merged its folders
    // into the one of this device in between.
    let later_v = |trashed: bool| {
        serde_json::json!({
            "id": "another",
            "name": "Vapor",
            "mimeType": "application/vnd.google-apps.folder",
            "parents": [MY_DRIVE_ID],
            "trashed": trashed,
            "appProperties": { "vaporMade": "token-y", "vaporTwin": "later-v" },
            "createdTime": made_ago(30),
        })
        .to_string()
    };
    let transport = Arc::new(ScriptedHttpTransport::new());
    let (provider, token) = after_a_new_root(&transport, Nested::PATH, &Nested::IDS);
    let nested = Nested::of(&token);
    let stored = stored_after(&provider, Vec::new());

    // The feed shows the folder that the other device took out, before
    // the check of this device ran: the check still has to run.
    provider.arm_root_checks_for(&serde_json::from_str(&later_v(true)).expect("an object"));
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 1, "the check is still due");

    let first_docs = folder(
        "first-d",
        "Docs",
        "later-v",
        &FIRST,
        serde_json::json!({ "vaporMade": "token-y" }),
    );
    let (root_changed, sent) = poll(
        &provider,
        &transport,
        &[
            listed(&[nested.own_v.clone(), later_v(false)]),
            listed(&[nested.own_d.clone(), first_docs]),
        ],
    );
    assert!(!root_changed);
    assert!(only_reads(&sent));
    let stored = stored_after(&provider, stored);
    assert_eq!(stored.len(), 1);
    let record: serde_json::Value = serde_json::from_str(&stored[0]).expect("a record");
    assert_eq!(
        record["newRoot"]["joins"],
        serde_json::json!({ "level": 1, "into": "first-d" }),
        "the later folder of this device goes into the one made first"
    );
}
