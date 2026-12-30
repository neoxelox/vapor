//! Names that one side cannot hold, against a Google Drive in memory: one
//! question for a folder, and one answer that gives each of them a name
//! that works.

use super::*;
use vapor_shared::constants::decision::KIND_FOLDER_NAMES;

/// A question about names: its number, its folder, and its list of old and new names.
type Asked = (i64, String, Vec<(String, String)>);

/// A folder that somebody made in the cloud, with files of these names. Gives its id, and
/// the ids of the files in the order of `names`.
fn a_folder_with(run: &mut Run, folder: &str, names: &[&str]) -> (String, Vec<String>) {
    let mut book = run.drive.book();
    let folder = book.make(ROOT, folder, true, Vec::new(), BTreeMap::new());
    let files = names
        .iter()
        .map(|name| {
            let text = format!("own {}", name.escape_debug()).into_bytes();
            let id = book.make(&folder, name, false, text, BTreeMap::new());
            book.other_makes(&id);
            id
        })
        .collect();
    (folder, files)
}

fn asked_about_names(run: &Run) -> Vec<Asked> {
    let text = |value: &Value| value.as_str().unwrap_or("?").to_string();
    open_questions(&run.device)
        .into_iter()
        .filter(|one| one.kind == KIND_FOLDER_NAMES)
        .map(|one| {
            let folder = one.path.expect("a folder");
            let folder = folder
                .strip_prefix(&run.device.watch_root)
                .expect("in the root");
            let names = one.evidence["names"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let names = names
                .iter()
                .map(|name| (text(&name["name"]), text(&name["newName"])));
            (one.id, folder.display().to_string(), names.collect())
        })
        .collect()
}

fn answers(run: &mut Run, id: i64, choice: &str) {
    let now = run.now();
    let runtime = &mut run.device.running().runtime;
    let answered = runtime.state_db_mut().resolve_decision(id, choice, now);
    answered.unwrap_or_else(|error| panic!("the answer {choice}: {error}"));
}

fn names_in_the_cloud(run: &Run, ids: &[String]) -> Vec<String> {
    let book = run.drive.book();
    ids.iter().map(|id| book.objects[id].name.clone()).collect()
}

/// Each reason, the names of one folder, and the name that each one gets. The first name of
/// each folder is one that syncs and that a new name would take.
#[test]
fn one_answer_gives_each_name_of_a_folder_one_that_syncs() {
    let long = "y".repeat(296) + ".txt";
    let short = "y".repeat(196) + ".txt";
    for (reason, names, new_names) in [
        (
            "a slash",
            vec!["plan 3-4.pdf", "plan 3/4.pdf", "1/2/3.txt"],
            vec!["plan 3-4.pdf", "plan 3-4 (2).pdf", "1-2-3.txt"],
        ),
        (
            "a backslash",
            vec!["a.txt", "a\\b.txt"],
            vec!["a.txt", "a-b.txt"],
        ),
        ("two dots", vec!["a.txt", ".."], vec!["a.txt", "--"]),
        ("too long", vec!["a.txt", &long], vec!["a.txt", &short]),
        (
            "a letter that the disk does not know",
            vec!["a.txt", "b\u{378}c.txt"],
            vec!["a.txt", "b-c.txt"],
        ),
    ] {
        let mut run = Run::in_sync();
        // Only APFS refuses a letter that the system does not know.
        let tried = run.device.local(names[1]);
        if reason.starts_with("a letter") && std::fs::write(&tried, "").is_ok() {
            continue;
        }
        let (_, ids) = a_folder_with(&mut run, "Plans", &names);
        run.run_for(60_000);
        run.asks_for_a_scan();
        run.run_for(60_000);

        let mut expected: Vec<(String, String)> = names
            .iter()
            .zip(&new_names)
            .filter(|(name, new_name)| name != new_name)
            .map(|(name, new_name)| (name.to_string(), new_name.to_string()))
            .collect();
        expected.sort();
        let asked = asked_about_names(&run);
        let [(id, folder, listed)] = asked.as_slice() else {
            panic!("{reason}: one question for the folder: {asked:#?}");
        };
        assert_eq!((folder.as_str(), listed), ("Plans", &expected), "{reason}");

        answers(&mut run, *id, "rename");
        run.run_for(60_000);
        assert_eq!(
            names_in_the_cloud(&run, &ids),
            new_names,
            "{reason}: the same objects"
        );
        let (here, there) = run.both_sides();
        assert_eq!(here, there, "{reason}");
        assert_eq!(asked_about_names(&run), vec![], "{reason}");
        assert_eq!(
            run.device
                .runtime()
                .state_db()
                .failed_depth()
                .expect("failed"),
            0,
            "{reason}"
        );
    }
}

/// The answer does the list that the user saw. A file that got another name since keeps it, one that
/// left stays gone, and a new one is a new question.
#[test]
fn an_answer_renames_only_what_its_question_lists() {
    let mut run = Run::in_sync();
    let (folder, ids) = a_folder_with(&mut run, "Plans", &["1/2.txt", "3/4.txt", "5/6.txt"]);
    run.run_for(60_000);
    run.asks_for_a_scan();
    run.run_for(60_000);
    let asked = asked_about_names(&run);
    assert_eq!(asked.len(), 1, "one question for the folder: {asked:#?}");
    let late = {
        let mut book = run.drive.book();
        book.objects.get_mut(&ids[1]).expect("it").name = "mine/too.txt".to_string();
        book.objects.get_mut(&ids[2]).expect("it").trashed = true;
        let late = book.make(
            &folder,
            "7/8.txt",
            false,
            b"own late".to_vec(),
            BTreeMap::new(),
        );
        book.other_makes(&late);
        late
    };
    answers(&mut run, asked[0].0, "rename");
    run.run_for(60_000);
    let left = [ids[1].clone(), late.clone()];
    assert_eq!(names_in_the_cloud(&run, &ids[..1]), ["1-2.txt"]);
    assert_eq!(names_in_the_cloud(&run, &left), ["mine/too.txt", "7/8.txt"]);
    assert!(run.drive.book().objects[&ids[2]].trashed);
    let again = asked_about_names(&run);
    assert_eq!(again.len(), 1, "{again:#?}");
    let names: Vec<&str> = again[0].2.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["7/8.txt", "mine/too.txt"]);
}

/// Another device gives a file the new name right before the request of the rename, or right after
/// it. Both files stay, and the later one gets the next number. The answer of the request can be
/// lost, and the daemon can stop.
#[test]
fn a_rename_replaces_no_file_that_takes_the_name_in_that_moment() {
    for takes_it in ["nobody", "before", "after"] {
        for end in ["an answer", "no answer", "a stop"] {
            let case = format!("{takes_it} takes it, {end}");
            let mut run = Run::in_sync();
            let (folder, ids) = a_folder_with(&mut run, "Plans", &["1/2.txt", "3/4.txt"]);
            let id = the_question(&mut run);
            answers(&mut run, id, "rename");
            let request = format!("PATCH files/{}", ids[0]);
            run.reaches(&request, None, 1_000);
            let mut others = Vec::new();
            let mut another_file = |run: &mut Run| {
                let mut book = run.drive.book();
                let body = b"own other".to_vec();
                let other = book.make(&folder, "1-2.txt", false, body, BTreeMap::new());
                book.other_makes(&other);
                others.push(other);
            };
            if takes_it == "before" {
                another_file(&mut run);
            }
            let ticket = run.waiting(&request);
            let answer = match end {
                "no answer" => Fault::AnswerLost,
                _ => Fault::None,
            };
            run.let_go(ticket, answer);
            if takes_it == "after" {
                another_file(&mut run);
            }
            if end == "a stop" {
                run.restart();
            }
            run.run_out(1_800_000);
            run.asks_for_a_scan();
            run.run_out(300_000);

            let expected = match takes_it {
                "nobody" => "1-2.txt",
                _ => "1-2 (2).txt",
            };
            assert_eq!(
                names_in_the_cloud(&run, &ids),
                [expected, "3-4.txt"],
                "{case}"
            );
            assert_eq!(
                names_in_the_cloud(&run, &others),
                vec!["1-2.txt"; others.len()]
            );
            for id in ids.iter().chain(&others) {
                assert!(!run.drive.book().is_in_the_trash(id), "{case}");
            }
            let (here, there) = run.both_sides();
            assert_eq!(here, there, "{case}");
            assert_eq!(open_questions(&run.device).len(), 0, "{case}");
        }
    }
}

/// A scan asks, and gives the number of the one question.
fn the_question(run: &mut Run) -> i64 {
    run.asks_for_a_scan();
    run.run_for(60_000);
    let asked = asked_about_names(run);
    let [(id, ..)] = asked.as_slice() else {
        panic!("one question: {asked:#?}");
    };
    *id
}

/// `skip` holds for the names that the question listed, also after a restart. A new name of the
/// folder is a new question, and it lists the new name only.
#[test]
fn a_skip_holds_for_the_names_that_the_question_listed() {
    let mut run = Run::in_sync();
    let (folder, ids) = a_folder_with(&mut run, "Plans", &["1/2.txt", "3/4.txt"]);
    let id = the_question(&mut run);
    answers(&mut run, id, "skip");
    run.run_for(10_000);
    run.restart();
    run.asks_for_a_scan();
    run.run_for(60_000);
    assert_eq!(asked_about_names(&run), vec![]);
    assert_eq!(names_in_the_cloud(&run, &ids), ["1/2.txt", "3/4.txt"]);
    {
        let mut book = run.drive.book();
        let late = book.make(
            &folder,
            "5/6.txt",
            false,
            b"own late".to_vec(),
            BTreeMap::new(),
        );
        book.other_makes(&late);
    }
    run.asks_for_a_scan();
    run.run_for(60_000);
    let asked = asked_about_names(&run);
    assert_eq!(asked.len(), 1, "{asked:#?}");
    assert_eq!(asked[0].2, [("5/6.txt".to_string(), "5-6.txt".to_string())]);
}

/// `1.0.0-alpha.2` asked about each file. An open question of it goes away when the one of the
/// folder is there, and a name that the user skipped then is in no question now.
#[test]
fn a_question_of_an_older_version_ends_and_its_skip_counts() {
    use crate::state_db::DecisionScope;
    let mut run = Run::in_sync();
    a_folder_with(&mut run, "Plans", &["1/2.txt", "3/4.txt"]);
    let now = run.now();
    let paths = ["Plans/1\u{2215}2.txt", "Plans/3\u{2215}4.txt"].map(|path| run.device.local(path));
    let state_db = run.device.running().runtime.state_db_mut();
    let old = paths.map(|path| {
        let evidence = json!({ "reason": "its name cannot be a path", "side": "cloud" });
        let options = crate::unsyncable::options();
        let kind = crate::unsyncable::DECISION_KIND;
        let scope = DecisionScope::Path;
        (state_db.create_decision(kind, scope, Some(&path), "?", &options, &evidence, now))
            .expect("an old question")
    });
    state_db
        .resolve_decision(old[1], "skip", now)
        .expect("the old answer");
    run.asks_for_a_scan();
    run.run_for(60_000);
    let open = open_questions(&run.device);
    assert_eq!(open.len(), 1, "{open:#?}");
    let asked = asked_about_names(&run);
    assert_eq!(asked[0].2, [("1/2.txt".to_string(), "1-2.txt".to_string())]);
}

/// The same for a name on this device, with a walk of its folder and no scan of everything.
#[cfg(unix)]
#[test]
fn a_walk_of_the_folder_ends_a_question_of_an_older_version_too() {
    use crate::state_db::DecisionScope;
    let mut run = Run::in_sync();
    let (folder, bad) = (run.device.local("src"), run.device.local("src/a\\b.txt"));
    std::fs::write(&bad, b"own ab").expect("a name that is no path");
    let now = run.now();
    let state_db = run.device.running().runtime.state_db_mut();
    let evidence = json!({ "reason": "it has a backslash in it", "side": "local" });
    let options = crate::unsyncable::options();
    let kind = crate::unsyncable::DECISION_KIND;
    (state_db.create_decision(
        kind,
        DecisionScope::Path,
        Some(&bad),
        "?",
        &options,
        &evidence,
        now,
    ))
    .expect("an old question");
    let walk = [(folder, PendingIntentKind::ReconcileSubtree, now)];
    (state_db.enqueue_intents_coalesced(&walk, crate::safeguards::IntentSource::Fresh))
        .expect("a walk of the folder");
    run.run_for(30_000);
    let open = open_questions(&run.device);
    assert_eq!(open.len(), 1, "{open:#?}");
    assert_eq!(open[0].kind, KIND_FOLDER_NAMES);
}

/// Somebody gives the files good names in the cloud. They come down, and the question ends with no
/// scan of everything.
#[test]
fn a_rename_by_hand_ends_the_question() {
    let mut run = Run::in_sync();
    let (_, ids) = a_folder_with(&mut run, "Plans", &["1/2.txt"]);
    the_question(&mut run);
    somebody_gives_the_path(&mut run, &ids[0], "Plans/mine.txt");
    run.run_for(120_000);
    assert!(run.device.local("Plans/mine.txt").is_file());
    assert_eq!(asked_about_names(&run), vec![]);
}

/// How many listings of a folder other than the top one were asked for.
fn listings_under_the_top(run: &Run) -> usize {
    let told = run.told.lock().expect("lines");
    let lists = |line: &&String| {
        line.contains("in parents and trashed = false") && !line.contains(&format!("'{ROOT}'"))
    };
    told.iter().filter(lists).count()
}

/// The top folder has a question about its names, and somebody saves other files there. That
/// lists no folder under it. A good name that somebody gives the file ends the question the
/// same way.
#[test]
fn a_change_next_to_a_bad_name_walks_nothing_else() {
    let mut run = Run::in_sync();
    let make = |run: &mut Run, name: &str| {
        let text = format!("own {}", name.escape_debug()).into_bytes();
        let mut book = run.drive.book();
        let id = book.make(ROOT, name, false, text, BTreeMap::new());
        book.other_makes(&id);
        id
    };
    let id = make(&mut run, "1/2.txt");
    the_question(&mut run);
    let before = listings_under_the_top(&run);
    for name in ["a.txt", "b.txt", "c.txt"] {
        make(&mut run, name);
        run.run_for(60_000);
        assert!(run.device.local(name).is_file(), "{name}");
    }
    assert_eq!(asked_about_names(&run).len(), 1);
    somebody_gives_the_path(&mut run, &id, "mine.txt");
    run.run_for(120_000);
    assert!(run.device.local("mine.txt").is_file());
    assert_eq!(asked_about_names(&run), vec![]);
    assert_eq!(listings_under_the_top(&run), before);
}

/// A synced file, a synced folder, and a new file get a name with a slash in Google Drive. What
/// is here stays, the question comes with no scan of everything, and its answer brings both
/// sides together.
#[test]
fn a_name_that_somebody_gives_in_the_cloud_is_asked_about_at_once() {
    for (what, new_name) in [
        ("notes.txt", "notes 1-2.txt"),
        ("src", "src-old"),
        ("", "3-4.txt"),
    ] {
        let mut run = Run::in_sync();
        grow_old(&mut run);
        let (id, name) = {
            let mut book = run.drive.book();
            // The path of nothing is the one of the top folder.
            let there = (!what.is_empty()).then(|| book.at(what).expect("it"));
            match there {
                Some(id) => (id, new_name.replace('-', "/")),
                None => {
                    let id = book.make(ROOT, "3/4.txt", false, b"own 34".to_vec(), BTreeMap::new());
                    book.other_makes(&id);
                    (id, "3/4.txt".to_string())
                }
            }
        };
        let (before, _) = run.both_sides();
        somebody_gives_the_path(&mut run, &id, &format!("={name}"));
        run.run_for(60_000);
        let (here, _) = run.both_sides();
        assert_eq!(here, before, "{what}: what is here stays");
        let asked = asked_about_names(&run);
        let [(question, folder, names)] = asked.as_slice() else {
            panic!("{what}: one question with no scan: {asked:#?}");
        };
        assert_eq!(folder, "", "{what}");
        assert_eq!(names, &[(name, new_name.to_string())], "{what}");

        answers(&mut run, *question, "rename");
        run.run_for(180_000);
        let (here, there) = run.both_sides();
        assert_eq!(here, there, "{what}");
        assert!(run.device.local(new_name).exists(), "{what}: {here:?}");
        assert_eq!(asked_about_names(&run), vec![], "{what}");
    }
}

/// Somebody puts the file into the trash in place of an answer: the question ends with no scan.
#[test]
fn a_bad_name_that_goes_to_the_trash_ends_its_question() {
    let mut run = Run::in_sync();
    let (_, ids) = a_folder_with(&mut run, "Plans", &["1/2.txt"]);
    the_question(&mut run);
    somebody_removes(&mut run, &ids[0]);
    run.run_for(120_000);
    assert_eq!(asked_about_names(&run), vec![]);
}

/// A folder whose name no device can hold comes down with all in it.
#[test]
fn a_folder_with_a_bad_name_comes_down_after_the_answer() {
    for name in ["2024/2025", &"d".repeat(300)] {
        let mut run = Run::in_sync();
        let file = {
            let mut book = run.drive.book();
            let folder = book.make(ROOT, name, true, Vec::new(), BTreeMap::new());
            let sub = book.make(&folder, "sub", true, Vec::new(), BTreeMap::new());
            let file = book.make(&sub, "in.txt", false, b"own in".to_vec(), BTreeMap::new());
            book.other_makes(&file);
            file
        };
        let id = the_question(&mut run);
        answers(&mut run, id, "rename");
        run.run_for(120_000);
        let (here, there) = run.both_sides();
        assert_eq!(here, there, "{name}");
        let path = run.drive.book().path_of(&file).expect("its path");
        assert!(run.device.local(&path).is_file(), "{path}");
        assert_eq!(asked_about_names(&run), vec![], "{name}");
    }
}

/// The feed says that a file left a name that no file here can have, alone or in a folder of
/// such a name. There is nothing to remove, no try fails, and no folder is compared for it.
#[test]
fn a_removal_of_a_name_that_the_disk_refuses_ends() {
    for mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
        let mut run = Run::in_sync();
        run.quits();
        run.drive.gate.set_open(true);
        run.device.stop();
        run.device.sync_mode = mode;
        run.start();
        run.run_for(60_000);
        let now = run.now();
        let long = "y".repeat(300);
        let gone = ["nul\0here.txt", "nul\0folder/inside.txt", &long].map(|name| {
            let kind = PendingIntentKind::ApplyRemoteDelete;
            (run.device.watch_root.join(name), kind, now)
        });
        let told_before = run.told.lock().expect("lines").len();
        let database = run.device.running().runtime.state_db_mut();
        database
            .enqueue_intents_coalesced(&gone, crate::safeguards::IntentSource::Fresh)
            .expect("the removals");
        run.run_for(10_000);
        let told = run.told.lock().expect("lines")[told_before..].to_vec();
        for (path, ..) in &gone {
            let queued = run.device.runtime().state_db().queued_kinds_at(path);
            let case = format!("{mode:?}, {path:?}: {told:#?}");
            assert_eq!(queued.expect("the queue"), [], "{case}");
        }
        let failed = run.device.runtime().state_db().failed_depth();
        assert_eq!(failed.expect("the failures"), 0, "{mode:?}");
        let lists = |line: &&String| line.contains("in parents and trashed");
        assert_eq!(told.iter().find(lists), None, "{mode:?}: {told:#?}");
        assert_eq!(open_questions(&run.device), [], "{mode:?}");
    }
}
