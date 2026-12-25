//! Google Drive can make a move of this device after its answer was lost. The
//! feed then reports the move, and nobody else gave the file another name.

use super::*;

const OLD_TEXT: &[u8] = b"one licence";
const NEW_TEXT: &[u8] = b"the new text";

/// Who the tag on the object names.
#[derive(Clone, Copy, Debug, PartialEq)]
enum MovedBy {
    /// The move of this device whose answer was lost.
    ThisDevice,
    AnotherDevice,
    /// Somebody on the site of the cloud, which leaves the tag as it is.
    ThePersonAtTheSite,
}

/// How this device hears of the new name.
#[derive(Clone, Copy, Debug, PartialEq)]
enum HeardBy {
    /// The feed names the old path and the new one.
    MoveInFeed,
    /// The feed names the new path only: the provider does not know the object
    /// any more, as after a start.
    ChangeInFeed,
    /// The feed says nothing. A scan sees it.
    Scan,
}

fn device_whose_move_got_no_answer() -> (Device, Arc<TickWaker>) {
    device_with_a_copy_whose_move_got_no_answer("copy.txt")
}

/// An editor keeps the old text of `gone.txt` in `copy` and writes the file new,
/// so the file is away for a moment. The copy asks for its cloud object, and no
/// answer comes to that move. The save then goes into the object.
fn device_with_a_copy_whose_move_got_no_answer(copy: &str) -> (Device, Arc<TickWaker>) {
    let (mut device, waker) = device_with_an_open_move(copy);
    std::fs::write(device.local("gone.txt"), NEW_TEXT).expect("it is written new");
    let hash = vapor_providers::filesystem::hash_hex_of_bytes(NEW_TEXT);
    let copy_here = device.local(copy);
    tick_with_workers_until(&mut device, &waker, |device| {
        let state_db = device.runtime().state_db();
        let row = state_db.sync_index(&device.local("gone.txt"));
        // A second look at the file that waits would come after the move.
        let queued = state_db.list_queue_intents(16).expect("read");
        row.expect("read")
            .is_some_and(|row| row.content_hash == hash)
            && queued.iter().all(|intent| intent.path == copy_here)
            && device.runtime().staged_executor.snapshot().active_total == 0
    });
    device.cloud.book().no_answer_for_moves_to = None;
    assert!(!device.cloud.root.join(copy).exists(), "not moved yet");
    (device, waker)
}

/// Where `gone.txt` is while it is away.
fn aside(device: &Device) -> PathBuf {
    device.watch_root.with_file_name("aside.txt")
}

/// [`device_with_a_copy_whose_move_got_no_answer`], before the save.
fn device_with_an_open_move(copy: &str) -> (Device, Arc<TickWaker>) {
    let (mut device, waker, _) = device_with_a_licence();
    device.cloud.book().no_answer_for_moves_to = Some(copy.to_string());
    std::fs::rename(device.local("gone.txt"), aside(&device)).expect("it is away");
    let copy_here = device.local(copy);
    std::fs::create_dir_all(copy_here.parent().expect("a folder")).expect("its folder");
    std::fs::write(copy_here, OLD_TEXT).expect("the old text");
    tick_with_workers_until(&mut device, &waker, |device| {
        device.cloud.book().tag_with_no_answer.is_some()
    });
    // The feed comes before the next try of the copy.
    device.cloud.book().stat_fails_at = Some(copy.to_string());
    (device, waker)
}

/// The object of `gone.txt` gets the name `to` in the cloud.
fn the_object_moves(device: &Device, to: &str, by: MovedBy, heard_by: HeardBy) {
    let row = device
        .runtime()
        .state_db()
        .sync_index(&device.local("gone.txt"));
    let row = row.expect("read").expect("a row");
    let tag = match by {
        MovedBy::ThisDevice => device
            .cloud
            .book()
            .tag_with_no_answer
            .clone()
            .expect("a try"),
        MovedBy::AnotherDevice => {
            format!(
                "{}7-a0-t1",
                crate::executor::own_op_id_prefix("otherdev", "default")
            )
        }
        MovedBy::ThePersonAtTheSite => row.last_op_id.clone(),
    };
    device.cloud.rename_with_no_feed_entry("gone.txt", to);
    let native = vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host();
    vapor_providers::tags::OpIdTagStore::new(Arc::new(native))
        .write_op_id(&device.cloud.root.join(to), &tag)
        .expect("the tag of the move");
    match heard_by {
        HeardBy::MoveInFeed => device.cloud.announce_with("gone.txt", to, Some(&tag)),
        HeardBy::ChangeInFeed => device.cloud.announce_file_with(to, Some(&tag)),
        HeardBy::Scan => {}
    }
}

fn the_feed_is_read(device: &mut Device, waker: &TickWaker) {
    two_polls_end(device, waker);
    device.cloud.book().stat_fails_at = None;
}

fn two_polls_end(device: &mut Device, waker: &TickWaker) {
    let polling = device.cloud.book().polling.clone();
    let before = polling.passes();
    tick_with_workers_until(device, waker, |_| polling.passes() >= before + 2);
}

/// The device comes to rest, and once more after a scan. Both sides hold the same
/// files then, and nothing went to the trash.
fn what_both_sides_hold(device: &mut Device, waker: &TickWaker) -> Vec<(String, Vec<u8>)> {
    rest_and_scan(device, waker);
    let here = names_and_bodies(&device.watch_root);
    assert_eq!(here, names_and_bodies(&device.cloud.root));
    assert!(device.trash_is_empty(), "{here:?}");
    here
}

fn files(expected: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
    let file = |(name, text): &(&str, &[u8])| (name.to_string(), text.to_vec());
    expected.iter().map(file).collect()
}

/// The file keeps its name and its text. The old text stays too, under the name of
/// the copy or of a conflict copy of it, which starts with `copy`.
fn assert_the_file_and_the_copy_stay(
    device: &mut Device,
    waker: &TickWaker,
    copy: &str,
    case: &str,
) {
    let held = what_both_sides_hold(device, waker);
    let holds = |name: &str, text: &[u8]| {
        held.iter()
            .any(|(at, body)| at.starts_with(name) && body == text)
    };
    assert!(holds("gone.txt", NEW_TEXT), "{case}: {held:?}");
    assert!(holds(copy, OLD_TEXT), "{case}: {held:?}");
}

/// The feed reports the move before the copy looks at the cloud again. The file
/// that lost its object goes up again: nobody removed it.
#[test]
fn a_late_move_of_this_device_takes_no_file_away() {
    for (heard_by, restarts) in [
        (HeardBy::MoveInFeed, false),
        (HeardBy::MoveInFeed, true),
        (HeardBy::ChangeInFeed, true),
    ] {
        let (mut device, mut waker) = device_whose_move_got_no_answer();
        the_object_moves(&device, "copy.txt", MovedBy::ThisDevice, heard_by);
        if restarts {
            device.stop();
            device.start();
            waker = Arc::new(TickWaker::default());
            let runtime = &mut device.running().runtime;
            runtime.enable_transfer_workers(Some(waker.clone()));
        }
        the_feed_is_read(&mut device, &waker);
        let case = format!("{heard_by:?}, restarts: {restarts}");
        assert_the_file_and_the_copy_stay(&mut device, &waker, "copy", &case);
    }
}

/// The same, seen by a scan while the feed says nothing. With the copy in a folder,
/// the scan compares the place of the file first, where the cloud has nothing.
#[test]
fn a_scan_that_sees_a_late_move_of_this_device_takes_no_file_away() {
    for (copy, starts_with) in [("copy.txt", "copy"), ("in/copy.txt", "in/copy")] {
        let (mut device, waker) = device_with_a_copy_whose_move_got_no_answer(copy);
        the_object_moves(&device, copy, MovedBy::ThisDevice, HeardBy::Scan);
        ask_for_a_scan(&mut device);
        let root = device.watch_root.clone();
        tick_with_workers_until(&mut device, &waker, |device| {
            let queued = device
                .runtime()
                .state_db()
                .list_queue_intents(64)
                .expect("read");
            queued.iter().all(|intent| intent.path != root)
        });
        device.cloud.book().stat_fails_at = None;
        assert_the_file_and_the_copy_stay(&mut device, &waker, starts_with, copy);
    }
}

/// The user removed the copy before this device hears of the move, so its name is
/// free here. The file keeps its name. The object at the other name comes down as
/// a file of its own: nothing says that the user removed what it holds.
#[test]
fn a_late_move_of_this_device_gives_a_file_no_other_name() {
    for (heard_by, stops) in [
        (HeardBy::MoveInFeed, false),
        (HeardBy::Scan, false),
        (HeardBy::Scan, true),
    ] {
        let (mut device, mut waker) = device_whose_move_got_no_answer();
        if stops {
            device.stop();
        }
        std::fs::remove_file(device.local("copy.txt")).expect("the user removes the copy");
        if stops {
            // The scan of the start sees the object before any other work does.
            device.start();
            waker = Arc::new(TickWaker::default());
            let runtime = &mut device.running().runtime;
            runtime.enable_transfer_workers(Some(waker.clone()));
        }
        the_object_moves(&device, "copy.txt", MovedBy::ThisDevice, heard_by);
        the_feed_is_read(&mut device, &waker);
        assert_eq!(
            what_both_sides_hold(&mut device, &waker),
            files(&[
                ("copy.txt", NEW_TEXT),
                ("gone.txt", NEW_TEXT),
                ("stays.txt", b"stays"),
            ]),
            "{heard_by:?}, stops: {stops}"
        );
    }
}

/// Somebody else gives the file another name in the same moment. This device
/// follows, whether the tag is of another device or the one that the object had.
#[test]
fn a_rename_by_somebody_else_is_followed_while_a_move_has_no_answer() {
    for by in [MovedBy::AnotherDevice, MovedBy::ThePersonAtTheSite] {
        for heard_by in [HeardBy::MoveInFeed, HeardBy::ChangeInFeed, HeardBy::Scan] {
            let (mut device, waker) = device_whose_move_got_no_answer();
            the_object_moves(&device, "other.txt", by, heard_by);
            the_feed_is_read(&mut device, &waker);
            assert_eq!(
                what_both_sides_hold(&mut device, &waker),
                files(&[
                    ("copy.txt", OLD_TEXT),
                    ("other.txt", NEW_TEXT),
                    ("stays.txt", b"stays"),
                ]),
                "{by:?}, {heard_by:?}"
            );
        }
    }
}

/// Somebody else gives the file another name, and this device looks at the old name
/// before it hears of that. Nothing tells the rename from the late move then, so
/// the file goes up again, one time: a removal after that is followed.
#[test]
fn a_file_goes_up_again_one_time_for_an_open_move() {
    let (mut device, waker) = device_whose_move_got_no_answer();
    the_object_moves(&device, "other.txt", MovedBy::AnotherDevice, HeardBy::Scan);
    let look = (
        device.local("gone.txt"),
        PendingIntentKind::Upload,
        timestamp_ms(device.now_ms),
    );
    let state_db = device.running().runtime.state_db_mut();
    state_db
        .enqueue_intents_coalesced(&[look], crate::safeguards::IntentSource::Fresh)
        .expect("queue a look");
    the_feed_is_read(&mut device, &waker);
    assert_eq!(
        what_both_sides_hold(&mut device, &waker),
        files(&[
            ("copy.txt", OLD_TEXT),
            ("gone.txt", NEW_TEXT),
            ("other.txt", NEW_TEXT),
            ("stays.txt", b"stays"),
        ])
    );

    let open = device.runtime().state_db().any_move_asked().expect("read");
    assert!(open, "the move is still on record");
    device.cloud.remove("gone.txt");
    rest_and_scan(&mut device, &waker);
    let left = files(&[
        ("copy.txt", OLD_TEXT),
        ("other.txt", NEW_TEXT),
        ("stays.txt", b"stays"),
    ]);
    assert_eq!(names_and_bodies(&device.watch_root), left);
    assert_eq!(names_and_bodies(&device.cloud.root), left);
}

/// The feed reports the move before its answer is here. The answer decides: the
/// copy has the object, and the file goes up as a new one.
#[test]
fn a_move_that_the_feed_reports_before_its_answer_is_settled_by_the_answer() {
    let (mut device, waker, _) = device_with_a_licence();
    let answer = OpenAtTheEnd(device.cloud.book().landed.clone());
    answer.hold();
    let before = answer.passes();
    std::fs::remove_file(device.local("gone.txt")).expect("it is away");
    std::fs::write(device.local("copy.txt"), OLD_TEXT).expect("the old text");
    tick_with_workers_until(&mut device, &waker, |_| answer.passes() > before);
    std::fs::write(device.local("gone.txt"), NEW_TEXT).expect("it is written new");
    let copy = device.cloud.root.join("copy.txt");
    let native = vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host();
    let tag = vapor_providers::tags::OpIdTagStore::new(Arc::new(native)).read_op_id(&copy);
    {
        // The object keeps its id with its new name.
        let mut book = device.cloud.book();
        book.rekey("gone.txt", "copy.txt");
    }
    device
        .cloud
        .announce_with("gone.txt", "copy.txt", tag.as_deref());
    the_feed_is_read(&mut device, &waker);
    answer.release();
    assert_eq!(
        what_both_sides_hold(&mut device, &waker),
        files(&[
            ("copy.txt", OLD_TEXT),
            ("gone.txt", NEW_TEXT),
            ("stays.txt", b"stays"),
        ])
    );
}

/// When the answer of the save comes, after the late move and the feed that
/// reports it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum AnswerComes {
    BeforeTheCopyLooks,
    /// The same, and the user removed the copy, so its name is free here.
    BeforeANewFileComesDown,
    AfterTheCopyLooked,
    AfterTheFeedNamedTheObjectAgain,
}

/// The save is in the object, and its answer comes last. It says that the file is
/// in sync, and the cloud has nothing at its name.
#[test]
fn an_upload_whose_answer_comes_after_the_late_move_takes_no_file_away() {
    for comes in [
        AnswerComes::BeforeTheCopyLooks,
        AnswerComes::BeforeANewFileComesDown,
        AnswerComes::AfterTheCopyLooked,
        AnswerComes::AfterTheFeedNamedTheObjectAgain,
    ] {
        let (mut device, waker) = device_with_an_open_move("copy.txt");
        let (file, copy) = (device.local("gone.txt"), device.local("copy.txt"));
        let answer = OpenAtTheEnd(device.cloud.book().landed.clone());
        answer.hold();
        let before = answer.passes();
        std::fs::write(&file, NEW_TEXT).expect("it is written new");
        tick_with_workers_until(&mut device, &waker, |_| answer.passes() > before);
        let saved = std::fs::read(device.cloud.root.join("gone.txt")).expect("the object");
        assert_eq!(saved, NEW_TEXT, "the save is in the object");
        device.cloud.book().no_answer_for_moves_to = None;
        if comes == AnswerComes::BeforeANewFileComesDown {
            std::fs::remove_file(&copy).expect("the user removes the copy");
        }

        let (to, by) = ("copy.txt", MovedBy::ThisDevice);
        the_object_moves(&device, to, by, HeardBy::MoveInFeed);
        two_polls_end(&mut device, &waker);
        let has_the_object = |device: &Device, path: &Path| {
            let row = device.runtime().state_db().sync_index(path).expect("read");
            row.is_some_and(|row| row.remote_id.is_some())
        };
        if matches!(
            comes,
            AnswerComes::AfterTheCopyLooked | AnswerComes::AfterTheFeedNamedTheObjectAgain
        ) {
            device.cloud.book().stat_fails_at = None;
            tick_with_workers_until(&mut device, &waker, |device| has_the_object(device, &copy));
        }
        if comes == AnswerComes::AfterTheFeedNamedTheObjectAgain {
            let tag = device.cloud.book().tag_with_no_answer.clone();
            device.cloud.announce_file_with("copy.txt", tag.as_deref());
            two_polls_end(&mut device, &waker);
        }
        answer.release();
        if device.cloud.book().stat_fails_at.is_some() {
            tick_with_workers_until(&mut device, &waker, |device| has_the_object(device, &file));
            device.cloud.book().stat_fails_at = None;
        }

        let held = what_both_sides_hold(&mut device, &waker);
        let holds = |name: &str, text: &[u8]| {
            held.iter()
                .any(|(at, body)| at.starts_with(name) && body == text)
        };
        assert!(holds("gone.txt", NEW_TEXT), "{comes:?}: {held:?}");
        let copy_stays = holds("copy", OLD_TEXT);
        assert!(
            copy_stays || comes == AnswerComes::BeforeANewFileComesDown,
            "{comes:?}: {held:?}"
        );
    }
}

/// The daemon stops with a move on its way: the request did not go out yet, or the
/// cloud made the move and the answer did not come. The file comes back as it was,
/// so it looks like the one of its row. The record is on the disk, so the start
/// knows the move.
#[test]
fn a_stop_with_a_move_on_its_way_takes_no_file_away() {
    for made_before_the_stop in [false, true] {
        let (mut device, _) = device_with_an_open_move("copy.txt");
        if made_before_the_stop {
            the_object_moves(
                &device,
                "copy.txt",
                MovedBy::ThisDevice,
                HeardBy::MoveInFeed,
            );
        }
        let open = device.runtime().state_db().any_move_asked().expect("read");
        assert!(open, "made before the stop: {made_before_the_stop}");
        device.stop();
        std::fs::rename(aside(&device), device.local("gone.txt")).expect("it is back");
        device.cloud.book().no_answer_for_moves_to = None;
        device.start();
        let waker = Arc::new(TickWaker::default());
        let runtime = &mut device.running().runtime;
        runtime.enable_transfer_workers(Some(waker.clone()));
        if !made_before_the_stop {
            the_object_moves(
                &device,
                "copy.txt",
                MovedBy::ThisDevice,
                HeardBy::MoveInFeed,
            );
        }
        the_feed_is_read(&mut device, &waker);
        assert_eq!(
            what_both_sides_hold(&mut device, &waker),
            files(&[
                ("copy.txt", OLD_TEXT),
                ("gone.txt", OLD_TEXT),
                ("stays.txt", b"stays"),
            ]),
            "made before the stop: {made_before_the_stop}"
        );
    }
}

/// The daemon gives up the move while its job runs, so nobody reads the answer. The
/// file comes back as it was, and the copy goes, so no work waits for the move. The
/// device sleeps for a day, and a scan finds the object at the old name. The job goes
/// on and gets no answer, and the request lands late.
#[test]
fn a_move_that_the_daemon_gave_up_takes_no_name_away() {
    for gives_up in GivesUp::EACH {
        let (mut device, waker, _) = device_with_a_licence();
        device.cloud.book().no_answer_for_moves_to = Some("copy.txt".to_string());
        let moving = OpenAtTheEnd(device.cloud.book().moving.clone());
        moving.hold();
        std::fs::rename(device.local("gone.txt"), aside(&device)).expect("it is away");
        std::fs::write(device.local("copy.txt"), OLD_TEXT).expect("the old text");
        tick_with_workers_until(&mut device, &waker, |_| moving.passes() > 0);
        std::fs::rename(aside(&device), device.local("gone.txt")).expect("it is back");
        std::fs::remove_file(device.local("copy.txt")).expect("the copy goes");
        gives_up.its_work(&mut device, &waker);
        nothing_is_queued(&mut device, &waker);
        device.now_ms += 25 * 60 * 60 * 1_000;
        ask_for_a_scan(&mut device);
        nothing_is_queued(&mut device, &waker);
        moving.release();
        rest_and_scan(&mut device, &waker);
        the_object_moves(
            &device,
            "copy.txt",
            MovedBy::ThisDevice,
            HeardBy::MoveInFeed,
        );
        assert_eq!(
            what_both_sides_hold(&mut device, &waker),
            files(&[
                ("copy.txt", OLD_TEXT),
                ("gone.txt", OLD_TEXT),
                ("stays.txt", b"stays"),
            ]),
            "{gives_up:?}"
        );
    }
}

/// The request of the move hangs. The feed reports the move in that time, and the
/// answer is lost after that. The feed does not say it again. The op-id at the new
/// name shows that the move was made, so nothing has to wait for the answer: the
/// file keeps its name, also when the name of the copy is free here.
#[test]
fn a_move_that_the_feed_reports_before_its_answer_is_lost_takes_no_file_away() {
    for copy_is_removed in [false, true] {
        let (mut device, waker, _) = device_with_a_licence();
        let answer = {
            let mut book = device.cloud.book();
            book.names_own_moves = true;
            book.next_move = Some(MoveFault::MadeAndTheAnswerLost);
            OpenAtTheEnd(book.in_the_feed.clone())
        };
        answer.hold();
        std::fs::rename(device.local("gone.txt"), aside(&device)).expect("it is away");
        std::fs::write(device.local("copy.txt"), OLD_TEXT).expect("the old text");
        tick_with_workers_until(&mut device, &waker, |_| answer.passes() > 0);
        std::fs::rename(aside(&device), device.local("gone.txt")).expect("it is back");
        if copy_is_removed {
            std::fs::remove_file(device.local("copy.txt")).expect("the user removes the copy");
        }
        two_polls_end(&mut device, &waker);
        answer.release();
        assert_eq!(
            what_both_sides_hold(&mut device, &waker),
            files(&[
                ("copy.txt", OLD_TEXT),
                ("gone.txt", OLD_TEXT),
                ("stays.txt", b"stays"),
            ]),
            "copy removed: {copy_is_removed}"
        );
    }
}

/// The user removes the file under its new name while its move is on its way. The
/// removal reaches the cloud, and nothing comes back.
#[test]
fn a_removal_while_a_move_is_on_its_way_ends_in_the_cloud() {
    let (mut device, waker, request) = device_with_a_licence();
    request.hold();
    let before = request.passes();
    std::fs::rename(device.local("gone.txt"), device.local("copy.txt")).expect("a rename");
    tick_with_workers_until(&mut device, &waker, |_| request.passes() > before);
    std::fs::remove_file(device.local("copy.txt")).expect("the user removes it");
    for _ in 0..10 {
        device.tick(1_000);
    }
    request.release();
    assert_eq!(
        what_both_sides_hold(&mut device, &waker),
        files(&[("stays.txt", b"stays")])
    );
}

/// The user takes a new name back while the move for it is on its way. The feed
/// reports the move before its answer is here. One file stays, under its old name.
#[test]
fn a_name_that_the_user_takes_back_before_the_answer_leaves_one_file() {
    let (mut device, waker, _) = device_with_a_licence();
    let answer = OpenAtTheEnd(device.cloud.book().landed.clone());
    answer.hold();
    let before = answer.passes();
    let (file, copy) = (device.local("gone.txt"), device.local("copy.txt"));
    std::fs::rename(&file, &copy).expect("a new name");
    tick_with_workers_until(&mut device, &waker, |_| answer.passes() > before);
    std::fs::rename(&copy, &file).expect("the old name again");
    let made = device.cloud.root.join("copy.txt");
    let native = vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host();
    let tag = vapor_providers::tags::OpIdTagStore::new(Arc::new(native)).read_op_id(&made);
    device.cloud.book().rekey("gone.txt", "copy.txt");
    device
        .cloud
        .announce_with("gone.txt", "copy.txt", tag.as_deref());
    the_feed_is_read(&mut device, &waker);
    answer.release();
    assert_eq!(
        what_both_sides_hold(&mut device, &waker),
        files(&[("gone.txt", OLD_TEXT), ("stays.txt", b"stays")])
    );
}

/// The answer of a move ends its record, before any feed or scan says something.
/// With no answer, the feed or a scan that finds the object where its row is ends
/// it.
#[test]
fn a_move_that_landed_leaves_no_record() {
    let has_a_record =
        |device: &Device| device.runtime().state_db().any_move_asked().expect("read");
    for answer_is_lost in [false, true] {
        let (mut device, waker, _) = device_with_a_licence();
        let feed = OpenAtTheEnd(device.cloud.book().polling.clone());
        if answer_is_lost {
            device.cloud.book().next_move = Some(MoveFault::MadeAndTheAnswerLost);
        } else {
            feed.hold();
        }
        std::fs::rename(device.local("gone.txt"), device.local("copy.txt")).expect("a rename");
        if !answer_is_lost {
            tick_with_workers_until(&mut device, &waker, |device| device.has_row("copy.txt"));
            assert!(!has_a_record(&device), "the answer is here");
            feed.release();
        }
        assert_eq!(
            what_both_sides_hold(&mut device, &waker),
            files(&[("copy.txt", OLD_TEXT), ("stays.txt", b"stays")]),
            "answer lost: {answer_is_lost}"
        );
        assert!(!has_a_record(&device), "answer lost: {answer_is_lost}");
    }
}

/// What has to hold before a file goes up again for a late move of its object.
#[test]
fn each_sign_of_a_late_move_counts() {
    type Change = fn(&Path, &mut DurableStateDb);
    let nothing: Change = |_, _| {};
    let cases: [(&str, &str, &str, Change, bool); 8] = [
        ("a late move", "id-1", "op-move", nothing, true),
        (
            "the op-id of another device",
            "id-1",
            "op-other",
            nothing,
            false,
        ),
        (
            "an object that nobody asked for",
            "id-2",
            "op-move",
            nothing,
            false,
        ),
        (
            "the op-id of the row",
            "id-1",
            "op-move",
            |file, state_db| {
                state_db
                    .set_sync_index(file, "hash", 1, None, None, "op-move", timestamp_ms(3))
                    .and_then(|_| state_db.set_sync_index_remote_id(file, "id-1"))
                    .expect("a row");
            },
            false,
        ),
        (
            "a move for this file",
            "id-1",
            "op-move",
            |file, state_db| {
                let other = file.with_file_name("other.txt");
                state_db
                    .end_move_asked("id-1", "op-move")
                    .and_then(|()| {
                        let (paths, now) = ((other.as_path(), file), timestamp_ms(3));
                        state_db.record_move_asked("id-1", "op-move", paths, now)
                    })
                    .expect("the record");
            },
            false,
        ),
        (
            "no file at the old name",
            "id-1",
            "op-move",
            |file, _| std::fs::remove_file(file).expect("it left"),
            false,
        ),
        (
            "a rule hides the old name",
            "id-1",
            "op-move",
            |file, _| {
                let rules = file.with_file_name(".vaporignore");
                std::fs::write(rules, "file.txt\n").expect("a rule");
            },
            false,
        ),
        (
            "the row waits for a move that the cloud is owed",
            "id-1",
            "op-move",
            |file, state_db| {
                let carry = crate::state_db::NameCarry {
                    new: file.with_file_name("moved.txt"),
                    rows_at: file.to_path_buf(),
                    cloud_at: file.to_path_buf(),
                };
                state_db
                    .record_name_carry(&carry, timestamp_ms(3))
                    .expect("the owed move");
            },
            false,
        ),
    ];
    let mut wrong = Vec::new();
    for (case, id, op_id, change, goes_up) in cases {
        let folder = TempDir::new().expect("a folder");
        let root = folder.path().join("sync");
        std::fs::create_dir(&root).expect("the sync folder");
        let root = vapor_shared::paths::canonicalize(&root).expect("its path");
        let (file, copy) = (root.join("file.txt"), root.join("copy.txt"));
        std::fs::write(&file, NEW_TEXT).expect("a file");
        let mut state_db =
            DurableStateDb::open(folder.path().join("vapor.sqlite")).expect("a database");
        state_db
            .set_sync_index(&file, "hash", 1, None, None, "op-save", timestamp_ms(1))
            .and_then(|_| state_db.set_sync_index_remote_id(&file, "id-1"))
            .expect("a row");
        state_db
            .record_move_asked("id-1", "op-move", (&file, &copy), timestamp_ms(2))
            .expect("the record");
        change(&file, &mut state_db);
        let filter = crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
            &root,
            crate::path_filter::EventPathFilterOptions::default(),
        );

        let sent = crate::executor::send_again_after_a_late_move(
            &mut state_db,
            Some(&filter),
            (Some(id), Some(op_id)),
            &copy,
            timestamp_ms(4),
        );

        let row = state_db.sync_index(&file).expect("read");
        let queued = state_db.queued_kinds_at(&file).expect("read");
        let went_up = row.is_none() && queued == [PendingIntentKind::Upload];
        if sent.expect("no database error") != goes_up || went_up != goes_up {
            wrong.push((case, row.is_some(), queued));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}
