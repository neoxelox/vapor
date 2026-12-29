//! A folder that Vapor removes on this device, on a device that reports it a minute
//! later because it was busy or asleep. The report is no removal by the user, so
//! nothing leaves the cloud for it. A folder that the user removes still leaves the
//! cloud, also when the index has no record of it.

use super::*;

/// Longer than the life of any record with a clock.
const LATE_MS: u64 = 60_000;

fn folders_in_the_cloud(device: &Device) -> Vec<String> {
    folders_under(&device.cloud.root)
}

/// Google Drive has a folder whose name is too long for a disk, in a folder that this device
/// does not have. Each try of the download makes that folder here and takes it back. Then
/// somebody removes the long folder.
#[test]
fn a_folder_that_a_failed_download_took_back_stays_in_the_cloud() {
    let mut run = Run::in_sync();
    let (above, long) = {
        let mut book = run.drive.book();
        let above = book.make(ROOT, "odd", true, Vec::new(), BTreeMap::new());
        let long = book.make(&above, &"d".repeat(256), true, Vec::new(), BTreeMap::new());
        let file = book.make(&long, "in.txt", false, b"own a".to_vec(), BTreeMap::new());
        book.other_makes(&file);
        (above, long)
    };
    let minutes = |run: &mut Run, count: usize| {
        for _ in 0..count {
            run.tick(LATE_MS);
            while run.grant(false) {}
            let queue = run.device.runtime().state_db().list_queue_intents(50);
            let queue = queue.expect("the queue").into_iter();
            let removals = queue.filter(|one| one.kind == PendingIntentKind::Delete);
            assert_eq!(removals.count(), 0, "nobody removed a folder");
        }
    };
    minutes(&mut run, 90);
    somebody_removes(&mut run, &long);
    minutes(&mut run, 60);
    assert!(!run.drive.book().is_in_the_trash(&above));
}

/// Another device removes a folder, this device follows, and then the other device makes an
/// empty folder of that name. With a file of the system in the folder here, a worker removes it.
#[test]
fn a_folder_that_left_with_the_cloud_takes_no_new_one_of_its_name_away() {
    let files: &[(&str, &[u8])] = &[("in/sub/a.txt", b"a"), ("next.txt", b"next")];
    for without_ids in [false, true] {
        for has_a_system_file in [false, true] {
            let case = format!("{without_ids}, {has_a_system_file}");
            let mut device = Device::synced_on(SyncMode::TwoWay, files, without_ids);
            if has_a_system_file {
                for folder in ["in", "in/sub"] {
                    let file = device.local(folder).join(".DS_Store");
                    std::fs::write(file, b"the view of a folder").expect("a file of the system");
                }
            }
            device.start();
            device.converge();
            device.cloud.remove_folder("in");
            for _ in 0..200 {
                device.tick(1_000);
                if !device.local("in").exists() {
                    break;
                }
            }
            assert!(!device.local("in").exists(), "{case}");
            std::fs::create_dir(device.cloud.root.join("in")).expect("the new folder");
            device.cloud.announce_folder("in");
            device.converge_in_steps_of(LATE_MS);
            assert_eq!(folders_in_the_cloud(&device), ["in"], "{case}");
        }
    }
}

/// The index can have no record of a folder that synced: a first sync can leave one out that
/// holds only folders, and a version before this one left such states behind.
#[test]
fn a_folder_with_no_record_that_the_user_removes_leaves_the_cloud() {
    let files: &[(&str, &[u8])] = &[
        ("lib/a/one.txt", b"one"),
        ("lib/b/two.txt", b"two"),
        ("next.txt", b"next"),
    ];
    for without_ids in [false, true] {
        for its_files_went_first in [false, true] {
            for step_ms in [1_000, LATE_MS] {
                let case = format!("{without_ids}, {its_files_went_first}, {step_ms}");
                let mut device = Device::synced_on(SyncMode::TwoWay, files, without_ids);
                device.start();
                device.converge();
                for folder in ["lib", "lib/a", "lib/b"].map(|folder| device.local(folder)) {
                    let state_db = device.running().runtime.state_db_mut();
                    state_db.forget_the_record_of(&folder);
                }
                if its_files_went_first {
                    for file in ["lib/a/one.txt", "lib/b/two.txt"] {
                        std::fs::remove_file(device.local(file)).expect("the user removes it");
                    }
                    device.converge_in_steps_of(step_ms);
                }
                std::fs::remove_dir_all(device.local("lib")).expect("the user removes it");
                device.converge_in_steps_of(step_ms);
                device.scan();
                assert!(folders_in_the_cloud(&device).is_empty(), "{case}");
                assert_eq!(files_under(&device.cloud.root), ["next.txt"], "{case}");
                assert_eq!(files_under(&device.watch_root), ["next.txt"], "{case}");
            }
        }
    }
}

/// Vapor removed the folder, and the report of that ended the note about it. The user makes a
/// folder of the name, it syncs, and the user removes it: that removal is the user's.
#[test]
fn a_new_folder_of_the_user_at_the_name_leaves_the_cloud_with_its_removal() {
    for step_ms in [1_000, LATE_MS] {
        let files: &[(&str, &[u8])] = &[("in/a.txt", b"a"), ("next.txt", b"next")];
        let mut device = Device::synced(SyncMode::TwoWay, files);
        device.start();
        device.converge();
        device.cloud.remove_folder("in");
        device.converge_in_steps_of(step_ms);
        let folder = device.local("in");
        assert!(!folder.exists(), "{step_ms}");
        let an_hour_later = timestamp_ms(device.now_ms + 3_600_000);
        let echoes = &mut device.running().runtime.local_echoes;
        let is_noted = echoes.removed_the_folder(&folder, an_hour_later);
        assert!(!is_noted, "{step_ms}: the report ended the note");
        std::fs::create_dir(&folder).expect("a new folder");
        std::fs::write(device.local("in/b.txt"), b"b").expect("a new file");
        device.converge_in_steps_of(step_ms);
        assert!(device.cloud.root.join("in/b.txt").is_file(), "{step_ms}");
        std::fs::remove_dir_all(device.local("in")).expect("the user removes it");
        device.converge_in_steps_of(step_ms);
        assert!(folders_in_the_cloud(&device).is_empty(), "{step_ms}");
    }
}

/// The user removes a folder. Google Drive puts a folder into the trash with all that it holds,
/// so what another device brings into it around that request comes back with it. The daemon can
/// stop right after the request, and its answer can be lost.
#[test]
fn what_comes_into_a_folder_as_its_removal_goes_out_brings_it_back() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Comes {
        AFile,
        AFolderWithFiles,
    }
    for comes in [Comes::AFile, Comes::AFolderWithFiles] {
        for before in [true, false] {
            for end in ["an answer", "no answer", "a stop"] {
                let case = format!("{comes:?}, before the request: {before}, {end}");
                let mut run = Run::in_sync();
                let [folder, other] =
                    ["src", "lib/b"].map(|path| run.drive.book().at(path).expect("a folder"));
                run.step(Who::Here, &Step::Remove("src".to_string()));
                let removal = format!("PATCH files/{folder} into the trash");
                run.reaches(&removal, None, 1_000);
                let brings_it = |run: &mut Run| {
                    let mut book = run.drive.book();
                    if comes == Comes::AFile {
                        let (body, none) = (b"own new".to_vec(), BTreeMap::new());
                        let new = book.make(&folder, "new.txt", false, body, none);
                        book.other_makes(&new);
                    } else {
                        book.objects.get_mut(&other).expect("it").parent = folder.clone();
                        book.note(&other);
                    }
                };
                if before {
                    brings_it(&mut run);
                }
                let ticket = run.waiting(&removal);
                let answer = match end {
                    "no answer" => Fault::AnswerLost,
                    _ => Fault::None,
                };
                run.let_go(ticket, answer);
                if !before {
                    brings_it(&mut run);
                }
                if end == "a stop" {
                    run.restart();
                }
                run.run_out(900_000);
                run.asks_for_a_scan();
                run.run_out(300_000);
                let (here, there) = run.both_sides();
                let expected: &[&str] = match comes {
                    Comes::AFile => &["src/new.txt"],
                    Comes::AFolderWithFiles => &["src/b/LICENSE", "src/b/index.js"],
                };
                let names = there.iter().map(|(name, _)| name.as_str());
                let in_it: Vec<&str> = names.filter(|name| name.starts_with("src")).collect();
                assert_eq!(in_it, expected, "{case}");
                assert_eq!(here, there, "{case}");
            }
        }
    }
}

/// A note about a folder that Vapor removed can be out of date: what is there now was never
/// reported. When the index knows something at the path or under it, the removal is the user's.
#[test]
fn an_old_note_hides_no_removal_of_something_that_synced() {
    let files: &[(&str, &[u8])] = &[("in/a.txt", b"a"), ("next.txt", b"next")];
    for (known, without_ids) in [
        ("a file under it", false),
        ("a file under it", true),
        ("the folder, by its id", false),
        (
            "the folder, on a disk that does not tell folders apart",
            false,
        ),
        ("the folder, with no id", true),
        ("a file at the path", false),
    ] {
        let case = format!("{known}, without ids: {without_ids}");
        let mut device = Device::synced_on(SyncMode::TwoWay, files, without_ids);
        device.start();
        device.converge();
        let mut path = device.local("in");
        if known.starts_with("a file") {
            // Only the files count here.
            let state_db = device.running().runtime.state_db_mut();
            state_db.forget_the_record_of(&path);
        } else {
            std::fs::remove_file(device.local("in/a.txt")).expect("the user removes it");
            device.converge();
            let now = timestamp_ms(device.now_ms);
            let state_db = device.running().runtime.state_db_mut();
            let id = state_db.synced_folder_id(&path).expect("read");
            if known.contains("does not tell") {
                let id = id.as_deref().expect("an id");
                (state_db.record_synced_folder_as(&path, id, None, now)).expect("its record");
            }
            let mark = state_db.folder_mark(&path).expect("read");
            assert_eq!(mark.is_none(), known.contains("does not tell"), "{case}");
        }
        if known == "a file at the path" {
            path = device.local("next.txt");
        }
        assert!(
            device
                .cloud
                .root
                .join(path.file_name().expect("a name"))
                .exists()
        );

        let now = timestamp_ms(device.now_ms);
        let echoes = &mut device.running().runtime.local_echoes;
        echoes.record_folder_removal(&path, now);
        device.tick(LATE_MS);
        match path.is_dir() {
            true => std::fs::remove_dir_all(&path).expect("the user removes it"),
            false => std::fs::remove_file(&path).expect("the user removes it"),
        }
        device.converge();
        assert!(
            !device
                .cloud
                .root
                .join(path.file_name().expect("a name"))
                .exists(),
            "{case}"
        );
    }
}
