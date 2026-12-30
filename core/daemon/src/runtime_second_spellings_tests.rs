//! Two files whose names differ only in capitals, against a Google Drive in memory. A disk that
//! folds capitals holds the second one as a conflict copy. Each is a file of its own.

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
/// user gives the copy that name before Vapor does.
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
            run.step(Who::Here, &Step::Rename(copy, own));
        }
        answers_what_comes(&mut run, picks_the_last);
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
