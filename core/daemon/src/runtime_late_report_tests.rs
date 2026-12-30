//! What Vapor removes or renames on this device, on a device that reports it late because it was
//! busy or asleep. The report is no removal by the user, so nothing leaves the cloud for it. What
//! the user removes still leaves the cloud, also when the index has no record of the folder.

use super::*;

/// Later than the time for which a removal by Vapor needs no other proof.
const LATE_MS: u64 = 60_000;
/// Later than the time for which Vapor remembers a rename that it made.
const LATE_FOR_A_RENAME_MS: u64 = 360_000;

fn folders_in_the_cloud(device: &Device) -> Vec<String> {
    folders_under(&device.cloud.root)
}

/// Google Drive is busy each time that this device starts to fetch a file. Each try makes the
/// folders of the file here and takes them back. Then somebody removes the inner folder.
#[test]
fn a_folder_that_a_failed_download_took_back_stays_in_the_cloud() {
    let mut run = Run::in_sync();
    let (above, inner, file) = {
        let mut book = run.drive.book();
        let above = book.make(ROOT, "odd", true, Vec::new(), BTreeMap::new());
        let inner = book.make(&above, "deep", true, Vec::new(), BTreeMap::new());
        let file = book.make(&inner, "in.txt", false, b"own a".to_vec(), BTreeMap::new());
        book.other_makes(&file);
        (above, inner, file)
    };
    let asks = format!("GET files/{file}");
    let minutes = |run: &mut Run, count: usize| {
        for _ in 0..count {
            run.tick(LATE_MS);
            while run.let_others_go(None, Some(&asks)) {
                let stages = run.device.runtime().staged_executor.active_stages();
                let starts = |stage: &str| stage.starts_with("Download");
                let fetches = stages.iter().any(|one| starts(&format!("{:?}", one.3)));
                let fault = if fetches { Fault::Busy } else { Fault::None };
                run.let_go(run.waiting(&asks), fault);
            }
            let queue = run.device.runtime().state_db().list_queue_intents(50);
            let queue = queue.expect("the queue").into_iter();
            let removals = queue.filter(|one| one.kind == PendingIntentKind::Delete);
            assert_eq!(removals.count(), 0, "nobody removed a folder");
        }
    };
    let echoes = |run: &mut Run| run.device.running().suppressed_echoes;
    let before = echoes(&mut run);
    minutes(&mut run, 90);
    assert!(echoes(&mut run) > before, "a report of the folder came");
    // A try can be at work after any number of minutes, because a slow machine moves the
    // tries. Its folder goes when it ends.
    let works = |run: &Run| {
        let stages = run.device.runtime().staged_executor.active_stages();
        !stages.is_empty()
    };
    for _ in 0..3 {
        if works(&run) {
            minutes(&mut run, 1);
        }
    }
    assert!(!run.device.local("odd").exists(), "the folder goes again");
    somebody_removes(&mut run, &inner);
    minutes(&mut run, 60);
    assert!(!run.drive.book().is_in_the_trash(&above));
}

/// Another device takes something away, this device follows, and then the other device makes
/// empty folders at the old paths. They stay, whatever was there before: folders, a file, or a
/// folder or a file that got another name.
#[test]
fn an_empty_folder_at_a_path_that_vapor_emptied_stays_in_the_cloud() {
    let files: &[(&str, &[u8])] = &[
        ("in/sub/a.txt", b"a"),
        ("old.txt", b"old"),
        ("next.txt", b"next"),
    ];
    type Act = fn(&Device);
    let cases: [(&str, Act, &[&str], u64); 4] = [
        (
            "a folder goes",
            |device| device.cloud.remove_folder("in"),
            &["in", "in/sub"],
            LATE_MS,
        ),
        (
            "a file goes",
            |device| device.cloud.remove("old.txt"),
            &["old.txt"],
            LATE_MS,
        ),
        (
            "a folder gets another name",
            |device| device.cloud.rename("in", "out"),
            &["in", "in/sub"],
            LATE_FOR_A_RENAME_MS,
        ),
        (
            "a file gets another name",
            |device| device.cloud.rename("old.txt", "new.txt"),
            &["old.txt"],
            LATE_FOR_A_RENAME_MS,
        ),
    ];
    for (what, act, left, late_ms) in cases {
        for without_ids in [false, true] {
            for has_a_system_file in [false, true] {
                let case = format!("{what}, {without_ids}, {has_a_system_file}");
                let mut device = Device::synced_on(SyncMode::TwoWay, files, without_ids);
                if has_a_system_file {
                    let file = device.local("in/sub/.DS_Store");
                    std::fs::write(file, b"the view of a folder").expect("a file of the system");
                }
                device.start();
                device.converge();
                act(&device);
                for _ in 0..200 {
                    device.tick(1_000);
                    if !device.local(left[0]).exists() {
                        break;
                    }
                }
                assert!(!device.local(left[0]).exists(), "{case}");
                for folder in left {
                    std::fs::create_dir(device.cloud.root.join(folder)).expect("the new folder");
                    device.cloud.announce_folder(folder);
                }
                let before = device.running().suppressed_echoes;
                device.tick(late_ms);
                assert!(
                    device.running().suppressed_echoes > before,
                    "{case}: a late report"
                );
                device.converge_in_steps_of(LATE_MS);
                for folder in left {
                    assert!(device.cloud.root.join(folder).is_dir(), "{case}: {folder}");
                }
            }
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

/// Vapor removed the folder. The user makes a folder of the name, it syncs, and the user removes
/// it: that removal is the user's.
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

/// The record of a removal by Vapor can be out of date: what is there now was never reported. When the index knows something at the path or under it, the removal is the user's.
/// Some disks do not tell a folder from another one, as each disk on Windows, and there the
/// index knows a folder by its id alone.
#[test]
fn an_old_record_hides_no_removal_of_something_that_synced() {
    use crate::root_identity::{NOTHING_TELLS_FOLDERS_APART, what_tells_a_folder_inside};
    let files: &[(&str, &[u8])] = &[("in/a.txt", b"a"), ("next.txt", b"next")];
    for nothing_tells in [false, true] {
        NOTHING_TELLS_FOLDERS_APART.set(nothing_tells);
        for (known, without_ids) in [
            ("a file under it", false),
            ("a file under it", true),
            ("the folder", false),
            ("the folder", true),
            ("a file at the path", false),
        ] {
            let case = format!("{known}, without ids: {without_ids}, {nothing_tells}");
            let mut device = Device::synced_on(SyncMode::TwoWay, files, without_ids);
            device.start();
            device.converge();
            let mut path = device.local("in");
            let the_disk_tells = what_tells_a_folder_inside(&path).is_some();
            if known == "the folder" && without_ids && !the_disk_tells {
                // With no file in it, the index knows nothing there.
                continue;
            }
            if known == "the folder" {
                std::fs::remove_file(device.local("in/a.txt")).expect("the user removes it");
                device.converge();
                let state_db = device.runtime().state_db();
                let id = state_db.synced_folder_id(&path).expect("read");
                let mark = state_db.folder_mark(&path).expect("read");
                let by = (id.is_some(), mark.is_some());
                assert_eq!(by, (!without_ids, the_disk_tells), "{case}");
            } else {
                // Only the files count here.
                let state_db = device.running().runtime.state_db_mut();
                state_db.forget_the_record_of(&path);
            }
            if known == "a file at the path" {
                path = device.local("next.txt");
            }
            let there = device.cloud.root.join(path.file_name().expect("a name"));
            assert!(there.exists(), "{case}");

            let now = timestamp_ms(device.now_ms);
            let echoes = &mut device.running().runtime.local_echoes;
            echoes.record_delete(crate::executor::path_key(&path), now);
            device.tick(LATE_MS);
            match path.is_dir() {
                true => std::fs::remove_dir_all(&path).expect("the user removes it"),
                false => std::fs::remove_file(&path).expect("the user removes it"),
            }
            device.converge();
            assert!(!there.exists(), "{case}");
        }
    }
    NOTHING_TELLS_FOLDERS_APART.set(false);
}

/// Another device moves a folder to the trash of Google Drive, and a folder of its name is there
/// again: another one with a new file, another one that got one of the old files, or the same
/// one with a file less. The feed names the folder alone, or everything in it. What is not in
/// the cloud any more leaves this device, with no scan of everything.
#[test]
fn a_folder_that_was_removed_and_made_again_in_google_drive_leaves_no_old_file_here() {
    #[derive(Clone, Copy, Debug)]
    enum Comes {
        Another,
        WithAPart,
        TheSameWithAFileLess,
    }
    for comes in [
        Comes::Another,
        Comes::WithAPart,
        Comes::TheSameWithAFileLess,
    ] {
        for (seconds, names_all) in [(0, false), (0, true), (20, false), (20, true)] {
            let case = format!("{comes:?} after {seconds} s, the feed names all: {names_all}");
            let mut run = Run::in_sync();
            for name in ["docs/a.txt", "docs/b.txt", "docs/sub/c.txt"] {
                run.step(Who::Here, &write(name, &format!("own {name}")));
            }
            run.run_for(60_000);
            run.rest("the folder");
            grow_old(&mut run);
            let [docs, a] = ["docs", "docs/a.txt"].map(|path| run.drive.book().at(path));
            let (docs, a) = (docs.expect("the folder"), a.expect("a file"));
            if names_all {
                somebody_removes(&mut run, &docs);
            } else {
                let mut book = run.drive.book();
                book.objects.get_mut(&docs).expect("the folder").trashed = true;
                let now = book.now_ms;
                book.gone_at.insert(docs.clone(), now);
                book.note(&docs);
            }
            run.run_for(seconds * 1_000);
            if let Comes::TheSameWithAFileLess = comes {
                let mut book = run.drive.book();
                for (id, trashed) in [(&docs, false), (&a, true)] {
                    book.objects.get_mut(id).expect("an object").trashed = trashed;
                    book.note(id);
                }
                book.gone_at.remove(&docs);
            } else {
                let mut book = run.drive.book();
                let again = book.make(ROOT, "docs", true, Vec::new(), BTreeMap::new());
                let text = b"own new".to_vec();
                let new = book.make(&again, "new.txt", false, text, BTreeMap::new());
                book.other_makes(&new);
            }
            if let Comes::WithAPart = comes {
                somebody_gives_the_path(&mut run, &a, "docs/a.txt");
            }
            run.run_for(300_000);
            let (here, there) = run.both_sides();
            assert_eq!(here, there, "{case}");
            assert!(!here.is_empty(), "{case}");
        }
    }
}
