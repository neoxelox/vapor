//! Two or more objects of one name in one folder of Google Drive, against a Google
//! Drive in memory: equal files become one with no question, and the user chooses
//! about the others.

use super::*;
use vapor_shared::constants::decision::KIND_FOLDER_TWINS;

const TEXT: &str = "own notes";

/// A second file of another program at `path`, which holds `text`. Gives the ids of the file
/// that was there and of the new one.
fn a_second_file(run: &mut Run, path: &str, text: &str) -> [String; 2] {
    let mut book = run.drive.book();
    let first = book.at(path).expect("the file");
    let (parent, name) = {
        let object = &book.objects[&first];
        (object.parent.clone(), object.name.clone())
    };
    let second = book.make(
        &parent,
        &name,
        false,
        text.as_bytes().to_vec(),
        BTreeMap::new(),
    );
    book.other_makes(&second);
    [first, second]
}

/// `src/notes.md` with [`TEXT`] on both sides, for longer than two devices need to settle what
/// they made at one moment.
fn with_notes() -> Run {
    let mut run = Run::in_sync();
    run.step(Who::Here, &write("src/notes.md", TEXT));
    run.run_for(60_000);
    run.rest("a new file");
    grow_old(&mut run);
    run
}

fn lives(run: &Run, id: &str) -> bool {
    !run.drive.book().is_in_the_trash(id)
}

/// The one open question about names with several objects: its number, its evidence, and the
/// keys of its answers.
fn the_question(run: &Run) -> Option<(i64, Value, Vec<String>)> {
    let mut open = open_questions(&run.device);
    open.retain(|one| one.kind == KIND_FOLDER_TWINS);
    assert!(open.len() <= 1, "one question for a folder: {open:#?}");
    let one = open.pop()?;
    let keys = one.options.iter().map(|option| option.key.clone());
    Some((one.id, one.evidence.clone(), keys.collect()))
}

/// Gives the daemon that runs a timeline. A start needs a new one.
fn a_timeline(run: &mut Run) -> Arc<crate::timeline::TimelineBuffer> {
    let timeline = crate::timeline::TimelineBuffer::new(100);
    let runtime = &mut run.device.running().runtime;
    runtime.attach_timeline(timeline.clone());
    timeline
}

/// The rows of the timeline that say that another file of a name went.
fn told_of_twins(timeline: &crate::timeline::TimelineBuffer) -> Vec<String> {
    let files = timeline.read().files;
    let rows = files.iter().flat_map(|list| &list.rows);
    rows.filter(|row| row.twin.is_some())
        .map(crate::timeline::FileRecord::message)
        .collect()
}

const AN_EQUAL_ONE_WENT: &str = "moved another src/notes.md to the trash of the cloud: it was \
     equal to the one that stays";

fn answers(run: &mut Run, choice: &str) {
    let (id, ..) = the_question(run).expect("a question");
    let now = run.now();
    let runtime = &mut run.device.running().runtime;
    let answered = runtime.state_db_mut().resolve_decision(id, choice, now);
    answered.unwrap_or_else(|error| panic!("the answer {choice}: {error}"));
}

fn text_here(run: &Run, path: &str) -> Option<String> {
    std::fs::read_to_string(run.device.local(path)).ok()
}

/// Minutes go by, with each request answered. The clock goes in long steps while nothing is
/// in work.
fn minutes(run: &mut Run, minutes: u64) {
    run.run_out_by(minutes * 60_000, 30_000);
}

/// Hours go by, five minutes at a time.
fn hours(run: &mut Run, hours: u64) {
    for _ in 0..hours * 12 {
        run.tick(300_000);
        while run.grant(false) {}
    }
}

/// Two equal files stand next to each other for a while, and then the one that Google Drive made
/// later goes to its trash. This is so for a new file next to the synced one, and for an older
/// one that somebody gave the name. Nobody is asked, and nothing changes on this device.
#[test]
fn of_two_equal_files_the_later_one_goes_after_a_while() {
    for the_new_one_is_older in [false, true] {
        let mut run = with_notes();
        let [synced, other] = a_second_file(&mut run, "src/notes.md", TEXT);
        let (first, later) = match the_new_one_is_older {
            true => (other.clone(), synced.clone()),
            false => (synced.clone(), other.clone()),
        };
        if the_new_one_is_older {
            let mut book = run.drive.book();
            let made_ms = book.objects[&synced].made_ms;
            book.objects.get_mut(&other).expect("it").made_ms = made_ms - 60_000;
        }
        let case = format!("the new one is older: {the_new_one_is_older}");
        let before = std::fs::metadata(run.device.local("src/notes.md")).expect("the file");
        let timeline = a_timeline(&mut run);
        run.asks_for_a_scan();
        minutes(&mut run, 8);
        assert!(
            lives(&run, &first) && lives(&run, &later),
            "{case}: they wait"
        );
        assert_eq!(the_question(&run), None, "{case}");

        minutes(&mut run, 12);
        assert!(lives(&run, &first), "{case}: the first one stays");
        assert!(!lives(&run, &later), "{case}: the later one goes");
        assert_eq!(the_question(&run), None, "{case}");
        run.rest(&case);
        assert_eq!(told_of_twins(&timeline), [AN_EQUAL_ONE_WENT], "{case}");
        let (here, there) = run.both_sides();
        assert_eq!(here, there, "{case}");
        let after = std::fs::metadata(run.device.local("src/notes.md")).expect("the file");
        assert_eq!(
            before.modified().expect("a time"),
            after.modified().expect("a time"),
            "{case}: nothing came down"
        );

        // The file of this device goes into the one that stays.
        run.step(Who::Here, &write("src/notes.md", "own later"));
        run.rest(&case);
        assert_eq!(
            run.drive.book().objects[&first].body,
            b"own later",
            "{case}"
        );
    }
}

#[test]
fn an_equal_file_comes_back_when_the_first_one_left_in_that_moment() {
    an_equal_file_when_the_first_one_leaves(Part::TierOne);
}

/// The first file goes, gets another name, or gets another text, right before the later one goes
/// to the trash or right after it. The answer of that request can be lost, and the daemon can
/// stop. The text that both had is in the cloud and on this device at the end.
pub(super) fn an_equal_file_when_the_first_one_leaves(part: Part) {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Act {
        Nothing,
        Removed,
        Renamed,
        Written,
    }
    let mut number = 0;
    for act in [Act::Nothing, Act::Removed, Act::Renamed, Act::Written] {
        for is_before in [true, false] {
            for end in ["an answer", "no answer", "a stop"] {
                // Nothing before the request and nothing after it are one story.
                if act == Act::Nothing && !is_before {
                    continue;
                }
                number += 1;
                if !part.takes(number - 1, 4) {
                    continue;
                }
                let case = format!("{act:?}, before {is_before}, {end}");
                let mut run = with_notes();
                let [first, later] = a_second_file(&mut run, "src/notes.md", TEXT);
                run.asks_for_a_scan();
                minutes(&mut run, 8);
                let request = format!("PATCH files/{later} into the trash");
                run.reaches(&request, None, 5_000);
                let happens = |run: &mut Run| match act {
                    Act::Nothing => {}
                    Act::Removed => {
                        somebody_removes(run, &first);
                    }
                    Act::Renamed => somebody_gives_the_path(run, &first, "src/mine.md"),
                    Act::Written => {
                        let mut book = run.drive.book();
                        book.write(&first, b"own newer".to_vec());
                        book.other_makes(&first);
                    }
                };
                if is_before {
                    happens(&mut run);
                }
                let ticket = run.waiting(&request);
                let fault = match end {
                    "no answer" => Fault::AnswerLost,
                    _ => Fault::None,
                };
                run.let_go(ticket, fault);
                if !is_before {
                    happens(&mut run);
                }
                if end == "a stop" {
                    run.restart();
                }
                let timeline = a_timeline(&mut run);
                minutes(&mut run, 25);
                run.asks_for_a_scan();
                minutes(&mut run, 5);

                let (here, there) = run.both_sides();
                assert_eq!(
                    here == there,
                    the_question(&run).is_none(),
                    "{case}: here {here:?}, there {there:?}"
                );
                let has = |text: &str| there.iter().any(|(_, body)| body == text);
                // One row, also when another run finished the removal, and none for a file
                // that came back.
                let told = told_of_twins(&timeline);
                let went = !lives(&run, &later);
                assert_eq!(told, [AN_EQUAL_ONE_WENT][..usize::from(went)], "{case}");
                match act {
                    Act::Nothing => {
                        assert!(lives(&run, &first) && !lives(&run, &later), "{case}");
                    }
                    // Somebody removed one of two files. The other one is a file of its own.
                    Act::Removed => assert!(has(TEXT), "{case}: {there:?}"),
                    Act::Renamed => {
                        assert!(
                            lives(&run, &first) && lives(&run, &later),
                            "{case}: {there:?}"
                        );
                    }
                    // The two are not equal any more, and the user has the word.
                    Act::Written => {
                        assert!(has("own newer") && has(TEXT), "{case}: {there:?}");
                    }
                }
            }
        }
    }
}

/// A program puts a backup next to the file for a moment, as a copy of it under its name. Then
/// the file that was there gets the name of the backup. Nothing goes.
#[test]
fn a_backup_that_stands_for_a_moment_takes_nothing() {
    let mut run = with_notes();
    let [first, later] = a_second_file(&mut run, "src/notes.md", TEXT);
    run.asks_for_a_scan();
    minutes(&mut run, 5);
    somebody_gives_the_path(&mut run, &first, "src/notes before.md");
    minutes(&mut run, 30);
    assert!(lives(&run, &first) && lives(&run, &later));
    run.rest("the backup has its name");
    let (here, there) = run.both_sides();
    assert_eq!(here, there, "{:#?}", run.told);
}

/// A file of somebody else, and one that has a link, do not go by themselves.
#[test]
fn an_equal_file_of_somebody_else_or_with_a_link_is_a_question() {
    for (why, stays_shared) in [
        ("of-somebody-else", false),
        ("shared", false),
        ("shared", true),
    ] {
        let case = format!("{why}, the first is shared too: {stays_shared}");
        let mut run = with_notes();
        let [first, later] = a_second_file(&mut run, "src/notes.md", TEXT);
        {
            let mut book = run.drive.book();
            match why {
                "shared" => book.shared.insert(later.clone()),
                _ => book.of_others.insert(later.clone()),
            };
            if stays_shared {
                book.shared.insert(first.clone());
            }
        }
        run.asks_for_a_scan();
        minutes(&mut run, 25);
        if stays_shared {
            assert!(lives(&run, &first) && !lives(&run, &later), "{case}");
            assert_eq!(the_question(&run), None, "{case}");
            continue;
        }
        assert!(lives(&run, &first) && lives(&run, &later), "{case}");
        let (_, evidence, keys) = the_question(&run).expect(&case);
        assert_eq!(evidence["twins"][0]["why"], why, "{case}");
        assert_eq!(keys, ["keep-both", "keep-1", "keep-2", "skip"], "{case}");
        // The user can still say it. Google Drive lets only the owner put a file into the
        // trash, and then the question stays.
        answers(&mut run, "keep-1");
        minutes(&mut run, 5);
        assert!(lives(&run, &first), "{case}");
        assert_eq!(lives(&run, &later), why == "of-somebody-else", "{case}");
        let asked = the_question(&run).map(|(_, evidence, _)| evidence["twins"][0]["why"].clone());
        let still = (why == "of-somebody-else").then(|| Value::from(why));
        assert_eq!(asked, still, "{case}");
    }
}

/// The start of the next run keeps the question about equal files as it is: it is not closed
/// and opened again. When the link is gone, the later file goes by itself within a day.
#[test]
fn the_question_about_a_file_with_a_link_ends_with_the_link() {
    let mut run = with_notes();
    let [first, later] = a_second_file(&mut run, "src/notes.md", TEXT);
    run.drive.book().shared.insert(later.clone());
    run.asks_for_a_scan();
    minutes(&mut run, 25);
    let asked = the_question(&run).expect("a question");
    run.quits();
    run.restart();
    minutes(&mut run, 25);
    assert_eq!(the_question(&run), Some(asked), "the same one");
    assert!(lives(&run, &later));

    run.drive.book().shared.clear();
    hours(&mut run, 25);
    minutes(&mut run, 60);
    assert!(lives(&run, &first) && !lives(&run, &later));
    assert_eq!(the_question(&run), None);
}

/// Somebody shares the later file after Vapor wrote down that it goes, and right before the look
/// that comes before the request. It stays, and the user is asked.
#[test]
fn a_link_of_the_last_moment_keeps_the_file() {
    let mut run = with_notes();
    let [first, later] = a_second_file(&mut run, "src/notes.md", TEXT);
    run.asks_for_a_scan();
    minutes(&mut run, 8);
    // The first look of these two asks whether it can go at all.
    let look = "name = 'notes.md'";
    run.reaches(look, None, 5_000);
    let ticket = run.waiting(look);
    run.let_go(ticket, Fault::None);
    run.drive.book().shared.insert(later.clone());
    minutes(&mut run, 40);
    assert!(
        lives(&run, &first) && lives(&run, &later),
        "{:#?}",
        run.told
    );
    let (_, evidence, _) = the_question(&run).expect("a question");
    assert_eq!(evidence["twins"][0]["why"], "shared");
}

/// A folder that no page of a listing holds has many equal pairs. Each poll goes on with some of
/// them, until none is left.
#[test]
fn many_equal_pairs_in_a_large_folder_all_become_one() {
    let mut run = with_notes();
    for number in 0..20 {
        let path = format!("src/pair {number}.md");
        run.step(Who::Here, &write(&path, &format!("own pair {number}")));
    }
    run.run_for(60_000);
    run.rest("the files");
    grow_old(&mut run);
    let pairs: Vec<[String; 2]> = (0..20)
        .map(|number| {
            let path = format!("src/pair {number}.md");
            a_second_file(&mut run, &path, &format!("own pair {number}"))
        })
        .collect();
    run.drive.book().page = Some(10);
    run.asks_for_a_scan();
    minutes(&mut run, 90);
    let stay = (pairs.iter())
        .filter(|[first, later]| !lives(&run, first) || lives(&run, later))
        .count();
    assert_eq!(stay, 0, "{:#?}", run.drive.book().writes);
    assert_eq!(the_question(&run), None);
    run.rest("one of each");
    let (here, there) = run.both_sides();
    assert_eq!(here, there);
}

/// A rule hides the folder after the pair was found. Vapor changes nothing there any more.
#[test]
fn equal_files_that_a_rule_hides_stay() {
    let mut run = with_notes();
    let [first, later] = a_second_file(&mut run, "src/notes.md", TEXT);
    run.asks_for_a_scan();
    minutes(&mut run, 5);
    run.step(Who::Here, &write(".vaporignore", "*.md\n"));
    minutes(&mut run, 40);
    assert!(lives(&run, &first) && lives(&run, &later));
    assert_eq!(the_question(&run), None);
}

/// The profile becomes a mirror while a file is on its way to the trash: after the record of it
/// is stored, and before the request. The next run does not go on with a choice, and one that
/// only pulls goes on with nothing.
#[test]
fn a_mirror_does_not_go_on_with_a_removal() {
    for (mode, choice) in [
        (SyncMode::PullOnly, None),
        (SyncMode::PullOnly, Some("keep-1")),
        (SyncMode::PushOnly, Some("keep-1")),
    ] {
        let mut run = with_notes();
        let text = if choice.is_some() {
            "own other text"
        } else {
            TEXT
        };
        let [first, later] = a_second_file(&mut run, "src/notes.md", text);
        run.asks_for_a_scan();
        minutes(&mut run, 8);
        if let Some(choice) = choice {
            answers(&mut run, choice);
        }
        let request = format!("PATCH files/{later} into the trash");
        run.reaches(&request, None, 1_000);
        // The request never gets there, and the record of the removal is in the database.
        let ticket = run.waiting(&request);
        run.let_go(ticket, Fault::NotMade);
        run.drive.gate.set_open(true);
        run.device.stop();
        let case = format!("{mode:?}, {choice:?}");
        assert!(lives(&run, &later), "{case}: nothing went yet");
        run.device.sync_mode = mode;
        run.start();
        minutes(&mut run, 60);
        assert!(lives(&run, &first) && lives(&run, &later), "{case}");
    }
}

/// Google Drive keeps two of the files that the user chose to remove, and gives no answer about
/// the third one for a while. The answer ends with that, after one request for each of the two,
/// and the question is there again and says why, also after a start. With the files in the hands
/// of the user the same answer works at once.
#[test]
fn an_answer_ends_when_google_drive_keeps_the_files() {
    for starts_again in [false, true] {
        let mut run = with_notes();
        let pairs = ["src/notes.md", "src/main.rs", "src/util.rs"]
            .map(|path| a_second_file(&mut run, path, "own newer text"));
        let kept = [&pairs[0][0], &pairs[1][0]].map(String::clone);
        let third = pairs[2][0].clone();
        run.drive.book().of_others.extend(kept.clone());
        run.asks_for_a_scan();
        minutes(&mut run, 3);
        answers(&mut run, "keep-newest");
        let request = format!("PATCH files/{third} into the trash");
        for _ in 0..3 {
            run.reaches(&request, None, 1_000);
            let ticket = run.waiting(&request);
            run.let_go(ticket, Fault::NotMade);
        }
        minutes(&mut run, 5);
        let (_, evidence, _) = the_question(&run).expect("a question");
        let left = evidence["twins"].as_array().expect("a list");
        assert_eq!(left.len(), 2);
        assert!(left.iter().all(|one| one["why"] == "refused"), "{left:#?}");
        assert!(!lives(&run, &third), "the third one went");
        let writes = run.drive.book().writes.clone();
        for id in &kept {
            let line = format!("refused: {id} is of somebody else");
            let asked = writes.iter().filter(|write| **write == line).count();
            assert_eq!(asked, 1, "{writes:#?}");
        }
        let why = "\"notes.md\" (the cloud did not let Vapor remove one of them)";
        let text = open_questions(&run.device).remove(0).question;
        assert!(text.contains(why), "{text}");
        if starts_again {
            run.quits();
            run.restart();
            minutes(&mut run, 2);
            let after_a_start = open_questions(&run.device).remove(0).question;
            assert_eq!(after_a_start, text);
        }

        run.drive.book().of_others.clear();
        answers(&mut run, "keep-newest");
        minutes(&mut run, 5);
        assert!(kept.iter().all(|id| !lives(&run, id)));
        assert_eq!(the_question(&run), None);
    }
}

/// Of three equal files one is edited in the moment of its removal, and Google Drive does not
/// answer the request that brings it back. Then the user keeps the first one. The edited file
/// comes back all the same: nobody saw its new text.
#[test]
fn a_choice_leaves_the_way_back_of_another_file_open() {
    let mut run = with_notes();
    let [_, edited] = a_second_file(&mut run, "src/notes.md", TEXT);
    let [_, other] = a_second_file(&mut run, "src/notes.md", TEXT);
    run.drive
        .book()
        .shared
        .extend([edited.clone(), other.clone()]);
    run.asks_for_a_scan();
    minutes(&mut run, 25);
    assert!(the_question(&run).is_some());
    run.drive.book().shared.clear();
    hours(&mut run, 23);
    let request = format!("PATCH files/{edited} into the trash");
    run.reaches(&request, None, 30_000);
    {
        let mut book = run.drive.book();
        book.write(&edited, b"own newer".to_vec());
        book.other_makes(&edited);
    }
    let ticket = run.waiting(&request);
    run.let_go(ticket, Fault::None);
    let back = format!("PATCH files/{edited}");
    run.reaches(&back, None, 1_000);
    let ticket = run.waiting(&back);
    run.let_go(ticket, Fault::NotMade);
    let request = format!("PATCH files/{other} into the trash");
    run.reaches(&request, None, 1_000);
    let ticket = run.waiting(&request);
    run.let_go(ticket, Fault::NotMade);
    assert!(!lives(&run, &edited), "it is in the trash");
    assert!(lives(&run, &other), "the user can still choose about it");
    answers(&mut run, "keep-1");
    minutes(&mut run, 40);
    assert!(lives(&run, &edited), "{:#?}", run.told);
    assert_eq!(run.drive.book().objects[&edited].body, b"own newer");
    assert!(!lives(&run, &other), "the choice went on");
}

/// Google Drive gives no answer about one of two equal files that go, and the other one gets a
/// link in that moment. The user is asked about it while the first one still waits.
#[test]
fn a_file_with_no_answer_holds_no_question_up() {
    let mut run = with_notes();
    let text = text_here(&run, "src/main.rs").expect("the file");
    let [_, waits] = a_second_file(&mut run, "src/main.rs", &text);
    let [_, linked] = a_second_file(&mut run, "src/notes.md", TEXT);
    run.asks_for_a_scan();
    minutes(&mut run, 8);
    // The look that asks whether the two can go. The next one is right before the requests.
    let look = "in parents and trashed = false";
    run.reaches(look, None, 5_000);
    let ticket = run.waiting(look);
    run.let_go(ticket, Fault::None);
    run.drive.book().shared.insert(linked.clone());
    let request = format!("PATCH files/{waits} into the trash");
    // The pair with the link waits its ten minutes again, and then the user is asked.
    let until = run.device.now_ms + 20 * 60_000;
    while run.device.now_ms < until {
        run.reaches(&request, None, 5_000);
        let ticket = run.waiting(&request);
        run.let_go(ticket, Fault::NotMade);
    }
    let Some((_, evidence, _)) = the_question(&run) else {
        panic!("no question: {:#?}", run.told);
    };
    assert_eq!(evidence["twins"][0]["name"], "notes.md");
    assert!(lives(&run, &waits) && lives(&run, &linked));
    minutes(&mut run, 5);
    assert!(!lives(&run, &waits) && lives(&run, &linked));
}

/// Google Drive does not let the later of two equal files go, and the user is asked. The file
/// belongs to the user again, and the device sleeps for a day. Vapor tries again then.
#[test]
fn a_refusal_ends_after_a_day_that_the_device_slept() {
    let mut run = with_notes();
    let [first, later] = a_second_file(&mut run, "src/notes.md", TEXT);
    run.asks_for_a_scan();
    minutes(&mut run, 8);
    let request = format!("PATCH files/{later} into the trash");
    run.reaches(&request, None, 1_000);
    run.drive.book().of_others.insert(later.clone());
    let ticket = run.waiting(&request);
    run.let_go(ticket, Fault::None);
    minutes(&mut run, 20);
    assert!(lives(&run, &later));
    assert!(the_question(&run).is_some(), "{:#?}", run.told);
    run.drive.book().of_others.clear();
    run.sleeps_for(25 * 3_600_000);
    minutes(&mut run, 60);
    assert!(lives(&run, &first) && !lives(&run, &later));
    assert_eq!(the_question(&run), None);
}

/// The link of a file that the user was asked about goes, and the daily look writes down that the
/// file leaves. In that moment the user keeps this very file. The word of the user counts.
#[test]
fn a_choice_stands_above_the_removal_of_an_equal_file() {
    let mut run = with_notes();
    let [first, later] = a_second_file(&mut run, "src/notes.md", TEXT);
    run.drive.book().shared.insert(later.clone());
    run.asks_for_a_scan();
    minutes(&mut run, 25);
    assert!(the_question(&run).is_some());
    run.drive.book().shared.clear();
    hours(&mut run, 23);
    let look = "name = 'notes.md'";
    run.reaches(look, None, 30_000);
    let ticket = run.waiting(look);
    run.let_go(ticket, Fault::None);
    run.tick(100);
    answers(&mut run, "keep-2");
    minutes(&mut run, 5);
    assert!(
        !lives(&run, &first) && lives(&run, &later),
        "{:#?}",
        run.told
    );
    assert_eq!(the_question(&run), None);
}

/// The rules count at the moment of the removal, not only at the listing that found the pair.
#[test]
fn only_a_pair_that_no_rule_hides_is_ready() {
    use crate::folder_twins::Ready;
    use crate::fs_events::SharedEventPathFilter;
    let mut run = with_notes();
    let ids = a_second_file(&mut run, "src/notes.md", TEXT);
    let twins = vapor_providers::RemoteTwins {
        name: "notes.md".to_string(),
        objects: ids
            .map(|id| vapor_providers::RemoteTwin {
                id,
                folder: false,
                size_bytes: 9,
                modified_at: run.now(),
                content_hash: None,
            })
            .to_vec(),
    };
    let ready = |rule: &str, rules_are_read: bool| {
        let options = crate::path_filter::EventPathFilterOptions {
            post_user_rules: vec![rule.to_string()],
            ..Default::default()
        };
        let filter = SharedEventPathFilter::new(&run.device.watch_root, options);
        if rules_are_read {
            filter.rebuild_if_requested();
        }
        let (state_db, path) = (
            run.device.runtime().state_db(),
            run.device.local("src/notes.md"),
        );
        crate::runtime::is_ready_to_be_one(state_db, Some(&filter), &path, &twins).expect("ready")
    };
    assert_eq!(ready("*.log", true), Ready::Yes);
    assert_eq!(ready("*.md", true), Ready::Hidden);
    assert_eq!(ready("*.log", false), Ready::NotNow);
}

/// Two files with two texts: the question lists both, and each answer does what it says.
#[test]
fn each_answer_about_two_files_does_what_it_says() {
    let other = "own other text";
    for choice in ["keep-both", "keep-1", "keep-2", "skip"] {
        let mut run = with_notes();
        let [first, later] = a_second_file(&mut run, "src/notes.md", other);
        run.asks_for_a_scan();
        minutes(&mut run, 2);
        let (_, evidence, _) = the_question(&run).expect(choice);
        let twins = &evidence["twins"][0];
        assert_eq!(twins["name"], "notes.md");
        assert_eq!(twins["objects"][0]["id"], first.as_str());
        assert_eq!(twins["objects"][0]["sizeBytes"], TEXT.len());
        assert_eq!(twins["objects"][1]["sizeBytes"], other.len());
        assert_eq!(twins["objects"][1]["newName"], "notes (2).md");

        answers(&mut run, choice);
        minutes(&mut run, 5);
        run.asks_for_a_scan();
        minutes(&mut run, 5);
        let name = |run: &Run| text_here(run, "src/notes.md");
        let number = text_here(&run, "src/notes (2).md");
        let (one, two) = (Some(TEXT.to_string()), Some(other.to_string()));
        match choice {
            "keep-both" => {
                assert_eq!((name(&run), number), (one, two), "{choice}");
                assert!(lives(&run, &first) && lives(&run, &later));
            }
            "keep-1" => {
                assert_eq!((name(&run), number), (one, None), "{choice}");
                assert!(lives(&run, &first) && !lives(&run, &later));
            }
            "keep-2" => {
                assert_eq!((name(&run), number), (two, None), "{choice}");
                assert!(!lives(&run, &first) && lives(&run, &later));
            }
            _ => {
                assert_eq!((name(&run), number), (one, None), "{choice}");
                assert!(lives(&run, &first) && lives(&run, &later));
            }
        }
        assert_eq!(the_question(&run), None, "{choice}");
        if choice != "skip" {
            run.rest(choice);
            let (here, there) = run.both_sides();
            assert_eq!(here, there, "{choice}");
        }
    }
}

/// The user chose the second file, and somebody changed one of the two since the question, or
/// the one that stays is gone in that moment. Nothing goes then, and the question is a new one.
#[test]
fn an_answer_removes_nothing_that_changed_since_the_question() {
    for what in [
        "the first is written",
        "a third one comes",
        "the second goes meanwhile",
        "the second gets a name meanwhile",
    ] {
        let mut run = with_notes();
        let [first, later] = a_second_file(&mut run, "src/notes.md", "own other text");
        run.asks_for_a_scan();
        minutes(&mut run, 2);
        let request = format!("PATCH files/{first} into the trash");
        match what {
            "the first is written" => {
                run.drive.book().write(&first, b"own newer".to_vec());
                run.drive.book().other_makes(&first);
                answers(&mut run, "keep-2");
            }
            "a third one comes" => {
                a_second_file(&mut run, "src/notes.md", "own third text");
                answers(&mut run, "keep-2");
            }
            _ => {
                answers(&mut run, "keep-2");
                run.reaches(&request, None, 1_000);
                match what {
                    "the second goes meanwhile" => {
                        somebody_removes(&mut run, &later);
                    }
                    _ => somebody_gives_the_path(&mut run, &later, "src/mine.md"),
                }
            }
        }
        minutes(&mut run, 10);
        run.asks_for_a_scan();
        minutes(&mut run, 5);
        assert!(lives(&run, &first), "{what}: the first file stays");
        run.rest(what);
        let asked = the_question(&run).map(|(_, evidence, _)| {
            let objects = evidence["twins"][0]["objects"].as_array().expect("a list");
            objects.len()
        });
        let still = match what {
            "the first is written" => Some(2),
            "a third one comes" => Some(3),
            _ => None,
        };
        assert_eq!(asked, still, "{what}");
        let (here, there) = run.both_sides();
        assert_eq!(here == there, still.is_none(), "{what}: {here:?} {there:?}");
    }
}

/// The user chose the second file. The answer of the request that puts the first one into the trash
/// can be lost, the daemon can stop, and the first one can get another text in that moment.
/// Nothing that the user did not see goes, and a choice that went well is not asked again.
#[test]
fn a_choice_survives_a_lost_answer_and_a_stop() {
    for is_written in [false, true] {
        for end in ["no answer", "a stop"] {
            let case = format!("written {is_written}, {end}");
            let mut run = with_notes();
            let [first, later] = a_second_file(&mut run, "src/notes.md", "own other text");
            run.asks_for_a_scan();
            minutes(&mut run, 2);
            answers(&mut run, "keep-2");
            let request = format!("PATCH files/{first} into the trash");
            run.reaches(&request, None, 1_000);
            if is_written {
                let mut book = run.drive.book();
                book.write(&first, b"own newer".to_vec());
                book.other_makes(&first);
            }
            let ticket = run.waiting(&request);
            run.let_go(ticket, Fault::AnswerLost);
            if end == "a stop" {
                run.restart();
            }
            let timeline = a_timeline(&mut run);
            minutes(&mut run, 30);
            assert!(lives(&run, &later), "{case}: the chosen one stays");
            assert_eq!(lives(&run, &first), is_written, "{case}: {:#?}", run.told);
            let went = "moved another src/notes.md to the trash of the cloud: you chose the one \
                        that stays";
            let told = told_of_twins(&timeline);
            assert_eq!(told, [went][..usize::from(!is_written)], "{case}");
            assert_eq!(the_question(&run).is_some(), is_written, "{case}");
        }
    }
}

/// Several names of one folder are one question, and the newer file of each stays.
#[test]
fn the_newer_of_each_name_stays() {
    let mut run = with_notes();
    let notes = a_second_file(&mut run, "src/notes.md", "own newer notes");
    let main = a_second_file(&mut run, "src/main.rs", "own newer main");
    {
        // The first `main.rs` is the newer text of the two.
        let mut book = run.drive.book();
        book.write(&main[0], b"own newest main".to_vec());
        book.other_makes(&main[0]);
    }
    run.asks_for_a_scan();
    minutes(&mut run, 3);
    let (_, evidence, keys) = the_question(&run).expect("a question");
    assert_eq!(
        evidence["twins"].as_array().map(Vec::len),
        Some(2),
        "{evidence}"
    );
    assert_eq!(keys, ["keep-both", "keep-newest", "skip"]);
    answers(&mut run, "keep-newest");
    minutes(&mut run, 10);
    run.rest("the newer of each");
    assert_eq!(
        text_here(&run, "src/notes.md").as_deref(),
        Some("own newer notes")
    );
    assert_eq!(
        text_here(&run, "src/main.rs").as_deref(),
        Some("own newest main")
    );
    let live = [&notes[0], &notes[1], &main[0], &main[1]].map(|id| lives(&run, id));
    assert_eq!(live, [false, true, true, false]);
    let (here, there) = run.both_sides();
    assert_eq!(here, there);
}

/// Two folders of one name: the second one gets a number and comes down, and no answer removes
/// one of them.
#[test]
fn the_second_of_two_folders_gets_a_number() {
    let (mut run, first, second) = with_a_second_folder(SyncMode::TwoWay);
    let asked = the_question(&run);
    let (_, evidence, keys) = asked.unwrap_or_else(|| panic!("no question: {:#?}", run.told));
    assert_eq!(keys, ["keep-both", "skip"]);
    assert_eq!(evidence["twins"][0]["objects"][1]["newName"], "src (2)");
    answers(&mut run, "keep-both");
    minutes(&mut run, 20);
    run.rest("two names");
    assert_eq!(run.drive.book().path_of(&first).as_deref(), Some("src"));
    assert_eq!(
        run.drive.book().path_of(&second).as_deref(),
        Some("src (2)")
    );
    let (here, there) = run.both_sides();
    assert_eq!(here, there);
    assert_eq!(the_question(&run), None);
}

/// A mirror offers no answer that changes the cloud, and one that only pulls touches no equal
/// file there.
#[test]
fn a_mirror_changes_no_name_in_the_cloud() {
    for mode in [SyncMode::PullOnly, SyncMode::PushOnly] {
        let (mut run, ..) = with_a_second_folder(mode);
        // In `push-only` the folder that got the name has its own one back by now.
        if mode == SyncMode::PushOnly {
            a_second_file(&mut run, "notes.txt", "own other text");
            run.asks_for_a_scan();
            minutes(&mut run, 2);
        }
        let asked = the_question(&run);
        let (_, evidence, keys) = asked.unwrap_or_else(|| panic!("{mode:?}: {:#?}", run.told));
        assert_eq!(keys, ["skip"], "{mode:?}");
        assert_eq!(evidence["twins"][0]["objects"][1]["newName"], Value::Null);
    }
    // Two equal files are one in the end for a mirror that sends. One that only pulls touches
    // neither.
    for mode in [SyncMode::PullOnly, SyncMode::PushOnly] {
        let (mut run, ..) = with_a_second_folder(mode);
        let [first, later] = a_second_file(&mut run, "notes.txt", "");
        let text = run.drive.book().objects[&first].body.clone();
        run.drive.book().write(&later, text);
        run.asks_for_a_scan();
        minutes(&mut run, 30);
        assert!(lives(&run, &first), "{mode:?}");
        assert_eq!(lives(&run, &later), mode == SyncMode::PullOnly, "{mode:?}");
    }
}

/// The user removes a folder here that holds names in the cloud that no path can carry, one of
/// them two times. The folder stays there for them, and one question lists each of them, also
/// when the question about its names came first. When the folder holds the second file of a name
/// too, which nobody saw here, it comes back with that file, and the names are asked about.
#[test]
fn each_name_in_a_folder_that_the_user_removes_is_in_one_question() {
    use vapor_shared::constants::decision::{KIND_CLOUD_ONLY_FILES, KIND_FOLDER_NAMES};
    for (has_a_second_file, a_scan_comes_first) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let case = format!("a second file: {has_a_second_file}, a scan: {a_scan_comes_first}");
        let mut run = with_notes();
        let second = has_a_second_file
            .then(|| a_second_file(&mut run, "src/notes.md", "own other text")[1].clone());
        let odd = {
            let mut book = run.drive.book();
            let folder = book.at("src").expect("the folder");
            ["1/2.txt", "1/2.txt", "3/4.txt"].map(|name| {
                let text = b"own odd".to_vec();
                let id = book.make(&folder, name, false, text, BTreeMap::new());
                book.other_makes(&id);
                id
            })
        };
        if a_scan_comes_first {
            run.asks_for_a_scan();
            minutes(&mut run, 3);
            assert!(!open_questions(&run.device).is_empty(), "{case}");
        }
        run.step(Who::Here, &Step::Remove("src".to_string()));
        for moment in ["after the removal", "after a scan"] {
            minutes(&mut run, 5);
            let open = open_questions(&run.device);
            let (list, kind) = match has_a_second_file {
                false => ("objects", KIND_CLOUD_ONLY_FILES),
                true => ("names", KIND_FOLDER_NAMES),
            };
            assert_eq!(open.len(), 1, "{case}, {moment}: {:#?}", run.told);
            assert_eq!(open[0].kind, kind, "{case}, {moment}");
            let listed = open[0].evidence[list].as_array().expect("a list");
            let mut ids: Vec<_> = listed.iter().filter_map(|one| one["id"].as_str()).collect();
            let mut all: Vec<&str> = odd.iter().map(String::as_str).collect();
            ids.sort();
            all.sort();
            assert_eq!(ids, all, "{case}, {moment}");
            run.asks_for_a_scan();
        }
        let theirs = odd.iter().chain(&second);
        assert!(theirs.into_iter().all(|id| lives(&run, id)), "{case}");
    }
}
