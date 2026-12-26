//! The rows of the timeline for the files that synced: one for each
//! file, one for an entry that moved as a whole, and none for what both
//! sides held already.

use super::*;
use crate::timeline::TimelineBuffer;

/// Starts the daemon of `device` with a timeline whose lists keep
/// `limit` entries.
fn start_with_a_timeline(device: &mut Device, limit: usize) -> Arc<TimelineBuffer> {
    let timeline = TimelineBuffer::new(limit);
    device.start();
    device.running().runtime.attach_timeline(timeline.clone());
    timeline
}

/// The rows that the timeline holds, as their text, and whether each
/// one is of a folder.
pub(super) fn rows(timeline: &TimelineBuffer) -> Vec<(String, bool)> {
    timeline
        .read()
        .files
        .iter()
        .flat_map(|list| &list.rows)
        .map(|row| (row.message(), row.is_folder))
        .collect()
}

/// The events of one kind: the text of each, and the file it is about.
fn events(timeline: &TimelineBuffer, kind: &str) -> Vec<(String, Option<String>)> {
    timeline
        .snapshot(None)
        .into_iter()
        .filter(|event| event.kind == kind)
        .map(|event| (event.message, event.path.map(|path| path.to_string())))
        .collect()
}

#[test]
fn an_entry_that_the_cloud_renamed_is_one_row_also_when_a_scan_finds_it() {
    for daemon_runs in [true, false] {
        let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
        if !daemon_runs {
            device.cloud.rename_with_no_feed_entry("Photos", "Pictures");
            device
                .cloud
                .rename_with_no_feed_entry("report.txt", "Pictures/final.txt");
            device.cloud.lose_the_feed_history();
        }
        let timeline = start_with_a_timeline(&mut device, 100);
        device.converge();
        if daemon_runs {
            assert!(rows(&timeline).is_empty(), "the scan of the start");
            device.cloud.rename("Photos", "Pictures");
            device.cloud.rename("report.txt", "Pictures/final.txt");
            device.converge();
        }
        assert!(device.local("Pictures/final.txt").exists());
        let mut rows = rows(&timeline);
        rows.sort();
        assert_eq!(
            rows,
            [
                (
                    "moved report.txt to Pictures/final.txt on this device".to_string(),
                    false
                ),
                (
                    "renamed Photos to Pictures on this device".to_string(),
                    true
                ),
            ],
            "the daemon runs: {daemon_runs}"
        );
    }
}

#[test]
fn a_folder_renamed_here_while_the_cloud_renames_it_is_one_row_from_its_place_in_the_cloud() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    std::fs::rename(device.local("Photos"), device.local("Album")).expect("local rename");
    device.cloud.rename("Photos", "Pictures");
    let timeline = start_with_a_timeline(&mut device, 100);
    device.converge();
    assert!(device.cloud.root.join("Album/a.jpg").exists());
    assert_eq!(
        rows(&timeline),
        [("renamed Pictures to Album in the cloud".to_string(), true)]
    );
}

#[test]
fn a_failure_names_the_file_that_failed() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    let timeline = start_with_a_timeline(&mut device, 100);
    device.converge();
    device.cloud.book().delete_fails_for_good = Some("report.txt".to_string());
    std::fs::remove_file(device.local("report.txt")).expect("removal");
    device.converge();
    assert_eq!(
        events(&timeline, constants::timeline::KIND_FAILURE),
        [(
            "the change to report.txt failed for good".to_string(),
            Some("report.txt".to_string())
        )]
    );
    assert!(rows(&timeline).is_empty(), "{:?}", rows(&timeline));
}

#[test]
fn a_conflict_stays_in_a_small_timeline_through_a_sync_of_many_files() {
    const LIMIT: usize = 64;
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    std::fs::write(device.local("report.txt"), b"the numbers of this device").expect("edit");
    std::fs::write(device.cloud.root.join("report.txt"), b"the cloud's numbers").expect("edit");
    let timeline = start_with_a_timeline(&mut device, LIMIT);
    device.converge();
    assert_eq!(
        events(&timeline, constants::timeline::KIND_CONFLICT),
        [(
            "kept both versions of report.txt".to_string(),
            Some("report.txt".to_string())
        )]
    );

    // Files in many folders, and removals: each folder is scanned, and
    // each tick that lands something has its own outcome.
    for round in 0..3 {
        for index in 0..100 {
            let folder = device.local(&format!("import/{round}-{}", index / 2));
            std::fs::create_dir_all(&folder).expect("folder");
            std::fs::write(folder.join(format!("{index}.txt")), format!("{index}")).expect("file");
        }
        device.converge();
        std::fs::remove_dir_all(device.local(&format!("import/{round}-0"))).expect("removal");
        device.converge();
    }
    assert_eq!(
        events(&timeline, constants::timeline::KIND_CONFLICT).len(),
        1
    );
    let files = timeline.read().files.remove(0);
    assert_eq!(files.rows.len(), LIMIT, "the newest rows");
    assert!(files.recorded >= 300, "{}", files.recorded);
}

/// The rows for a rename of `report.txt` to `to` on this device. The
/// cloud gets one move, and no upload of the file.
fn rows_of_a_rename_here(
    sync_mode: SyncMode,
    without_ids: bool,
    to: &str,
    fault: Option<MoveFault>,
) -> Vec<String> {
    let mut device = Device::synced_on(sync_mode, PHOTOS, without_ids);
    let timeline = start_with_a_timeline(&mut device, 100);
    device.converge();
    let before = device.cloud.traffic();
    let answer_was_lost = matches!(fault, Some(MoveFault::MadeAndTheAnswerLost));
    device.cloud.book().next_move = fault;
    std::fs::rename(device.local("report.txt"), device.local(to)).expect("rename");
    device.converge();
    let (uploads, downloads, deletes, moves) = traffic_since(&device, &before);
    assert_eq!(
        (uploads, deletes, moves),
        (0, 0, one_move("report.txt", to))
    );
    // The feed named the move whose answer was lost. Only the size and the
    // time pair the file here with it then, so the two are compared.
    let compared = usize::from(answer_was_lost && !without_ids);
    assert!(downloads <= compared, "{downloads} downloads");
    rows(&timeline).into_iter().map(|(text, _)| text).collect()
}

#[test]
fn a_file_renamed_here_is_one_row_also_when_only_the_case_changed() {
    for sync_mode in [SyncMode::TwoWay, SyncMode::PushOnly] {
        for without_ids in [false, true] {
            for to in ["final.txt", "Report.txt"] {
                assert_eq!(
                    rows_of_a_rename_here(sync_mode, without_ids, to, None),
                    [format!("renamed report.txt to {to} in the cloud")],
                    "{sync_mode:?}, a cloud without ids: {without_ids}"
                );
            }
        }
    }
}

#[test]
fn a_rename_whose_answer_was_lost_is_one_row_with_the_old_name_while_vapor_knows_it() {
    for sync_mode in [SyncMode::TwoWay, SyncMode::PushOnly] {
        let lost = Some(MoveFault::MadeAndTheAnswerLost);
        assert_eq!(
            rows_of_a_rename_here(sync_mode, true, "final.txt", lost),
            ["renamed report.txt to final.txt in the cloud"],
            "{sync_mode:?}"
        );
        // The feed of this cloud named the move before the retry, and the index
        // has the old name no more. In `two-way` the record of the move has it.
        assert_eq!(
            rows_of_a_rename_here(sync_mode, false, "final.txt", lost),
            match sync_mode {
                SyncMode::PushOnly => ["uploaded final.txt"],
                _ => ["renamed report.txt to final.txt in the cloud"],
            },
            "{sync_mode:?}"
        );
    }
}

#[test]
fn a_folder_that_has_its_new_name_in_the_cloud_already_is_a_row_when_this_device_gave_it() {
    for (tagged_by, expected) in [
        (
            None,
            vec![("renamed Photos to Pics in the cloud".to_string(), true)],
        ),
        (Some("another device"), Vec::new()),
    ] {
        let mut device = device_whose_folder_move_got_on(MoveFault::MadeAndTheAnswerLost, false);
        {
            let mut book = device.cloud.book();
            // The daemon finds the folder before the feed names the move.
            book.feed.pop().expect("the feed holds the move");
            if tagged_by.is_some() {
                let tag = format!(
                    "{}9-a0-t1",
                    crate::executor::own_op_id_prefix("otherdev", "default")
                );
                book.folder_tags.insert("Pics".to_string(), tag);
            }
        }
        device.stop();
        let timeline = start_with_a_timeline(&mut device, 100);
        device.converge();
        assert!(device.has_row("Pics/a.jpg"));
        assert_eq!(rows(&timeline), expected, "tagged by {tagged_by:?}");
    }
}

#[test]
fn a_tick_that_is_not_saved_gives_no_row_and_the_next_run_gives_one() {
    let device_with_a_new_file = || {
        let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
        let timeline = start_with_a_timeline(&mut device, 100);
        device.converge();
        std::fs::write(device.local("new.txt"), b"a new file").expect("new file");
        (device, timeline)
    };
    // How many ticks a daemon needs to record the upload.
    let (mut counted, timeline) = device_with_a_new_file();
    let mut ticks_to_the_row = 0;
    while rows(&timeline).is_empty() {
        counted.tick(1_000);
        ticks_to_the_row += 1;
        assert!(ticks_to_the_row < 40, "the upload lands");
    }

    let (mut device, timeline) = device_with_a_new_file();
    for _ in 1..ticks_to_the_row {
        device.tick(1_000);
    }
    assert!(device.cloud.root.join("new.txt").exists());
    assert!(matches!(
        device.tick_that_is_not_saved(1_000),
        DaemonRuntimeError::TickNotSaved(_)
    ));
    assert!(rows(&timeline).is_empty(), "{:?}", rows(&timeline));

    device.stop();
    device.start();
    device.running().runtime.attach_timeline(timeline.clone());
    device.converge();
    assert!(device.has_row("new.txt"));
    assert_eq!(rows(&timeline), [("uploaded new.txt".to_string(), false)]);
}
