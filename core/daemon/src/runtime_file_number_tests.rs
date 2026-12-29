//! Another file with the size and the time of the synced one can take its
//! place: a package tool and an archive give each file one fixed time. Its
//! content decides what it is, and only the file here is read for it.

use super::*;

/// The date that npm gives each file of a package.
const ONE_TIME: Duration = Duration::from_secs(499_162_500);
const SYNCED: &str = "version 1.0";
const ANOTHER: &str = "version 1.1";
const FROM_THE_CLOUD: &str = "the cloud has this one";

/// Puts another file at `path`, as a tool does that writes a file next to it
/// and then gives it the name.
fn put_another_file(device: &Device, path: &str, body: &str) {
    let new = device.temp.path().join("new");
    std::fs::write(&new, body).expect("file");
    let file = std::fs::File::options().write(true).open(&new);
    file.and_then(|file| file.set_modified(SystemTime::UNIX_EPOCH + ONE_TIME))
        .expect("time");
    std::fs::rename(new, device.local(path)).expect("it takes the name");
}

/// A device in sync with `files` files of [`SYNCED`], all with one time. `None`
/// where nothing tells its files apart.
pub(super) fn device_with(files: usize, sync_mode: SyncMode, without_ids: bool) -> Option<Device> {
    let mut device = Device::new(SyncMode::TwoWay);
    device.cloud.book().without_ids = without_ids;
    if !numbers_count_at(&device.watch_root) {
        return None;
    }
    std::fs::create_dir(device.local("pkg")).expect("folder");
    for file in 0..files {
        put_another_file(&device, &format!("pkg/{file}.js"), SYNCED);
    }
    device.start();
    device.converge_in_steps_of(1_000);
    device.scan();
    device.stop();
    device.sync_mode = sync_mode;
    Some(device)
}

/// Puts `count` more synced files on both sides, with the rows that a sync
/// writes: a thousand uploads would take most of the time of a test.
pub(super) fn add_synced_files(device: &Device, count: usize) {
    let mut state_db = DurableStateDb::open(device.temp.path().join("state/vapor.sqlite"))
        .expect("the state database");
    state_db.keep_the_numbers_of_files(true);
    state_db.keep_the_change_times_of_files(vapor_platform::fs_ops::volume_keeps_change_times(
        &device.watch_root,
    ));
    let hash = vapor_providers::filesystem::hash_hex_of_bytes(SYNCED.as_bytes());
    let at = timestamp_ms(device.now_ms);
    let added = state_db.in_one_write(|state_db| {
        for file in 0..count {
            let name = format!("pkg/more-{file}.js");
            put_another_file(device, &name, SYNCED);
            let there = device.cloud.root.join(&name);
            std::fs::write(&there, SYNCED).expect("the cloud file");
            let [here, there] =
                [device.local(&name), there].map(|path| std::fs::metadata(path).expect("the file"));
            state_db.record_synced_version(
                &device.local(&name),
                &hash,
                here.len(),
                crate::local_version::LocalVersion::of(&here),
                there.modified().ok(),
                "op",
                at,
            )?;
        }
        Ok(())
    });
    added.expect("the rows");
}

fn numbers_count_at(root: &Path) -> bool {
    let metadata = std::fs::metadata(root).expect("the root");
    vapor_platform::fs_ops::volume_tells_folders_apart(root)
        && vapor_platform::fs_ops::number_of_a_file(&metadata).is_some()
}

/// The number that the index has for each file, and the one of the file here.
fn numbers(device: &Device) -> Vec<(Option<u64>, Option<u64>)> {
    let rows = device
        .runtime()
        .state_db()
        .sync_index_rows_under(&device.watch_root);
    rows.expect("rows")
        .into_iter()
        .map(|row| {
            let metadata = std::fs::metadata(&row.path).expect("the file");
            let here = vapor_platform::fs_ops::number_of_a_file(&metadata);
            (row.local_number, here)
        })
        .collect()
}

fn all_numbers_are_known(device: &Device) -> bool {
    let numbers = numbers(device);
    !numbers.is_empty()
        && numbers
            .iter()
            .all(|(row, here)| row.is_some() && row == here)
}

#[test]
fn another_file_with_the_size_and_the_time_of_the_synced_one_is_an_edit() {
    for (mode, runs, without_ids) in [
        (SyncMode::TwoWay, false, false),
        (SyncMode::TwoWay, false, true),
        (SyncMode::TwoWay, true, false),
        (SyncMode::PushOnly, false, false),
        (SyncMode::PushOnly, true, false),
        (SyncMode::PullOnly, false, false),
        (SyncMode::PullOnly, false, true),
    ] {
        let case = format!("{mode:?}, Vapor runs: {runs}, no ids: {without_ids}");
        let Some(mut device) = device_with(2, mode, without_ids) else {
            return;
        };
        if runs {
            device.start();
            device.converge();
        }
        put_another_file(&device, "pkg/0.js", ANOTHER);
        if runs {
            device.report_local_event(&device.local("pkg/0.js"), FsEventKind::Renamed);
        } else {
            device.start();
        }
        device.converge();

        // A mirror of the cloud puts the version of the cloud back.
        let wanted = match mode {
            SyncMode::PullOnly => SYNCED,
            _ => ANOTHER,
        };
        let both = [("pkg/0.js", wanted), ("pkg/1.js", SYNCED)]
            .map(|(name, body)| (name.to_string(), body.as_bytes().to_vec()));
        assert_eq!(names_and_bodies(&device.watch_root), both, "{case}");
        assert_eq!(names_and_bodies(&device.cloud.root), both, "{case}");
        assert!(
            all_numbers_are_known(&device),
            "{case}: {:?}",
            numbers(&device)
        );
    }
}

/// An install that puts the same files there again costs reads on this device,
/// and none of the cloud.
#[test]
fn a_thousand_new_copies_with_the_same_content_ask_the_cloud_nothing() {
    for (mode, files) in [(SyncMode::TwoWay, 1_000), (SyncMode::PullOnly, 50)] {
        let Some(mut device) = device_with(1, mode, false) else {
            return;
        };
        add_synced_files(&device, files - 1);
        put_another_file(&device, "pkg/0.js", SYNCED);
        for file in 0..files - 1 {
            put_another_file(&device, &format!("pkg/more-{file}.js"), SYNCED);
        }
        let asked = |device: &Device| {
            let book = device.cloud.book();
            let looks = book.stats.values().sum::<usize>();
            let reads = book.hash_reads.values().sum::<usize>();
            (looks, reads, book.hashes)
        };
        let (traffic, before) = (device.cloud.traffic(), asked(&device));
        device.start();
        device.converge_in_steps_of(1_000);

        assert_eq!(device.cloud.traffic(), traffic, "{mode:?}");
        assert_eq!(asked(&device), before, "{mode:?}");
        assert_eq!(numbers(&device).len(), files, "{mode:?}");
        assert!(all_numbers_are_known(&device), "{mode:?}");
    }
}

/// A restore gives each file another number, and the first scan of an index
/// that has no number yet finds one for each file. Neither reads a file.
#[test]
fn a_restored_folder_and_an_index_with_no_numbers_compare_no_file() {
    for restored in [true, false] {
        let Some(mut device) = device_with(3, SyncMode::TwoWay, false) else {
            return;
        };
        if restored {
            let (root, old) = (device.watch_root.clone(), device.temp.path().join("old"));
            std::fs::rename(&root, &old).expect("the disk before");
            std::fs::create_dir(&root).expect("the restored folder");
            std::fs::copy(old.join(".vapor-root"), root.join(".vapor-root")).expect("marker");
            copy_with_times(
                &old.join("pkg"),
                &root.join("pkg"),
                &["0.js", "1.js", "2.js"],
            );
        }
        device.start();
        let state_db = device.running().runtime.state_db_mut();
        state_db.fail_writes("INSERT", "queue_intents", "NEW.kind = 'compare_content'");
        if !restored {
            assert_eq!(state_db.forget_the_numbers_of_files().expect("write"), 3);
        }
        device.converge();
        assert!(all_numbers_are_known(&device), "restored: {restored}");
    }
}

/// `tar` and `rsync` give the folder that they fill an older date, and on a Mac
/// the time when the folder was made moves with it. The numbers still count.
#[test]
fn an_older_date_on_the_sync_folder_hides_no_new_file() {
    let Some(mut device) = device_with(2, SyncMode::TwoWay, false) else {
        return;
    };
    put_another_file(&device, "pkg/0.js", ANOTHER);
    std::fs::File::open(&device.watch_root)
        .and_then(|folder| folder.set_modified(SystemTime::UNIX_EPOCH + ONE_TIME))
        .expect("an older date");
    device.start();
    device.converge();
    let there = std::fs::read_to_string(device.cloud.root.join("pkg/0.js"));
    assert_eq!(there.expect("the file"), ANOTHER);
}

/// A disk with a copy of the folder comes to the path while Vapor runs. The
/// numbers of the disk before go, and a scan finds those of this one, with no
/// word from the user.
#[test]
fn a_scan_follows_when_another_disk_gives_the_numbers() {
    let _hooks = crate::root_identity::DiskHooks;
    let mark = |mark: &str| crate::root_identity::VOLUME_MARK.set(Some(mark.to_string()));
    mark("one");
    let Some(mut device) = device_with(2, SyncMode::TwoWay, false) else {
        return;
    };
    device.start();
    device.converge();
    assert!(all_numbers_are_known(&device));
    mark("two");
    let step = 1_000 * vapor_shared::constants::engine::ROOT_CHECK_INTERVAL_SECONDS;
    let forgot = (0..20).any(|_| {
        device.tick(step / 10);
        numbers(&device).iter().all(|(row, _)| row.is_none())
    });
    assert!(forgot, "{:?}", numbers(&device));
    // The files have their times from before, so nobody reads them for the new numbers.
    let before = crate::local_hash::content_reads_on_this_thread();
    device.converge();
    device.scan();
    let reads = crate::local_hash::content_reads_on_this_thread() - before;
    assert_eq!(reads, 0);
    assert!(all_numbers_are_known(&device), "{:?}", numbers(&device));
}

/// FAT32 and exFAT make the numbers up, and a share has those of its server.
#[test]
fn a_volume_that_keeps_no_numbers_gives_the_index_none() {
    let Some(mut device) = device_with(2, SyncMode::TwoWay, false) else {
        return;
    };
    crate::root_identity::NOTHING_TELLS_FOLDERS_APART.set(true);
    put_another_file(&device, "pkg/0.js", SYNCED);
    device.start();
    std::fs::write(device.local("pkg/2.js"), b"a new file").expect("file");
    device.converge();
    device.scan();
    let none = numbers(&device).iter().all(|(row, _)| row.is_none());
    assert!(none, "{:?}", numbers(&device));
}

/// The cloud removed the file, and the user has another one at its place. The
/// row does not describe that file, so its content decides: a new one stays and
/// goes up, and an equal copy goes as the file would.
#[test]
fn a_cloud_removal_takes_an_equal_copy_and_no_other_file() {
    for (the_feed_tells_it, body) in [
        (true, ANOTHER),
        (false, ANOTHER),
        (true, SYNCED),
        (false, SYNCED),
    ] {
        let Some(mut device) = device_with(2, SyncMode::TwoWay, false) else {
            return;
        };
        put_another_file(&device, "pkg/0.js", body);
        device.cloud.remove("pkg/0.js");
        if !the_feed_tells_it {
            device.cloud.lose_the_feed_history();
        }
        device.start();
        device.converge();

        let left = [("pkg/0.js", ANOTHER), ("pkg/1.js", SYNCED)]
            .map(|(name, body)| (name.to_string(), body.as_bytes().to_vec()));
        let left = if body == SYNCED {
            &left[1..]
        } else {
            &left[..]
        };
        let case = format!("the feed tells it: {the_feed_tells_it}, {body}");
        assert_eq!(names_and_bodies(&device.watch_root), left, "{case}");
        assert_eq!(names_and_bodies(&device.cloud.root), left, "{case}");
    }
}

/// The cloud gives the file another name, and the user has a new version of it
/// at the old one. It ends as with an edit that has a time of its own: the new
/// version is on both sides.
#[test]
fn a_new_version_and_a_cloud_rename_end_as_with_any_edit() {
    for without_ids in [false, true] {
        let mut ends = Vec::new();
        for has_a_time_of_its_own in [false, true] {
            let Some(mut device) = device_with(2, SyncMode::TwoWay, without_ids) else {
                return;
            };
            put_another_file(&device, "pkg/0.js", ANOTHER);
            if has_a_time_of_its_own {
                std::fs::write(device.local("pkg/0.js"), ANOTHER).expect("an edit");
            }
            device.cloud.rename("pkg/0.js", "pkg/moved.js");
            device.start();
            device.converge();
            device.scan();

            let here = names_and_bodies(&device.watch_root);
            let case = format!("no ids: {without_ids}, own time: {has_a_time_of_its_own}");
            assert_eq!(here, names_and_bodies(&device.cloud.root), "{case}");
            let is_there = here.iter().any(|(_, body)| body == ANOTHER.as_bytes());
            assert!(is_there, "{case}: {here:?}");
            ends.push(here);
        }
        assert_eq!(ends[0], ends[1], "no ids: {without_ids}");
    }
}

/// A mirror of the cloud reads an equal copy, brings nothing down, and knows
/// the copy from then on.
#[test]
fn a_mirror_keeps_an_equal_copy() {
    let Some(mut device) = device_with(2, SyncMode::PullOnly, false) else {
        return;
    };
    device.start();
    device.converge();
    let traffic = device.cloud.traffic();
    put_another_file(&device, "pkg/0.js", SYNCED);
    device.report_local_event(&device.local("pkg/0.js"), FsEventKind::Renamed);
    device.converge();
    assert_eq!(device.cloud.traffic(), traffic);
    assert!(all_numbers_are_known(&device), "{:?}", numbers(&device));
}

/// The same with an edit in the cloud: both versions stay.
#[test]
fn an_edit_in_the_cloud_and_another_file_here_are_both_kept() {
    let Some(mut device) = device_with(2, SyncMode::TwoWay, false) else {
        return;
    };
    put_another_file(&device, "pkg/0.js", ANOTHER);
    device.cloud.create("pkg/0.js", FROM_THE_CLOUD.as_bytes());
    device.start();
    device.converge();

    for side in [&device.watch_root, &device.cloud.root] {
        let files = names_and_bodies(side);
        assert_eq!(files.len(), 3, "{files:?}");
        for body in [ANOTHER, FROM_THE_CLOUD, SYNCED] {
            let kept = files.iter().any(|(_, kept)| kept == body.as_bytes());
            assert!(kept, "{body}: {files:?}");
        }
    }
}
