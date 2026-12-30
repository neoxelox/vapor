//! Two files whose names differ only in capitals, against a Google Drive in memory. A disk that
//! folds capitals holds the second one as a conflict copy. Each is a file of its own.

use super::names::{answers, asked_about_names};
use super::*;
use vapor_shared::constants::decision::KIND_CONFLICT;

/// `Code/start.S`, which this device has, and `Code/start.s` next to it in the cloud, which is
/// here as a copy. Gives the ids of both and the path of the copy. `None` on a disk that holds
/// each of the names.
fn with_a_second_spelling() -> Option<(Run, [String; 2], String)> {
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
        let text = b"own object code".to_vec();
        let second = book.make(&folder, "start.s", false, text, BTreeMap::new());
        book.other_makes(&second);
        [first, second]
    };
    run.run_out(180_000);
    let copy = files_here(&run).into_iter().find(|name| name.contains('~'));
    let copy = format!("Code/{}", copy.expect("the copy"));
    Some((run, ids, copy))
}

fn files_here(run: &Run) -> Vec<String> {
    let entries = std::fs::read_dir(run.device.local("Code")).expect("the folder");
    let names = entries.map(|entry| entry.expect("an entry").file_name());
    let mut names: Vec<String> = names
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        // Where a volume keeps no note of a file with it, the note is a file next to it.
        .filter(|name| !name.ends_with(vapor_shared::constants::provider::OP_ID_SIDE_FILE_SUFFIX))
        .collect();
    names.sort();
    names
}

/// The one question that is open: about the names in `Code`, with these old and new names. Gives
/// its number.
fn the_question(run: &Run, names: &[(&str, &str)]) -> i64 {
    assert_eq!(open_questions(&run.device).len(), 1, "{:#?}", run.told);
    let (id, folder, listed) = asked_about_names(run).remove(0);
    let listed: Vec<_> = (listed.iter())
        .map(|(old, new)| (old.as_str(), new.as_str()))
        .collect();
    assert_eq!((folder.as_str(), listed.as_slice()), ("Code", names));
    id
}

/// The name of the file at `path`, a file in `Code`.
fn name_of(path: &str) -> &str {
    path.strip_prefix("Code/").expect("a file in the folder")
}

/// Gives each question about versions its first or its last answer, as `vapor decisions resolve`
/// does, until none comes any more.
fn answers_what_comes(run: &mut Run, picks_the_last: bool) {
    for _ in 0..6 {
        run.run_out(120_000);
        let root = run.device.watch_root.clone();
        let mut open = open_questions(&run.device).into_iter();
        let Some(asked) = open.find(|one| one.kind == KIND_CONFLICT) else {
            continue;
        };
        let answer = if picks_the_last {
            asked.options.last()
        } else {
            asked.options.first()
        };
        let choice = &answer.expect("an answer").key;
        let original = asked.path.expect("a file");
        let versions = crate::conflict::Conflict::find_in(Some(&root), &original);
        if let Some(versions) = versions.expect("the folder") {
            crate::conflict::keep(&versions, choice, |version, _| {
                std::fs::remove_file(version)
            })
            .expect("the answer");
        }
        let now = run.now();
        let database = run.device.running().runtime.state_db_mut();
        database
            .resolve_decision(asked.id, choice, now)
            .expect("the answer");
        database
            .mark_decision_applied(asked.id, now)
            .expect("its end");
    }
    run.asks_for_a_scan();
    run.run_out(120_000);
    run.rest("the answers");
}

/// The user removes the first of the two, and answers every question that comes. The second one
/// is another file: it is here and in the cloud at the end, under its own name. So it is when the
/// user gives the copy that name with no question.
#[test]
fn the_second_of_two_files_stays_when_the_user_removes_the_first_one() {
    let cases = [
        (None, false),
        (None, true),
        (Some(15_000), false),
        (Some(0), false),
    ];
    for (renames_after_ms, picks_the_last) in cases {
        let Some((mut run, [first, second], copy)) = with_a_second_spelling() else {
            return;
        };
        run.step(Who::Here, &Step::Remove("Code/start.S".to_string()));
        if let Some(after_ms) = renames_after_ms {
            run.run_for(after_ms);
            let own = "Code/start.s".to_string();
            run.step(Who::Here, &Step::Rename(copy.clone(), own));
        }
        answers_what_comes(&mut run, picks_the_last);
        if renames_after_ms.is_none() {
            assert_eq!(files_here(&run), [name_of(&copy)], "nothing by itself");
            let id = the_question(&run, &[(name_of(&copy), "start.s")]);
            answers(&mut run, id, "rename");
            run.run_out(120_000);
            run.rest("the real name");
        }
        let case = format!("the last answer: {picks_the_last}, renames: {renames_after_ms:?} ms");
        let is_there = !run.drive.book().is_in_the_trash(&second);
        // With both in one moment a disk that folds capitals shows one file with another
        // spelling. The text stays, and the name can have the capitals of the first file.
        let names = match renames_after_ms {
            Some(0) => files_here(&run)
                .iter()
                .map(|name| name.to_lowercase())
                .collect(),
            _ => files_here(&run),
        };
        assert_eq!(
            (names, is_there),
            (vec!["start.s".to_string()], true),
            "{case}: {:#?}",
            run.told
        );
        assert!(run.drive.book().is_in_the_trash(&first), "{case}");
        assert_eq!(open_questions(&run.device), [], "{case}");
        let (here, there) = run.both_sides();
        assert_eq!(here, there, "{case}");
        let texts = here.iter().filter(|(path, _)| path.starts_with("Code/"));
        let texts: Vec<&str> = texts.map(|(_, text)| text.as_str()).collect();
        assert_eq!(texts, ["own object code"], "{case}");
    }
}

/// Another device gives the first file another name. The real name of the second one is free here
/// then, and one question offers it. A skip leaves the name, also after a start.
#[test]
fn the_second_of_two_files_can_have_its_name_when_another_device_renames_the_first_one() {
    for choice in ["rename", "skip"] {
        let Some((mut run, ids, copy)) = with_a_second_spelling() else {
            return;
        };
        somebody_gives_the_path(&mut run, &ids[0], "Code/begin.S");
        run.run_out_by(900_000, 30_000);
        let copy = name_of(&copy);
        assert_eq!(files_here(&run), ["begin.S", copy]);
        let id = the_question(&run, &[(copy, "start.s")]);
        run.asks_for_a_scan();
        run.run_out(120_000);
        assert_eq!(the_question(&run, &[(copy, "start.s")]), id, "one question");
        answers(&mut run, id, choice);
        run.run_out(120_000);
        if choice == "skip" {
            run.quits();
            run.restart();
            run.run_out(120_000);
        }
        let name = if choice == "rename" { "start.s" } else { copy };
        assert_eq!(files_here(&run), ["begin.S", name], "{:#?}", run.told);
        assert_eq!(open_questions(&run.device), [], "{choice}");
        let book = run.drive.book();
        assert!(ids.iter().all(|id| !book.is_in_the_trash(id)), "{choice}");
        let there = [&ids[0], &ids[1]].map(|id| book.objects[id].name.clone());
        assert_eq!(there, ["begin.S", "start.s"], "{choice}");
    }
}

/// A program that saves takes the first file away and puts it back. The question about the real
/// name ends then, and it asks about the two again.
#[test]
fn the_question_about_a_real_name_ends_when_the_first_file_is_back() {
    let Some((mut run, [_, second], copy)) = with_a_second_spelling() else {
        return;
    };
    run.step(Who::Here, &Step::Remove("Code/start.S".to_string()));
    run.run_out_by(300_000, 30_000);
    let copy = name_of(&copy);
    the_question(&run, &[(copy, "start.s")]);
    run.step(Who::Here, &write("Code/start.S", "own edited"));
    run.run_out_by(900_000, 30_000);
    run.rest("the save");
    assert_eq!(files_here(&run), ["start.S", copy], "{:#?}", run.told);
    the_question(&run, &[("start.s", "start (2).s")]);
    assert!(!run.drive.book().is_in_the_trash(&second));
}

/// The user hides all conflict copies and writes into this one, so the text is for this device
/// only. Nobody offers the copy its real name when the first file goes: no rule hides that name,
/// and the text would go to the cloud. The question comes when the rule goes.
#[test]
fn a_copy_that_a_rule_hides_is_not_offered_its_name() {
    let Some((mut run, [_, second], copy)) = with_a_second_spelling() else {
        return;
    };
    run.step(Who::Here, &write(".vaporignore", "*~conflict-*\n"));
    run.run_out(60_000);
    run.step(Who::Here, &write(&copy, "own hidden"));
    run.step(Who::Here, &Step::Remove("Code/start.S".to_string()));
    run.run_out_by(1_200_000, 30_000);
    let name = name_of(&copy);
    assert_eq!(files_here(&run), [name], "{:#?}", run.told);
    let there = run.drive.book().objects[&second].body.clone();
    assert_eq!(there, b"own object code");
    assert_eq!(open_questions(&run.device), []);

    run.step(Who::Here, &Step::Remove(".vaporignore".to_string()));
    let filter = run.device.runtime().path_filter.clone();
    filter.expect("a filter").request_reload();
    run.run_out_by(1_200_000, 30_000);
    let id = the_question(&run, &[(name, "start.s")]);
    answers(&mut run, id, "rename");
    run.run_out(120_000);
    run.rest("no rule");
    assert_eq!(files_here(&run), ["start.s"], "{:#?}", run.told);
    let (here, there) = run.both_sides();
    assert_eq!(here, there);
}

/// The ignore files changed, and nobody read them yet. The open question stays as it is, and no
/// new one comes: a new rule can hide the copy.
#[test]
fn the_question_about_a_real_name_stays_while_the_rules_are_read_again() {
    let Some((mut run, _, copy)) = with_a_second_spelling() else {
        return;
    };
    run.step(Who::Here, &Step::Remove("Code/start.S".to_string()));
    run.run_out(60_000);
    let id = the_question(&run, &[(name_of(&copy), "start.s")]);
    let filter = run.device.runtime().path_filter.clone();
    filter.expect("a filter").request_reload();
    let now = run.now();
    let runtime = &mut run.device.running().runtime;
    let look = |runtime: &mut DaemonRuntime| {
        let looked = runtime.ask_about_real_names(now);
        looked.expect("a look");
    };
    look(runtime);
    let is_open = |runtime: &DaemonRuntime| {
        let decisions = runtime.state_db().decisions(false).expect("the questions");
        decisions.iter().any(|decision| decision.id == id)
    };
    assert!(is_open(runtime));
    (runtime.withdraw_decision(id, now)).expect("no question");
    look(runtime);
    assert_eq!(runtime.state_db().decisions(false).expect("none"), []);
}

/// The first file leaves the cloud, and a pause begins in the same moment. Nothing is asked in the
/// pause, although the name is free, and an open question stays in one.
#[test]
fn a_pause_brings_no_question_about_a_real_name() {
    let Some((mut run, [first, _], copy)) = with_a_second_spelling() else {
        return;
    };
    let pauses = |run: &mut Run, is_paused: bool| {
        let app = &mut run.device.running().runtime.app;
        match is_paused {
            true => app.set_run_state(RunState::Paused, "a pause"),
            false => app.set_run_state(RunState::Running, "the end of the pause"),
        }
    };
    let alone = [(name_of(&copy), "start.s")];
    let is_asked = |run: &Run| {
        let mut asked = asked_about_names(run).into_iter();
        asked.any(|(_, _, names)| names.iter().any(|(old, _)| old == alone[0].0))
    };
    run.step(Who::Here, &Step::Remove("Code/start.S".to_string()));
    let own = run.device.local("Code/start.s");
    let has_no_row = |run: &Run| {
        let state_db = run.device.runtime().state_db();
        let row = state_db.sync_index_row_spelled_otherwise(&own);
        row.expect("the index").is_none()
    };
    while !run.drive.book().is_in_the_trash(&first) || !has_no_row(&run) {
        // The next look at the copies comes in the pause.
        let runtime = &mut run.device.running().runtime;
        runtime.last_conflict_sync_inst = Some(runtime.clock.now());
        run.run_for(250);
    }
    assert!(!is_asked(&run), "the pause comes too late: {:#?}", run.told);
    pauses(&mut run, true);
    run.run_out_by(1_200_000, 30_000);
    assert!(!is_asked(&run), "in the pause: {:#?}", run.told);
    pauses(&mut run, false);
    run.run_out_by(300_000, 30_000);
    let id = the_question(&run, &alone);
    pauses(&mut run, true);
    run.run_out_by(1_200_000, 30_000);
    assert_eq!(the_question(&run, &alone), id);
    assert_eq!(files_here(&run), [name_of(&copy)]);
}

/// Three names that this device takes for one, and the first file went. Gives the ids of the two
/// that are here as copies.
fn with_two_copies_alone() -> Option<(Run, [String; 2])> {
    let (mut run, [first, second], _) = with_a_second_spelling()?;
    let third = {
        let mut book = run.drive.book();
        let folder = book.objects[&first].parent.clone();
        let third = book.make(
            &folder,
            "START.S",
            false,
            b"own third".to_vec(),
            BTreeMap::new(),
        );
        book.other_makes(&third);
        third
    };
    run.run_out(180_000);
    run.step(Who::Here, &Step::Remove("Code/start.S".to_string()));
    run.run_out_by(300_000, 30_000);
    Some((run, [second, third]))
}

/// The user wants no other name for one of two copies. The other one is offered its name then.
#[test]
fn a_skip_of_one_copy_is_no_skip_of_the_other_one() {
    let Some((mut run, _)) = with_two_copies_alone() else {
        return;
    };
    let mut skipped = Vec::new();
    for _ in 0..2 {
        let (id, _, names) = asked_about_names(&run).remove(0);
        let [(copy, real_name)] = names.as_slice() else {
            panic!("one name: {names:?}");
        };
        assert_eq!(real_name.to_lowercase(), "start.s");
        assert!(!skipped.contains(copy), "{copy} again");
        skipped.push(copy.clone());
        answers(&mut run, id, "skip");
        run.run_out_by(120_000, 30_000);
    }
    assert_eq!(open_questions(&run.device), [], "{:#?}", run.told);
    let copies = files_here(&run)
        .into_iter()
        .filter(|name| name.contains('~'));
    assert_eq!(copies.count(), 2, "nothing is renamed");
}

/// Three names that this device takes for one, and the first file goes. One of the other two can
/// have its real name, and then the last one is next to it and gets a number. No card says one
/// name and gives another one.
#[test]
fn one_of_two_copies_gets_its_real_name() {
    let Some((mut run, [second, third])) = with_two_copies_alone() else {
        return;
    };
    let (id, _, names) = asked_about_names(&run).remove(0);
    assert_eq!(names.len(), 1, "{names:?}");
    let given = names[0].1.clone();
    answers(&mut run, id, "rename");
    run.run_out_by(300_000, 30_000);
    assert!(files_here(&run).contains(&given), "{:#?}", run.told);
    let (id, _, names) = asked_about_names(&run).remove(0);
    let [(old, new)] = names.as_slice() else {
        panic!("one name: {names:?}");
    };
    assert!(new.contains("(2)"), "{old} to {new}");
    let mut expected = [given, new.clone()];
    expected.sort();
    answers(&mut run, id, "rename");
    run.run_out_by(300_000, 30_000);
    run.rest("both names");
    assert_eq!(files_here(&run), expected, "{:#?}", run.told);
    assert_eq!(open_questions(&run.device), []);
    let book = run.drive.book();
    assert!(![&second, &third].iter().any(|id| book.is_in_the_trash(id)));
    let mut there = [&second, &third].map(|id| book.objects[id].name.clone());
    there.sort();
    assert_eq!(there, expected);
}

/// The first file went, and the question still has the row that gives the copy a number. The copy
/// has one row then: an answer to both would do the first one.
#[test]
fn a_copy_that_can_have_its_real_name_has_no_other_row() {
    use crate::folder_names::{BadName, NamesOfAFolder, Side, Why, key_of};
    let Some((mut run, _, copy)) = with_a_second_spelling() else {
        return;
    };
    let folder = run.device.local("Code");
    let id = key_of(name_of(&copy).as_ref());
    let pair = BadName::new("start.s".into(), Side::Local, false, Why::Spelling, id);
    let another = BadName::new("a/b".into(), Side::Cloud, false, Why::Sign, "an id".into());
    run.step(Who::Here, &Step::Remove("Code/start.S".to_string()));
    run.run_out_by(300_000, 30_000);
    let now = run.now();
    let names = vec![pair, another];
    let found = vec![NamesOfAFolder { folder, names }];
    let runtime = &mut run.device.running().runtime;
    (runtime.ask_about_folder_names(found, false, now)).expect("the question");
    let listed = asked_about_names(&run).remove(0).2;
    let listed: Vec<_> = listed.iter().map(|(old, _)| old.as_str()).collect();
    assert_eq!(listed, ["a/b", name_of(&copy)]);
}

/// A stop comes right after the rename of the answer, before Vapor wrote anything about it. The
/// next start goes on with the answer, and the file is here one time.
#[test]
fn a_stop_right_after_the_rename_brings_no_second_file() {
    let Some((mut run, [_, second], copy)) = with_a_second_spelling() else {
        return;
    };
    run.step(Who::Here, &Step::Remove("Code/start.S".to_string()));
    run.run_out_by(300_000, 30_000);
    let id = the_question(&run, &[(name_of(&copy), "start.s")]);
    answers(&mut run, id, "rename");
    run.quits();
    let own = run.device.local("Code/start.s");
    std::fs::rename(run.device.local(&copy), own).expect("the rename of the worker");
    let made = run.drive.book().objects.len();
    run.restart();
    run.run_out_by(300_000, 30_000);
    run.rest("the start");
    assert_eq!(files_here(&run), ["start.s"], "{:#?}", run.told);
    assert_eq!(run.drive.book().objects.len(), made, "{:#?}", run.told);
    assert!(!run.drive.book().is_in_the_trash(&second));
    assert_eq!(open_questions(&run.device), []);
}

/// A mirror offers the real name too, because the cloud has the file under it.
#[test]
fn a_mirror_offers_a_copy_its_real_name() {
    for mode in [SyncMode::PullOnly, SyncMode::PushOnly] {
        let Some((mut run, [first, second], copy)) = with_a_second_spelling() else {
            return;
        };
        run.quits();
        run.drive.gate.set_open(true);
        run.device.stop();
        run.device.sync_mode = mode;
        run.start();
        match mode {
            SyncMode::PullOnly => drop(somebody_removes(&mut run, &first)),
            _ => run.step(Who::Here, &Step::Remove("Code/start.S".to_string())),
        }
        run.run_out_by(600_000, 30_000);
        let id = the_question(&run, &[(name_of(&copy), "start.s")]);
        answers(&mut run, id, "rename");
        run.run_out(120_000);
        run.asks_for_a_scan();
        run.run_out(120_000);
        run.rest("the scan");
        assert_eq!(files_here(&run), ["start.s"], "{mode:?}: {:#?}", run.told);
        assert!(!run.drive.book().is_in_the_trash(&second), "{mode:?}");
        assert_eq!(open_questions(&run.device), [], "{mode:?}");
        let (here, there) = run.both_sides();
        assert_eq!(here, there, "{mode:?}");
    }
}

/// In a mirror that only pulls, the user gives the copy its own name. The next scan brings no
/// other copy next to it.
#[test]
fn a_mirror_brings_no_copy_back_next_to_a_file_with_its_own_name() {
    let Some((mut run, [first, _], copy)) = with_a_second_spelling() else {
        return;
    };
    run.quits();
    run.drive.gate.set_open(true);
    run.device.stop();
    run.device.sync_mode = SyncMode::PullOnly;
    run.start();
    somebody_removes(&mut run, &first);
    run.run_out(120_000);
    let own = "Code/start.s".to_string();
    run.step(Who::Here, &Step::Rename(copy, own));
    run.run_out(60_000);
    run.asks_for_a_scan();
    run.run_out(120_000);
    run.rest("the scan");
    assert_eq!(files_here(&run), ["start.s"], "{:#?}", run.told);
    let (here, there) = run.both_sides();
    assert_eq!(here, there);
}

/// The user removes the first file, and another device changed it in that moment, so it comes
/// back. Its requests get no answer for a while. Nobody offers the name to the copy.
#[test]
fn the_name_of_a_file_that_is_on_its_way_is_not_free() {
    let Some((mut run, [first, _], copy)) = with_a_second_spelling() else {
        return;
    };
    let copy = copy.strip_prefix("Code/").expect("its name").to_string();
    run.step(Who::Here, &Step::Remove("Code/start.S".to_string()));
    {
        let mut book = run.drive.book();
        book.write(&first, b"own edited".to_vec());
        book.other_makes(&first);
    }
    let request = format!("files/{first}");
    let until = run.device.now_ms + 1_200_000;
    while run.device.now_ms < until {
        if run.run_up_to(&request, None, 5_000) {
            let ticket = run.waiting(&request);
            run.let_go(ticket, Fault::NotMade);
        }
    }
    assert_eq!(files_here(&run), [copy.as_str()], "{:#?}", run.told);
    let offered = asked_about_names(&run)
        .into_iter()
        .flat_map(|asked| asked.2);
    let offered: Vec<_> = offered.filter(|(old, _)| *old == copy).collect();
    assert_eq!(offered, [], "{:#?}", run.told);
    run.run_out(300_000);
    run.rest("the first file");
    assert_eq!(
        files_here(&run),
        ["start.S", copy.as_str()],
        "{:#?}",
        run.told
    );
    let text = std::fs::read_to_string(run.device.local("Code/start.S"));
    assert_eq!(text.expect("the first file"), "own edited");
}
