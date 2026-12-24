//! Two folders can hold files of the same names, sizes, and times with other
//! content: a package tool and an archive give each file one fixed time. No
//! folder and no file gets the cloud object of another one for that.

use super::*;
use vapor_shared::constants::engine as constants_of_the_engine;

/// The date that npm gives each file of a package.
const ONE_TIME: Duration = Duration::from_secs(499_162_500);

/// What says which folder of this device is which.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Told {
    Volume,
    /// exFAT, FAT32, a share, and Windows today.
    Nothing,
    /// The cloud has no ids, as a folder on a disk.
    VolumeWithNoIds,
}

const ALL_TOLD: [Told; 3] = [Told::Volume, Told::Nothing, Told::VolumeWithNoIds];

/// What the user puts at the old place of the first package.
#[derive(Clone, Copy, Debug)]
enum AtTheOldPlace {
    Nothing,
    AFile,
    ANewFolder,
}

fn write_at_one_time(path: &Path, body: &str) {
    std::fs::write(path, body).expect("file");
    let file = std::fs::File::options().write(true).open(path);
    file.and_then(|file| file.set_modified(SystemTime::UNIX_EPOCH + ONE_TIME))
        .expect("time");
}

/// A device in sync with packages of one shape in it.
fn device_with(packages: usize, same_licence: bool, told: Told) -> Device {
    let mut device = Device::new(SyncMode::TwoWay);
    device.cloud.book().without_ids = told == Told::VolumeWithNoIds;
    crate::root_identity::NOTHING_TELLS_FOLDERS_APART.set(told == Told::Nothing);
    for package in 0..packages {
        let folder = device.local(&format!("pkg{package}"));
        std::fs::create_dir_all(&folder).expect("folder");
        write_at_one_time(
            &folder.join("package.json"),
            &format!("{{\"name\": \"pkg{package}\"}}"),
        );
        write_at_one_time(
            &folder.join("index.js"),
            &format!("module.exports = {package};"),
        );
        if same_licence {
            write_at_one_time(&folder.join("LICENSE"), "the same for all");
        }
    }
    device.start();
    device.converge();
    device.scan();
    device
}

/// What differs between the two sides, when nothing asks the user.
fn differences(device: &Device) -> Vec<String> {
    let text = |body: &[u8]| String::from_utf8_lossy(body).into_owned();
    let (here, there) = (
        names_and_bodies(&device.watch_root),
        names_and_bodies(&device.cloud.root),
    );
    let only = |side: &str, one: &[(String, Vec<u8>)], other: &[(String, Vec<u8>)]| {
        let only = one.iter().filter(|file| !other.contains(file));
        only.map(|(name, body)| format!("{side} {name}: {}", text(body)))
            .collect::<Vec<_>>()
    };
    let asked: Vec<_> = open_questions(device)
        .into_iter()
        .filter_map(|question| question.path)
        .collect();
    let mut wrong = only("here", &here, &there);
    wrong.extend(only("cloud", &there, &here));
    wrong.retain(|_| asked.is_empty());
    wrong
}

#[test]
fn packages_of_one_shape_that_get_another_name_keep_their_content_in_the_cloud() {
    let mut wrong = String::new();
    for told in ALL_TOLD {
        for at in [
            AtTheOldPlace::Nothing,
            AtTheOldPlace::AFile,
            AtTheOldPlace::ANewFolder,
        ] {
            for (packages, same_licence) in [(2, false), (2, true), (3, false)] {
                let mut device = device_with(packages, same_licence, told);
                for package in 0..packages {
                    let [old, new] =
                        ["", ".old"].map(|end| device.local(&format!("pkg{package}{end}")));
                    std::fs::rename(old, new).expect("the user renames it");
                }
                let place = device.local("pkg0");
                match at {
                    AtTheOldPlace::Nothing => {}
                    AtTheOldPlace::AFile => std::fs::write(place, b"a file").expect("file"),
                    AtTheOldPlace::ANewFolder => {
                        std::fs::create_dir(&place).expect("folder");
                        write_at_one_time(&place.join("package.json"), "{\"name\": \"new0\"}");
                        write_at_one_time(&place.join("index.js"), "module.exports = 9;");
                    }
                }
                device.converge_in_steps_of(1_000);
                device.scan();
                let differs = differences(&device);
                if !differs.is_empty() {
                    let moves = device.cloud.book().moves.clone();
                    wrong += &format!(
                        "\n{told:?}, {at:?}, {packages} packages, licence {same_licence}: {differs:?}, moves {moves:?}"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}\n");
}

/// A tool puts a new version next to the old one and removes the old one. The
/// name and the number in `package.json` have the same length in both.
#[test]
fn a_new_version_next_to_the_old_one_goes_up_with_its_own_content() {
    let mut wrong = String::new();
    for told in ALL_TOLD {
        for same_licence in [false, true] {
            for the_old_one_goes_first in [false, true] {
                let mut device = device_with(1, same_licence, told);
                let [old, new] = ["pkg0", "pkg1"].map(|name| device.local(name));
                if the_old_one_goes_first {
                    std::fs::remove_dir_all(&old).expect("removal");
                }
                std::fs::create_dir(&new).expect("folder");
                write_at_one_time(&new.join("package.json"), "{\"name\": \"pkg1\"}");
                write_at_one_time(&new.join("index.js"), "module.exports = 1;");
                if same_licence {
                    write_at_one_time(&new.join("LICENSE"), "the same for all");
                }
                if !the_old_one_goes_first {
                    std::fs::remove_dir_all(&old).expect("removal");
                }
                device.converge_in_steps_of(1_000);
                device.scan();
                let differs = differences(&device);
                if !differs.is_empty() {
                    let moves = device.cloud.book().moves.clone();
                    wrong += &format!(
                        "\n{told:?}, licence {same_licence}: {differs:?}, moves {moves:?}"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}\n");
}

/// Another device replaces a file by one of the same size and time, and the
/// feed has nothing about it. The scan sees another cloud object.
#[test]
fn another_cloud_object_of_the_same_size_and_time_comes_down() {
    let mut device = device_with(1, false, Told::Volume);
    device.stop();
    let file = device.cloud.root.join("pkg0/index.js");
    let time = std::fs::metadata(&file).and_then(|file| file.modified());
    let time = time.expect("time");
    device.cloud.remove_with_no_feed_entry("pkg0/index.js");
    std::fs::write(&file, "module.exports = 7;").expect("another file");
    let opened = std::fs::File::options().write(true).open(&file);
    opened
        .and_then(|file| file.set_modified(time))
        .expect("time");
    device.cloud.lose_the_feed_history();
    device.start();
    device.converge();

    let here = std::fs::read(device.local("pkg0/index.js")).expect("the file");
    assert_eq!(here, b"module.exports = 7;");
}

/// The cloud moves one file while the user removes it here and has another one
/// of the same size and time under a new name next to it.
#[test]
fn a_new_file_of_the_same_size_and_time_does_not_take_the_place_of_a_moved_one() {
    for told in ALL_TOLD {
        let mut device = Device::new(SyncMode::TwoWay);
        device.cloud.book().without_ids = told == Told::VolumeWithNoIds;
        crate::root_identity::NOTHING_TELLS_FOLDERS_APART.set(told == Told::Nothing);
        std::fs::create_dir_all(device.local("in")).expect("folder");
        std::fs::create_dir_all(device.local("third")).expect("folder");
        write_at_one_time(&device.local("in/a.json"), "{\"name\": \"a\"}");
        std::fs::write(device.local("third/t.txt"), b"a folder that stays").expect("file");
        device.start();
        device.converge();
        device.scan();

        device.cloud.rename("in/a.json", "third/a.json");
        std::fs::remove_file(device.local("in/a.json")).expect("the user removes it");
        write_at_one_time(&device.local("in/b.json"), "{\"name\": \"b\"}");
        device.converge_in_steps_of(1_000);
        device.scan();

        let differs = differences(&device);
        assert!(differs.is_empty(), "{told:?}: {differs:?}");
        let here = names_and_bodies(&device.watch_root);
        for body in ["{\"name\": \"a\"}", "{\"name\": \"b\"}"] {
            // The other device kept the first one, and the user made the second.
            let is_there = here.iter().any(|(_, there)| there == body.as_bytes());
            assert!(is_there, "{told:?}: {here:?}");
        }
    }
}

/// The same, and the new file has the name that the cloud gave the moved one.
/// Both versions stay.
#[test]
fn a_new_file_at_the_new_name_of_a_moved_one_is_compared() {
    for told in ALL_TOLD {
        let mut device = device_with(1, false, told);
        device.cloud.rename("pkg0/index.js", "pkg0/main.js");
        std::fs::remove_file(device.local("pkg0/index.js")).expect("the user removes it");
        write_at_one_time(&device.local("pkg0/main.js"), "module.exports = 9;");
        device.converge_in_steps_of(1_000);
        device.scan();

        let differs = differences(&device);
        assert!(differs.is_empty(), "{told:?}: {differs:?}");
        let there = names_and_bodies(&device.cloud.root);
        for body in ["module.exports = 0;", "module.exports = 9;"] {
            let is_there = there.iter().any(|(_, there)| there == body.as_bytes());
            assert!(is_there, "{told:?}: {there:?}");
        }
    }
}

/// A cloud without ids moved the folder away while Vapor did not run, and the
/// user has a copy at its place. The moved files come down as new ones, and the
/// copy stays where it is.
#[test]
fn a_copy_stays_when_a_cloud_without_ids_moved_the_folder() {
    let mut device = device_with(1, false, Told::VolumeWithNoIds);
    if crate::root_identity::what_tells_a_folder_inside(&device.local("pkg0")).is_none() {
        return;
    }
    device.converge();
    device.stop();
    device.cloud.rename("pkg0", "moved");
    device.cloud.lose_the_feed_history();
    let (folder, backup) = (device.local("pkg0"), device.temp.path().join("backup"));
    copy_with_times(&folder, &backup, &["index.js", "package.json"]);
    std::fs::remove_dir_all(&folder).expect("removal");
    std::fs::rename(&backup, &folder).expect("the copy");
    device.start();
    device.converge();

    let here = files_under(&device.watch_root);
    let both = [
        "moved/index.js",
        "moved/package.json",
        "pkg0/index.js",
        "pkg0/package.json",
    ];
    assert_eq!(here, both);
    assert_eq!(files_under(&device.cloud.root), both);
}

/// A folder came back from a backup with the same files, and a scan saw it. The
/// index knows the new folder then, so its rename is one move.
#[test]
fn a_scan_learns_the_folder_that_came_back() {
    for told in [Told::Volume, Told::VolumeWithNoIds] {
        let mut device = device_with(1, false, told);
        let (folder, backup) = (device.local("pkg0"), device.temp.path().join("backup"));
        copy_with_times(&folder, &backup, &["index.js", "package.json"]);
        std::fs::remove_dir_all(&folder).expect("removal");
        std::fs::rename(&backup, &folder).expect("it comes back");
        device.converge_in_steps_of(1_000);
        device.scan();
        device.converge();
        std::fs::rename(&folder, device.local("pkg0.old")).expect("rename");
        device.converge_in_steps_of(1_000);

        let moves = device.cloud.book().moves.clone();
        let one = [("pkg0".to_string(), "pkg0.old".to_string())];
        assert_eq!(moves, one, "{told:?}");
    }
}

/// Another device moves a package, and a tool here puts a new version next to it
/// and removes the old one. The old content is in the cloud, where the other
/// device put it, and the new one goes up.
#[test]
fn a_new_version_does_not_replace_the_old_one_that_another_device_moved() {
    for told in ALL_TOLD {
        let mut device = device_with(1, false, told);
        std::fs::create_dir(device.cloud.root.join("kept")).expect("folder");
        device.cloud.rename("pkg0", "kept/pkg0");
        std::fs::remove_dir_all(device.local("pkg0")).expect("removal");
        let new = device.local("pkg1");
        std::fs::create_dir(&new).expect("folder");
        write_at_one_time(&new.join("package.json"), "{\"name\": \"pkg1\"}");
        write_at_one_time(&new.join("index.js"), "module.exports = 1;");
        device.converge_in_steps_of(1_000);
        device.scan();
        device.converge();

        let differs = differences(&device);
        assert!(differs.is_empty(), "{told:?}: {differs:?}");
        let there = names_and_bodies(&device.cloud.root);
        for body in ["module.exports = 0;", "module.exports = 1;"] {
            let is_there = there.iter().any(|(_, there)| there == body.as_bytes());
            assert!(is_there, "{told:?}: {there:?}");
        }
    }
}

/// The same with a new version that differs in more: a file has another size, or
/// a late file of a large package is not in it. Most files are the same, and the
/// other device still keeps each file of the old version.
#[test]
fn a_new_version_that_changed_a_file_or_left_one_out_takes_none_from_another_device() {
    for told in ALL_TOLD {
        for (files, leaves_one_out) in [(4, false), (20, true)] {
            let mut device = Device::new(SyncMode::TwoWay);
            device.cloud.book().without_ids = told == Told::VolumeWithNoIds;
            crate::root_identity::NOTHING_TELLS_FOLDERS_APART.set(told == Told::Nothing);
            let old = device.local("lib-1.0");
            std::fs::create_dir(&old).expect("folder");
            let name = |file: usize| format!("f{file:02}.js");
            for file in 0..files {
                write_at_one_time(&old.join(name(file)), &format!("page {file:02}"));
            }
            device.start();
            device.converge();
            device.scan();
            std::fs::create_dir(device.cloud.root.join("kept")).expect("folder");
            device.cloud.rename("lib-1.0", "kept/lib-1.0");
            let before = names_and_bodies(&device.cloud.root);
            std::fs::remove_dir_all(&old).expect("removal");
            let new = device.local("lib-1.1");
            std::fs::create_dir(&new).expect("folder");
            for file in 0..files - 1 {
                write_at_one_time(&new.join(name(file)), &format!("page {file:02}"));
            }
            if !leaves_one_out {
                write_at_one_time(&new.join(name(files - 1)), "another page");
            }
            device.converge_in_steps_of(1_000);
            device.scan();
            device.converge();

            let case = format!("{told:?}, {files} files");
            let differs = differences(&device);
            assert!(differs.is_empty(), "{case}: {differs:?}");
            let there = names_and_bodies(&device.cloud.root);
            for file in &before {
                assert!(there.contains(file), "{case}: {file:?} left");
            }
        }
    }
}

/// A tool writes a file with the same size and time, and its folder gets another
/// name before Vapor reads the file. The new content goes up.
#[test]
fn an_edit_just_before_the_rename_of_its_folder_goes_up() {
    for told in ALL_TOLD {
        let mut device = device_with(1, true, told);
        let file = device.local("pkg0/index.js");
        write_at_one_time(&file, "module.exports = 5;");
        device.report_local_event(&file, FsEventKind::Modified);
        // A watcher reports the folder, and nothing for the files in it.
        let [old, new] = ["pkg0", "pkg0.old"].map(|name| device.local(name));
        std::fs::rename(&old, &new).expect("rename");
        let now_there = local_tree_state(&device.watch_root);
        device.running().watched = now_there;
        for folder in [&old, &new] {
            device.report_local_event(folder, FsEventKind::Renamed);
        }
        device.converge_in_steps_of(1_000);
        device.scan();
        device.converge();

        let there = std::fs::read(device.cloud.root.join("pkg0.old/index.js"));
        assert_eq!(there.expect("the file"), b"module.exports = 5;", "{told:?}");
        assert!(differences(&device).is_empty(), "{told:?}");
    }
}

/// The cloud removes a large file while its row waits for the comparison. The
/// file goes here too, and no scan reads it again and again.
#[test]
fn a_large_file_that_the_cloud_removed_before_its_comparison_goes_here_too() {
    let mut device = Device::new(SyncMode::TwoWay);
    std::fs::create_dir(device.local("in")).expect("folder");
    let large = vec![7_u8; constants_of_the_engine::HASH_STAGE_STEP_BYTES as usize + 1];
    std::fs::write(device.local("in/large.bin"), &large).expect("file");
    std::fs::write(device.local("in/small.txt"), b"it stays").expect("file");
    device.start();
    device.converge();
    device.scan();
    device.converge();
    device.stop();
    device.start();
    let folder = device.local("in");
    let state_db = device.running().runtime.state_db_mut();
    state_db
        .compare_the_content_at_and_under(&folder)
        .expect("the rows wait");
    device.cloud.remove("in/large.bin");
    device.converge();
    device.scan();
    device.converge();

    assert_eq!(files_under(&device.watch_root), ["in/small.txt"]);
    assert_eq!(files_under(&device.cloud.root), ["in/small.txt"]);
}

/// A rename of a folder reads no file of it where the volume tells folders
/// apart, with ids in the cloud and without.
#[test]
fn a_rename_of_a_folder_that_the_index_knows_compares_no_content() {
    for told in [Told::Volume, Told::VolumeWithNoIds] {
        let mut device = device_with(1, true, told);
        let probe = crate::root_identity::what_tells_a_folder_inside(&device.local("pkg0"));
        if probe.is_none() {
            return;
        }
        std::fs::rename(device.local("pkg0"), device.local("pkg0.old")).expect("rename");
        device.converge_in_steps_of(1_000);
        let moves = device.cloud.book().moves.clone();
        assert_eq!(moves, [("pkg0".to_string(), "pkg0.old".to_string())]);
        let row = device
            .runtime()
            .state_db()
            .sync_index(&device.local("pkg0.old/index.js"));
        let row = row.expect("index").expect("the row");
        assert!(row.local_modified_at.is_some(), "{told:?}");
    }
}
