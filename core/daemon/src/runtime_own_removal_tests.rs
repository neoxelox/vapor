//! This device asks the cloud to remove an object, and never hears the outcome: the
//! answer was lost, or the daemon stopped. The file can be back here by then.
//! Nobody else removed it, so it stays.

use super::*;

/// The files of these tests. `in/sub/a.txt` is the one that the user removes and
/// puts back.
const FILES: &[(&str, &[u8])] = &[
    ("in/sub/a.txt", b"the one"),
    ("in/sub/b.txt", b"next to it"),
    ("in/x.txt", b"another folder"),
];
const FILE: &str = "in/sub/a.txt";
const HOUR_MS: u64 = 60 * 60 * 1_000;

/// A device with these files on both sides, and the id that the cloud has for the
/// file that goes.
fn synced_device() -> (Device, String) {
    let device = device_at_rest(false);
    let id = device.cloud.book().ids.get(FILE).cloned();
    (device, id.expect("an id"))
}

fn device_at_rest(without_ids: bool) -> Device {
    let mut device = Device::synced_on(SyncMode::TwoWay, FILES, without_ids);
    device.start();
    device.converge();
    device
}

/// Where the file is while it is away, with its time.
fn aside(device: &Device) -> PathBuf {
    device.watch_root.with_file_name("aside.txt")
}

fn takes_it_away(device: &Device) {
    std::fs::rename(device.local(FILE), aside(device)).expect("the user removes it");
}

fn puts_it_back(device: &Device) {
    std::fs::rename(aside(device), device.local(FILE)).expect("the user puts it back");
}

/// Ticks one second at a time until the cloud made the removal. How many it took.
/// Its answer is read by the next tick.
fn ticks_until_it_is_made(device: &mut Device) -> usize {
    for tick in 1..200 {
        device.tick(1_000);
        if device.cloud.book().deletes > 0 {
            return tick;
        }
    }
    panic!("the removal never went out");
}

/// The files of both sides at rest, as names and texts. Nothing went to the trash.
fn at_rest(device: &mut Device, case: &str) -> Vec<(String, String)> {
    device.converge_in_steps_of(1_000);
    device.converge();
    device.scan();
    the_same_on_both_sides(device, case)
}

/// [`at_rest`] for a device with worker threads.
fn at_rest_with_workers(
    device: &mut Device,
    waker: &TickWaker,
    case: &str,
) -> Vec<(String, String)> {
    rest_with_workers(device, waker, case);
    ask_for_a_scan(device);
    rest_with_workers(device, waker, case);
    the_same_on_both_sides(device, case)
}

fn the_same_on_both_sides(device: &Device, case: &str) -> Vec<(String, String)> {
    let here = names_and_bodies(&device.watch_root);
    assert_eq!(here, names_and_bodies(&device.cloud.root), "{case}");
    assert!(device.trash_is_empty(), "{case}: {here:?}");
    let text = |body: Vec<u8>| String::from_utf8(body).expect("text");
    here.into_iter()
        .map(|(name, body)| (name, text(body)))
        .collect()
}

fn named(files: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut files: Vec<_> = (files.iter())
        .map(|(name, body)| (name.to_string(), body.to_string()))
        .collect();
    files.sort();
    files
}

/// The answer of the removal is lost, and the file is back before the removal is
/// tried again. Its folder can have another name by then: it moves as one, and the
/// removal that waited leaves the queue. Nothing else says that this device made it.
#[test]
fn a_file_whose_removal_got_no_answer_stays() {
    for (the_folder_moves, the_feed_tells) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let case = format!("moves: {the_folder_moves}, the feed tells: {the_feed_tells}");
        let (mut device, id) = synced_device();
        device.cloud.book().next_delete_answer_is_lost = true;
        takes_it_away(&device);
        ticks_until_it_is_made(&mut device);
        puts_it_back(&device);
        let folder = if the_folder_moves {
            "in/kept"
        } else {
            "in/sub"
        };
        std::fs::rename(device.local("in/sub"), device.local(folder)).expect("a new name");
        if the_feed_tells {
            (device.cloud).announce_removal(FILE, Some(id), device.cloud.now());
        }
        // No scan is needed for the file to go up again.
        device.converge_in_steps_of(1_000);
        let file = format!("{folder}/a.txt");
        assert!(
            device.cloud.root.join(&file).exists(),
            "{case}: no scan yet"
        );
        let files = at_rest(&mut device, &case);
        let wanted = [
            (file.as_str(), "the one"),
            (&format!("{folder}/b.txt"), "next to it"),
            ("in/x.txt", "another folder"),
        ];
        assert_eq!(files, named(&wanted), "{case}");
    }
}

/// How the removal that lands late meets the way back of its object. The provider
/// takes a version that nobody compared out of the trash.
#[derive(Clone, Copy, Debug, PartialEq)]
enum WayBack {
    /// It never comes back, as on a cloud that keeps no check.
    None,
    BeforeThisDeviceHears,
    /// This device sent the file up again, so the object comes back as a copy.
    AfterTheNewObject,
}

/// The request of the removal is on its way for some seconds. In that time another
/// device saves the file, and this one drops its removal and brings the new version
/// down. Then the removal lands on the new version. Nobody removed that one. This
/// device can sleep for some days before it hears of that, from the feed or by the
/// scan that is due then.
#[test]
fn a_removal_that_lands_on_a_newer_version_takes_no_file_away() {
    const NEWER: &str = "a newer version";
    for (way_back, the_feed_tells, hours) in [
        (WayBack::None, false, 72),
        (WayBack::None, true, 72),
        (WayBack::BeforeThisDeviceHears, true, 0),
        (WayBack::AfterTheNewObject, true, 0),
    ] {
        let case = format!("{way_back:?}, the feed tells: {the_feed_tells}, after {hours} h");
        let (mut device, id) = synced_device();
        device.cloud.book().next_delete_fails = true;
        takes_it_away(&device);
        for _ in 0..200 {
            device.tick(1_000);
            if device.cloud.book().delete_requests > 0 {
                break;
            }
        }
        std::fs::write(device.cloud.root.join(FILE), NEWER).expect("a save");
        device.cloud.announce_file(FILE);
        device.converge_in_steps_of(1_000);
        let here = std::fs::read_to_string(device.local(FILE));
        assert_eq!(here.expect("it came down"), NEWER, "{case}");

        if the_feed_tells {
            device.cloud.remove(FILE);
        } else {
            device.cloud.remove_with_no_feed_entry(FILE);
        }
        device.now_ms += hours * HOUR_MS;
        let puts_back = |device: &Device, name: &str| {
            std::fs::write(device.cloud.root.join(name), NEWER).expect("the object");
            (device.cloud.book().ids).insert(name.to_string(), id.clone());
            device.cloud.announce_file(name);
        };
        let copy = "in/sub/a~conflict-replaced-1.txt";
        match way_back {
            WayBack::None => {}
            WayBack::BeforeThisDeviceHears => puts_back(&device, FILE),
            WayBack::AfterTheNewObject => {
                device.converge_in_steps_of(1_000);
                assert!(device.cloud.root.join(FILE).exists(), "{case}: sent again");
                puts_back(&device, copy);
            }
        }
        let files = at_rest(&mut device, &case);
        let mut wanted = vec![
            (FILE, NEWER),
            ("in/sub/b.txt", "next to it"),
            ("in/x.txt", "another folder"),
        ];
        if way_back == WayBack::AfterTheNewObject {
            wanted.push((copy, NEWER));
        }
        assert_eq!(files, named(&wanted), "{case}");
    }
}

/// Where the daemon stops, and with that never hears of the outcome.
#[derive(Clone, Copy, Debug, PartialEq)]
enum StopsAfter {
    /// The tick that planned the removal is not saved, so nothing went out.
    Plan,
    Request,
    /// The answer is here, and the tick that read it is not saved.
    Answer,
    /// It goes on, and the answer is lost.
    Never,
}

/// The daemon stops at a point of the removal, or loses the answer, and the user
/// puts the file back. Another device can have made a new file of that name. The stop
/// can take some days, and then the scan of the start is late. A cloud with no id for
/// its files keeps no record, and both files stay there too. It loses no answer.
#[test]
fn a_file_that_comes_back_after_a_removal_with_no_known_outcome_stays() {
    let ticks = [false, true].map(|without_ids| {
        let mut device = device_at_rest(without_ids);
        takes_it_away(&device);
        ticks_until_it_is_made(&mut device)
    });
    // Where it stops and for how many hours, whether there is a new one, and whether
    // the cloud has no ids. After the plan the object is still there, so no new one
    // takes its name.
    for (stops, hours, a_new_one, without_ids) in [
        (StopsAfter::Plan, 0, false, false),
        (StopsAfter::Request, 0, false, false),
        (StopsAfter::Request, 72, true, false),
        (StopsAfter::Answer, 0, true, false),
        (StopsAfter::Never, 0, true, false),
        (StopsAfter::Request, 0, false, true),
        (StopsAfter::Request, 0, true, true),
    ] {
        let case =
            format!("{stops:?} for {hours} h, a new one: {a_new_one}, no ids: {without_ids}");
        let mut device = device_at_rest(without_ids);
        device.cloud.book().next_delete_answer_is_lost = stops == StopsAfter::Never;
        takes_it_away(&device);
        for _ in 1..ticks[usize::from(without_ids)] {
            device.tick(1_000);
        }
        if stops == StopsAfter::Plan {
            device.tick_that_is_not_saved(1_000);
        } else {
            device.tick(1_000);
        }
        if stops == StopsAfter::Answer {
            device.tick_that_is_not_saved(1_000);
        }
        let made = usize::from(stops != StopsAfter::Plan);
        assert_eq!(device.cloud.book().deletes, made, "{case}");
        if stops != StopsAfter::Never {
            device.stop();
        }
        puts_it_back(&device);
        if a_new_one {
            device.cloud.create(FILE, b"of another device");
        }
        if stops != StopsAfter::Never {
            device.now_ms += hours * HOUR_MS;
            device.start();
        }
        let files = at_rest(&mut device, &case);
        let mut texts: Vec<&str> = (files.iter())
            .filter(|(name, _)| name.starts_with("in/sub/a"))
            .map(|(_, body)| body.as_str())
            .collect();
        texts.sort_unstable();
        let wanted: &[&str] = match a_new_one {
            true => &["of another device", "the one"],
            false => &["the one"],
        };
        assert_eq!(texts, wanted, "{case}: {files:?}");
        assert_eq!(files.len(), 2 + wanted.len(), "{case}: {files:?}");
    }
}

/// A device as [`synced_device`] makes it, with worker threads.
fn device_with_workers() -> (Device, Arc<TickWaker>) {
    let (mut device, _) = synced_device();
    let waker = Arc::new(TickWaker::default());
    (device.running().runtime).enable_transfer_workers(Some(waker.clone()));
    (device, waker)
}

/// The answer of the removal is slow. The file is back by then, and it has another
/// name, or its folder has, by an act here or by another device. The move of the
/// folder waits for the answer, and the file goes up as a new one.
#[test]
fn a_file_with_another_path_at_the_answer_of_its_removal_stays() {
    for (from, to, file, by_another_device, ticks_before_the_answer) in [
        ("in/sub", "in/kept", "in/kept/a.txt", false, 0),
        ("in/sub", "in/kept", "in/kept/a.txt", false, 8),
        ("in/sub", "in/kept", "in/kept/a.txt", true, 8),
        (FILE, "in/sub/c.txt", "in/sub/c.txt", false, 8),
    ] {
        let case = format!(
            "{file}, by another device: {by_another_device}, {ticks_before_the_answer} ticks"
        );
        let (mut device, waker) = device_with_workers();
        let deleted = OpenAtTheEnd(device.cloud.book().deleted.clone());
        deleted.hold();
        takes_it_away(&device);
        tick_with_workers_until(&mut device, &waker, |_| deleted.passes() > 0);
        puts_it_back(&device);
        if by_another_device {
            device.cloud.rename(from, to);
        } else {
            the_user_renames(&device.local(from), &device.local(to));
        }
        for _ in 0..ticks_before_the_answer {
            device.tick(1_000);
            waker.wait_for_a_worker(Duration::from_millis(20));
        }
        deleted.release();
        rest_with_workers(&mut device, &waker, &case);
        assert!(device.cloud.root.join(file).exists(), "{case}: no scan yet");
        let files = at_rest_with_workers(&mut device, &waker, &case);
        let next_to_it = file.replace("a.txt", "b.txt").replace("c.txt", "b.txt");
        let wanted = [
            (file, "the one"),
            (&next_to_it, "next to it"),
            ("in/x.txt", "another folder"),
        ];
        assert_eq!(files, named(&wanted), "{case}");
    }
}

/// The next try of the removal finds a newer version of another device and brings it
/// down. The late removal lands on that version, and the feed tells of it while no
/// row has the object.
#[test]
fn a_newer_version_that_comes_down_as_the_removal_lands_stays() {
    const NEWER: &str = "a newer version";
    let (mut device, waker) = device_with_workers();
    device.cloud.book().next_delete_fails = true;
    takes_it_away(&device);
    tick_with_workers_until(&mut device, &waker, |device| {
        device.cloud.book().delete_requests > 0
    });
    let downloaded = OpenAtTheEnd(device.cloud.book().downloaded.clone());
    downloaded.hold();
    std::fs::write(device.cloud.root.join(FILE), NEWER).expect("a save");
    tick_with_workers_until(&mut device, &waker, |_| downloaded.passes() > 0);
    assert!(!device.has_row(FILE));
    device.cloud.remove(FILE);
    for _ in 0..20 {
        device.tick(1_000);
        waker.wait_for_a_worker(Duration::from_millis(20));
    }
    downloaded.release();
    let files = at_rest_with_workers(&mut device, &waker, "a newer version");
    let wanted = [
        (FILE, NEWER),
        ("in/sub/b.txt", "next to it"),
        ("in/x.txt", "another folder"),
    ];
    assert_eq!(files, named(&wanted));
}

/// The device sleeps for a day after the record of the removal, and before its
/// request goes out. The file comes back, and a scan finds the object still there.
/// Then the request lands. The record counts its day from the request, also when the
/// device slept in the middle of a tick, which read its time before that.
#[test]
fn a_removal_that_goes_out_after_a_sleep_takes_no_file_away() {
    for sleeps_in_a_tick in [false, true] {
        goes_out_after_a_sleep(sleeps_in_a_tick);
    }
}

fn goes_out_after_a_sleep(sleeps_in_a_tick: bool) {
    let (mut device, waker) = device_with_workers();
    device.cloud.book().next_delete_fails = true;
    let deleting = OpenAtTheEnd(device.cloud.book().deleting.clone());
    deleting.hold();
    takes_it_away(&device);
    tick_with_workers_until(&mut device, &waker, |_| deleting.passes() > 0);
    puts_it_back(&device);
    if sleeps_in_a_tick {
        let two_days = Duration::from_millis(48 * HOUR_MS);
        device.running().clock.advance_system(two_days);
        deleting.release();
        nothing_is_queued(&mut device, &waker);
        device.now_ms += 48 * HOUR_MS;
    } else {
        device.now_ms += 25 * HOUR_MS;
        deleting.release();
    }
    at_rest_with_workers(&mut device, &waker, "before it lands");
    device.cloud.remove(FILE);
    let case = format!("after it landed, a sleep in a tick: {sleeps_in_a_tick}");
    let files = at_rest_with_workers(&mut device, &waker, &case);
    let wanted = [
        (FILE, "the one"),
        ("in/sub/b.txt", "next to it"),
        ("in/x.txt", "another folder"),
    ];
    assert_eq!(files, named(&wanted), "{case}");
}

/// The daemon gives up the removal while its job runs, so nobody reads the answer.
/// The file comes back, the device sleeps for a day, and a scan finds the object
/// still there. The job goes on and gets no answer, and the request lands late.
#[test]
fn a_removal_that_the_daemon_gave_up_takes_no_file_away() {
    for gives_up in GivesUp::EACH {
        let case = format!("{gives_up:?}");
        let (mut device, waker) = device_with_workers();
        device.cloud.book().next_delete_fails = true;
        let deleting = OpenAtTheEnd(device.cloud.book().deleting.clone());
        deleting.hold();
        takes_it_away(&device);
        tick_with_workers_until(&mut device, &waker, |_| deleting.passes() > 0);
        puts_it_back(&device);
        gives_up.its_work(&mut device, &waker);
        nothing_is_queued(&mut device, &waker);
        device.now_ms += 25 * HOUR_MS;
        ask_for_a_scan(&mut device);
        nothing_is_queued(&mut device, &waker);
        deleting.release();
        at_rest_with_workers(&mut device, &waker, &case);
        device.cloud.remove(FILE);
        let files = at_rest_with_workers(&mut device, &waker, &case);
        let wanted = [
            (FILE, "the one"),
            ("in/sub/b.txt", "next to it"),
            ("in/x.txt", "another folder"),
        ];
        assert_eq!(files, named(&wanted), "{case}");
    }
}

/// Another device removes the whole folder while the removal has no answer. The
/// other files follow it, and the file that nobody else removed stays.
#[test]
fn a_removed_folder_takes_no_file_along_whose_removal_got_no_answer() {
    let (mut device, _) = synced_device();
    device.cloud.book().next_delete_answer_is_lost = true;
    takes_it_away(&device);
    ticks_until_it_is_made(&mut device);
    puts_it_back(&device);
    device.cloud.remove_folder("in/sub");
    device.converge_in_steps_of(1_000);
    device.converge();
    device.scan();
    let wanted = ["in/sub/a.txt", "in/x.txt"];
    assert_eq!(files_under(&device.watch_root), wanted);
    assert_eq!(files_under(&device.cloud.root), wanted);
}

/// Another device makes a file with the same content and time under another name.
/// This device removed the old object itself, so nobody renamed the file.
#[test]
fn a_file_whose_removal_got_no_answer_takes_no_name_of_a_new_file() {
    let (mut device, _) = synced_device();
    let time = std::fs::metadata(device.cloud.root.join(FILE)).and_then(|file| file.modified());
    device.cloud.book().next_delete_answer_is_lost = true;
    takes_it_away(&device);
    ticks_until_it_is_made(&mut device);
    puts_it_back(&device);
    let new = device.cloud.root.join("in/new.txt");
    std::fs::write(&new, b"the one").expect("a new file");
    let file = std::fs::File::options().write(true).open(&new);
    file.and_then(|file| file.set_modified(time.expect("its time")))
        .expect("the same time");
    device.cloud.announce_file("in/new.txt");
    let files = at_rest(&mut device, "a copy");
    let mut wanted = named(&[("in/new.txt", "the one")]);
    wanted.extend(named(&[
        ("in/sub/a.txt", "the one"),
        ("in/sub/b.txt", "next to it"),
        ("in/x.txt", "another folder"),
    ]));
    assert_eq!(files, wanted);
}

/// Another file of [`FILES`], with the text of the one that goes.
const TWIN: &str = "in/twin.txt";
/// The name that it has for a moment. No ignore rule hides it.
const BETWEEN: &str = "in/twin-moves.txt";

/// The user did `act` at [`FILE`], and each look of the daemon at the object there fails
/// for some seconds. In that time another device gives its own equal file that name, by
/// way of a name that this device never had, and the feed tells of the last step. Only
/// from the feed can a row have the id of that object by then.
fn after_an_equal_file_took_the_name(act: impl FnOnce(&mut Device)) -> Device {
    let files = [FILES, &[(TWIN, b"the one".as_slice())]].concat();
    let mut device = Device::synced_on(SyncMode::TwoWay, &files, false);
    device.start();
    device.converge();
    act(&mut device);
    device.cloud.book().stat_fails_at = Some(FILE.to_string());
    device.cloud.rename_with_no_feed_entry(TWIN, BETWEEN);
    device.cloud.rename_with_no_feed_entry(BETWEEN, FILE);
    // With the hash of the content, as Google Drive gives it.
    device.cloud.announce_with(BETWEEN, FILE, Some("op-twin"));
    for _ in 0..40 {
        device.tick(250);
    }
    let state_db = device.runtime().state_db();
    let row = (state_db.sync_index(&device.local(FILE))).expect("read");
    if let Some(row) = row {
        let its_object = device.cloud.book().ids.get(FILE).cloned();
        assert_eq!(row.remote_id, its_object, "the feed came in time");
    } else {
        // The object waits to come down, because each look at it fails.
        let queued = (state_db.queued_kinds_at(&device.local(FILE))).expect("read");
        let comes_down = queued.contains(&PendingIntentKind::Download);
        assert!(comes_down, "the feed came in time: {queued:?}");
    }
    device.cloud.book().stat_fails_at = None;
    device.converge_in_steps_of(250);
    device.scan();
    device
}

/// The files of both sides, which are the same, as names and texts.
fn on_both_sides(device: &Device) -> Vec<(String, String)> {
    let here = names_and_bodies(&device.watch_root);
    assert_eq!(here, names_and_bodies(&device.cloud.root));
    let text = |body: Vec<u8>| String::from_utf8(body).expect("text");
    here.into_iter()
        .map(|(name, body)| (name, text(body)))
        .collect()
}

/// The answer of a removal was lost, and the user makes a new file at the name. The row
/// there is of the file that went, so it does not take the object that comes: an edit on
/// the word of that row would go over the file of the other device. Both stay.
#[test]
fn a_new_file_stays_next_to_an_equal_one_that_another_device_moved_there() {
    let act = |device: &mut Device| {
        device.cloud.book().next_delete_answer_is_lost = true;
        takes_it_away(device);
        ticks_until_it_is_made(device);
        std::fs::write(device.local(FILE), "a new text").expect("a new file");
    };
    let device = after_an_equal_file_took_the_name(act);
    let files = on_both_sides(&device);
    let mut texts: Vec<&str> = files.iter().map(|(_, body)| body.as_str()).collect();
    texts.sort_unstable();
    let wanted = ["a new text", "another folder", "next to it", "the one"];
    assert_eq!(texts, wanted, "{files:?}");
    assert!(
        files.contains(&(FILE.to_string(), "the one".to_string())),
        "{files:?}"
    );
}

/// The same, and no removal went out: the user saved the file in its place, or took it
/// away and made it again at once. The other device put its object in the place of the
/// old one, so the row takes that object, and the edit goes over it with no copy.
#[test]
fn an_edit_goes_over_an_equal_object_when_no_removal_went_out() {
    for makes_it_again in [false, true] {
        let act = |device: &mut Device| {
            if makes_it_again {
                takes_it_away(device);
                device.tick(250);
            }
            std::fs::write(device.local(FILE), "a new text").expect("the user writes");
        };
        let device = after_an_equal_file_took_the_name(act);
        assert_eq!(device.cloud.book().delete_requests, 0, "{makes_it_again}");
        let wanted = [
            (FILE, "a new text"),
            ("in/sub/b.txt", "next to it"),
            ("in/x.txt", "another folder"),
        ];
        assert_eq!(on_both_sides(&device), named(&wanted), "{makes_it_again}");
    }
}

/// The record changes nothing else. A program that saves by a removal and a new
/// file makes no copy, also when the removal gets no answer. And a removal by
/// another device is followed as soon as this one knows the end of its own.
#[test]
fn a_save_makes_no_copy_and_a_removal_by_another_device_is_followed() {
    for answer_is_lost in [false, true] {
        let case = format!("the answer is lost: {answer_is_lost}");
        let (mut device, _) = synced_device();
        device.cloud.book().next_delete_answer_is_lost = answer_is_lost;
        takes_it_away(&device);
        ticks_until_it_is_made(&mut device);
        std::fs::write(device.local(FILE), b"saved again").expect("a save");
        let files = at_rest(&mut device, &case);
        let wanted = [
            ("in/sub/a.txt", "saved again"),
            ("in/sub/b.txt", "next to it"),
            ("in/x.txt", "another folder"),
        ];
        assert_eq!(files, named(&wanted), "{case}");

        device.cloud.remove(FILE);
        device.converge();
        device.scan();
        let left = ["in/sub/b.txt", "in/x.txt"];
        assert_eq!(files_under(&device.watch_root), left, "{case}");
        assert_eq!(files_under(&device.cloud.root), left, "{case}");
    }
}

/// The removal did not land, and a scan a day later finds the object at its place.
/// Nothing of this device is on its way any more, so the record ends, and a removal
/// by another device is followed. So it is when the daemon stopped with the removal
/// out.
#[test]
fn a_scan_a_day_after_a_removal_ends_its_record() {
    for the_daemon_stops in [false, true] {
        a_scan_ends_the_record(the_daemon_stops);
    }
}

fn a_scan_ends_the_record(the_daemon_stops: bool) {
    let (mut device, _) = synced_device();
    device.cloud.book().next_delete_fails = true;
    takes_it_away(&device);
    for _ in 0..200 {
        device.tick(1_000);
        if device.cloud.book().delete_requests > 0 {
            break;
        }
    }
    if the_daemon_stops {
        device.stop();
        device.start();
    }
    std::fs::write(device.cloud.root.join(FILE), "a newer version").expect("a save");
    device.cloud.announce_file(FILE);
    at_rest(&mut device, "it came down");
    let is_open =
        |device: &Device| (device.runtime().state_db().any_removal_asked()).expect("read");
    assert!(is_open(&device), "a scan on the same day");
    device.now_ms += 25 * HOUR_MS;
    at_rest(&mut device, "a day later");
    assert!(!is_open(&device));

    device.cloud.remove(FILE);
    device.converge();
    let left = ["in/sub/b.txt", "in/x.txt"];
    assert_eq!(files_under(&device.watch_root), left);
}

/// The files of both sides at rest. What this device removed went to no trash.
fn names_at_rest(device: &mut Device) -> Vec<String> {
    device.converge_in_steps_of(1_000);
    device.converge();
    device.scan();
    on_both_sides(device)
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// The user removes a file here, and another device puts an equal one of its own at the
/// name before this device hears of it. Nobody removed that one, so it comes down.
/// Nothing goes to the cloud for it, so no device can send it back and forth, and the
/// next removal takes it. When this device had heard of it, the first removal does.
#[test]
fn a_removal_takes_an_equal_file_of_another_device_once_this_one_knows_it() {
    let others = ["in/sub/b.txt", "in/x.txt"];
    for known in [false, true] {
        let (mut device, first) = synced_device();
        let uploads = device.cloud.book().uploads;
        if !known {
            takes_it_away(&device);
        }
        device.cloud.remove(FILE);
        std::fs::write(device.cloud.root.join(FILE), "the one").expect("an equal file");
        // With the hash of the content, as Google Drive gives it.
        device.cloud.announce_file_with(FILE, Some("op-other"));
        let second = device.cloud.book().ids.get(FILE).cloned();
        assert_ne!(second, Some(first), "{known}");
        if known {
            device.converge();
        } else {
            let names = names_at_rest(&mut device);
            assert_eq!(names, [FILE, others[0], others[1]], "it comes down");
            assert_eq!(device.cloud.book().delete_requests, 0);
        }
        let row = device.runtime().state_db().sync_index(&device.local(FILE));
        let row = row.expect("read").expect("a row");
        assert_eq!(row.remote_id, second, "{known}");
        takes_it_away(&device);
        assert_eq!(names_at_rest(&mut device), others, "{known}");
        let book = device.cloud.book();
        assert_eq!((book.uploads, book.deletes), (uploads, 1), "{known}");
    }
}

/// The user removes a file, and at that moment another device gives it another name. It
/// comes down there with its object, while the removal of the old name still waits. Then
/// a third device puts an equal file at the old name. The removal has nothing to take.
#[test]
fn a_removal_that_waits_at_a_name_that_the_object_left_takes_no_file_there() {
    const MOVED: &str = "in/moved.txt";
    let (mut device, id) = synced_device();
    device.cloud.book().stat_fails_at = Some(FILE.to_string());
    takes_it_away(&device);
    device.tick(250);
    device.cloud.rename(FILE, MOVED);
    let row_of = |device: &Device, name: &str| {
        let row = device.runtime().state_db().sync_index(&device.local(name));
        row.expect("read")
    };
    let mut came = false;
    for _ in 0..400 {
        device.tick(1_000);
        came = row_of(&device, MOVED).is_some_and(|row| row.remote_id.as_ref() == Some(&id));
        if came {
            break;
        }
    }
    let waits = (device.runtime().state_db()).deletion_is_queued(&device.local(FILE));
    let waits = waits.expect("read");
    std::fs::write(device.cloud.root.join(FILE), "the one").expect("an equal file");
    device.cloud.announce_file_with(FILE, Some("op-other"));
    device.cloud.book().stat_fails_at = None;
    let names = names_at_rest(&mut device);
    assert!(came && waits, "came {came}, waits {waits}");
    assert_eq!(names, ["in/moved.txt", FILE, "in/sub/b.txt", "in/x.txt"]);
}

/// The feed names an object that this device sent: a new file, and an edit. The daemon
/// started again since, so only the row knows it. The row has the id of its object, so
/// nothing is planned, and the cloud gets no request for the file.
#[test]
fn the_word_of_the_feed_about_an_own_upload_plans_nothing() {
    const NEW: &str = "in/own.txt";
    let (mut device, _) = synced_device();
    std::fs::write(device.local(NEW), "a new file").expect("the user writes");
    std::fs::write(device.local(FILE), "an edit").expect("the user saves");
    device.converge();
    for name in [NEW, FILE] {
        let row = device.runtime().state_db().sync_index(&device.local(name));
        let row = row.expect("read").expect("a row");
        let its_object = device.cloud.book().ids.get(name).cloned();
        assert_eq!(row.remote_id, its_object, "{name}");
    }
    device.stop();
    device.start();
    device.converge();
    for name in [NEW, FILE] {
        let looks = |device: &Device| device.cloud.book().stats.get(name).copied();
        let before = looks(&device);
        device
            .cloud
            .announce_file_with(name, Some("op-of-the-upload"));
        device.converge();
        assert!(!device.runtime().remote_poller.more_changes_expected());
        assert_eq!(looks(&device), before, "{name}");
    }
}

/// This device sends an edit, and right after it another device puts an equal file in its
/// place. The feed names the bytes of our own write and another object. The row takes
/// the id of that one, so a removal here takes it.
#[test]
fn an_equal_object_right_after_an_own_write_is_no_echo_of_it() {
    let (mut device, first) = synced_device();
    let uploads = device.cloud.book().uploads;
    std::fs::write(device.local(FILE), "an edit").expect("the user saves");
    for _ in 0..200 {
        device.tick(250);
        if device.cloud.book().uploads > uploads {
            break;
        }
    }
    device.tick(250);
    device.cloud.remove_with_no_feed_entry(FILE);
    std::fs::write(device.cloud.root.join(FILE), "an edit").expect("an equal file");
    device.cloud.announce_file_with(FILE, Some("op-other"));
    let second = device.cloud.book().ids.get(FILE).cloned();
    assert!(second.is_some() && second != Some(first));
    for _ in 0..40 {
        device.tick(250);
    }
    let row = device.runtime().state_db().sync_index(&device.local(FILE));
    assert_eq!(row.expect("read").expect("a row").remote_id, second);
}
