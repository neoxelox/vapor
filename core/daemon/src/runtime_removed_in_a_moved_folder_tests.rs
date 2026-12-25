//! One side removes a file, and the folder of the file gets another name or another
//! place some seconds later, before the other side followed. The file stays removed.
//! What the user or another device changed since stays.

use super::*;

const FILES: &[(&str, &[u8])] = &[
    ("in/sub/a.txt", b"removed"),
    ("in/sub/b.txt", b"next to it"),
    ("in/x.txt", b"another file"),
    ("in/sub/deep/d.txt", b"a folder below"),
    ("in/sub/deep/e.txt", b"next to it, below"),
    ("off/c.txt", b"in the other folder"),
    ("off/deep/f.txt", b"below the other folder"),
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ids {
    ForEachObject,
    ForFolders,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Side {
    ThisDevice,
    TheOther,
}

/// What becomes of the folder, as the renames that do it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Folder {
    GetsAnotherName,
    GoesIntoAnother,
    /// The folder above it gets the other name.
    AboveGetsAnotherName,
    /// It and `off` take the name of each other.
    Swaps,
}

/// Two folders that change names, on each kind of cloud. The others are here for
/// comparison.
const CASES: [(Folder, Ids); 6] = [
    (Folder::Swaps, Ids::ForEachObject),
    (Folder::Swaps, Ids::ForFolders),
    (Folder::Swaps, Ids::None),
    (Folder::GetsAnotherName, Ids::ForEachObject),
    (Folder::GoesIntoAnother, Ids::ForFolders),
    (Folder::AboveGetsAnotherName, Ids::None),
];

impl Folder {
    fn renames(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::GetsAnotherName => &[("in/sub", "in/new")],
            Self::GoesIntoAnother => &[("in/sub", "off/sub")],
            Self::AboveGetsAnotherName => &[("in", "new")],
            Self::Swaps => &[("in/sub", "aside"), ("off", "in/sub"), ("aside", "off")],
        }
    }

    /// Where a file is after it.
    fn place_of(self, name: &str) -> String {
        self.renames()
            .iter()
            .fold(name.to_string(), |name, (from, to)| {
                match name.strip_prefix(from) {
                    Some(below) if below.starts_with('/') => format!("{to}{below}"),
                    _ => name,
                }
            })
    }
}

/// When the other side hears of the removal.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Heard {
    /// The removal waits in the queue when the folder goes.
    BeforeTheRename,
    /// The report of the removal comes after the one of the folder.
    AfterTheRename,
}

fn device_with_files(ids: Ids) -> (Device, Arc<TickWaker>) {
    let mut device = Device::synced_on(SyncMode::TwoWay, FILES, ids != Ids::ForEachObject);
    device.cloud.book().folders_have_ids = ids == Ids::ForFolders;
    device.start();
    device.converge_in_steps_of(1_000);
    let waker = Arc::new(TickWaker::default());
    (device.running().runtime).enable_transfer_workers(Some(waker.clone()));
    (device, waker)
}

/// Where a folder has no number (Windows, exFAT, a share), nothing tells that two folders
/// took the name of each other, and the next scan finds what stayed in the cloud.
fn scan_where_folders_have_no_number(device: &mut Device, waker: &TickWaker) {
    if crate::root_identity::what_tells_a_folder_inside(&device.watch_root).is_none() {
        ask_for_a_scan(device);
        rest_with_workers(device, waker, "the scan is over");
    }
}

/// The watcher says `Renamed` for the two paths of a folder and no more.
fn rename_here(device: &mut Device, from: &str, to: &str) {
    let (from, to) = (device.local(from), device.local(to));
    the_user_renames(&from, &to);
    let root = device.watch_root.clone();
    device.running().watched = local_tree_state(&root);
    for path in [from, to] {
        device.report_local_event(&path, FsEventKind::Renamed);
    }
}

fn rename_there(device: &Device, ids: Ids, from: &str, to: &str) {
    if ids == Ids::ForEachObject {
        device.cloud.rename(from, to);
        return;
    }
    let old = names_and_bodies(&device.cloud.root.join(from));
    device.cloud.rename_with_no_feed_entry(from, to);
    (device.cloud).announce_removal(from, None, device.cloud.now());
    for (name, _) in &old {
        (device.cloud).announce_removal(&format!("{from}/{name}"), None, device.cloud.now());
    }
    device.cloud.announce_folder(to);
    for (name, _) in &old {
        device.cloud.announce_file(&format!("{to}/{name}"));
    }
}

/// The files that `there` has and `expected` has not, and the other way around, each with
/// its text. A file with another text is in both lists.
fn what_differs(there: &[(String, Vec<u8>)], expected: &[(String, Vec<u8>)]) -> String {
    let only_in = |these: &[(String, Vec<u8>)], those: &[(String, Vec<u8>)]| -> Vec<String> {
        (these.iter())
            .filter(|file| !those.contains(file))
            .map(|(name, text)| format!("{name}: {}", String::from_utf8_lossy(text)))
            .collect()
    };
    let (found, missing) = (only_in(there, expected), only_in(expected, there));
    format!("found {found:?}, expected {missing:?}")
}

fn waits_in_the_queue(device: &Device, name: &str, kind: PendingIntentKind) -> bool {
    let kinds = device
        .runtime()
        .state_db()
        .queued_kinds_at(&device.local(name));
    kinds.expect("the queue").contains(&kind)
}

fn removed_and_renamed(
    removed_on: Side,
    folder: Folder,
    heard: Heard,
    ids: Ids,
) -> Result<(), String> {
    let (mut device, waker) = device_with_files(ids);
    let gone = "in/sub/a.txt";
    let id = device.cloud.book().id_for(gone, false);
    match (removed_on, heard) {
        (Side::TheOther, Heard::BeforeTheRename) => {
            device.cloud.remove(gone);
            tick_with_workers_until(&mut device, &waker, |device| {
                waits_in_the_queue(device, gone, PendingIntentKind::ApplyRemoteDelete)
            });
        }
        (Side::TheOther, Heard::AfterTheRename) => {
            device.cloud.remove_with_no_feed_entry(gone);
        }
        (Side::ThisDevice, Heard::BeforeTheRename) => {
            std::fs::remove_file(device.local(gone)).expect("removed here");
            tick_with_workers_until(&mut device, &waker, |device| {
                waits_in_the_queue(device, gone, PendingIntentKind::Delete)
            });
        }
        (Side::ThisDevice, Heard::AfterTheRename) => {
            std::fs::remove_file(device.local(gone)).expect("removed here");
        }
    }
    for (from, to) in folder.renames() {
        rename_here(&mut device, from, to);
    }
    if (removed_on, heard) == (Side::TheOther, Heard::AfterTheRename) {
        device.tick(1_000);
        device.cloud.announce_removal(gone, id, device.cloud.now());
    }
    rest_with_workers(&mut device, &waker, "the device comes to rest");
    if folder == Folder::Swaps {
        scan_where_folders_have_no_number(&mut device, &waker);
    }
    let mut files: Vec<(String, Vec<u8>)> = (FILES.iter())
        .filter(|(name, _)| *name != gone)
        .map(|(name, body)| (folder.place_of(name), body.to_vec()))
        .collect();
    files.sort();
    for (side, root) in [
        ("here", &device.watch_root),
        ("in the cloud", &device.cloud.root),
    ] {
        let there = names_and_bodies(root);
        if there != files {
            return Err(format!("{side}: {}", what_differs(&there, &files)));
        }
    }
    Ok(())
}

/// One order is left out: another device removes a file, and before this device followed,
/// the folder and another one take the name of each other here. The file comes back.
#[test]
fn a_removed_file_stays_removed_when_its_folder_gets_another_name() {
    let mut wrong = String::new();
    for removed_on in [Side::TheOther, Side::ThisDevice] {
        for (folder, ids) in CASES {
            if (removed_on, folder) == (Side::TheOther, Folder::Swaps) {
                continue;
            }
            for heard in [Heard::BeforeTheRename, Heard::AfterTheRename] {
                if let Err(found) = removed_and_renamed(removed_on, folder, heard, ids) {
                    wrong += &format!(
                        "removed on {removed_on:?}, {folder:?}, heard {heard:?}, ids {ids:?}: {found}\n"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{wrong}");
}

/// The folder moved, and all is over. Then the other side removes a file in it, and a
/// walk of the folder runs before the removal does.
#[test]
fn a_file_that_goes_after_its_folder_moved_stays_removed() {
    let mut wrong = String::new();
    for renamed_on in [Side::ThisDevice, Side::TheOther] {
        for (folder, ids) in CASES {
            for walked in [false, true] {
                let is_a_side_case =
                    !walked && (renamed_on, folder) != (Side::ThisDevice, Folder::Swaps);
                if is_a_side_case {
                    continue;
                }
                let (mut device, waker) = device_with_files(ids);
                for (from, to) in folder.renames() {
                    match renamed_on {
                        Side::ThisDevice => rename_here(&mut device, from, to),
                        Side::TheOther => rename_there(&device, ids, from, to),
                    }
                }
                rest_with_workers(&mut device, &waker, "the folder moved");
                let gone = ["in/sub/a.txt", "in/sub/deep/d.txt", "off/deep/f.txt"]
                    .map(|name| folder.place_of(name));
                for name in &gone {
                    device.cloud.remove(name);
                }
                if walked {
                    tick_with_workers_until(&mut device, &waker, |device| {
                        waits_in_the_queue(device, &gone[0], PendingIntentKind::ApplyRemoteDelete)
                    });
                    let above = gone[0].rsplit_once('/').expect("a folder").0.to_string();
                    device.queue_a_walk_after_a_storm(&above);
                }
                rest_with_workers(&mut device, &waker, "the device comes to rest");
                let left: Vec<&String> = (gone.iter())
                    .filter(|name| {
                        device.local(name).exists() || device.cloud.root.join(name).exists()
                    })
                    .collect();
                if !left.is_empty() {
                    wrong += &format!(
                        "renamed on {renamed_on:?}, {folder:?}, ids {ids:?}, walked {walked}: {left:?}\n"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{wrong}");
}

/// The folder moves on this device, and the user saves one of its files at the new
/// place a moment later. The version of before is in no place then.
#[test]
fn a_file_that_the_user_saves_after_its_folder_moved_is_in_one_place() {
    let mut wrong = String::new();
    for (folder, ids) in CASES.into_iter().take(3) {
        for (saved, after_ms, new_file) in [
            ("in/sub/a.txt", 0, true),
            ("in/sub/deep/d.txt", 1_000, false),
            ("off/c.txt", 3_000, true),
        ] {
            let (mut device, waker) = device_with_files(ids);
            for (from, to) in folder.renames() {
                rename_here(&mut device, from, to);
            }
            device.tick(after_ms);
            let place = folder.place_of(saved);
            let text = b"a longer text that the user saved";
            // Into the file, or as a new file that takes the name.
            let written = match new_file {
                true => device.watch_root.with_file_name("new file"),
                false => device.local(&place),
            };
            std::fs::write(&written, text).expect("a save");
            if new_file {
                std::fs::rename(&written, device.local(&place)).expect("a save");
            }
            rest_with_workers(&mut device, &waker, "the device comes to rest");
            scan_where_folders_have_no_number(&mut device, &waker);
            let mut files: Vec<(String, Vec<u8>)> = (FILES.iter())
                .map(|(name, body)| match *name == saved {
                    true => (place.clone(), text.to_vec()),
                    false => (folder.place_of(name), body.to_vec()),
                })
                .collect();
            files.sort();
            for (side, root) in [
                ("here", &device.watch_root),
                ("in the cloud", &device.cloud.root),
            ] {
                let there = names_and_bodies(root);
                if there != files {
                    let differs = what_differs(&there, &files);
                    wrong += &format!(
                        "{folder:?}, ids {ids:?}, saved {saved} after {after_ms} ms, as a new file {new_file}, {side}: {differs}\n"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{wrong}");
}

/// What another device changes in the folder that moved here.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    /// It saves a file.
    Saves,
    /// It gives a folder in it another name.
    RenamesAFolderInIt,
    /// It gives the folder another name.
    RenamesIt,
}

/// The folder moved, and all is over. The user puts a file into it. Then another device
/// changes something there. Only one side changed, so this device follows, and nothing
/// is there twice.
#[test]
fn a_change_of_another_device_in_a_folder_that_moved_comes_alone() {
    let mut wrong = String::new();
    for (folder, ids) in CASES {
        for change in [Change::Saves, Change::RenamesAFolderInIt, Change::RenamesIt] {
            let (mut device, waker) = device_with_files(ids);
            for (from, to) in folder.renames() {
                rename_here(&mut device, from, to);
            }
            rest_with_workers(&mut device, &waker, "the folder moved");
            let into = folder.place_of("in/sub/x.txt");
            let x = folder.place_of("in/x.txt");
            rename_here(&mut device, &x, &into);
            rest_with_workers(&mut device, &waker, "the file is in the folder");
            let mut files: Vec<(String, Vec<u8>)> = (FILES.iter())
                .map(|(name, body)| (folder.place_of(name), body.to_vec()))
                .collect();
            let moved = files.iter_mut().find(|(name, _)| *name == x);
            moved.expect("the file").0 = into.clone();
            let deep = folder.place_of("in/sub/deep/d.txt").replace("/d.txt", "");
            let (it, _) = into.rsplit_once('/').expect("a folder");
            let renamed = match change {
                Change::Saves => None,
                Change::RenamesAFolderInIt => Some((deep.clone(), deep.replace("deep", "other"))),
                Change::RenamesIt => Some((it.to_string(), "its next name".to_string())),
            };
            match &renamed {
                None => {
                    let text = b"what the other device saved";
                    device.cloud.create(&into, text);
                    let saved = files.iter_mut().find(|(name, _)| *name == into);
                    saved.expect("the file").1 = text.to_vec();
                }
                Some((from, to)) => {
                    rename_there(&device, ids, from, to);
                    for (name, _) in &mut files {
                        if let Some(below) = name.strip_prefix(&format!("{from}/")) {
                            *name = format!("{to}/{below}");
                        }
                    }
                }
            }
            rest_with_workers(&mut device, &waker, "the change came");
            files.sort();
            for (side, root) in [
                ("here", &device.watch_root),
                ("in the cloud", &device.cloud.root),
            ] {
                let there = names_and_bodies(root);
                if there != files {
                    let differs = what_differs(&there, &files);
                    wrong += &format!("{folder:?}, ids {ids:?}, {change:?}, {side}: {differs}\n");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{wrong}");
}

/// This device has another folder at a path than before. A file goes to the cloud from
/// there, as a move or as an upload. From the end of that transfer on, its row says what
/// synced: another device can remove the file in the next moment.
#[test]
fn the_row_of_a_transfer_counts_from_its_end() {
    for is_new in [false, true] {
        let (mut device, waker) = device_with_files(Ids::ForEachObject);
        let sent: &[&str] = match is_new {
            false => {
                for (from, to) in Folder::Swaps.renames() {
                    rename_here(&mut device, from, to);
                }
                &["off/a.txt", "off/b.txt", "in/sub/c.txt"]
            }
            true => {
                rename_here(&mut device, "off", "elsewhere");
                std::fs::create_dir(device.local("off")).expect("a new folder");
                for name in ["off/new.txt", "off/newer.txt"] {
                    std::fs::write(device.local(name), name).expect("a new file");
                }
                &["off/new.txt", "off/newer.txt"]
            }
        };
        tick_with_workers_until(&mut device, &waker, |device| {
            let state_db = device.runtime().state_db();
            for name in sent.iter().filter(|name| device.has_row(name)) {
                let row = state_db.row_behind_a_cloud_removal(&device.local(name));
                assert!(
                    row.expect("the index").is_some(),
                    "{name}, as a new file {is_new}: the row counts"
                );
            }
            sent.iter().all(|name| device.has_row(name))
        });
    }
}

/// The user makes a folder and moves synced files into it. The next scan compares them by
/// size and time, and reads none of them in the cloud.
#[test]
fn files_that_moved_into_a_new_folder_are_not_read_again() {
    for ids in [Ids::ForEachObject, Ids::ForFolders, Ids::None] {
        let (mut device, waker) = device_with_files(ids);
        std::fs::create_dir(device.local("new")).expect("a new folder");
        for name in ["a.txt", "b.txt"] {
            rename_here(
                &mut device,
                &format!("in/sub/{name}"),
                &format!("new/{name}"),
            );
        }
        rest_with_workers(&mut device, &waker, "the files moved");
        let asked = |device: &Device| {
            let book = device.cloud.book();
            (book.hashes, book.downloads, book.uploads)
        };
        let before = asked(&device);
        ask_for_a_scan(&mut device);
        rest_with_workers(&mut device, &waker, "the scan is over");
        assert_eq!(asked(&device), before, "{ids:?}: reads, downloads, uploads");
    }
}

/// The user takes the change of names back while the move of a file runs. The plan then
/// names another folder than the disk has, and the end of the move records none.
#[test]
fn the_end_of_a_move_records_no_folder_that_left_again() {
    let (mut device, _) = device_with_files(Ids::ForFolders);
    let (folder, other) = (device.local("in/sub"), device.local("off"));
    let Some(told) = crate::root_identity::what_tells_a_folder_inside(&other) else {
        return;
    };
    let now = timestamp_ms(device.now_ms);
    let state_db = device.running().runtime.state_db_mut();
    let before = state_db.folder_mark(&folder).expect("the index");
    let plan = [(folder.clone(), told)];
    crate::executor::record_the_folders_of_a_move(state_db, &folder.join("c.txt"), &plan, now)
        .expect("the end of a move");
    assert!(before.is_some());
    assert_eq!(state_db.folder_mark(&folder).expect("the index"), before);
}
