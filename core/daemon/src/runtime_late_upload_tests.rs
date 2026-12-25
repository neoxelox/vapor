//! Google Drive can make an upload of this device after the device gave it up. A
//! newer save is up by then, and the object holds the older one again.

use super::*;

const OLD_SAVE: &[u8] = b"a save that got no answer";
const NEW_SAVE: &[u8] = b"the newer save";
const LAST_SAVE: &[u8] = b"one more save";
const THEIR_SAVE: &[u8] = b"a save of another device";

/// What happens between the newer save and the late one.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    Nothing,
    /// The user saves once more. The late upload lands before that save goes up.
    ThisDeviceSaves,
    TheFileGetsAnotherName,
    ItsFolderGetsAnotherName,
    TheFileIsRemoved,
    /// The same while no daemon runs, so a scan finds it.
    TheFileIsRemovedAfterAStop,
    /// Another device saves the file, and that version is here.
    AnotherDeviceSaves,
    TheDaemonStartsAgain,
}

/// How this device hears of the late upload.
#[derive(Clone, Copy, Debug, PartialEq)]
enum HeardBy {
    Feed,
    Scan,
}

fn synced_device() -> Device {
    let files: &[(&str, &[u8])] = &[("in/note.txt", b"first"), ("in/stays.txt", b"stays")];
    let mut device = Device::synced(SyncMode::TwoWay, files);
    device.cloud.book().lists_hashes = true;
    device.start();
    device.converge();
    device.scan();
    device
}

/// The user saves the file. The upload gets no answer, and the cloud has it in hand.
fn a_save_gets_no_answer(device: &mut Device, body: &[u8]) {
    let before = device.cloud.book().late_uploads.len();
    device.cloud.book().makes_an_upload_late_to = Some("in/note.txt".to_string());
    std::fs::write(device.local("in/note.txt"), body).expect("the old save");
    crate::test_wait::until("the save is on its way", || {
        device.tick(250);
        device.cloud.book().late_uploads.len() > before
    });
}

/// A synced file whose old save got no answer. The newer save is up.
fn device_with_a_save_on_its_way() -> Device {
    let mut device = synced_device();
    a_save_gets_no_answer(&mut device, OLD_SAVE);
    std::fs::write(device.local("in/note.txt"), NEW_SAVE).expect("the newer save");
    device.converge();
    assert_eq!(in_the_cloud(&device, "in/note.txt"), NEW_SAVE);
    device
}

fn in_the_cloud(device: &Device, name: &str) -> Vec<u8> {
    std::fs::read(device.cloud.root.join(name)).unwrap_or_default()
}

fn the_tag_of_the_late_save(device: &Device) -> String {
    let book = device.cloud.book();
    book.late_uploads.last().expect("one in hand").op_id.clone()
}

fn the_late_save_lands(device: &mut Device, heard_by: HeardBy) {
    let op_id = the_tag_of_the_late_save(device);
    let place = device.cloud.a_late_upload_lands();
    if let (Some(place), HeardBy::Feed) = (place, heard_by) {
        device.cloud.announce_file_with(&place, Some(&op_id));
    }
}

/// The newest text that the file has, and its name, or `None` when the user
/// removed it.
fn make(device: &mut Device, then: Then) -> Option<(&'static str, &'static [u8])> {
    let note = device.local("in/note.txt");
    let mut last = Some(("in/note.txt", NEW_SAVE));
    match then {
        Then::Nothing => {}
        Then::ThisDeviceSaves => {
            std::fs::write(&note, LAST_SAVE).expect("a save");
            last = Some(("in/note.txt", LAST_SAVE));
        }
        Then::TheFileGetsAnotherName => {
            std::fs::rename(&note, device.local("in/other.txt")).expect("rename");
            device.converge_in_steps_of(1_000);
            last = Some(("in/other.txt", NEW_SAVE));
        }
        Then::ItsFolderGetsAnotherName => {
            std::fs::rename(device.local("in"), device.local("trip")).expect("rename");
            device.converge_in_steps_of(1_000);
            last = Some(("trip/note.txt", NEW_SAVE));
        }
        Then::TheFileIsRemoved => {
            std::fs::remove_file(&note).expect("removal");
            last = None;
        }
        Then::TheFileIsRemovedAfterAStop => {
            device.stop();
            std::fs::remove_file(&note).expect("removal");
            last = None;
        }
        Then::AnotherDeviceSaves => {
            device.cloud.create("in/note.txt", THEIR_SAVE);
            device.converge();
            assert_eq!(std::fs::read(&note).expect("the file"), THEIR_SAVE);
            last = Some(("in/note.txt", THEIR_SAVE));
        }
        Then::TheDaemonStartsAgain => {
            device.stop();
            device.start();
            device.converge();
        }
    }
    last
}

/// The device comes to rest, and once more after a scan. The file has its newest
/// text on both sides, and no copy of an older one is next to it.
fn the_newest_text_is_on_both_sides(device: &mut Device, last: Option<(&str, &[u8])>, case: &str) {
    device.converge_in_steps_of(1_000);
    device.scan();
    device.converge();
    both_sides_hold(device, last, case);
}

fn both_sides_hold(device: &Device, last: Option<(&str, &[u8])>, case: &str) {
    let here = names_and_bodies(&device.watch_root);
    let text = |files: &[(String, Vec<u8>)]| {
        let name =
            |(name, body): &(String, Vec<u8>)| format!("{name}: {}", String::from_utf8_lossy(body));
        files.iter().map(name).collect::<Vec<_>>()
    };
    let folder = last.map_or("in", |(name, _)| name.split('/').next().expect("folder"));
    let mut expected = vec![(format!("{folder}/stays.txt"), b"stays".to_vec())];
    expected.extend(last.map(|(name, body)| (name.to_string(), body.to_vec())));
    expected.sort();
    assert_eq!(text(&here), text(&expected), "{case}: on this device");
    let there = names_and_bodies(&device.cloud.root);
    assert_eq!(text(&there), text(&expected), "{case}: in the cloud");
}

#[test]
fn an_old_save_that_lands_late_never_goes_over_a_newer_one() {
    let mut red = Vec::new();
    for then in [
        Then::Nothing,
        Then::ThisDeviceSaves,
        Then::TheFileGetsAnotherName,
        Then::ItsFolderGetsAnotherName,
        Then::TheFileIsRemoved,
        Then::TheFileIsRemovedAfterAStop,
        Then::AnotherDeviceSaves,
        Then::TheDaemonStartsAgain,
    ] {
        for heard_by in [HeardBy::Feed, HeardBy::Scan] {
            let case = format!("{then:?}, {heard_by:?}");
            let ends = std::panic::catch_unwind(|| {
                let mut device = device_with_a_save_on_its_way();
                let last = make(&mut device, then);
                the_late_save_lands(&mut device, heard_by);
                if device.running.is_none() {
                    device.start();
                }
                the_newest_text_is_on_both_sides(&mut device, last, &case);
            });
            if let Err(panic) = ends {
                let what = panic.downcast_ref::<String>().cloned();
                red.push(what.unwrap_or_else(|| case.clone()));
            }
        }
    }
    assert!(red.is_empty(), "{} red:\n{}", red.len(), red.join("\n"));
}

/// Two saves in a row got no answer. Each of them lands later, the newer one first.
#[test]
fn two_old_saves_that_land_late_both_go() {
    let mut device = synced_device();
    a_save_gets_no_answer(&mut device, b"the oldest save");
    a_save_gets_no_answer(&mut device, OLD_SAVE);
    std::fs::write(device.local("in/note.txt"), NEW_SAVE).expect("the newer save");
    device.converge();
    for case in ["the first one", "the second one"] {
        the_late_save_lands(&mut device, HeardBy::Feed);
        the_newest_text_is_on_both_sides(&mut device, Some(("in/note.txt", NEW_SAVE)), case);
    }
}

/// The late save meets the newer one on its way: before the cloud has that one, or
/// after that and before its answer is here.
#[test]
fn an_old_save_that_lands_while_the_newer_one_goes_up_does_not_stay() {
    for the_newer_one_is_in in [false, true] {
        let case = format!("the newer one is in the cloud: {the_newer_one_is_in}");
        let mut device = synced_device();
        let waker = Arc::new(TickWaker::default());
        let runtime = &mut device.running().runtime;
        runtime.enable_transfer_workers(Some(waker.clone()));
        a_save_gets_no_answer(&mut device, OLD_SAVE);
        let gate = match the_newer_one_is_in {
            true => device.cloud.book().landed.clone(),
            false => device.cloud.book().uploading.clone(),
        };
        let gate = OpenAtTheEnd(gate);
        gate.hold();
        let before = gate.passes();
        std::fs::write(device.local("in/note.txt"), NEW_SAVE).expect("the newer save");
        tick_with_workers_until(&mut device, &waker, |_| gate.passes() > before);
        the_late_save_lands(&mut device, HeardBy::Feed);
        gate.release();
        rest_and_scan(&mut device, &waker);
        both_sides_hold(&device, Some(("in/note.txt", NEW_SAVE)), &case);
    }
}

/// Another device saved the file, and the late save went over that version before it
/// was here, or while its download waited for a place. The newest save of this
/// device goes back up, or the file leaves the cloud when the user removed it. The
/// provider hears of the late write, with the version that it was to replace here:
/// so it finds the one of the other device, and keeps it.
#[test]
fn a_version_of_another_device_under_a_late_save_is_told_to_the_provider() {
    for (a_download_waits, is_removed) in [(false, false), (true, false), (false, true)] {
        let case = format!("a download waits: {a_download_waits}, removed: {is_removed}");
        let mut device = device_with_a_save_on_its_way();
        let waker = Arc::new(TickWaker::default());
        let runtime = &mut device.running().runtime;
        runtime.enable_transfer_workers(Some(waker.clone()));
        device.cloud.create("in/note.txt", THEIR_SAVE);
        let begins = OpenAtTheEnd(device.cloud.book().download_begins.clone());
        if a_download_waits {
            begins.hold();
            let before = begins.passes();
            tick_with_workers_until(&mut device, &waker, |_| begins.passes() > before);
        }
        let tag = the_tag_of_the_late_save(&device);
        device.cloud.book().told_of_writes.clear();
        the_late_save_lands(&mut device, HeardBy::Feed);
        if is_removed {
            std::fs::remove_file(device.local("in/note.txt")).expect("removal");
        }
        begins.release();
        rest_and_scan(&mut device, &waker);
        let last = (!is_removed).then_some(("in/note.txt", NEW_SAVE));
        both_sides_hold(&device, last, &case);
        let hash = vapor_providers::filesystem::hash_hex_of_bytes;
        let told = (hash(NEW_SAVE), hash(OLD_SAVE), tag);
        let all = device.cloud.book().told_of_writes.clone();
        assert!(all.contains(&told), "{case}: {all:?}");
        assert!(device.cloud.book().told_with_a_time.contains(&told.2));
    }
}

/// A setting goes on, off, and on again. This device gave the first "on" up and saved
/// "off", and another device saves "on" on purpose. The content is the one of the
/// upload with no answer, and it is the newest save.
#[test]
fn the_same_text_that_another_device_saves_on_purpose_comes_down() {
    // An upload of another device has its own tag. A program that writes into the
    // object leaves the tag of the newer save.
    for tag in [Some("op-of-another-device"), None] {
        let mut device = device_with_a_save_on_its_way();
        device.cloud.create("in/note.txt", OLD_SAVE);
        if let Some(tag) = tag {
            let native = vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host();
            vapor_providers::tags::OpIdTagStore::new(Arc::new(native))
                .write_op_id(&device.cloud.root.join("in/note.txt"), tag)
                .expect("the tag of the other device");
            device.cloud.announce_file_with("in/note.txt", Some(tag));
        }
        let last = Some(("in/note.txt", OLD_SAVE));
        the_newest_text_is_on_both_sides(&mut device, last, &format!("{tag:?}"));
    }
}

/// A mirror of this device removes what another device saved, and a copy of it would
/// be one more thing to remove.
#[test]
fn a_mirror_tells_the_provider_of_no_late_save_before_a_deletion() {
    for (sync_mode, is_told) in [(SyncMode::TwoWay, true), (SyncMode::PushOnly, false)] {
        let files: &[(&str, &[u8])] = &[("in/note.txt", NEW_SAVE), ("in/stays.txt", b"stays")];
        let mut device = Device::synced(sync_mode, files);
        // As Google Drive does.
        device.cloud.book().lists_hashes = true;
        device.start();
        device.converge();
        let note = device.local("in/note.txt");
        let row = device.runtime().state_db().sync_index(&note);
        let row = row.expect("read").expect("a row");
        // A write of this device that no row names.
        let tag = format!("{}-lost", row.last_op_id);
        device.cloud.create("in/note.txt", OLD_SAVE);
        let native = vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host();
        vapor_providers::tags::OpIdTagStore::new(Arc::new(native))
            .write_op_id(&device.cloud.root.join("in/note.txt"), &tag)
            .expect("the tag");
        device.cloud.book().feed.clear();
        device.cloud.book().told_of_writes.clear();
        std::fs::remove_file(&note).expect("removal");
        device.converge();
        let told = device.cloud.book().told_of_writes.clone();
        let is_it = told.iter().any(|(_, _, op_id)| *op_id == tag);
        assert_eq!(is_it, is_told, "{sync_mode:?}: {told:?}");
    }
}

/// An answer ends the record of its upload. Else the saves of one hour would push the
/// one out that the cloud still has in hand.
#[test]
fn a_save_that_got_its_answer_leaves_no_record() {
    let device = device_with_a_save_on_its_way();
    let state_db = device.runtime().state_db();
    let row = state_db.sync_index(&device.local("in/note.txt"));
    let row = row.expect("read").expect("a row");
    let id = row.remote_id.expect("an id");
    let is_on_record = |op_id: &str| {
        let asked = state_db.upload_asked(&id, op_id);
        asked.expect("read").is_some()
    };
    assert!(is_on_record(&the_tag_of_the_late_save(&device)));
    assert!(!is_on_record(&row.last_op_id));
}

/// Nobody ever tells what became of an upload with no answer. A scan a day later sees
/// that the object holds the newer save, so the record ends.
#[test]
fn a_scan_a_day_later_ends_the_record_of_a_save() {
    let mut device = device_with_a_save_on_its_way();
    let has_a_record = |device: &Device| {
        device
            .runtime()
            .state_db()
            .any_upload_asked()
            .expect("read")
    };
    device.scan();
    assert!(has_a_record(&device), "the cloud can still make it");
    device.tick(25 * 60 * 60 * 1_000);
    device.scan();
    assert!(!has_a_record(&device), "the cloud makes it no more");
}

/// The lid closes in the middle of a save. The device sleeps for a day, and a scan
/// finds the object as its row says. Then the last part goes out and gets no answer,
/// and the cloud makes it late, over a newer save. The scan ended nothing: the save
/// was out still.
#[test]
fn a_save_that_goes_out_after_a_sleep_goes_over_no_newer_one() {
    let mut device = synced_device();
    let waker = Arc::new(TickWaker::default());
    (device.running().runtime).enable_transfer_workers(Some(waker.clone()));
    let sends = OpenAtTheEnd(device.cloud.book().uploading.clone());
    sends.hold();
    let passes = sends.passes();
    device.cloud.book().makes_an_upload_late_to = Some("in/note.txt".to_string());
    std::fs::write(device.local("in/note.txt"), OLD_SAVE).expect("the old save");
    tick_with_workers_until(&mut device, &waker, |_| sends.passes() > passes);

    let listings = |device: &Device| device.cloud.book().listings.get("in").copied();
    let before = listings(&device);
    device.now_ms += 25 * 60 * 60 * 1_000;
    ask_for_a_scan(&mut device);
    tick_with_workers_until(&mut device, &waker, |device| listings(device) > before);
    for _ in 0..4 {
        device.tick(1_000);
        waker.wait_timeout(Duration::from_millis(20));
    }
    sends.release();
    tick_with_workers_until(&mut device, &waker, |device| {
        !device.cloud.book().late_uploads.is_empty()
    });
    std::fs::write(device.local("in/note.txt"), NEW_SAVE).expect("the newer save");
    rest_with_workers(&mut device, &waker, "the newer save is up");
    assert_eq!(in_the_cloud(&device, "in/note.txt"), NEW_SAVE);
    the_late_save_lands(&mut device, HeardBy::Feed);
    rest_with_workers(&mut device, &waker, "the late save landed");
    ask_for_a_scan(&mut device);
    rest_with_workers(&mut device, &waker, "after a scan");
    both_sides_hold(&device, Some(("in/note.txt", NEW_SAVE)), "a sleep");
}

/// Another Mac that got the data of this one has the same device id, and so the same
/// kind of tag. What it saves is no late save of this device: only the record says
/// that, and never the tag.
#[test]
fn a_save_with_a_tag_of_this_device_and_no_record_comes_down() {
    let mut device = device_with_a_save_on_its_way();
    let tag = the_tag_of_the_late_save(&device);
    let note = device.local("in/note.txt");
    let state_db = device.running().runtime.state_db_mut();
    let row = state_db.sync_index(&note).expect("read").expect("a row");
    let id = row.remote_id.expect("an id");
    state_db.end_upload_asked(&id, &tag).expect("no record");
    the_late_save_lands(&mut device, HeardBy::Feed);
    the_newest_text_is_on_both_sides(&mut device, Some(("in/note.txt", OLD_SAVE)), "no record");
}
