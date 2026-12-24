//! A write that Drive answered with success, for an object in the trash.
//!
//! Drive answers a read of a new file with `trashed: false` for a moment when
//! a folder above it is in the trash, so the answers here say that too.

use super::*;

const NONE: &str = r#"{"files":[]}"#;
const BOTH_FOLDERS: &str = r#"{"files":[{"id":"id-p","name":"p","parents":["id-t"]},{"id":"id-t","name":"t","parents":["root-folder"]}]}"#;

/// A read of the folder `id` by its id.
fn read_of(id: &str, name: &str, above: &str, trashed: bool) -> String {
    format!(r#"{{"id":"{id}","name":"{name}","parents":["{above}"],"trashed":{trashed}}}"#)
}

/// The answers when another device put `t` in the trash: the list shows what
/// is under it for a moment more, and the folder itself no more.
fn the_folder_above_went(transport: &ScriptedHttpTransport) {
    transport.push_response(
        200,
        r#"{"files":[{"id":"id-p","name":"p","parents":["id-t"]}]}"#,
    );
    transport.push_response(200, read_of("id-p", "p", "id-t", false));
    transport.push_response(200, read_of("id-t", "t", "root-folder", true));
}

/// A provider that knows `t/p`, and that asks for the folders of each write.
fn provider_that_asks(transport: &Arc<ScriptedHttpTransport>) -> GoogleDriveProvider {
    let provider = provider_with_a_confirmed_folder(transport);
    provider.landings.ask(true);
    provider
}

/// The answer to the commit of the file `id` with the content of
/// [`an_upload_into`].
fn committed(id: &str, trashed: bool) -> String {
    format!(
        r#"{{"id":"{id}","name":"f.txt","md5Checksum":"{}","size":"7","parents":["id-p"],"trashed":{trashed}}}"#,
        md5_hex_of_bytes(b"payload")
    )
}

fn end_of(session: &mut Box<dyn TransferSession>) -> Result<TransferOutcome, ProviderError> {
    loop {
        if let TransferStep::Completed(outcome) = session.step(u64::MAX)? {
            return Ok(outcome);
        }
    }
}

fn last_requests(transport: &ScriptedHttpTransport, since: usize) -> Vec<String> {
    let sent = transport.recorded_requests();
    sent[since..].iter().map(|sent| sent.url.clone()).collect()
}

#[test]
fn a_new_file_in_a_folder_that_went_to_the_trash_did_not_land() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    for known in [Some("t/p"), None] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_asks(&transport);
        transport.push_response(200, NONE);
        let mut session = provider
            .begin_upload(an_upload_into(
                &scratch,
                "t/p/f.txt",
                known,
                RemotePrecondition::Absent,
            ))
            .expect("the folder is trusted");
        transport.push_response(200, committed("new", false));
        the_folder_above_went(&transport);

        let refused = end_of(&mut session).expect_err("the file is in the trash");

        // The engine waits for the news of a folder that it knows. The next
        // try makes one that it does not know.
        let wanted = match known {
            Some(_) => ProviderErrorKind::FolderGone,
            None => ProviderErrorKind::Transient,
        };
        assert_eq!(refused.kind, wanted, "{refused}");
        assert!(
            !provider.owes_the_check_of("new"),
            "no name is left to check for a file that no device sees"
        );

        // The next look walks from the root: it trusts no folder on the way.
        let before = transport.recorded_requests().len();
        transport.push_response(200, NONE);
        let path = RemotePath::new("t/p/f.txt").expect("path");
        assert_eq!(provider.stat(&path).expect("a look"), None);
        let asked = last_requests(&transport, before);
        assert!(asked[0].contains("root-folder"), "{asked:?}");
    }
}

#[test]
fn a_large_new_file_asks_when_its_last_chunk_landed() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let (source, content) = a_file_of_many_chunks(&scratch);
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_asks(&transport);
    transport.push_response(200, NONE);
    transport.push_response_with_headers(
        200,
        "",
        vec![(
            "Location".to_string(),
            "https://upload.example/session-late".to_string(),
        )],
    );
    let request = UploadRequest {
        planned_hash: planned_hash(&source),
        local_source: source,
        ..an_upload_into(
            &scratch,
            "t/p/big.bin",
            Some("t/p"),
            RemotePrecondition::Absent,
        )
    };
    let mut session = provider.begin_upload(request).expect("session");
    session.step(u64::MAX).expect("the session opens");
    transport.push_response(
        200,
        format!(
            r#"{{"id":"big","md5Checksum":"{}","trashed":false}}"#,
            md5_hex_of_bytes(&content)
        ),
    );
    the_folder_above_went(&transport);

    let refused = end_of(&mut session).expect_err("the file is in the trash");

    assert_eq!(refused.kind, ProviderErrorKind::FolderGone, "{refused}");
}

#[test]
fn an_edit_of_a_file_that_went_to_the_trash_did_not_land() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let old = r#"{"id":"id-f","name":"f.txt","mimeType":"text/plain","md5Checksum":"m-old","parents":["id-p"]}"#;
    for the_folder_went in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_asks(&transport);
        transport.push_response(200, format!(r#"{{"files":[{old}]}}"#));
        let mut session = provider
            .begin_upload(an_upload_into(
                &scratch,
                "t/p/f.txt",
                Some("t/p"),
                RemotePrecondition::HashEquals("m-old".to_string()),
            ))
            .expect("session");
        // The last look finds the file live, and the commit does not.
        transport.push_response(200, old);
        transport.push_response(200, committed("id-f", !the_folder_went));
        if the_folder_went {
            the_folder_above_went(&transport);
        } else {
            transport.push_response(200, BOTH_FOLDERS);
        }

        let refused = end_of(&mut session).expect_err("the file is in the trash");

        // An edit against a removal of the file keeps the edit.
        let wanted = match the_folder_went {
            true => ProviderErrorKind::FolderGone,
            false => ProviderErrorKind::PreconditionFailed,
        };
        assert_eq!(refused.kind, wanted, "{refused}");
        let changes = provider.take_follow_up_changes();
        let open = changes.iter().fold(0, |open, change| match change {
            FollowUpChange::Started(_) => open + 1,
            FollowUpChange::Finished(_) => open - 1,
        });
        assert_eq!(open, 1, "the check of a replaced version is owed");
    }
}

/// The word of one list takes nothing back: each folder is read by its id first.
#[test]
fn a_move_into_a_folder_that_went_to_the_trash_did_not_land() {
    for (the_folder_went, the_list_shows_it) in [(false, true), (false, false), (true, false)] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_asks(&transport);
        transport.push_response(
            200,
            r#"{"files":[{"id":"x","name":"x.txt","mimeType":"text/plain","md5Checksum":"m","parents":["root-folder"]}]}"#,
        );
        transport.push_response(200, NONE);
        transport.push_response(200, r#"{"id":"x"}"#);
        if the_folder_went {
            the_folder_above_went(&transport);
            transport.push_response(200, r#"{"id":"x"}"#);
        } else if the_list_shows_it {
            transport.push_response(200, BOTH_FOLDERS);
        } else {
            transport.push_response(200, NONE);
            transport.push_response(200, read_of("id-p", "p", "id-t", false));
            transport.push_response(200, read_of("id-t", "t", "root-folder", false));
        }

        let moved = provider.move_object(
            &RemotePath::new("x.txt").expect("path"),
            &RemotePath::new("t/p/x.txt").expect("path"),
            "dev-op-move",
            Some(&RemotePath::new("t/p").expect("path")),
            None,
        );

        let refused = moved.err().map(|error| error.kind);
        let wanted = the_folder_went.then_some(ProviderErrorKind::FolderGone);
        assert_eq!(refused, wanted);
        // The object goes back to where it was: it can be a folder with files
        // that this device does not hold.
        let last = transport.recorded_requests().pop().expect("a request");
        let went_back = last.method == "PATCH"
            && last
                .url
                .contains("addParents=root-folder&removeParents=id-p");
        assert_eq!(went_back, the_folder_went, "{} {}", last.method, last.url);
        if went_back {
            let body: serde_json::Value = serde_json::from_slice(&last.body).expect("JSON");
            assert_eq!(body["name"], "x.txt");
            assert_eq!(body["trashed"], false);
            assert_eq!(
                body["appProperties"][OP_ID_PROPERTY],
                serde_json::Value::Null
            );
        }
    }
}

/// Uploads that run side by side and landed before one question share it.
#[test]
fn one_list_asks_for_every_folder_of_all_the_writes_before_it() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_asks(&transport);
    let before = provider.request_counts();
    transport.push_response(200, NONE);
    let mut session = provider
        .begin_upload(an_upload_into(
            &scratch,
            "t/p/f.txt",
            Some("t/p"),
            RemotePrecondition::Absent,
        ))
        .expect("session");
    let landed_before = std::time::Instant::now();
    transport.push_response(200, committed("new", false));
    transport.push_response(200, BOTH_FOLDERS);

    let outcome = end_of(&mut session).expect("it landed");

    assert_eq!(outcome.remote_id.as_deref(), Some("new"));
    assert_eq!(
        sent_since(&provider, &before),
        [(RequestKind::List, 2), (RequestKind::Upload, 1)],
        "the name, the file, and one list for the two folders"
    );
    let asked = transport.recorded_requests().pop().expect("the list").url;
    for part in ["root-folder", "id-t", "trashed%20%3D%20false"] {
        assert!(asked.contains(part), "{part}: {asked}");
    }

    let place = provider
        .landing_place(
            &RemotePath::new("t/p/other.txt").expect("path"),
            "id-p",
            None,
        )
        .expect("place");
    let sent = transport.recorded_requests().len();
    let there = provider
        .landings
        .is_still_there(&provider.handle(), &place, landed_before);
    assert!(there.expect("known"), "it landed before the question");
    assert_eq!(transport.recorded_requests().len(), sent, "no request");
    // A write that lands after it asks again.
    transport.push_response(200, BOTH_FOLDERS);
    let there =
        provider
            .landings
            .is_still_there(&provider.handle(), &place, std::time::Instant::now());
    assert!(there.expect("asked"));
    assert_eq!(transport.recorded_requests().len(), sent + 1);
}

/// Another device gave a folder on the way another name: the file is in the
/// cloud, and the feed says where.
#[test]
fn a_write_whose_folder_got_another_name_landed() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_asks(&transport);
    transport.push_response(200, NONE);
    let mut session = provider
        .begin_upload(an_upload_into(
            &scratch,
            "t/p/f.txt",
            Some("t/p"),
            RemotePrecondition::Absent,
        ))
        .expect("session");
    transport.push_response(200, committed("new", false));
    transport.push_response(200, NONE);
    transport.push_response(200, read_of("id-p", "p", "id-t", false));
    transport.push_response(200, read_of("id-t", "another name", "root-folder", false));

    assert!(end_of(&mut session).is_ok());
}

/// Nobody can say whether the folder is there: the upload counts as one whose
/// answer did not come, and the next look trusts no folder.
#[test]
fn a_write_with_no_answer_about_its_folder_has_no_outcome() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_asks(&transport);
    transport.push_response(200, NONE);
    let mut session = provider
        .begin_upload(an_upload_into(
            &scratch,
            "t/p/f.txt",
            Some("t/p"),
            RemotePrecondition::Absent,
        ))
        .expect("session");
    transport.push_response(200, committed("new", false));
    transport.push_transport_error("the network is gone");

    let failed = end_of(&mut session).expect_err("nobody knows");

    assert_eq!(failed.kind, ProviderErrorKind::Transient, "{failed}");
    assert!(
        provider.owes_the_check_of("new"),
        "the file can be there, so its name is checked"
    );
    let before = transport.recorded_requests().len();
    transport.push_response(200, NONE);
    let path = RemotePath::new("t/p/f.txt").expect("path");
    assert_eq!(provider.stat(&path).expect("a look"), None);
    assert!(last_requests(&transport, before)[0].contains("root-folder"));
}

/// Another device moved the file during the upload. Drive writes into it all the
/// same, and what counts is the folder that it is in now.
#[test]
fn an_edit_of_a_file_that_moved_meanwhile_is_judged_by_its_new_folder() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let old = r#"{"id":"id-f","name":"f.txt","mimeType":"text/plain","md5Checksum":"m-old","parents":["id-p"]}"#;
    for the_new_folder_went in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_asks(&transport);
        transport.push_response(200, format!(r#"{{"files":[{old}]}}"#));
        let mut session = provider
            .begin_upload(an_upload_into(
                &scratch,
                "t/p/f.txt",
                Some("t/p"),
                RemotePrecondition::HashEquals("m-old".to_string()),
            ))
            .expect("session");
        let moved = |file: String| file.replace("id-p", "id-b");
        transport.push_response(200, moved(old.to_string()));
        transport.push_response(200, moved(committed("id-f", false)));
        transport.push_response(
            200,
            read_of("id-b", "b", "root-folder", the_new_folder_went),
        );

        let ended = end_of(&mut session).map(|_| ()).map_err(|error| error.kind);

        let wanted = match the_new_folder_went {
            true => Err(ProviderErrorKind::PreconditionFailed),
            false => Ok(()),
        };
        assert_eq!(ended, wanted);
    }
}

/// Another device wrote the file right before the commit, and then the folder
/// went to the trash. The version of that device is kept as a copy in the cloud
/// root, also when the daemon stops before the check.
#[test]
fn a_version_that_an_upload_replaced_is_kept_when_the_folder_left() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let old = r#"{"id":"id-f","name":"f.txt","mimeType":"text/plain","md5Checksum":"base-md5","parents":["id-p"]}"#;
    let ours = md5_hex_of_bytes(b"payload");
    for the_daemon_stops in [false, true] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let mut provider = Arc::new(provider_that_asks(&transport));
        transport.push_response(200, format!(r#"{{"files":[{old}]}}"#));
        let mut session = provider
            .begin_upload(an_upload_into(
                &scratch,
                "t/p/f.txt",
                Some("t/p"),
                RemotePrecondition::HashEquals("base-md5".to_string()),
            ))
            .expect("session");
        transport.push_response(200, old);
        transport.push_response(200, committed("id-f", false));
        the_folder_above_went(&transport);
        let refused = end_of(&mut session).expect_err("the file is in the trash");
        assert_eq!(refused.kind, ProviderErrorKind::FolderGone, "{refused}");

        let mut stored = Vec::new();
        for change in provider.take_follow_up_changes() {
            match change {
                FollowUpChange::Started(record) => stored.push(record),
                FollowUpChange::Finished(record) => stored.retain(|kept| *kept != record),
            }
        }
        assert_eq!(stored.len(), 1, "{stored:?}");
        if the_daemon_stops {
            provider = Arc::new(ensured_provider(transport.clone()));
            provider.landings.ask(true);
            assert!(provider.resume_follow_ups(stored).is_empty(), "it is taken");
        }

        let before = transport.recorded_requests().len();
        transport.push_response(200, versions_with_their_edit(&ours, 10));
        transport.push_response(200, committed("id-f", false));
        transport.push_response(200, FEED);
        provider.poll_changes(Some("t1"), 100).expect("poll");
        // The file has no place: the folder above it is in the trash.
        transport.push_response(200, read_of("id-p", "p", "id-t", false));
        transport.push_response(200, read_of("id-t", "t", "root-folder", true));
        transport.push_response(200, NONE);
        transport.push_response(200, "their edit");
        transport.push_response(200, r#"{"id":"copy-id"}"#);
        run_owed_copy(&provider)
            .expect("a copy is owed")
            .expect("the copy ends");

        let requests = transport.recorded_requests();
        let work = &requests[before..];
        assert!(
            work[0].url.contains("/files/id-f/revisions?"),
            "{}",
            work[0].url
        );
        let created = created_copy(work);
        assert!(
            created.contains(r#""parents":["root-folder"]"#),
            "{created}"
        );
        assert!(created.contains("f~conflict-replaced-"), "{created}");
        assert!(created.contains("their edit"));
    }
}

/// The folder of the copy itself leaves while the copy is made. The copy is made
/// again, in the cloud root.
#[test]
fn a_copy_that_went_into_a_folder_that_left_is_made_again() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = Arc::new(ensured_provider(transport.clone()));
    let ours = landed_overwrite_in_a_folder(&provider, &transport);
    provider.landings.ask(true);
    let file = format!(
        r#"{{"id":"doc-id","name":"doc.txt","md5Checksum":"{ours}","parents":["notes-id"]}}"#
    );
    transport.push_response(200, versions_with_their_edit(&ours, 10));
    transport.push_response(200, file.as_str());
    transport.push_response(200, FEED);
    provider.poll_changes(Some("t1"), 100).expect("poll");

    transport.push_response(200, read_of("notes-id", "notes", "root-folder", false));
    transport.push_response(200, NONE);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id"}"#);
    transport.push_response(200, read_of("notes-id", "notes", "root-folder", true));
    let first = run_owed_copy(&provider).expect("a copy is owed");
    // Such a failure counts as a try, so the work ends.
    assert_eq!(
        first.map_err(|error| error.kind).err(),
        Some(ProviderErrorKind::Permanent)
    );
    let finished = |change: &FollowUpChange| matches!(change, FollowUpChange::Finished(_));
    let changes = provider.take_follow_up_changes();
    let still_owed = changes.len() - 2 * changes.iter().filter(|change| finished(change)).count();
    assert_eq!(still_owed, 1, "the check stays owed: {changes:?}");

    let before = transport.recorded_requests().len();
    transport.push_response(200, file.as_str());
    transport.push_response(200, read_of("notes-id", "notes", "root-folder", true));
    transport.push_response(200, NONE);
    transport.push_response(200, "their edit");
    transport.push_response(200, r#"{"id":"copy-id-2"}"#);
    run_owed_copy(&provider)
        .expect("the copy is still owed")
        .expect("the copy ends");
    let created = created_copy(&transport.recorded_requests()[before..]);
    assert!(
        created.contains(r#""parents":["root-folder"]"#),
        "{created}"
    );
    assert!(run_owed_copy(&provider).is_none(), "it is made one time");
    let changes = provider.take_follow_up_changes();
    assert!(changes.iter().any(finished), "nothing is owed: {changes:?}");
}

/// Three writes into three folders landed and wait for their turn. The first of
/// them asks for all: one list, or one failure.
#[test]
fn the_writes_that_wait_share_one_list_also_for_other_folders() {
    for the_network_is_there in [true, false] {
        let transport = Arc::new(ScriptedHttpTransport::new());
        let provider = provider_that_asks(&transport);
        for folder in ["u", "v"] {
            provider.cache_mapping(folder, &format!("id-{folder}"));
        }
        let places = [("t/p", "id-p"), ("u", "id-u"), ("v", "id-v")].map(|(folder, id)| {
            let file = RemotePath::new(format!("{folder}/new.txt")).expect("path");
            provider.landing_place(&file, id, None).expect("place")
        });
        match the_network_is_there {
            true => transport.push_response(
                200,
                BOTH_FOLDERS.replace(
                    "]}]}",
                    r#"]},{"id":"id-u","name":"u","parents":["root-folder"]},{"id":"id-v","name":"v","parents":["root-folder"]}]}"#,
                ),
            ),
            false => transport.push_transport_error("the network is gone"),
        }
        let sent = transport.recorded_requests().len();
        let landed_at = std::time::Instant::now();
        let answers = std::thread::scope(|scope| {
            let turn = provider.landings.hold();
            let writes = places.each_ref().map(|place| {
                let provider = &provider;
                scope.spawn(move || {
                    (provider.landings).is_still_there(&provider.handle(), place, landed_at)
                })
            });
            while provider.landings.how_many_wait() < 3 {
                std::thread::yield_now();
            }
            drop(turn);
            writes.map(|write| write.join().expect("a write"))
        });

        for answer in answers {
            let there = answer.map_err(|error| error.kind);
            let wanted = the_network_is_there.then_some(true);
            assert_eq!(there, wanted.ok_or(ProviderErrorKind::Transient));
        }
        assert_eq!(transport.recorded_requests().len(), sent + 1);
    }
}

/// Drive refuses the list for good when it names a folder that was deleted from
/// the trash. The write landed all the same: the ids tell, and with no answer
/// from them the next try looks again.
#[test]
fn a_list_that_is_refused_for_good_ends_no_write() {
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_asks(&transport);
    let path = RemotePath::new("t/p/new.txt").expect("path");
    let place = provider.landing_place(&path, "id-p", None).expect("place");
    let ask = || {
        let now = std::time::Instant::now();
        let answer = (provider.landings).is_still_there(&provider.handle(), &place, now);
        answer.map_err(|error| error.kind)
    };
    const REFUSED: &str = r#"{"error":{"code":404,"errors":[{"reason":"notFound"}]}}"#;

    transport.push_response(404, REFUSED);
    transport.push_response(200, read_of("id-p", "p", "id-u", false));
    transport.push_response(200, read_of("id-u", "u", "root-folder", false));
    assert_eq!(ask(), Ok(true));

    transport.push_response(404, REFUSED);
    transport.push_response(400, r#"{"error":{"code":400}}"#);
    assert_eq!(ask(), Err(ProviderErrorKind::Transient));
}

#[test]
fn a_file_in_the_cloud_root_asks_for_no_folder() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let transport = Arc::new(ScriptedHttpTransport::new());
    let provider = provider_that_asks(&transport);
    let before = provider.request_counts();
    transport.push_response(200, NONE);
    let mut session = provider
        .begin_upload(an_upload_into(
            &scratch,
            "f.txt",
            None,
            RemotePrecondition::Absent,
        ))
        .expect("session");
    transport.push_response(200, committed("new", false).replace("id-p", "root-folder"));
    end_of(&mut session).expect("it landed");
    assert_eq!(
        sent_since(&provider, &before),
        [(RequestKind::List, 1), (RequestKind::Upload, 1)]
    );
}
