//! A synced folder that became a file on this device, while the cloud
//! adds or removes a file one or more levels under that folder. A path
//! under a file names no item here: nothing fails, nothing waits on the
//! path, and the question about the file decides what comes down.

use super::*;
use crate::type_mismatch::{OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD, OPTION_PREFER_LOCAL};

/// A device that synced [`TOP_TREE`], whose user put a file in the
/// place of the folder `Top`.
fn device_with_a_file_at_top() -> Device {
    let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
    device.start();
    device.converge();
    std::fs::remove_dir_all(device.local("Top")).expect("the folder goes");
    std::fs::write(device.local("Top"), b"a file now").expect("a file in its place");
    device
}

/// Another device removes the folder at `path` from the cloud, with
/// nothing in the feed yet. The id that the folder had, for the one
/// entry that [`announce_one_removal`] gives.
fn remove_cloud_folder(device: &Device, path: &str) -> Option<String> {
    std::fs::remove_dir_all(device.cloud.root.join(path)).expect("cloud folder delete");
    let mut book = device.cloud.book();
    let id = (!book.without_ids).then(|| book.id_of(path));
    book.forget(path);
    id
}

/// The feed has one entry for the folder that left `path`, and none for
/// what it held.
fn announce_one_removal(device: &Device, path: &str, id: Option<String>) {
    device
        .cloud
        .announce_removal(path, id, timestamp_ms(device.now_ms));
}

/// The time that the cloud has for the file at `path`.
fn cloud_time(device: &Device, path: &str) -> SystemTime {
    std::fs::metadata(device.cloud.root.join(path))
        .and_then(|metadata| metadata.modified())
        .expect("time")
}

/// Another device removes the file `Top` from the cloud and puts the
/// folder back, with the file at `path` as it was: the same bytes and
/// the same time, as a restore from the trash of the cloud gives.
fn put_the_cloud_folder_back(device: &Device, path: &str, body: &[u8], modified_at: SystemTime) {
    device
        .cloud
        .remove_seen_at("Top", timestamp_ms(device.now_ms));
    let cloud_file = device.cloud.root.join(path);
    std::fs::create_dir_all(cloud_file.parent().expect("folder")).expect("cloud folder");
    device.cloud.announce_folder("Top");
    std::fs::write(&cloud_file, body).expect("cloud file");
    std::fs::File::options()
        .write(true)
        .open(&cloud_file)
        .and_then(|file| file.set_modified(modified_at))
        .expect("time");
}

#[test]
fn an_upload_that_waited_while_its_folder_became_a_file_ends() {
    // The user saves a file, and puts a file in the place of one of the
    // folders above it before the upload was planned. The watcher drops
    // an event under a file, so nothing takes the upload's place.
    for saved in ["Top/c.txt", "Top/f0/a.txt"] {
        let mut device = device_with_a_file_at_top();
        device.tick(1_000);
        let (path, now) = (device.local(saved), timestamp_ms(device.now_ms));
        device
            .running()
            .runtime
            .state_db_mut()
            .enqueue_intent(&path, PendingIntentKind::Upload, now)
            .expect("the upload of the save");

        tick_with_no_retry(&mut device, saved);
        device.converge();

        // The file here is in the cloud in the place of the folder.
        assert_eq!(files_under(&device.cloud.root), ["Top", "next.txt"]);
        assert!(open_questions(&device).is_empty(), "{saved}");
    }
}

/// Ticks for a while, and fails when an intent was ever tried again.
fn tick_with_no_retry(device: &mut Device, case: &str) {
    for _ in 0..120 {
        device.tick(1_000);
        let queue = device
            .runtime()
            .state_db()
            .list_queue_intents(64)
            .expect("queue");
        assert!(
            queue.iter().all(|intent| intent.attempt_count == 0),
            "{case}: an intent was tried again: {queue:?}"
        );
    }
}

#[test]
fn a_cloud_removal_under_a_file_here_removes_nothing_and_holds_nothing() {
    for removed in ["Top/c.txt", "Top/f0/a.txt"] {
        let mut device = device_with_a_file_at_top();
        device.cloud.remove_seen_at(removed, SystemTime::UNIX_EPOCH);

        tick_with_no_retry(&mut device, removed);
        device.converge();

        assert_eq!(
            device.runtime().state_db().failed_summaries(),
            Vec::<String>::new(),
            "{removed}"
        );
        assert!(open_questions(&device).is_empty(), "{removed}");
        // The removal of the folder here went on: the cloud holds the
        // file of this device in its place.
        for root in [&device.watch_root, &device.cloud.root] {
            assert_eq!(files_under(root), ["Top", "next.txt"], "{removed}");
            assert_eq!(
                std::fs::read(root.join("Top")).expect("the file"),
                b"a file now",
                "{removed}"
            );
        }
        assert!(device.trash_is_empty(), "{removed}");
        // The path left both sides, and its row with it.
        assert!(!device.has_row(removed), "{removed}");
    }
}

#[test]
fn a_file_restored_in_the_cloud_after_a_removal_under_a_file_here_comes_down() {
    let mut device = device_with_a_file_at_top();
    let modified_at = cloud_time(&device, "Top/c.txt");
    device.cloud.remove("Top/c.txt");
    device.converge();
    assert_eq!(files_under(&device.cloud.root), ["Top", "next.txt"]);

    put_the_cloud_folder_back(&device, "Top/c.txt", b"ccc", modified_at);
    device.cloud.announce_file("Top/c.txt");
    device.converge();

    assert_eq!(
        device.runtime().state_db().failed_summaries(),
        Vec::<String>::new()
    );
    assert_eq!(
        std::fs::read(device.cloud.root.join("Top/c.txt")).expect("the file stays in the cloud"),
        b"ccc"
    );
    assert_eq!(
        std::fs::read(device.local("Top/c.txt")).expect("the file came down"),
        b"ccc"
    );
    // No row vouches for a removal here, so nothing is asked: the file
    // of this device that held the name synced, and it gives way to
    // the trash.
    assert!(open_questions(&device).is_empty());
    assert!(!device.trash_is_empty());
}

#[test]
fn a_folder_restored_in_the_cloud_after_it_left_in_one_entry_comes_down() {
    // The folder that another device removes is the one whose name the
    // file here has, or a folder in it. Nothing in the feed names the
    // files that went with it. The entry of the feed comes before the
    // file here goes up, at the start of the daemon, or after it.
    for (removed, sent_first) in [("Top", false), ("Top", true), ("Top/f0", false)] {
        let mut device = device_with_a_file_at_top();
        let modified_at = cloud_time(&device, "Top/f0/a.txt");
        if sent_first {
            let id = remove_cloud_folder(&device, removed);
            for _ in 0..60 {
                device.tick(1_000);
            }
            assert_eq!(files_under(&device.cloud.root), ["Top", "next.txt"]);
            announce_one_removal(&device, removed, id);
        } else {
            device.stop();
            let id = remove_cloud_folder(&device, removed);
            announce_one_removal(&device, removed, id);
            device.start();
        }
        device.converge();
        let removed = format!("{removed}, the file went up first: {sent_first}");
        for root in [&device.watch_root, &device.cloud.root] {
            assert_eq!(files_under(root), ["Top", "next.txt"], "{removed}");
        }
        for file in ["Top/c.txt", "Top/f0/a.txt", "Top/f1/b.txt"] {
            assert!(!device.has_row(file), "{removed}: the row of {file} stays");
        }
        assert!(
            device.has_row("Top"),
            "{removed}: the file that has the name now synced"
        );

        put_the_cloud_folder_back(&device, "Top/f0/a.txt", b"a", modified_at);
        device.converge();

        assert_eq!(
            device.runtime().state_db().failed_summaries(),
            Vec::<String>::new(),
            "{removed}"
        );
        for root in [&device.watch_root, &device.cloud.root] {
            assert_eq!(files_under(root), ["Top/f0/a.txt", "next.txt"], "{removed}");
        }
        assert!(open_questions(&device).is_empty(), "{removed}");
    }
}

#[test]
fn a_cloud_file_two_or_three_levels_under_a_file_here_comes_down_after_the_answer() {
    for new_file in ["Top/f0/new.txt", "Top/g/h/new.txt"] {
        for choice in [OPTION_PREFER_CLOUD, OPTION_KEEP_BOTH] {
            let case = format!("{new_file}, {choice}");
            let mut device = Device::synced(SyncMode::TwoWay, TOP_TREE);
            device.start();
            device.converge();
            let cloud_file = device.cloud.root.join(new_file);
            std::fs::create_dir_all(cloud_file.parent().expect("folder")).expect("cloud folder");
            device.cloud.create(new_file, b"added elsewhere");
            std::fs::remove_dir_all(device.local("Top")).expect("the folder goes");
            std::fs::write(device.local("Top"), b"a file now").expect("a file in its place");
            device.converge();

            assert_eq!(
                device.runtime().state_db().failed_summaries(),
                Vec::<String>::new(),
                "{case}"
            );
            let questions = open_questions(&device);
            assert_eq!(questions.len(), 1, "{case}: {questions:?}");
            assert_eq!(
                questions[0].kind,
                crate::type_mismatch::DECISION_KIND,
                "{case}"
            );
            assert_eq!(questions[0].path, Some(device.local("Top")), "{case}");

            let now = timestamp_ms(device.now_ms);
            device
                .running()
                .runtime
                .state_db_mut()
                .resolve_decision(questions[0].id, choice, now)
                .expect("answer");
            device.converge();

            assert_eq!(
                device.runtime().state_db().failed_summaries(),
                Vec::<String>::new(),
                "{case}"
            );
            assert_eq!(
                std::fs::read(device.local(new_file)).expect("the file came down"),
                b"added elsewhere",
                "{case}"
            );
        }
    }
}

#[test]
fn an_answer_whose_name_is_two_levels_under_a_file_here_now_moves_nothing() {
    // The folder two levels above the name became a file here before
    // the answer acts. Nothing is at the name here: the answer ends,
    // with nothing moved and no deletion, and is not tried again. The
    // walk asks about the file above.
    for choice in [OPTION_KEEP_BOTH, OPTION_PREFER_LOCAL, OPTION_PREFER_CLOUD] {
        let mut device = Device::synced(
            SyncMode::TwoWay,
            &[
                ("Box/Dir/Top/c.txt", b"ccc"),
                ("Box/Dir/next.txt", b"next to it"),
            ],
        );
        device.start();
        device.converge();
        device
            .cloud
            .create("Box/Dir/Top/new.txt", b"added elsewhere");
        std::fs::remove_dir_all(device.local("Box/Dir/Top")).expect("remove");
        std::fs::write(device.local("Box/Dir/Top"), b"a file now").expect("file");
        device.scan();
        let asked = open_questions(&device).pop().expect("the question");
        assert_eq!(asked.path, Some(device.local("Box/Dir/Top")), "{choice}");
        std::fs::remove_dir_all(device.local("Box")).expect("remove the folder above");
        std::fs::write(device.local("Box"), b"a file above").expect("a file above");
        let deletes = device.cloud.traffic().2;
        let now = timestamp_ms(device.now_ms);
        device
            .running()
            .runtime
            .state_db_mut()
            .resolve_decision(asked.id, choice, now)
            .expect("answer");
        device.converge();

        let answered = device
            .runtime()
            .state_db()
            .decision(asked.id)
            .expect("read")
            .expect("the decision");
        assert!(answered.applied_at.is_some(), "{choice}: the answer waits");
        assert_eq!(device.cloud.traffic().2, deletes, "{choice}: no deletion");
        assert_eq!(
            files_under(&device.cloud.root),
            vec![
                "Box/Dir/Top/c.txt",
                "Box/Dir/Top/new.txt",
                "Box/Dir/next.txt"
            ],
            "{choice}"
        );
        assert_eq!(files_under(&device.watch_root), vec!["Box"], "{choice}");
        assert!(device.trash_is_empty(), "{choice}");
        let open = open_questions(&device);
        assert_eq!(open.len(), 1, "{choice}: {open:?}");
        assert_eq!(
            open[0].path.as_deref(),
            Some(device.local("Box").as_path()),
            "{choice}"
        );
    }
}
