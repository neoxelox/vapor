//! Names that one side cannot hold, against a Google Drive in memory: one
//! question for a folder, and one answer that gives each of them a name
//! that works.

use super::*;
use vapor_shared::constants::decision::KIND_FOLDER_NAMES;

/// A question about names: its number, its folder, and its list of old and new names.
pub(super) type Asked = (i64, String, Vec<(String, String)>);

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

pub(super) fn asked_about_names(run: &Run) -> Vec<Asked> {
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

pub(super) fn answers(run: &mut Run, id: i64, choice: &str) {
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

/// A folder that this disk cannot hold comes to the cloud while Vapor runs. The feed tells of it,
/// and the question comes with no scan of everything. Nothing tries to read the folder here again
/// and again.
#[test]
fn a_folder_with_a_name_that_the_disk_refuses_is_asked_about_at_once() {
    // A folder that moves in from another place can come with no entry for what it holds.
    for the_feed_has_the_file in [true, false] {
        let mut run = Run::in_sync();
        let name = "d".repeat(300);
        {
            let mut book = run.drive.book();
            let folder = book.make(ROOT, &name, true, Vec::new(), BTreeMap::new());
            let sub = book.make(&folder, "sub", true, Vec::new(), BTreeMap::new());
            let file = book.make(&sub, "in.txt", false, b"own in".to_vec(), BTreeMap::new());
            match the_feed_has_the_file {
                true => {
                    book.other_makes(&file);
                    book.note_tree(&folder);
                }
                false => book.note(&folder),
            }
        }
        run.run_for(60_000);
        let asked = asked_about_names(&run);
        let [(id, folder, names)] = asked.as_slice() else {
            panic!("one question: {asked:#?} {:#?}", run.told);
        };
        assert_eq!((folder.as_str(), names[0].0.as_str()), ("", name.as_str()));
        let waits = run.device.runtime().state_db().list_queue_intents(8);
        assert_eq!(waits.expect("the queue"), []);
        answers(&mut run, *id, "rename");
        run.run_for(120_000);
        let (here, there) = run.both_sides();
        assert_eq!(here, there);
    }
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

// Two names that differ only in capitals, or in the form of an accent.

/// Long steps of the clock, for a time in which the test only waits.
fn waits(run: &mut Run, seconds: u64) {
    run.run_out_by(seconds * 1_000, 30_000);
}

/// `Code/start.S`, which this device has, and files of `names` next to it in the cloud. Gives
/// the ids of all, the one of `start.S` first. `None` on a disk that holds each of the names.
fn with_second_spellings(names: &[&str]) -> Option<(Run, Vec<String>)> {
    let mut run = Run::in_sync();
    if !crate::name_collision::folds_case_at(&run.device.watch_root) {
        return None;
    }
    run.step(Who::Here, &write("Code/start.S", "own source"));
    run.run_for(60_000);
    run.rest("the source");
    grow_old(&mut run);
    let ids = {
        let mut book = run.drive.book();
        let first = book.at("Code/start.S").expect("the source");
        let folder = book.objects[&first].parent.clone();
        let mut ids = vec![first];
        for name in names {
            let text = format!("own {}", name.escape_debug()).into_bytes();
            let id = book.make(&folder, name, false, text, BTreeMap::new());
            book.other_makes(&id);
            ids.push(id);
        }
        ids
    };
    waits(&mut run, 180);
    Some((run, ids))
}

/// The labels of the answers to the one open question, and the kinds of all of them.
fn labels(run: &Run) -> (Vec<String>, Vec<String>) {
    let open = open_questions(&run.device);
    let kinds = open.iter().map(|one| one.kind.clone()).collect();
    let options = open.into_iter().flat_map(|one| one.options);
    (options.map(|option| option.label).collect(), kinds)
}

fn files_here(run: &Run, folder: &str) -> Vec<String> {
    let entries = std::fs::read_dir(run.device.local(folder)).expect("the folder");
    let mut names: Vec<String> = entries
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| !name.starts_with('.'))
        // Where a volume keeps no note of a file with it, the note is a file next to it.
        .filter(|name| !name.ends_with(vapor_shared::constants::provider::OP_ID_SIDE_FILE_SUFFIX))
        .collect();
    names.sort();
    names
}

/// A source and what a compiler made of it, `start.S` and `start.s`. The second one comes down
/// as a copy. "Rename" gives it a number on both sides, and it stays the same object.
#[test]
fn both_files_stay_when_their_names_differ_in_capitals() {
    let Some((mut run, ids)) = with_second_spellings(&["start.s"]) else {
        return;
    };
    let copy = files_here(&run, "Code");
    assert_eq!(copy.len(), 2, "{copy:?}");
    assert!(
        copy.iter().any(|name| name.starts_with("start~conflict-")),
        "{copy:?}"
    );
    let asked = asked_about_names(&run);
    let [(id, folder, names)] = asked.as_slice() else {
        panic!(
            "one question: {asked:#?} {:#?}",
            open_questions(&run.device)
        );
    };
    assert_eq!(folder, "Code");
    assert_eq!(*names, [("start.s".to_string(), "start (2).s".to_string())]);
    let kinds = vec![KIND_FOLDER_NAMES.to_string()];
    let labeled = ["Rename", "Skip"].map(str::to_string).to_vec();
    assert_eq!(labels(&run), (labeled, kinds), "and none about versions");

    let made = run.drive.book().objects.len();
    answers(&mut run, *id, "rename");
    run.run_for(120_000);
    assert_eq!(files_here(&run, "Code"), ["start (2).s", "start.S"]);
    assert_eq!(names_in_the_cloud(&run, &ids), ["start.S", "start (2).s"]);
    assert_eq!(run.drive.book().objects.len(), made, "no new object");
    run.rest("both names");
    let (here, there) = run.both_sides();
    assert_eq!(here, there);
    let aliases = run.device.runtime().state_db().aliased_local_paths();
    assert!(aliases.expect("aliases").is_empty());
    run.asks_for_a_scan();
    run.run_for(60_000);
    assert_eq!(open_questions(&run.device), []);
}

/// `Code/start.s` is here as a copy, another device writes into it, and the user says "Rename"
/// while the new text comes down. Gives the ids of `start.S` and `start.s`, the path of the copy,
/// and the request of the download, which waits. The answer waits for it.
fn with_an_answer_that_waits_for_a_text() -> Option<(Run, Vec<String>, String, u64)> {
    let (mut run, ids) = with_second_spellings(&["start.s"])?;
    let asked = asked_about_names(&run);
    let copy = files_here(&run, "Code");
    let copy = copy.iter().find(|name| name.contains('~'));
    let copy = format!("Code/{}", copy.expect("the copy"));
    {
        let mut book = run.drive.book();
        book.write(&ids[1], b"own newer".to_vec());
        book.other_makes(&ids[1]);
    }
    let look = format!("GET files/{}", ids[1]);
    let request = loop {
        run.reaches(&look, None, 250);
        let ticket = run.waiting(&look);
        if run.stage_of_the_download(&copy).is_some() {
            break ticket;
        }
        run.let_go(ticket, Fault::None);
        run.tick(250);
    };
    answers(&mut run, asked[0].0, "rename");
    for _ in 0..20 {
        run.let_others_go(Some(request), None);
        run.tick(1_000);
    }
    assert!(run.device.local(&copy).is_file(), "the answer waits");
    Some((run, ids, copy, request))
}

/// One click is enough, and the file keeps its object.
#[test]
fn a_rename_waits_for_the_newer_text_of_the_copy() {
    let Some((mut run, ids, _, request)) = with_an_answer_that_waits_for_a_text() else {
        return;
    };
    let made = run.drive.book().objects.len();
    run.let_go(request, Fault::None);
    run.run_for(180_000);
    run.rest("both names");
    assert_eq!(files_here(&run, "Code"), ["start (2).s", "start.S"]);
    assert_eq!(names_in_the_cloud(&run, &ids), ["start.S", "start (2).s"]);
    assert_eq!(run.drive.book().objects.len(), made, "no new object");
    let text = std::fs::read_to_string(run.device.local("Code/start (2).s"));
    assert_eq!(text.expect("the copy"), "own newer");
    assert_eq!(open_questions(&run.device), []);
}

/// The download goes on for longer than the answer waits. The file here gets its number, and
/// the newer text is one more copy when it is here.
#[test]
fn a_rename_waits_ten_minutes_at_most() {
    let Some((mut run, _, copy, request)) = with_an_answer_that_waits_for_a_text() else {
        return;
    };
    let numbered = run.device.local("Code/start (2).s");
    let answered = run.device.now_ms;
    while !numbered.is_file() {
        let waited = run.device.now_ms - answered;
        assert!(waited < 620_000, "no end: {:#?}", run.told);
        run.let_others_go(Some(request), None);
        run.tick(5_000);
    }
    assert!(run.device.now_ms - answered > 540_000, "it waits");
    run.let_go(request, Fault::None);
    run.run_for(120_000);
    run.rest("the slow download");
    let text = |path: &Path| std::fs::read_to_string(path).expect("a file");
    assert_eq!(text(&numbered), "own start.s");
    assert_eq!(text(&run.device.local(&copy)), "own newer");
}

/// The user hides all conflict copies while the question is open. It goes, because its answer
/// would give the copy a name that no rule hides.
#[test]
fn the_question_about_two_spellings_ends_when_a_rule_hides_the_copy() {
    let Some((mut run, ids)) = with_second_spellings(&["start.s"]) else {
        return;
    };
    assert_eq!(asked_about_names(&run).len(), 1);
    let before = files_here(&run, "Code");
    run.step(Who::Here, &write(".vaporignore", "*~conflict-*\n"));
    run.run_for(60_000);
    run.asks_for_a_scan();
    waits(&mut run, 120);
    assert_eq!(open_questions(&run.device), []);
    assert_eq!(files_here(&run, "Code"), before);
    assert_eq!(names_in_the_cloud(&run, &ids), ["start.S", "start.s"]);
}

/// Google Drive refuses the download for good. The wait ends with it: the file here gets its
/// number with the text that it has. The newer text stays in the cloud, and it comes down as a
/// copy once Google Drive gives it.
#[test]
fn a_rename_goes_on_when_the_newer_text_cannot_come() {
    let Some((mut run, ids, copy, mut request)) = with_an_answer_that_waits_for_a_text() else {
        return;
    };
    let look = format!("GET files/{}", ids[1]);
    let numbered = run.device.local("Code/start (2).s");
    for _ in 0..40 {
        run.let_go(request, Fault::Refused);
        run.tick(1_000);
        if numbered.is_file() || !run.run_up_to(&look, None, 1_000) {
            break;
        }
        request = run.waiting(&look);
    }
    assert!(numbered.is_file(), "the wait ends: {:#?}", run.told);
    run.run_for(60_000);
    run.rest("the refusal is over");
    let text = |path: &Path| std::fs::read_to_string(path).expect("a file");
    assert_eq!(text(&numbered), "own start.s");
    assert_eq!(text(&run.device.local(&copy)), "own newer");
    let book = run.drive.book();
    assert!(!book.is_in_the_trash(&ids[1]));
    assert_eq!(book.objects[&ids[1]].body, b"own newer");
}

/// All of a folder are one question, with those that cannot sync for another reason.
#[test]
fn all_second_spellings_of_a_folder_are_one_question() {
    let names = [
        "start.s",
        "START.S",
        "cafe\u{301}.txt",
        "caf\u{e9}.txt",
        "1/2.txt",
    ];
    let Some((mut run, ids)) = with_second_spellings(&names) else {
        return;
    };
    let asked = asked_about_names(&run);
    let [(id, _, listed)] = asked.as_slice() else {
        panic!(
            "one question: {asked:#?} {:#?}",
            open_questions(&run.device)
        );
    };
    // Some volumes fold capitals and keep the two forms of an accent apart.
    let accents = run.device.local("Code/caf\u{e9}.txt").is_file()
        && files_here(&run, "Code")
            .iter()
            .any(|name| name.starts_with("caf") && name.contains('~'));
    assert_eq!(listed.len(), 3 + usize::from(accents), "{listed:?}");
    assert_eq!(labels(&run).0, ["Rename", "Skip"]);
    answers(&mut run, *id, "rename");
    run.run_for(180_000);
    run.rest("all names");
    let (here, there) = run.both_sides();
    assert_eq!(here, there);
    let texts = here.iter().filter(|(path, _)| path.starts_with("Code/"));
    assert_eq!(texts.count(), 6, "{here:?}");
    assert!(ids.iter().all(|id| !run.drive.book().is_in_the_trash(id)));
    assert_eq!(open_questions(&run.device), []);
}

/// A skip leaves the copy as it is, and nobody is asked again, also after a start.
#[test]
fn a_skip_leaves_the_copy_of_a_second_spelling() {
    let Some((mut run, ids)) = with_second_spellings(&["start.s"]) else {
        return;
    };
    let before = files_here(&run, "Code");
    let id = asked_about_names(&run)[0].0;
    answers(&mut run, id, "skip");
    waits(&mut run, 60);
    run.quits();
    run.restart();
    waits(&mut run, 60);
    run.asks_for_a_scan();
    waits(&mut run, 60);
    assert_eq!(open_questions(&run.device), []);
    assert_eq!(files_here(&run, "Code"), before);
    assert_eq!(names_in_the_cloud(&run, &ids), ["start.S", "start.s"]);
}

/// Who wants only one of the two removes the other, and the question about the two goes. When the
/// copy is left, its real name is free, and the question asks about that.
#[test]
fn the_question_about_two_spellings_ends_when_one_of_the_files_goes() {
    for the_copy_goes in [true, false] {
        let Some((mut run, ids)) = with_second_spellings(&["start.s"]) else {
            return;
        };
        let copy = (files_here(&run, "Code").into_iter()).find(|name| name.contains('~'));
        let (gone, left) = match the_copy_goes {
            true => (copy.expect("the copy"), "start.S"),
            false => ("start.S".to_string(), "start.s"),
        };
        run.step(Who::Here, &Step::Remove(format!("Code/{gone}")));
        waits(&mut run, 900);
        let case = format!("the copy goes: {the_copy_goes}");
        if !the_copy_goes {
            let copy = files_here(&run, "Code").remove(0);
            let asked = asked_about_names(&run);
            let [(id, _, names)] = asked.as_slice() else {
                panic!("one question: {asked:#?} {:#?}", run.told);
            };
            assert_eq!(*names, [(copy, left.to_string())]);
            assert_eq!(labels(&run).0, ["Rename", "Skip"]);
            answers(&mut run, *id, "rename");
            waits(&mut run, 120);
        }
        run.rest("one of the two");
        assert_eq!(open_questions(&run.device), [], "{case}");
        assert_eq!(files_here(&run, "Code"), [left], "{case}: {:#?}", run.told);
        let trashed = |id: &&String| run.drive.book().is_in_the_trash(id);
        let alive: Vec<String> = ids.iter().filter(|id| !trashed(id)).cloned().collect();
        assert_eq!(names_in_the_cloud(&run, &alive), [left], "{case}");
    }
}

/// The rules of the user hide the names that a browser gives to a second download. The number
/// of "Rename" is one of these, and a file with it would leave the cloud.
#[test]
fn a_rename_gives_no_name_that_a_rule_hides() {
    let Some((mut run, ids)) = with_second_spellings(&["start.s"]) else {
        return;
    };
    run.step(Who::Here, &write(".vaporignore", "* (2).*\n"));
    run.run_for(60_000);
    run.asks_for_a_scan();
    waits(&mut run, 60);
    let id = asked_about_names(&run)[0].0;
    answers(&mut run, id, "rename");
    waits(&mut run, 180);
    run.rest("the number");
    assert_eq!(files_here(&run, "Code"), ["start (3).s", "start.S"]);
    assert_eq!(names_in_the_cloud(&run, &ids), ["start.S", "start (3).s"]);
}

/// A mirror that only pulls has no rights over a name, so its question has no answer but to
/// leave the two as they are. One that only pushes gives the number.
#[test]
fn a_mirror_with_two_spellings_offers_what_its_mode_allows() {
    for mode in [SyncMode::PullOnly, SyncMode::PushOnly] {
        let Some((mut run, _)) = with_second_spellings(&["start.s"]) else {
            return;
        };
        let before = files_here(&run, "Code");
        run.quits();
        run.drive.gate.set_open(true);
        run.device.stop();
        run.device.sync_mode = mode;
        run.start();
        waits(&mut run, 120);
        let pulls = mode == SyncMode::PullOnly;
        let answers_now = match pulls {
            true => vec!["Skip"],
            false => vec!["Rename", "Skip"],
        };
        assert_eq!(labels(&run).0, answers_now, "{mode:?}");
        let asked = open_questions(&run.device).remove(0);
        assert!(asked.question.contains("\"start.S\""), "{}", asked.question);
        if pulls {
            assert_eq!(files_here(&run, "Code"), before);
            continue;
        }
        answers(&mut run, asked.id, "rename");
        waits(&mut run, 180);
        run.rest("the number");
        assert_eq!(files_here(&run, "Code"), ["start (2).s", "start.S"]);
        let (here, there) = run.both_sides();
        assert_eq!(here, there);
    }
}

/// `1.0.0-alpha.2` asked about the copy as about a version, and its one answer removed it. That
/// question goes, also with the answer given and not carried out. No file does.
#[test]
fn a_question_of_an_older_version_that_would_remove_the_second_file_goes() {
    use crate::state_db::{DecisionOption, DecisionScope};
    use vapor_shared::constants::decision::KIND_CONFLICT;
    for answered in [false, true] {
        let Some((mut run, ids)) = with_second_spellings(&["start.s"]) else {
            return;
        };
        let (now, original) = (run.now(), run.device.local("Code/start.s"));
        let run_root = run.device.watch_root.clone();
        let copy = files_here(&run, "Code");
        let database = run.device.running().runtime.state_db_mut();
        let open = database.decisions(false).expect("the questions");
        database
            .withdraw_decision(open[0].id, now)
            .expect("the state of before");
        let versions: Vec<Value> = ["start.S", copy[1].as_str()]
            .iter()
            .map(|file| {
                let path = run_root.join("Code").join(file);
                let size = std::fs::metadata(path).expect("the file").len();
                let device =
                    crate::conflict::parse_conflict_copy_name(file).map(|copy| copy.device_id);
                json!({"file": file, "device": device, "sizeBytes": size, "modifiedAtMs": 1})
            })
            .collect();
        let old = database
            .create_decision(
                KIND_CONFLICT,
                DecisionScope::Path,
                Some(&original),
                &format!(
                    "The cloud has 2 files named like {} that differ only in case or accents. \
                     This device can hold one of them, {}, so the others are here as conflict \
                     copies. Keep only start.S? The copies go to the trash and their cloud files \
                     are deleted.",
                    original.display(),
                    run_root.join("Code/start.S").display(),
                ),
                &[DecisionOption {
                    key: "start.S".to_string(),
                    label: "Keep Only start.S".to_string(),
                }],
                &json!({ "versions": versions }),
                now,
            )
            .expect("the old question");
        if answered {
            database
                .resolve_decision(old, "start.S", now)
                .expect("the answer");
        }
        run.quits();
        run.restart();
        waits(&mut run, 180);
        let kinds: Vec<String> = open_questions(&run.device)
            .into_iter()
            .map(|one| one.kind)
            .collect();
        assert_eq!(kinds, [KIND_FOLDER_NAMES], "answered {answered}");
        assert_eq!(files_here(&run, "Code"), copy, "answered {answered}");
        assert!(ids.iter().all(|id| !run.drive.book().is_in_the_trash(id)));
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
