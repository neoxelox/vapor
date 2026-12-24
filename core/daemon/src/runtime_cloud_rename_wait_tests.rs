//! A folder that gets another name or another place in the cloud while
//! work runs or waits under it on this device. It stays one folder on
//! both sides, and no act of the user in it is lost.

use super::*;
use crate::folder_waits::LONGEST;
use constants::engine::{
    FOLDER_NEWS_WAIT_REASON, FOLDER_RENAME_WAIT_REASON, FOLDER_RENAME_WAITS_FOR_WORK_REASON,
};

const DOCS: &[(&str, &[u8])] = &[
    ("docs/a.txt", b"page a"),
    ("docs/b.txt", b"page b"),
    ("docs/c.txt", b"page c"),
    ("docs/deep/d.txt", b"page d"),
];

/// A device with [`DOCS`] synced and its daemon at rest.
fn device_with_docs(sync_mode: SyncMode) -> Device {
    device_with_docs_on(sync_mode, false)
}

/// [`device_with_docs`], on a cloud that gives its objects no id when
/// `without_ids` says so.
fn device_with_docs_on(sync_mode: SyncMode, without_ids: bool) -> Device {
    let mut device = Device::synced_on(sync_mode, DOCS, without_ids);
    device.start();
    device.converge();
    device
}

/// Gives the transfers of the device worker threads.
fn with_workers(device: &mut Device) -> Arc<TickWaker> {
    let waker = Arc::new(TickWaker::default());
    device
        .running()
        .runtime
        .enable_transfer_workers(Some(waker.clone()));
    waker
}

/// The reasons of the rows that wait, by path under the root. No wait is
/// a failed try.
fn waiting(device: &Device) -> BTreeMap<String, String> {
    device
        .runtime()
        .state_db()
        .list_queue_intents(64)
        .expect("queue")
        .into_iter()
        .inspect(|intent| assert_eq!(intent.attempt_count, 0, "{intent:?}"))
        .filter_map(|intent| {
            let name = intent.path.strip_prefix(&device.watch_root).ok()?;
            let name = name.to_string_lossy().replace('\\', "/");
            Some((name, intent.last_error?))
        })
        .collect()
}

/// Whether the work of each of `names` waits for `reason`.
fn all_wait(device: &Device, names: &[&str], reason: &str) -> bool {
    let held = waiting(device);
    names
        .iter()
        .all(|name| held.get(*name).map(String::as_str) == Some(reason))
}

fn nothing_waits(device: &Device) -> bool {
    device.runtime().folder_waits.is_empty() && waiting(device).is_empty()
}

fn rest(device: &mut Device, waker: &TickWaker) {
    let mut quiet_ticks = 0;
    tick_with_workers_until(device, waker, |device| {
        let quiet = device.runtime().state_db().queue_depth().expect("depth") == 0
            && device.runtime().staged_executor.active_stages().is_empty();
        quiet_ticks = if quiet { quiet_ticks + 1 } else { 0 };
        quiet_ticks >= 4
    });
}

/// [`Device::scan`] for a device with worker threads.
fn scan_with_workers(device: &mut Device, waker: &TickWaker) {
    let (root, now) = (device.watch_root.clone(), timestamp_ms(device.now_ms));
    device
        .running()
        .runtime
        .state_db_mut()
        .enqueue_intents_coalesced(
            &[(root, PendingIntentKind::ReconcileSubtree, now)],
            crate::safeguards::IntentSource::Fresh,
        )
        .expect("queue a scan");
    rest(device, waker);
}

/// Both sides hold exactly `files`, each with a row, and no folder
/// `docs` is left.
fn assert_one_folder(device: &Device, files: &[(&str, &[u8])]) {
    let expected: Vec<_> = files
        .iter()
        .map(|(name, body)| (name.to_string(), body.to_vec()))
        .collect();
    assert_eq!(synced_content(&device.cloud.root), expected, "the cloud");
    assert_eq!(synced_content(&device.watch_root), expected, "this device");
    for root in [&device.cloud.root, &device.watch_root] {
        assert!(!root.join("docs").exists(), "the old name is made again");
    }
    for (name, _) in files {
        assert!(device.has_row(name), "{name}");
    }
    let state_db = device.runtime().state_db();
    assert_eq!(state_db.failed_depth().expect("failed"), 0);
    assert!(device.runtime().folder_waits.is_empty());
}

#[test]
fn a_folder_renamed_in_the_cloud_while_an_upload_runs_under_it_stays_one_folder() {
    // The upload stands before its last piece, or the cloud has the file
    // and its answer is on its way. The cloud of this test is a folder
    // on a disk, and Windows renames no folder while the staged file of
    // an upload is open in it.
    let moments: &[bool] = if cfg!(windows) {
        &[true]
    } else {
        &[false, true]
    };
    for &has_landed in moments {
        let mut device = device_with_docs(SyncMode::TwoWay);
        let waker = with_workers(&mut device);
        let gate = {
            let book = device.cloud.book();
            OpenAtTheEnd(if has_landed {
                book.landed.clone()
            } else {
                book.uploading.clone()
            })
        };
        gate.hold();
        let passes = gate.passes();
        let before = device.cloud.traffic();
        std::fs::write(device.local("docs/big.bin"), b"a large file").expect("new file");
        tick_until_it_holds_what_is_left(&mut device, &waker, &gate, passes);

        device.cloud.rename("docs", "papers");
        let docs = device.local("docs");
        tick_with_workers_until(&mut device, &waker, |device| {
            waiting(device).get("papers").map(String::as_str)
                == Some(FOLDER_RENAME_WAITS_FOR_WORK_REASON)
        });
        // The user works on under the name that this device shows.
        std::fs::write(docs.join("a.txt"), b"page a, changed").expect("save");
        std::fs::write(docs.join("new.txt"), b"a new page").expect("new page");
        std::fs::remove_file(docs.join("b.txt")).expect("remove");
        std::fs::rename(docs.join("c.txt"), docs.join("c2.txt")).expect("rename");
        tick_with_workers_until(&mut device, &waker, |device| {
            all_wait(
                device,
                &["docs/a.txt", "docs/new.txt", "docs/b.txt", "docs/c2.txt"],
                FOLDER_RENAME_WAIT_REASON,
            )
        });
        let state_db = device.runtime().state_db();
        assert_eq!(state_db.blocked_depth().expect("blocked"), 0);
        assert!(docs.join("deep").join("d.txt").exists(), "no rename yet");
        assert!(!device.local("papers").exists());

        gate.release();
        rest(&mut device, &waker);
        assert_one_folder(
            &device,
            &[
                ("papers/a.txt", b"page a, changed"),
                ("papers/big.bin", b"a large file"),
                ("papers/c2.txt", b"page c"),
                ("papers/deep/d.txt", b"page d"),
                ("papers/new.txt", b"a new page"),
            ],
        );
        assert!(device.trash_is_empty(), "landed: {has_landed}");
        let (uploads, downloads, deletes, moves) = traffic_since(&device, &before);
        assert_eq!(
            (downloads, deletes, moves),
            (0, 1, one_move("papers/c.txt", "papers/c2.txt")),
            "landed: {has_landed}"
        );
        // An upload that did not land goes again, in full.
        assert_eq!(uploads, if has_landed { 3 } else { 4 });
    }
}

#[test]
fn a_folder_moved_in_the_cloud_while_a_download_runs_into_it_stays_one_folder() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    device.cloud.make_tree(&["archive".to_string()], &[]);
    device.converge();
    let waker = with_workers(&mut device);
    let timeline = crate::timeline::TimelineBuffer::new(64);
    device.running().runtime.attach_timeline(timeline.clone());
    let downloaded = OpenAtTheEnd(device.cloud.book().downloaded.clone());
    downloaded.hold();
    device.cloud.create("docs/big.bin", b"a large file");
    let passes = downloaded.passes();
    tick_until_it_holds_what_is_left(&mut device, &waker, &downloaded, passes);

    device.cloud.rename("docs", "archive/docs");
    tick_with_workers_until(&mut device, &waker, |device| {
        waiting(device).contains_key("archive/docs")
    });
    downloaded.release();
    rest(&mut device, &waker);

    assert_one_folder(
        &device,
        &[
            ("archive/docs/a.txt", b"page a"),
            ("archive/docs/b.txt", b"page b"),
            ("archive/docs/big.bin", b"a large file"),
            ("archive/docs/c.txt", b"page c"),
            ("archive/docs/deep/d.txt", b"page d"),
        ],
    );
    assert!(device.trash_is_empty());
    assert_eq!(
        super::synced_files::rows(&timeline),
        [
            ("downloaded docs/big.bin".to_string(), false),
            (
                "moved docs to archive/docs on this device".to_string(),
                true
            ),
        ]
    );
}

/// The acts of the user under `docs` after the cloud gave the folder
/// another name, and before the feed says so.
fn acts_before_the_report(device: &Device) {
    let docs = device.local("docs");
    std::fs::write(docs.join("a.txt"), b"page a, changed").expect("save");
    std::fs::write(docs.join("new.txt"), b"a new page").expect("new page");
    std::fs::remove_file(docs.join("b.txt")).expect("remove");
}

const AFTER_THE_ACTS: &[(&str, &[u8])] = &[
    ("papers/a.txt", b"page a, changed"),
    ("papers/c.txt", b"page c"),
    ("papers/deep/d.txt", b"page d"),
    ("papers/new.txt", b"a new page"),
];

#[test]
fn work_before_the_report_of_a_rename_waits_for_it_and_goes_to_the_new_name() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    device.cloud.rename_with_no_feed_entry("docs", "papers");
    acts_before_the_report(&device);
    std::fs::rename(device.local("docs/c.txt"), device.local("docs/c2.txt")).expect("rename");
    for _ in 0..20 {
        device.tick(1_000);
    }

    let held = waiting(&device);
    for name in ["docs/a.txt", "docs/new.txt", "docs/b.txt", "docs/c2.txt"] {
        assert_eq!(
            held.get(name).map(String::as_str),
            Some(FOLDER_NEWS_WAIT_REASON),
            "{name}: {held:?}"
        );
    }
    let state_db = device.runtime().state_db();
    assert_eq!(state_db.blocked_depth().expect("blocked"), 0);
    assert!(
        state_db
            .queued_paths_of_kind(PendingIntentKind::ReconcileSubtree)
            .expect("queue")
            .is_empty(),
        "the wait asks for no walk"
    );
    assert_eq!(traffic_since(&device, &before), (0, 0, 0, Vec::new()));
    assert!(!device.cloud.root.join("docs").exists());
    // The requests do not go again while the work waits.
    let stats = device.cloud.book().stats.clone();
    for _ in 0..20 {
        device.tick(1_000);
    }
    assert_eq!(device.cloud.book().stats, stats);

    device.cloud.announce("docs", "papers");
    device.converge();
    assert_one_folder(
        &device,
        &[
            ("papers/a.txt", b"page a, changed"),
            ("papers/c2.txt", b"page c"),
            ("papers/deep/d.txt", b"page d"),
            ("papers/new.txt", b"a new page"),
        ],
    );
    assert_eq!(
        traffic_since(&device, &before),
        (2, 0, 1, one_move("papers/c.txt", "papers/c2.txt"))
    );
    assert!(device.trash_is_empty());
}

#[test]
fn a_file_whose_folder_left_a_moment_ago_is_not_taken_for_a_removed_one() {
    // The provider still holds an answer about the folder from before
    // the rename, and the file is not at its path. With the folder there,
    // that is a removal in the cloud, and a file that was only touched
    // here would go to the trash.
    let mut device = device_with_docs(SyncMode::TwoWay);
    device.cloud.rename_with_no_feed_entry("docs", "papers");
    device.cloud.book().folder_seen_before = Some("docs".to_string());
    std::fs::write(device.local("docs/a.txt"), b"page a").expect("touch");
    for _ in 0..20 {
        device.tick(1_000);
    }
    assert!(device.local("docs/a.txt").exists());
    assert!(all_wait(&device, &["docs/a.txt"], FOLDER_NEWS_WAIT_REASON));
    assert!(device.trash_is_empty());
}

#[test]
fn a_deletion_that_is_out_at_the_rename_of_its_folder_is_not_undone() {
    // The look at the cloud found the file. Then the folder gets another
    // name, and the request finds nothing at the old path.
    let mut device = device_with_docs(SyncMode::TwoWay);
    let waker = with_workers(&mut device);
    let deleting = OpenAtTheEnd(device.cloud.book().deleting.clone());
    deleting.hold();
    let passes = deleting.passes();
    std::fs::remove_file(device.local("docs/b.txt")).expect("remove");
    tick_until_it_holds_what_is_left(&mut device, &waker, &deleting, passes);
    device.cloud.rename_with_no_feed_entry("docs", "papers");
    deleting.release();
    tick_with_workers_until(&mut device, &waker, |device| {
        all_wait(device, &["docs/b.txt"], FOLDER_NEWS_WAIT_REASON)
    });

    device.cloud.announce("docs", "papers");
    rest(&mut device, &waker);
    assert_one_folder(
        &device,
        &[
            ("papers/a.txt", b"page a"),
            ("papers/c.txt", b"page c"),
            ("papers/deep/d.txt", b"page d"),
        ],
    );
    assert!(device.trash_is_empty());
}

#[test]
fn work_and_a_rename_during_a_pause_end_in_one_folder() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    let control = Arc::new(crate::runtime_control::RuntimeControl::new());
    device.running().runtime.attach_control(control.clone());
    control.request_pause();
    device.tick(1_000);
    device.cloud.rename("docs", "papers");
    acts_before_the_report(&device);
    for _ in 0..5 {
        device.tick(2_000);
    }
    control.request_resume();
    device.converge_in_steps_of(1_000);
    assert_one_folder(&device, AFTER_THE_ACTS);
    assert_eq!(traffic_since(&device, &before), (2, 0, 1, Vec::new()));
}

#[test]
fn a_feed_that_says_nothing_of_the_folder_ends_the_wait_at_its_longest_and_not_before() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    device.cloud.rename_with_no_feed_entry("docs", "papers");
    std::fs::write(device.local("docs/a.txt"), b"page a, changed").expect("save");
    let held = |device: &Device| waiting(device).contains_key("docs/a.txt");
    while !held(&device) {
        device.tick(1_000);
    }
    let since = device.now_ms;
    // The feed is read all the time, and other news of it ends nothing.
    device.cloud.create("other.txt", b"of another device");
    while held(&device) {
        assert!(!device.cloud.root.join("docs").exists());
        device.tick(1_000);
    }
    assert!(device.watch_root.join("other.txt").exists());
    let waited = Duration::from_millis(device.now_ms - since);
    assert!(
        (LONGEST..LONGEST + Duration::from_secs(5)).contains(&waited),
        "{waited:?}"
    );
    assert!(nothing_waits(&device), "{:?}", waiting(&device));
    device.converge();
    // The save is in the cloud, in a folder of the old name.
    assert_eq!(
        std::fs::read(device.cloud.root.join("docs/a.txt")).expect("the save"),
        b"page a, changed"
    );
}

#[test]
fn a_save_in_a_folder_that_another_device_removed_goes_up_with_the_report_of_the_removal() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    std::fs::remove_dir_all(device.cloud.root.join("docs")).expect("another device");
    std::fs::write(device.local("docs/a.txt"), b"page a, changed").expect("save");
    for _ in 0..20 {
        device.tick(1_000);
    }
    assert_eq!(
        waiting(&device).get("docs/a.txt").map(String::as_str),
        Some(FOLDER_NEWS_WAIT_REASON)
    );

    device
        .cloud
        .announce_removal("docs", None, timestamp_ms(device.now_ms));
    let since = device.now_ms;
    while !device.cloud.root.join("docs").join("a.txt").exists() {
        device.tick(1_000);
        assert!(device.now_ms - since < 20_000, "{:?}", waiting(&device));
    }
    device.converge();
    // The save wins over the removal, and the files with no change go.
    let expected = vec![("docs/a.txt".to_string(), b"page a, changed".to_vec())];
    assert_eq!(synced_content(&device.cloud.root), expected);
    assert_eq!(synced_content(&device.watch_root), expected);
    assert!(nothing_waits(&device));
}

/// The upload landed, and another device removes its folder or its object before
/// the answer. The provider says so, and the content goes up again: nobody
/// removed it.
#[test]
fn what_landed_in_a_folder_that_left_before_the_answer_goes_up_again() {
    for (name, removed) in [
        ("docs/new.txt", "docs"),
        ("docs/a.txt", "docs"),
        ("docs/a.txt", "docs/a.txt"),
        ("docs/new.txt", "docs/new.txt"),
    ] {
        let case = format!("{name}, another device removes {removed}");
        let mut device = device_with_docs(SyncMode::TwoWay);
        let waker = with_workers(&mut device);
        device.cloud.book().asks_after_uploads = true;
        let landed = OpenAtTheEnd(device.cloud.book().landed.clone());
        landed.hold();
        let passes = landed.passes();
        std::fs::write(device.local(name), b"written here").expect("file");
        tick_until_it_holds_what_is_left(&mut device, &waker, &landed, passes);
        assert!(device.cloud.root.join(name).is_file(), "{case}");
        match removed {
            "docs" => device.cloud.remove_folder("docs"),
            file => device.cloud.remove(file),
        }
        landed.release();
        rest(&mut device, &waker);
        scan_with_workers(&mut device, &waker);

        let there = synced_content(&device.cloud.root);
        assert_eq!(synced_content(&device.watch_root), there, "{case}");
        let written: Vec<_> = (there.iter())
            .filter(|(_, body)| body == b"written here")
            .map(|(at, _)| at.as_str())
            .collect();
        assert_eq!(written, [name], "{case}: {there:?}");
        // What this device did not touch goes with the folder.
        assert_eq!(there.len() == 1, removed == "docs", "{case}: {there:?}");
        assert!(nothing_waits(&device), "{case}: {:?}", waiting(&device));
    }
}

#[test]
fn a_folder_removed_and_made_again_on_this_device_waits_for_nothing() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    std::fs::remove_dir_all(device.local("docs")).expect("remove");
    device.converge_in_steps_of(1_000);
    assert!(!device.cloud.root.join("docs").exists());

    std::fs::create_dir_all(device.local("docs")).expect("make");
    std::fs::write(device.local("docs/a.txt"), b"a new page a").expect("new file");
    let since = device.now_ms;
    while !device.cloud.root.join("docs").join("a.txt").exists() {
        device.tick(1_000);
        assert!(device.now_ms - since < 20_000, "{:?}", waiting(&device));
    }
    device.converge();
    assert!(nothing_waits(&device));
}

#[test]
fn a_new_file_in_a_synced_folder_asks_the_cloud_nothing_about_the_folder() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    device.cloud.book().stats.clear();
    std::fs::write(device.local("docs/new.txt"), b"a new page").expect("new file");
    device.converge();
    assert!(device.cloud.root.join("docs/new.txt").exists());
    assert_eq!(
        device.cloud.book().stats.get("docs"),
        None,
        "{:?}",
        device.cloud.book().stats
    );
}

#[test]
fn a_second_move_of_a_folder_that_waits_is_made_after_the_first() {
    // The folder moves on, or comes back to its first name.
    for (second, last) in [("drafts", "drafts"), ("docs", "docs")] {
        let mut device = device_with_docs(SyncMode::TwoWay);
        let waker = with_workers(&mut device);
        let landed = OpenAtTheEnd(device.cloud.book().landed.clone());
        landed.hold();
        let passes = landed.passes();
        let before = device.cloud.traffic();
        std::fs::write(device.local("docs/big.bin"), b"a large file").expect("new file");
        tick_until_it_holds_what_is_left(&mut device, &waker, &landed, passes);
        device.cloud.rename("docs", "papers");
        tick_with_workers_until(&mut device, &waker, |device| {
            waiting(device).contains_key("papers")
        });
        device.cloud.rename("papers", second);
        tick_with_workers_until(&mut device, &waker, |device| {
            device.runtime().folder_waits.places().len() == 2
        });
        std::fs::write(device.local("docs/a.txt"), b"page a, changed").expect("save");
        for _ in 0..5 {
            device.tick(1_000);
        }
        landed.release();
        rest(&mut device, &waker);

        let expected: Vec<(String, Vec<u8>)> = [
            ("a.txt", &b"page a, changed"[..]),
            ("b.txt", b"page b"),
            ("big.bin", b"a large file"),
            ("c.txt", b"page c"),
            ("deep/d.txt", b"page d"),
        ]
        .iter()
        .map(|(name, body)| (format!("{last}/{name}"), body.to_vec()))
        .collect();
        assert_eq!(synced_content(&device.cloud.root), expected, "{second}");
        assert_eq!(synced_content(&device.watch_root), expected, "{second}");
        assert!(nothing_waits(&device));
        assert!(device.trash_is_empty());
        let (uploads, downloads, deletes, _) = traffic_since(&device, &before);
        assert_eq!((uploads, downloads, deletes), (2, 0, 0), "{second}");
    }
}

#[test]
fn a_new_path_that_is_taken_on_this_device_ends_the_wait_file_by_file() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    let waker = with_workers(&mut device);
    let landed = OpenAtTheEnd(device.cloud.book().landed.clone());
    landed.hold();
    let passes = landed.passes();
    std::fs::write(device.local("docs/big.bin"), b"a large file").expect("new file");
    tick_until_it_holds_what_is_left(&mut device, &waker, &landed, passes);
    device.cloud.rename("docs", "papers");
    tick_with_workers_until(&mut device, &waker, |device| {
        waiting(device).contains_key("papers")
    });
    // The user makes a folder of that name while the rename waits.
    std::fs::create_dir_all(device.local("papers")).expect("folder");
    std::fs::write(device.local("papers/mine.txt"), b"of this device").expect("file");
    landed.release();
    rest(&mut device, &waker);
    scan_with_workers(&mut device, &waker);

    let files: Vec<(String, Vec<u8>)> = synced_content(&device.cloud.root);
    assert_eq!(synced_content(&device.watch_root), files);
    let bodies: std::collections::BTreeSet<&[u8]> =
        files.iter().map(|(_, body)| body.as_slice()).collect();
    for body in [
        &b"page a"[..],
        b"page b",
        b"page c",
        b"page d",
        b"a large file",
        b"of this device",
    ] {
        assert!(bodies.contains(body), "{files:?}");
    }
    assert!(nothing_waits(&device));
}

/// Where the daemon stops in [`restarted_in_a_wait`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum At {
    /// The work waits for news of its folder.
    Guard,
    /// The rename of the folder waits for an upload.
    Rename,
    /// The same, and a kill writes no word of an orderly stop.
    KilledInRename,
}

/// A device whose daemon stopped in a wait, after the acts of
/// [`acts_before_the_report`], and that came to rest after its start.
fn restarted_in_a_wait(at: At, without_ids: bool) -> Device {
    let mut device = device_with_docs_on(SyncMode::TwoWay, without_ids);
    let waker = with_workers(&mut device);
    let landed = OpenAtTheEnd(device.cloud.book().landed.clone());
    if at == At::Guard {
        device.cloud.rename_with_no_feed_entry("docs", "papers");
        acts_before_the_report(&device);
        tick_with_workers_until(&mut device, &waker, |device| {
            all_wait(
                device,
                &["docs/a.txt", "docs/new.txt", "docs/b.txt"],
                FOLDER_NEWS_WAIT_REASON,
            )
        });
        device.cloud.announce("docs", "papers");
    } else {
        landed.hold();
        let passes = landed.passes();
        std::fs::write(device.local("docs/new.txt"), b"a new page").expect("new page");
        tick_until_it_holds_what_is_left(&mut device, &waker, &landed, passes);
        device.cloud.rename("docs", "papers");
        tick_with_workers_until(&mut device, &waker, |device| {
            waiting(device).contains_key("papers")
        });
        std::fs::write(device.local("docs/a.txt"), b"page a, changed").expect("save");
        std::fs::remove_file(device.local("docs/b.txt")).expect("remove");
        tick_with_workers_until(&mut device, &waker, |device| {
            all_wait(
                device,
                &["docs/a.txt", "docs/b.txt"],
                FOLDER_RENAME_WAIT_REASON,
            )
        });
        landed.release();
    }
    if at != At::KilledInRename {
        let now = timestamp_ms(device.now_ms);
        device
            .running()
            .runtime
            .flush_for_shutdown(now)
            .expect("stop in order");
    }
    device.stop();
    device.start();
    device.converge_in_steps_of(1_000);
    device
}

#[test]
fn a_restart_in_any_of_the_waits_loses_no_act_and_leaves_one_folder() {
    for at in [At::Guard, At::Rename, At::KilledInRename] {
        let device = restarted_in_a_wait(at, false);
        assert_one_folder(&device, AFTER_THE_ACTS);
        assert!(nothing_waits(&device), "{at:?}");
    }
}

#[test]
fn a_restart_in_a_wait_on_a_cloud_with_no_ids_keeps_every_save() {
    // Nothing tells the new daemon that the two folders are one, so it
    // works file by file. No content is lost, and no wait is left.
    for at in [At::Guard, At::Rename, At::KilledInRename] {
        let mut device = restarted_in_a_wait(at, true);
        device.scan();
        let files = synced_content(&device.cloud.root);
        assert_eq!(synced_content(&device.watch_root), files, "{at:?}");
        for body in [&b"page a, changed"[..], b"a new page", b"page c", b"page d"] {
            assert!(
                files.iter().any(|(_, held)| held == body),
                "{at:?}: {files:?}"
            );
        }
        assert!(nothing_waits(&device), "{at:?}");
        let failed = device.runtime().state_db().failed_depth();
        assert_eq!(failed.expect("failed"), 0, "{at:?}");
    }
}

#[test]
fn a_folder_renamed_here_under_a_folder_that_the_cloud_renames_keeps_both_names() {
    // The move of the inner folder is one that the cloud is owed, and it
    // waits like the saves do.
    let mut device = device_with_docs(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    device.cloud.rename_with_no_feed_entry("docs", "papers");
    std::fs::rename(device.local("docs/deep"), device.local("docs/inner")).expect("rename");
    for _ in 0..20 {
        device.tick(1_000);
    }
    assert!(!device.cloud.root.join("docs").exists());
    device.cloud.announce("docs", "papers");
    device.converge_in_steps_of(1_000);
    assert_one_folder(
        &device,
        &[
            ("papers/a.txt", b"page a"),
            ("papers/b.txt", b"page b"),
            ("papers/c.txt", b"page c"),
            ("papers/inner/d.txt", b"page d"),
        ],
    );
    assert_eq!(
        traffic_since(&device, &before),
        (0, 0, 0, one_move("papers/deep", "papers/inner"))
    );
    assert!(device.trash_is_empty());
}

#[test]
fn a_pull_only_mirror_waits_for_its_download_and_takes_the_name_of_the_cloud() {
    let mut device = device_with_docs(SyncMode::PullOnly);
    let waker = with_workers(&mut device);
    let downloaded = OpenAtTheEnd(device.cloud.book().downloaded.clone());
    downloaded.hold();
    let before = device.cloud.traffic();
    device.cloud.create("docs/big.bin", b"a large file");
    let passes = downloaded.passes();
    tick_until_it_holds_what_is_left(&mut device, &waker, &downloaded, passes);
    device.cloud.rename("docs", "papers");
    tick_with_workers_until(&mut device, &waker, |device| {
        waiting(device).contains_key("papers")
    });
    downloaded.release();
    rest(&mut device, &waker);
    assert_one_folder(
        &device,
        &[
            ("papers/a.txt", b"page a"),
            ("papers/b.txt", b"page b"),
            ("papers/big.bin", b"a large file"),
            ("papers/c.txt", b"page c"),
            ("papers/deep/d.txt", b"page d"),
        ],
    );
    let (uploads, _, deletes, moves) = traffic_since(&device, &before);
    assert_eq!((uploads, deletes, moves), (0, 0, Vec::new()));
}

#[test]
fn a_push_only_mirror_waits_for_no_rename_of_the_cloud() {
    // Its tree is the truth: a save makes the folder again at once, and
    // the cloud folder takes its name back.
    let mut device = device_with_docs(SyncMode::PushOnly);
    device.cloud.rename_with_no_feed_entry("docs", "papers");
    std::fs::write(device.local("docs/a.txt"), b"page a, changed").expect("save");
    let since = device.now_ms;
    while !device.cloud.root.join("docs").join("a.txt").exists() {
        device.tick(1_000);
        assert!(device.now_ms - since < 20_000, "{:?}", waiting(&device));
        assert!(nothing_waits(&device));
    }

    let mut device = device_with_docs(SyncMode::PushOnly);
    let waker = with_workers(&mut device);
    let landed = OpenAtTheEnd(device.cloud.book().landed.clone());
    landed.hold();
    let passes = landed.passes();
    std::fs::write(device.local("docs/big.bin"), b"a large file").expect("new file");
    tick_until_it_holds_what_is_left(&mut device, &waker, &landed, passes);
    device.cloud.rename("docs", "papers");
    for _ in 0..10 {
        device.tick(1_000);
        assert!(device.runtime().folder_waits.is_empty());
    }
    landed.release();
    rest(&mut device, &waker);
    scan_with_workers(&mut device, &waker);
    let expected: Vec<(String, Vec<u8>)> = [
        ("docs/a.txt", &b"page a"[..]),
        ("docs/b.txt", b"page b"),
        ("docs/big.bin", b"a large file"),
        ("docs/c.txt", b"page c"),
        ("docs/deep/d.txt", b"page d"),
    ]
    .iter()
    .map(|(name, body)| (name.to_string(), body.to_vec()))
    .collect();
    assert_eq!(synced_content(&device.cloud.root), expected);
    assert_eq!(synced_content(&device.watch_root), expected);
}

/// A device with `files` synced and its daemon at rest.
fn device_with(files: &[(&str, &[u8])]) -> Device {
    let mut device = Device::synced(SyncMode::TwoWay, files);
    device.start();
    device.converge();
    device
}

/// The state in which the rename of `from` to `to` in the cloud waits on
/// this device: an upload of `big.bin` runs in the folder until the gate
/// that comes back opens.
fn rename_that_waits(device: &mut Device, waker: &TickWaker, from: &str, to: &str) -> OpenAtTheEnd {
    let landed = OpenAtTheEnd(device.cloud.book().landed.clone());
    landed.hold();
    let passes = landed.passes();
    std::fs::write(device.local(from).join("big.bin"), b"a large file").expect("new file");
    tick_until_it_holds_what_is_left(device, waker, &landed, passes);
    device.cloud.rename(from, to);
    tick_with_workers_until(device, waker, |device| waiting(device).contains_key(to));
    landed
}

fn assert_both_hold(device: &Device, files: &[(&str, &[u8])], what: &str) {
    let expected: Vec<_> = files
        .iter()
        .map(|(name, body)| (name.to_string(), body.to_vec()))
        .collect();
    assert_eq!(synced_content(&device.cloud.root), expected, "{what}");
    assert_eq!(synced_content(&device.watch_root), expected, "{what}");
}

#[test]
fn a_file_that_the_cloud_moves_into_a_folder_that_waits_goes_into_it_after_its_rename() {
    let mut files = DOCS.to_vec();
    files.push(("other/x.txt", b"page x"));
    let mut device = device_with(&files);
    let waker = with_workers(&mut device);
    let landed = rename_that_waits(&mut device, &waker, "docs", "papers");
    device.cloud.rename("other/x.txt", "papers/x.txt");
    std::fs::write(device.local("docs/a.txt"), b"page a, changed").expect("save");
    std::fs::remove_file(device.local("docs/b.txt")).expect("remove");
    for _ in 0..40 {
        device.tick(1_000);
    }
    assert!(!device.local("papers").exists(), "made for the file");

    landed.release();
    rest(&mut device, &waker);
    assert_one_folder(
        &device,
        &[
            ("papers/a.txt", b"page a, changed"),
            ("papers/big.bin", b"a large file"),
            ("papers/c.txt", b"page c"),
            ("papers/deep/d.txt", b"page d"),
            ("papers/x.txt", b"page x"),
        ],
    );
}

#[test]
fn a_folder_whose_first_files_the_user_removed_in_a_wait_is_still_that_folder() {
    let probe = tempfile::TempDir::new().expect("temp dir");
    if crate::root_identity::what_tells_a_folder_inside(probe.path()).is_some() {
        the_user_removed_the_first_files_in_a_wait(true);
    }
}

/// Where the volume does not tell folders apart, a new file with none of the
/// synced ones next to it can be in another folder as well: both stay.
#[test]
fn a_folder_that_shows_nothing_but_a_new_file_stays_where_only_the_files_tell() {
    crate::root_identity::NOTHING_TELLS_FOLDERS_APART.set(true);
    the_user_removed_the_first_files_in_a_wait(false);
}

fn the_user_removed_the_first_files_in_a_wait(tells_folders_apart: bool) {
    // One file, or more files than one look at the folder reads.
    for (count, removed) in [(1_usize, 1_usize), (20, 17)] {
        for before_the_report in [true, false] {
            let what = format!("{count} files, before the report: {before_the_report}");
            let files: Vec<(String, Vec<u8>)> = (0..count)
                .map(|n| (format!("{n:02}.txt"), format!("page {n}").into_bytes()))
                .collect();
            let synced: Vec<(String, &[u8])> = files
                .iter()
                .map(|(name, body)| (format!("docs/{name}"), body.as_slice()))
                .collect();
            let synced: Vec<(&str, &[u8])> = synced
                .iter()
                .map(|(name, body)| (name.as_str(), *body))
                .collect();
            let mut device = device_with(&synced);
            let waker = with_workers(&mut device);
            let landed = if before_the_report {
                device.cloud.rename_with_no_feed_entry("docs", "papers");
                None
            } else {
                Some(rename_that_waits(&mut device, &waker, "docs", "papers"))
            };
            let docs = device.local("docs");
            for (name, _) in files.iter().take(removed) {
                std::fs::remove_file(docs.join(name)).expect("remove");
            }
            std::fs::write(docs.join("new.txt"), b"a new page").expect("new page");
            for _ in 0..20 {
                device.tick(1_000);
            }
            match landed {
                Some(landed) => landed.release(),
                None => device.cloud.announce("docs", "papers"),
            }
            rest(&mut device, &waker);

            let mut expected: Vec<(String, &[u8])> = files
                .iter()
                .skip(removed)
                .map(|(name, body)| (format!("papers/{name}"), body.as_slice()))
                .collect();
            if !before_the_report {
                expected.push(("papers/big.bin".to_string(), b"a large file"));
            }
            // With nothing left of what synced, the new file is all that the
            // folder shows.
            if tells_folders_apart || !expected.is_empty() {
                expected.push(("papers/new.txt".to_string(), b"a new page"));
            } else {
                expected.push(("docs/new.txt".to_string(), b"a new page"));
                expected.push(("papers/00.txt".to_string(), b"page 0"));
            }
            let expected: Vec<(&str, &[u8])> = expected
                .iter()
                .map(|(name, body)| (name.as_str(), *body))
                .collect();
            assert_both_hold(&device, &expected, &what);
            assert!(nothing_waits(&device), "{what}");
        }
    }
}

/// The user moves the folder to another disk in a wait, with a link in
/// its place. Nothing goes through the link, and no file leaves the
/// cloud.
#[cfg(unix)]
#[test]
fn a_folder_that_becomes_a_link_in_a_wait_keeps_its_files_on_both_sides_of_the_link() {
    for before_the_report in [true, false] {
        let mut device = device_with_docs(SyncMode::TwoWay);
        let waker = with_workers(&mut device);
        let landed = if before_the_report {
            device.cloud.rename_with_no_feed_entry("docs", "papers");
            std::fs::write(device.local("docs/a.txt"), b"page a, changed").expect("save");
            tick_with_workers_until(&mut device, &waker, |device| {
                waiting(device).contains_key("docs/a.txt")
            });
            None
        } else {
            Some(rename_that_waits(&mut device, &waker, "docs", "papers"))
        };
        let (docs, outside) = (device.local("docs"), device.temp.path().join("outside"));
        std::fs::rename(&docs, &outside).expect("to another disk");
        std::os::unix::fs::symlink(&outside, &docs).expect("a link in its place");
        let moved_out = synced_content(&outside);
        for _ in 0..20 {
            device.tick(1_000);
        }
        match landed {
            Some(landed) => landed.release(),
            None => device.cloud.announce("docs", "papers"),
        }
        rest(&mut device, &waker);
        scan_with_workers(&mut device, &waker);

        let what = format!("before the report: {before_the_report}");
        assert_eq!(synced_content(&outside), moved_out, "{what}");
        assert!(std::fs::read_link(&docs).is_ok(), "{what}: the link stays");
        let mut expected = vec!["papers/a.txt", "papers/b.txt", "papers/c.txt"];
        if !before_the_report {
            expected.insert(2, "papers/big.bin");
        }
        expected.push("papers/deep/d.txt");
        assert_eq!(files_under(&device.cloud.root), expected, "{what}");
        let papers = synced_content(&device.cloud.root.join("papers"));
        assert_eq!(synced_content(&device.local("papers")), papers, "{what}");
        assert!(nothing_waits(&device), "{what}");
    }
}

#[test]
fn the_removal_of_the_folder_above_waits_for_the_rename_out_of_it() {
    let mut device = device_with(&[("a/docs/1.txt", b"page 1"), ("a/docs/2.txt", b"page 2")]);
    let waker = with_workers(&mut device);
    let before = device.cloud.traffic();
    let landed = rename_that_waits(&mut device, &waker, "a/docs", "docs");
    device.cloud.remove_folder("a");
    for _ in 0..90 {
        device.tick(1_000);
    }
    let kept = synced_content(&device.watch_root);
    assert_eq!(kept.len(), 3, "{kept:?}");

    landed.release();
    rest(&mut device, &waker);
    let expected: &[(&str, &[u8])] = &[
        ("docs/1.txt", b"page 1"),
        ("docs/2.txt", b"page 2"),
        ("docs/big.bin", b"a large file"),
    ];
    assert_both_hold(&device, expected, "after the rename");
    assert!(device.trash_is_empty());
    assert_eq!(traffic_since(&device, &before), (1, 0, 0, Vec::new()));
    assert!(!device.local("a").exists());
}

#[test]
fn a_file_that_holds_the_name_of_the_new_place_leaves_before_the_rename() {
    let mut files = DOCS.to_vec();
    files.push(("notes", b"a file of this name"));
    let mut device = device_with(&files);
    let waker = with_workers(&mut device);
    let landed = OpenAtTheEnd(device.cloud.book().landed.clone());
    landed.hold();
    let passes = landed.passes();
    std::fs::write(device.local("docs/big.bin"), b"a large file").expect("new file");
    tick_until_it_holds_what_is_left(&mut device, &waker, &landed, passes);
    let before = device.cloud.traffic();
    device
        .cloud
        .remove_seen_at("notes", timestamp_ms(device.now_ms));
    device.cloud.rename("docs", "notes/docs");
    tick_with_workers_until(&mut device, &waker, |device| {
        waiting(device).contains_key("notes/docs")
    });
    for _ in 0..90 {
        device.tick(1_000);
    }
    landed.release();
    rest(&mut device, &waker);
    let expected: &[(&str, &[u8])] = &[
        ("notes/docs/a.txt", b"page a"),
        ("notes/docs/b.txt", b"page b"),
        ("notes/docs/big.bin", b"a large file"),
        ("notes/docs/c.txt", b"page c"),
        ("notes/docs/deep/d.txt", b"page d"),
    ];
    assert_both_hold(&device, expected, "after the rename");
    let (_, downloads, deletes, moves) = traffic_since(&device, &before);
    assert_eq!((downloads, deletes, moves), (0, 0, Vec::new()));
}

#[test]
fn a_rename_that_waits_is_made_while_a_poll_of_an_earlier_runtime_is_out() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    let waker = with_workers(&mut device);
    let landed = rename_that_waits(&mut device, &waker, "docs", "papers");
    let polling = OpenAtTheEnd(device.cloud.book().polling.clone());
    polling.hold();
    let passes = polling.passes();
    tick_with_workers_until(&mut device, &waker, |_| polling.passes() > passes);
    let runtime = &mut device.running().runtime;
    let polls = runtime.take_polls_in_flight();
    assert_eq!(polls.len(), 1);
    runtime.poll_after(polls);

    landed.release();
    tick_with_workers_until(&mut device, &waker, |device| {
        device.local("papers/big.bin").exists()
    });
    assert!(!device.local("docs").exists());
    assert_eq!(polling.passes(), passes + 1, "no other poll began");
    polling.release();
    rest(&mut device, &waker);
    assert_one_folder(
        &device,
        &[
            ("papers/a.txt", b"page a"),
            ("papers/b.txt", b"page b"),
            ("papers/big.bin", b"a large file"),
            ("papers/c.txt", b"page c"),
            ("papers/deep/d.txt", b"page d"),
        ],
    );
}

#[test]
fn a_feed_that_does_not_answer_ends_no_wait() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    device.cloud.rename("docs", "papers");
    device.cloud.book().feed_is_down = true;
    acts_before_the_report(&device);
    let twice = 2 * LONGEST.as_secs();
    for _ in 0..twice {
        device.tick(1_000);
    }
    assert!(!device.cloud.root.join("docs").exists(), "made again");

    device.cloud.book().feed_is_down = false;
    device.converge_in_steps_of(1_000);
    assert_one_folder(&device, AFTER_THE_ACTS);
}

#[test]
fn a_feed_that_lost_its_history_leaves_the_wait_to_the_scan_that_follows() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    device.cloud.rename_with_no_feed_entry("docs", "papers");
    device.cloud.book().feed_is_down = true;
    acts_before_the_report(&device);
    for _ in 0..LONGEST.as_secs() + 30 {
        device.tick(1_000);
    }
    device.cloud.lose_the_feed_history();
    device.cloud.book().feed_is_down = false;
    device.converge_in_steps_of(1_000);
    assert_one_folder(&device, AFTER_THE_ACTS);
}

#[test]
fn an_answer_that_was_read_before_the_rename_ends_no_wait() {
    // The answer waits for the end of a pause, longer than the wait
    // for news lasts.
    let mut device = device_with_docs(SyncMode::TwoWay);
    let waker = with_workers(&mut device);
    let control = Arc::new(crate::runtime_control::RuntimeControl::new());
    device.running().runtime.attach_control(control.clone());
    let polling = OpenAtTheEnd(device.cloud.book().polling.clone());
    polling.hold();
    let passes = polling.passes();
    tick_with_workers_until(&mut device, &waker, |_| polling.passes() > passes);
    device.cloud.rename_with_no_feed_entry("docs", "papers");
    acts_before_the_report(&device);
    tick_with_workers_until(&mut device, &waker, |device| {
        waiting(device).contains_key("docs/a.txt")
    });
    control.request_pause();
    device.tick(1_000);
    polling.release();
    for _ in 0..LONGEST.as_secs() + 30 {
        device.tick(1_000);
    }
    control.request_resume();
    device.tick(1_000);
    device.cloud.announce("docs", "papers");
    rest(&mut device, &waker);
    assert_one_folder(&device, AFTER_THE_ACTS);
}

#[test]
fn a_scan_ends_the_wait_for_a_feed_that_does_not_answer() {
    for renamed in [true, false] {
        let mut device = device_with_docs(SyncMode::TwoWay);
        if renamed {
            device.cloud.rename("docs", "papers");
        } else {
            device.cloud.remove_folder("docs");
        }
        device.cloud.book().feed_is_down = true;
        acts_before_the_report(&device);
        for _ in 0..20 {
            device.tick(1_000);
        }
        assert!(
            all_wait(
                &device,
                &["docs/a.txt", "docs/new.txt", "docs/b.txt"],
                FOLDER_NEWS_WAIT_REASON
            ),
            "{:?}",
            waiting(&device)
        );

        device.scan();
        if renamed {
            assert_one_folder(&device, AFTER_THE_ACTS);
        } else {
            // The saves win over the removal, and the rest goes.
            let expected: &[(&str, &[u8])] = &[
                ("docs/a.txt", b"page a, changed"),
                ("docs/new.txt", b"a new page"),
            ];
            assert_both_hold(&device, expected, "after the scan");
        }
        assert!(nothing_waits(&device), "{:?}", waiting(&device));
    }
}

#[test]
fn a_folder_that_came_back_to_the_cloud_is_not_made_again_after_its_next_rename() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    let parked = device.temp.path().join("parked");
    std::fs::rename(device.cloud.root.join("docs"), &parked).expect("removed");
    device
        .cloud
        .announce_removal("docs", None, timestamp_ms(device.now_ms));
    device.converge_in_steps_of(1_000);
    assert!(!device.local("docs/a.txt").exists());
    std::fs::rename(&parked, device.cloud.root.join("docs")).expect("restored");
    device.cloud.book().forget("docs");
    device.cloud.announce_folder("docs");
    device.converge_in_steps_of(1_000);
    assert!(device.local("docs/a.txt").exists());

    device.cloud.rename_with_no_feed_entry("docs", "papers");
    std::fs::write(device.local("docs/a.txt"), b"page a, changed").expect("save");
    for _ in 0..20 {
        device.tick(1_000);
    }
    assert!(all_wait(&device, &["docs/a.txt"], FOLDER_NEWS_WAIT_REASON));
    assert!(!device.cloud.root.join("docs").exists(), "made again");
}

#[test]
fn a_folder_that_came_back_before_its_files_left_here_has_the_guard_again() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    let before = device.cloud.traffic();
    let parked = device.temp.path().join("parked");
    std::fs::rename(device.cloud.root.join("docs"), &parked).expect("removed");
    device
        .cloud
        .announce_removal("docs", None, timestamp_ms(device.now_ms));
    device.tick(1_000);
    std::fs::rename(&parked, device.cloud.root.join("docs")).expect("restored");
    device.cloud.book().forget("docs");
    device.cloud.announce_folder("docs");
    device.converge_in_steps_of(1_000);
    assert!(device.local("docs/a.txt").exists());
    assert_eq!(traffic_since(&device, &before), (0, 0, 0, Vec::new()));

    device.cloud.rename_with_no_feed_entry("docs", "papers");
    std::fs::write(device.local("docs/a.txt"), b"page a, changed").expect("save");
    for _ in 0..20 {
        device.tick(1_000);
    }
    assert!(!device.cloud.root.join("docs").exists(), "made again");
    assert!(all_wait(&device, &["docs/a.txt"], FOLDER_NEWS_WAIT_REASON));
}

#[test]
fn a_deletion_whose_object_another_device_removed_ends_after_one_request() {
    // The look at the cloud found the file, and another device removes
    // it before the request. The folder stays.
    let mut device = device_with_docs(SyncMode::TwoWay);
    let waker = with_workers(&mut device);
    let deleting = OpenAtTheEnd(device.cloud.book().deleting.clone());
    deleting.hold();
    let passes = deleting.passes();
    std::fs::remove_file(device.local("docs/b.txt")).expect("remove");
    tick_until_it_holds_what_is_left(&mut device, &waker, &deleting, passes);
    device.cloud.remove_with_no_feed_entry("docs/b.txt");
    deleting.release();
    tick_with_workers_until(&mut device, &waker, |device| {
        waiting(device).contains_key("docs/b.txt")
    });
    let since = device.now_ms;
    tick_with_workers_until(&mut device, &waker, |device| {
        device.runtime().state_db().queue_depth().expect("depth") == 0
    });
    assert!(device.now_ms - since <= 5_000);
    assert_eq!(deleting.passes(), passes + 1, "one request");
    rest(&mut device, &waker);
    assert!(!device.has_row("docs/b.txt"));
    assert!(!device.local("docs/b.txt").exists());
    assert!(nothing_waits(&device));
    assert_eq!(assert_both_sides_agree(&device).len(), 3);
}

/// A large upload from `docs` runs while the cloud gives the folder another
/// name. The user moves `docs` away and makes a new one. The upload went up
/// from the old folder, so it says nothing about the new one.
#[test]
fn a_folder_that_takes_the_name_while_an_upload_from_the_old_one_runs_stays() {
    let mut device = device_with_docs(SyncMode::TwoWay);
    let waker = with_workers(&mut device);
    let landed = rename_that_waits(&mut device, &waker, "docs", "papers");
    std::fs::rename(device.local("docs"), device.local("mine")).expect("the user moves it");
    std::fs::create_dir(device.local("docs")).expect("a new folder");
    std::fs::write(device.local("docs/new.txt"), b"a new page").expect("a new file");
    for _ in 0..10 {
        device.tick(1_000);
    }
    landed.release();
    rest(&mut device, &waker);
    scan_with_workers(&mut device, &waker);

    let here = synced_content(&device.watch_root);
    assert_eq!(here, synced_content(&device.cloud.root));
    let holds = |name: &str, body: &[u8]| {
        here.iter()
            .any(|(there, bytes)| there == name && bytes == body)
    };
    assert!(holds("docs/new.txt", b"a new page"), "{here:?}");
    assert!(holds("mine/big.bin", b"a large file"), "{here:?}");
    for (name, body) in DOCS {
        let name = name.replace("docs/", "mine/");
        assert!(holds(&name, body), "{name}: {here:?}");
    }
    assert!(device.trash_is_empty());
}
