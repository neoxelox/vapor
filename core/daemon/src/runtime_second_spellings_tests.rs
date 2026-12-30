//! Two files whose names differ only in capitals, against a Google Drive in memory. A disk that
//! folds capitals holds the second one as a conflict copy. Each is a file of its own.

use super::names::{answers, asked_about_names, asks_as_alpha_2};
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
        let original = asked.path.clone().expect("a file");
        let second = crate::conflict::SecondFiles::of(run.device.runtime().state_db(), Some(&root));
        let second = second.expect("the record of the copies");
        let versions =
            crate::conflict::Conflict::find_in(Some(&root), &original, &second, Some(&asked));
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

// An ordinary conflict copy is a version of its file, also after the file got other capitals.

/// Both sides changed `Code/<name>` at one time, so an ordinary conflict copy is next to it.
/// Gives the path of the copy and the number of the question about the versions.
fn both_sides_change(run: &mut Run, name: &str) -> (String, i64) {
    let path = format!("Code/{name}");
    run.step(Who::Here, &write(&path, "own words of this device"));
    run.step(Who::Cloud, &write(&path, "own words of the other one"));
    run.run_out(180_000);
    let (stem, sign) = name.split_once('.').expect("a sign");
    let (start, end) = (format!("{stem}~conflict-"), format!(".{sign}"));
    let mut files = files_here(run).into_iter();
    let copy = files
        .find(|file| file.starts_with(&start) && file.ends_with(&end))
        .unwrap_or_else(|| panic!("no copy: {:#?}", run.told));
    let (id, versions) = the_versions(run);
    assert_eq!(versions, [name, copy.as_str()], "{:#?}", run.told);
    (format!("Code/{copy}"), id)
}

/// The number of the one open question about versions, and the files that it gives to choose.
fn the_versions(run: &Run) -> (i64, Vec<String>) {
    let mut open = open_questions(&run.device);
    open.retain(|one| one.kind == KIND_CONFLICT);
    assert_eq!(open.len(), 1, "{open:#?} {:#?}", run.told);
    let asked = open.remove(0);
    let files = asked.options.into_iter().map(|option| option.key);
    (asked.id, files.collect())
}

/// A file with an ordinary conflict copy gets other capitals, or the copy does, or first one and
/// then the other, here or on another device. There is no second file, so nobody asks about
/// names. The question about the versions stays open with both, and each answer keeps its text
/// on both sides under the name that the file has now.
#[test]
fn a_conflict_stays_a_conflict_when_one_of_its_files_gets_other_capitals() {
    for (who, renames_the_file, renames_the_copy) in [
        (Who::Here, true, false),
        (Who::Here, false, true),
        (Who::Here, true, true),
        (Who::Cloud, true, false),
        (Who::Cloud, false, true),
        (Who::Cloud, true, true),
    ] {
        for picks_the_last in [false, true] {
            let mut run = Run::in_sync();
            if !crate::name_collision::folds_case_at(&run.device.watch_root) {
                return;
            }
            run.step(Who::Here, &write("Code/plan.txt", "own first words"));
            run.run_for(60_000);
            run.rest("the plan");
            grow_old(&mut run);
            let (mut copy, id) = both_sides_change(&mut run, "plan.txt");
            run.rest("both versions");
            let mut file = "Code/plan.txt".to_string();
            for (renames, path) in [(renames_the_file, &mut file), (renames_the_copy, &mut copy)] {
                if renames {
                    let new_name = path.replacen("plan", "Plan", 1);
                    run.step(who, &Step::Rename(path.clone(), new_name.clone()));
                    *path = new_name;
                    run.run_out(120_000);
                }
            }
            let case = format!("{who:?} {file} {copy}");
            let names = [&file, &copy].map(|path| name_of(path).to_string());
            for scan in [false, true] {
                if scan {
                    run.asks_for_a_scan();
                }
                run.run_out(120_000);
                let mut sorted = names.to_vec();
                sorted.sort();
                assert_eq!(files_here(&run), sorted, "{case}");
                assert_eq!(asked_about_names(&run), [], "{case} {:#?}", run.told);
                assert_eq!(the_versions(&run), (id, names.to_vec()), "{case}");
            }
            let kept = if picks_the_last { &copy } else { &file };
            let text = std::fs::read_to_string(run.device.local(kept)).expect("the version");
            answers_what_comes(&mut run, picks_the_last);
            assert_eq!(files_here(&run), [name_of(&file)], "{case} {:#?}", run.told);
            assert_eq!(open_questions(&run.device), [], "{case}");
            let (here, there) = run.both_sides();
            assert_eq!(here, there, "{case}");
            assert!(here.contains(&(file.clone(), text)), "{case} {here:?}");
        }
    }
}

/// `start.S` has a second file next to it, `start.s`, and an ordinary conflict copy. Each has its
/// own question, and each question is right, also after `start.S` got other capitals.
#[test]
fn a_second_file_and_a_second_version_are_two_questions() {
    let Some((mut run, ids, second)) = with_a_second_spelling() else {
        return;
    };
    let (names, folder, listed) = asked_about_names(&run).remove(0);
    let (copy, versions) = both_sides_change(&mut run, "start.S");
    for file in ["start.S", "Start.S"] {
        if file == "Start.S" {
            let new_name = "Code/Start.S".to_string();
            run.step(
                Who::Here,
                &Step::Rename("Code/start.S".to_string(), new_name),
            );
            run.run_out(120_000);
            run.asks_for_a_scan();
            run.run_out(120_000);
        }
        let mut expected = vec![file, name_of(&copy), name_of(&second)];
        expected.sort_unstable();
        assert_eq!(files_here(&run), expected, "{:#?}", run.told);
        let listed = listed.clone();
        let asked = asked_about_names(&run);
        assert_eq!(asked, [(names, folder.clone(), listed)], "{:#?}", run.told);
        let files = vec![file.to_string(), name_of(&copy).to_string()];
        assert_eq!(the_versions(&run), (versions, files), "{:#?}", run.told);
    }
    let book = run.drive.book();
    assert!(ids.iter().all(|id| !book.is_in_the_trash(id)));
}

/// The kinds of the questions that are open.
fn kinds(run: &Run) -> Vec<String> {
    let open = open_questions(&run.device).into_iter();
    open.map(|one| one.kind).collect()
}

/// The user moves `start.S` and the copy that stands for `start.s` into another folder, or makes
/// a copy of both there. Nothing says any more that the two are two files, and nobody may ask
/// which of them stays: an answer would remove one.
#[test]
fn a_second_file_in_another_folder_is_no_version_of_the_first_one() {
    for moves in [true, false] {
        let Some((mut run, _, copy)) = with_a_second_spelling() else {
            return;
        };
        for path in ["Code/start.S", copy.as_str()] {
            let (from, to) = (path.to_string(), format!("Old/{}", name_of(path)));
            let step = if moves {
                Step::Rename(from, to)
            } else {
                Step::Copy(from, to)
            };
            run.step(Who::Here, &step);
        }
        let texts = ["Old/start.S".to_string(), format!("Old/{}", name_of(&copy))];
        for scan in [false, true] {
            if scan {
                run.asks_for_a_scan();
            }
            run.run_out(180_000);
            let open = kinds(&run);
            assert!(!open.contains(&KIND_CONFLICT.to_string()), "{open:?}");
            for path in &texts {
                assert!(run.device.local(path).is_file(), "{path}, moves: {moves}");
            }
        }
    }
}

/// `start.s` has an ordinary conflict copy of another device, which comes down with it or after
/// it. It is a version of `start.s` and never one of `start.S`: not while the two files are on
/// their way, and not when another device removed `start.s`.
#[test]
fn a_version_of_the_second_file_is_no_version_of_the_first_one() {
    let Some((mut run, [first, second], _)) = with_a_second_spelling() else {
        return;
    };
    let version = "start~conflict-other-mac-1750000000123.s";
    let folder = run.drive.book().objects[&first].parent.clone();
    let asks_about_versions = |run: &Run| kinds(run).contains(&KIND_CONFLICT.to_string());
    {
        let mut book = run.drive.book();
        let text = b"own older object code".to_vec();
        let id = book.make(&folder, version, false, text, BTreeMap::new());
        book.other_makes(&id);
    }
    run.run_out(180_000);
    assert!(run.device.local(&format!("Code/{version}")).is_file());
    assert!(!asks_about_versions(&run), "{:#?}", run.told);

    run.step(Who::Cloud, &Step::Remove("Code/start.s".to_string()));
    assert!(run.drive.book().is_in_the_trash(&second));
    for scan in [false, true] {
        if scan {
            run.asks_for_a_scan();
        }
        run.run_out(180_000);
        assert_eq!(files_here(&run), ["start.S", version], "{:#?}", run.told);
        assert!(!asks_about_versions(&run), "{:#?}", run.told);
    }
}

/// The second file and a version of it come down in one moment, in any order.
#[test]
fn nobody_asks_about_versions_while_a_second_file_is_on_its_way() {
    let mut run = Run::in_sync();
    if !crate::name_collision::folds_case_at(&run.device.watch_root) {
        return;
    }
    run.step(Who::Here, &write("Code/start.S", "own source"));
    run.run_for(60_000);
    run.rest("the source");
    grow_old(&mut run);
    {
        let mut book = run.drive.book();
        let first = book.at("Code/start.S").expect("the source");
        let folder = book.objects[&first].parent.clone();
        for name in ["start~conflict-other-mac-1750000000123.s", "start.s"] {
            let text = format!("own {name}").into_bytes();
            let id = book.make(&folder, name, false, text, BTreeMap::new());
            book.other_makes(&id);
        }
    }
    for _ in 0..720 {
        run.run_for(250);
        assert!(
            !kinds(&run).contains(&KIND_CONFLICT.to_string()),
            "{:#?}",
            run.told
        );
    }
    assert_eq!(files_here(&run).len(), 3);
}

/// Both sides change the file again after it got other capitals. The new copy has the new name
/// in its own, and it is one more version of the same file.
#[test]
fn a_file_with_copies_from_before_and_after_other_capitals_is_one_question() {
    let mut run = Run::in_sync();
    if !crate::name_collision::folds_case_at(&run.device.watch_root) {
        return;
    }
    run.step(Who::Here, &write("Code/plan.txt", "own first words"));
    run.run_for(60_000);
    run.rest("the plan");
    grow_old(&mut run);
    let (first, id) = both_sides_change(&mut run, "plan.txt");
    run.rest("both versions");
    let [old, new] = ["Code/plan.txt", "Code/Plan.txt"].map(str::to_string);
    run.step(Who::Here, &Step::Rename(old, new.clone()));
    run.run_out(120_000);
    run.step(Who::Here, &write(&new, "own later words of this device"));
    run.step(Who::Cloud, &write(&new, "own later words of the other one"));
    run.run_out(180_000);
    let files = files_here(&run);
    let second = files.iter().find(|name| name.starts_with("Plan~conflict-"));
    let second = second.unwrap_or_else(|| panic!("{files:?} {:#?}", run.told));
    let expected = ["Plan.txt", name_of(&first), second].map(str::to_string);
    assert_eq!(
        the_versions(&run),
        (id, expected.to_vec()),
        "{:#?}",
        run.told
    );
}

/// The copy that stood for `start.s` comes into another folder alone, and Vapor offers it the
/// name of a file that is gone. Then `start.S` comes there. It is another file, so the question
/// goes, and both stay.
#[test]
fn a_question_about_a_copy_alone_takes_in_no_other_file() {
    let Some((mut run, _, copy)) = with_a_second_spelling() else {
        return;
    };
    let moves = |run: &mut Run, path: &str| {
        let to = format!("Old/{}", name_of(path));
        run.step(Who::Here, &Step::Rename(path.to_string(), to));
        run.run_out(180_000);
    };
    moves(&mut run, &copy);
    let (_, versions) = the_versions(&run);
    assert_eq!(versions, [name_of(&copy)]);
    moves(&mut run, "Code/start.S");
    assert_eq!(kinds(&run), Vec::<String>::new(), "{:#?}", run.told);
    for name in ["start.S", name_of(&copy)] {
        assert!(run.device.local(&format!("Old/{name}")).is_file(), "{name}");
    }
}

/// `start.s` has two versions and an open question. It goes, and a new file `start.S` comes, in
/// one moment or later. That is no version of `start.s`.
#[test]
fn a_question_takes_in_no_new_file_with_other_capitals() {
    for time_between_ms in [0, 60_000] {
        let mut run = Run::in_sync();
        if !crate::name_collision::folds_case_at(&run.device.watch_root) {
            return;
        }
        run.step(Who::Here, &write("Code/start.s", "own first words"));
        run.run_for(60_000);
        run.rest("the file");
        grow_old(&mut run);
        let (copy, _) = both_sides_change(&mut run, "start.s");
        run.rest("both versions");
        run.step(Who::Here, &Step::Remove("Code/start.s".to_string()));
        run.run_for(time_between_ms);
        run.step(
            Who::Here,
            &write("Code/start.S", "own source of another file"),
        );
        run.run_out(180_000);
        assert_eq!(files_here(&run), ["start.S", name_of(&copy)]);
        let case = format!("{time_between_ms} ms: {:#?}", run.told);
        assert_eq!(kinds(&run), Vec::<String>::new(), "{case}");
    }
}

/// The file gets other capitals, gets one more copy, and has its old name again. The question
/// saw all of them, so it still has all of them.
#[test]
fn a_question_keeps_each_version_when_the_file_has_its_old_capitals_again() {
    let mut run = Run::in_sync();
    if !crate::name_collision::folds_case_at(&run.device.watch_root) {
        return;
    }
    run.step(Who::Here, &write("Code/plan.txt", "own first words"));
    run.run_for(60_000);
    run.rest("the plan");
    grow_old(&mut run);
    let (_, id) = both_sides_change(&mut run, "plan.txt");
    run.rest("both versions");
    let [old, new] = ["Code/plan.txt", "Code/Plan.txt"].map(str::to_string);
    run.step(Who::Here, &Step::Rename(old.clone(), new.clone()));
    run.run_out(120_000);
    run.step(Who::Here, &write(&new, "own later words of this device"));
    run.step(Who::Cloud, &write(&new, "own later words of the other one"));
    run.run_out(180_000);
    let (_, before) = the_versions(&run);
    assert_eq!(before.len(), 3, "{before:?}");
    run.step(Who::Here, &Step::Rename(new, old));
    run.run_out(180_000);
    let mut expected = before;
    expected[0] = "plan.txt".to_string();
    assert_eq!(the_versions(&run), (id, expected), "{:#?}", run.told);
}

/// `1.0.0-alpha.2` asked about a file and a copy in a folder that both came to, with one answer:
/// keep the file. Nothing says that the two are versions of one file. The question goes, and both
/// stay.
#[test]
fn a_question_of_an_older_version_is_no_proof_of_two_versions() {
    let mut run = Run::in_sync();
    if !crate::name_collision::folds_case_at(&run.device.watch_root) {
        return;
    }
    let files = ["start.S", "start~conflict-other-mac-1750000000123.s"];
    for name in files {
        run.step(
            Who::Here,
            &write(&format!("Code/{name}"), &format!("own {name}")),
        );
    }
    run.run_out(120_000);
    run.rest("the two files");
    let (now, original) = (run.now(), run.device.local("Code/start.s"));
    asks_as_alpha_2(
        run.device.running().runtime.state_db_mut(),
        &original,
        files,
        now,
    );
    run.quits();
    run.restart();
    for scan in [false, true] {
        if scan {
            run.asks_for_a_scan();
        }
        run.run_out(120_000);
        assert_eq!(kinds(&run), Vec::<String>::new(), "{:#?}", run.told);
        assert_eq!(files_here(&run), files);
    }
}

/// The file has a copy of another device and one of this device. The one of this device gets
/// other capitals, and then the file goes. The question about both copies is the only one: the
/// name in the copy is no second file to ask about.
#[test]
fn a_copy_with_other_capitals_is_in_one_question_only() {
    let mut run = Run::in_sync();
    if !crate::name_collision::folds_case_at(&run.device.watch_root) {
        return;
    }
    run.step(Who::Here, &write("Code/plan.txt", "own first words"));
    let of_another = "plan~conflict-other-mac-1750000000123.txt";
    let path = format!("Code/{of_another}");
    run.step(Who::Here, &write(&path, "own words of another device"));
    run.run_for(60_000);
    run.rest("the plan");
    grow_old(&mut run);
    run.step(
        Who::Here,
        &write("Code/plan.txt", "own words of this device"),
    );
    run.step(
        Who::Cloud,
        &write("Code/plan.txt", "own words of the other one"),
    );
    run.run_out(180_000);
    let (id, versions) = the_versions(&run);
    assert_eq!(versions.len(), 3, "{versions:?} {:#?}", run.told);
    let own = versions.iter().skip(1).find(|name| *name != of_another);
    let own = format!("Code/{}", own.expect("the copy of this device"));
    let renamed = own.replacen("plan", "Plan", 1);
    run.step(Who::Here, &Step::Rename(own, renamed.clone()));
    run.run_out(120_000);
    let copies = [of_another, name_of(&renamed)].map(str::to_string);
    let all = [&["plan.txt".to_string()], &copies[..]].concat();
    assert_eq!(the_versions(&run), (id, all), "{:#?}", run.told);
    run.step(Who::Here, &Step::Remove("Code/plan.txt".to_string()));
    run.run_out(120_000);
    assert_eq!(the_versions(&run), (id, copies.to_vec()), "{:#?}", run.told);
}

/// `start.S`, an ordinary copy of it, and the copy that stands for `start.s` come into another
/// folder. The question there is about the first two only.
#[test]
fn a_new_question_takes_in_no_copy_with_other_capitals() {
    let Some((mut run, _, second)) = with_a_second_spelling() else {
        return;
    };
    let (copy, _) = both_sides_change(&mut run, "start.S");
    for path in ["Code/start.S", copy.as_str(), second.as_str()] {
        let to = format!("Old/{}", name_of(path));
        run.step(Who::Here, &Step::Rename(path.to_string(), to));
    }
    for scan in [false, true] {
        if scan {
            run.asks_for_a_scan();
        }
        run.run_out(180_000);
        let (_, versions) = the_versions(&run);
        assert_eq!(versions, ["start.S", name_of(&copy)], "{:#?}", run.told);
        assert!(
            run.device
                .local(&format!("Old/{}", name_of(&second)))
                .is_file()
        );
    }
}

/// `start.s` has an open question and gets other capitals. Then a device that holds both names
/// makes another `start.s`, and only a copy of that one comes here. The question did not see it,
/// so no answer reaches it.
#[test]
fn a_question_takes_in_no_later_copy_under_the_old_name() {
    let mut run = Run::in_sync();
    if !crate::name_collision::folds_case_at(&run.device.watch_root) {
        return;
    }
    run.step(Who::Here, &write("Code/start.s", "own first words"));
    run.run_for(60_000);
    run.rest("the file");
    grow_old(&mut run);
    let (copy, id) = both_sides_change(&mut run, "start.s");
    run.rest("both versions");
    let [old, new] = ["Code/start.s", "Code/start.S"].map(str::to_string);
    run.step(Who::Here, &Step::Rename(old, new.clone()));
    run.run_out(120_000);
    let later = "start~conflict-other-mac-1750000000123.s";
    {
        let mut book = run.drive.book();
        let file = book.at(&new).expect("the file");
        let folder = book.objects[&file].parent.clone();
        let text = b"own words of another file".to_vec();
        let made = book.make(&folder, later, false, text, BTreeMap::new());
        book.other_makes(&made);
    }
    run.run_out(180_000);
    assert!(run.device.local(&format!("Code/{later}")).is_file());
    let seen = ["start.S", name_of(&copy)].map(str::to_string).to_vec();
    assert_eq!(the_versions(&run), (id, seen), "{:#?}", run.told);
}

/// A copy of another device has a conflict of its own, and `plan.txt` is not here. When that file
/// is back, it gets its question about the same copy. The open one is about another file.
#[test]
fn a_question_about_a_copy_of_a_copy_holds_no_other_one_back() {
    let mut run = Run::in_sync();
    let copy = "plan~conflict-other-mac-1750000000123.txt";
    let path = format!("Code/{copy}");
    run.step(Who::Here, &write(&path, "own words of another device"));
    run.run_for(60_000);
    run.rest("the copy");
    grow_old(&mut run);
    both_sides_change(&mut run, copy);
    run.step(Who::Here, &write("Code/plan.txt", "own plan"));
    run.run_out(180_000);
    let mut open = open_questions(&run.device);
    open.retain(|one| one.kind == KIND_CONFLICT);
    let asked = open.iter().filter_map(|one| one.path.as_deref());
    let asked: std::collections::BTreeSet<&Path> = asked.collect();
    let expected = [path.as_str(), "Code/plan.txt"].map(|path| run.device.local(path));
    let expected = expected.iter().map(PathBuf::as_path).collect();
    assert_eq!(asked, expected, "{:#?}", run.told);
}

/// `Plan.txt` has an open question from when it was `plan.txt`, and both sides change it again.
/// The upload meets the text of the cloud first. Vapor takes the one of this device aside then,
/// and no file has the name until the other one is here. A look at each step in between ends no
/// question, and it keeps each version.
#[test]
fn a_question_goes_on_while_its_file_is_on_its_way() {
    let mut run = Run::in_sync();
    if !crate::name_collision::folds_case_at(&run.device.watch_root) {
        return;
    }
    run.step(Who::Here, &write("Code/plan.txt", "own first words"));
    run.run_for(60_000);
    run.rest("the plan");
    grow_old(&mut run);
    let (first, id) = both_sides_change(&mut run, "plan.txt");
    run.rest("both versions");
    let [old, new] = ["Code/plan.txt", "Code/Plan.txt"].map(str::to_string);
    run.step(Who::Here, &Step::Rename(old, new.clone()));
    run.run_out(120_000);
    run.reaches("GET changes", None, 250);
    let news = run.waiting("GET changes");
    run.step(Who::Here, &write(&new, "own later words of this device"));
    run.step(Who::Cloud, &write(&new, "own later words of the other one"));
    let path = run.device.local(&new);
    let mut was_away = false;
    for _ in 0..60 {
        run.device.running().runtime.last_conflict_sync_inst = None;
        run.let_others_go(Some(news), None);
        run.tick(1_000);
        was_away |= !path.exists();
    }
    assert!(was_away, "the file was there all the time: {:#?}", run.told);
    run.let_go(news, Fault::None);
    run.run_out(180_000);
    let (now, versions) = the_versions(&run);
    assert_eq!(
        (now, versions.len()),
        (id, 3),
        "{versions:?} {:#?}",
        run.told
    );
    assert_eq!(versions[..2], ["Plan.txt", name_of(&first)]);
}
