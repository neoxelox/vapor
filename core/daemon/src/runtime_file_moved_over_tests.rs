//! A package tool and an archive give each file one fixed time, and two files of
//! a package often have one size. Such a file takes the path of a synced one, and
//! the folder above gets another name before Vapor looks. The cloud gets what is
//! here then, whatever the watcher said and whatever the volume tells.

use super::*;

/// The date that npm gives each file of a package.
const ONE_TIME: Duration = Duration::from_secs(499_162_500);

/// How another file comes to the path `lib/b/index.js`.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Comes {
    /// `lib/a/index.js` gets the name.
    MovedOver,
    /// It and `lib/a/index.js` take the name of each other.
    Exchanged,
    /// A tool writes a file next to it and gives it the name.
    SavedAsANewFile,
    /// The file is removed, and one with other content is made there.
    MadeAgain,
    /// A tool writes into the same file and sets the old date.
    WrittenInPlace,
    /// The folders `lib/a` and `lib/b` take the name of each other.
    FoldersExchanged,
    /// `lib/b` is removed, and `lib/a` gets its name.
    FolderMovedOver,
    /// `lib/b` is removed, and one from a backup gets its name.
    FolderFromABackup,
}

const ALL_COMES: [Comes; 8] = [
    Comes::MovedOver,
    Comes::Exchanged,
    Comes::SavedAsANewFile,
    Comes::MadeAgain,
    Comes::WrittenInPlace,
    Comes::FoldersExchanged,
    Comes::FolderMovedOver,
    Comes::FolderFromABackup,
];

/// What happens right after it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    Nothing,
    /// `lib` gets another name.
    Renamed,
    /// `lib/b` gets another name.
    FolderOfTheFileRenamed,
    /// `lib` goes into `other`.
    MovedIntoAnother,
    /// `lib` gets other capitals.
    OtherCapitals,
    /// `lib` gets another name here, and another one in the cloud.
    RenamedOnBothSides,
    /// Vapor stops, `lib` gets another name, and Vapor starts.
    RenamedWhileStopped,
    /// `lib/b/index.js` itself gets another name.
    FileRenamed,
}

const ALL_THEN: [Then; 8] = [
    Then::Nothing,
    Then::Renamed,
    Then::FolderOfTheFileRenamed,
    Then::MovedIntoAnother,
    Then::OtherCapitals,
    Then::RenamedOnBothSides,
    Then::RenamedWhileStopped,
    Then::FileRenamed,
];

/// What happens from the change of the file to the move of the folder.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Between {
    /// Vapor does not look before both are done.
    Nothing,
    /// Vapor works for this long.
    Works(u64),
    /// The cloud is away for this long, and comes back after the move.
    WithNoCloud(u64),
    /// The device sleeps for this long, and Vapor gets one look.
    Sleeps(u64),
}

/// Which of the two comes first.
#[derive(Clone, Copy, Debug, PartialEq)]
enum First {
    TheFile,
    TheFolder,
}

/// What the cloud gives an id.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ids {
    ForEachObject,
    ForFolders,
    None,
}

#[derive(Clone, Copy, Debug)]
struct Case {
    comes: Comes,
    then: Then,
    first: First,
    /// The volume gives its files and folders numbers that stay.
    numbers: bool,
    ids: Ids,
    mode: SyncMode,
    between: Between,
    first_tick_ms: u64,
}

/// Two known gaps. No content is lost in either.
///
/// A mirror of the cloud puts a file of this device back when its size, its time,
/// its number, or the time of its last change is another one. A volume with no file
/// numbers gives the last two to nobody, and the file stays as it is there.
///
/// On such a volume, a file gets another name, and then its folder and another
/// one take the name of each other, before the cloud has the first change. The
/// cloud keeps one old copy too much until the next scan.
fn is_a_known_gap(case: Case) -> bool {
    let stays_at_its_path = match case.then {
        Then::Nothing | Then::OtherCapitals => true,
        // The other one of the two is still there.
        Then::FolderOfTheFileRenamed | Then::FileRenamed => {
            matches!(case.comes, Comes::Exchanged | Comes::FoldersExchanged)
        }
        _ => false,
    };
    let a_mirror_keeps_it = case.mode == SyncMode::PullOnly && stays_at_its_path && !case.numbers;
    let leaves_an_old_copy = case.first == First::TheFolder
        && case.then == Then::FileRenamed
        && case.comes == Comes::FoldersExchanged
        && !case.numbers
        && !matches!(case.between, Between::Works(1_250) | Between::Sleeps(_));
    a_mirror_keeps_it || leaves_an_old_copy
}

fn write_at_one_time(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
    std::fs::write(path, body).expect("file");
    let file = std::fs::File::options().write(true).open(path);
    file.and_then(|file| file.set_modified(SystemTime::UNIX_EPOCH + ONE_TIME))
        .expect("time");
}

fn synced_device(case: Case) -> Device {
    let mut device = Device::new(SyncMode::TwoWay);
    {
        let mut book = device.cloud.book();
        book.without_ids = case.ids != Ids::ForEachObject;
        book.folders_have_ids = case.ids == Ids::ForFolders;
        book.lists_hashes = case.ids == Ids::ForEachObject;
    }
    for package in ["a", "b", "c"] {
        let file = device.local(&format!("lib/{package}/index.js"));
        write_at_one_time(&file, &format!("module.exports = {package};"));
        let file = device.local(&format!("lib/{package}/LICENSE"));
        write_at_one_time(&file, "the same for all");
    }
    write_at_one_time(&device.local("other/notes.txt"), "a folder that stays");
    device.start();
    device.converge();
    device.scan();
    device.stop();
    device.sync_mode = case.mode;
    device.start();
    device.converge();
    device
}

/// The names of the entries, before the folder moves or after it.
struct Names {
    lib: &'static str,
    folder_b: &'static str,
    file: &'static str,
}

const AT_FIRST: Names = Names {
    lib: "lib",
    folder_b: "b",
    file: "index.js",
};

fn names_after(then: Then) -> Names {
    match then {
        Then::Nothing => AT_FIRST,
        Then::Renamed | Then::RenamedOnBothSides | Then::RenamedWhileStopped => Names {
            lib: "lib-new",
            ..AT_FIRST
        },
        Then::FolderOfTheFileRenamed => Names {
            folder_b: "b-new",
            ..AT_FIRST
        },
        Then::MovedIntoAnother => Names {
            lib: "other/lib",
            ..AT_FIRST
        },
        Then::OtherCapitals => Names {
            lib: "LIB",
            ..AT_FIRST
        },
        Then::FileRenamed => Names {
            file: "main.js",
            ..AT_FIRST
        },
    }
}

/// Does what `comes` says, and reports what a watcher would.
fn the_file_comes(device: &mut Device, comes: Comes, names: Names) {
    use FsEventKind::{Created, Modified, Removed, Renamed};
    let lib = device.local(names.lib);
    let (folder_a, folder_b) = (lib.join("a"), lib.join(names.folder_b));
    let (a, b, aside) = (
        folder_a.join("index.js"),
        folder_b.join(names.file),
        lib.join("aside"),
    );
    let licence = folder_b.join("LICENSE");
    let rename = |from: &Path, to: &Path| std::fs::rename(from, to).expect("rename");
    let other = "module.exports = x;";
    let mut told: Vec<(&Path, FsEventKind)> = Vec::new();
    match comes {
        Comes::MovedOver => {
            rename(&a, &b);
            told.extend([(a.as_path(), Renamed), (&b, Renamed)]);
        }
        Comes::Exchanged | Comes::FoldersExchanged => {
            let (one, two) = match comes {
                Comes::Exchanged => (&a, &b),
                _ => (&folder_a, &folder_b),
            };
            for (from, to) in [(one, &aside), (two, one), (&aside, two)] {
                rename(from, to);
                told.extend([(from.as_path(), Renamed), (to, Renamed)]);
            }
        }
        Comes::SavedAsANewFile => {
            write_at_one_time(&aside, other);
            rename(&aside, &b);
            told.extend([(aside.as_path(), Created), (&aside, Renamed), (&b, Renamed)]);
        }
        Comes::MadeAgain => {
            std::fs::remove_file(&b).expect("removal");
            write_at_one_time(&b, other);
            told.extend([(b.as_path(), Removed), (&b, Created)]);
        }
        Comes::WrittenInPlace => {
            write_at_one_time(&b, other);
            told.push((&b, Modified));
        }
        Comes::FolderMovedOver | Comes::FolderFromABackup => {
            let backup = device.temp.path().join("backup");
            write_at_one_time(&backup.join(names.file), other);
            write_at_one_time(&backup.join("LICENSE"), "the same for all");
            std::fs::remove_dir_all(&folder_b).expect("removal");
            told.extend([(b.as_path(), Removed), (&licence, Removed)]);
            told.push((&folder_b, Removed));
            if comes == Comes::FolderMovedOver {
                rename(&folder_a, &folder_b);
                told.push((&folder_a, Renamed));
            } else {
                rename(&backup, &folder_b);
            }
            told.push((&folder_b, Renamed));
        }
    }
    let told: Vec<_> = told
        .into_iter()
        .map(|(path, kind)| (path.to_path_buf(), kind))
        .collect();
    for (path, kind) in told {
        device.report_local_event(&path, kind);
    }
}

fn the_folder_moves(device: &mut Device, then: Then) {
    if then == Then::Nothing {
        return;
    }
    if then == Then::RenamedOnBothSides {
        device.cloud.rename("lib", "lib-there");
    }
    let place = |names: Names| match then {
        Then::FolderOfTheFileRenamed => format!("{}/{}", names.lib, names.folder_b),
        Then::FileRenamed => format!("{}/{}/{}", names.lib, names.folder_b, names.file),
        _ => names.lib.to_string(),
    };
    let [from, to] = [place(AT_FIRST), place(names_after(then))].map(|name| device.local(&name));
    if then == Then::RenamedWhileStopped {
        device.stop();
        std::fs::rename(&from, &to).expect("the folder moves");
        // A one-way profile starts with a cloud that answers only.
        device.cloud.book().away = false;
        device.start();
        return;
    }
    std::fs::rename(&from, &to).expect("it moves");
    for path in [&from, &to] {
        device.report_local_event(path, FsEventKind::Renamed);
    }
}

/// What is wrong at the end of one case.
fn what_is_wrong(case: Case) -> Option<String> {
    crate::root_identity::NOTHING_TELLS_FOLDERS_APART.set(!case.numbers);
    let mut device = synced_device(case);
    // Only the reports say something.
    let only_what_is_told = |device: &mut Device| {
        let now_there = local_tree_state(&device.watch_root);
        device.running().watched = now_there;
    };
    match case.first {
        First::TheFile => the_file_comes(&mut device, case.comes, AT_FIRST),
        First::TheFolder => the_folder_moves(&mut device, case.then),
    }
    device.cloud.book().away = matches!(case.between, Between::WithNoCloud(_));
    let (looks, step_ms) = match case.between {
        Between::Nothing => (0, 0),
        Between::Works(ms) | Between::WithNoCloud(ms) => (ms / 250, 250),
        Between::Sleeps(ms) => (1, ms),
    };
    if looks > 0 {
        only_what_is_told(&mut device);
    }
    for _ in 0..looks {
        device.tick(step_ms);
    }
    match case.first {
        First::TheFile => the_folder_moves(&mut device, case.then),
        First::TheFolder => the_file_comes(&mut device, case.comes, names_after(case.then)),
    }
    only_what_is_told(&mut device);
    device.cloud.book().away = false;
    let expected = match case.mode {
        SyncMode::PullOnly => names_and_bodies(&device.cloud.root),
        _ => names_and_bodies(&device.watch_root),
    };
    device.tick(case.first_tick_ms);
    device.converge_in_steps_of(1_000);
    // When both sides renamed the folder, and nothing or too little says that the
    // two are one, both folders stay on both sides.
    let is_right = |device: &Device| {
        let sides = [&device.watch_root, &device.cloud.root].map(|root| names_and_bodies(root));
        let has_all = |side: &Vec<_>| match case.then {
            Then::RenamedOnBothSides => expected.iter().all(|file| side.contains(file)),
            _ => *side == expected,
        };
        sides[0] == sides[1] && has_all(&sides[0])
    };
    let before = is_right(&device);
    // What a side has too much, and what it lacks.
    let differs = |root: &Path| -> Vec<String> {
        let files = names_and_bodies(root);
        let said = |sign: &str, (name, body): &(String, Vec<u8>)| {
            format!("{sign}{name}: {}", String::from_utf8_lossy(body))
        };
        let extra = files.iter().filter(|file| !expected.contains(file));
        let missing = expected.iter().filter(|file| !files.contains(file));
        let extra = extra.map(|file| said("+", file));
        extra.chain(missing.map(|file| said("-", file))).collect()
    };
    let first_look = [&device.watch_root, &device.cloud.root].map(|root| differs(root));
    device.scan();
    device.converge();
    let after = is_right(&device);
    if before && after {
        return None;
    }
    let what = match after {
        true => "wrong until the next scan",
        false => "WRONG FOR EVER",
    };
    Some(format!(
        "{case:?}: {what}, here {:?}, there {:?}",
        first_look[0], first_look[1]
    ))
}

fn all_cases() -> Vec<Case> {
    use Between::{Nothing, Sleeps, WithNoCloud, Works};
    use First::{TheFile, TheFolder};
    use Ids::{ForEachObject, ForFolders};
    use SyncMode::{PullOnly, PushOnly, TwoWay};
    let mut ways = Vec::new();
    for first in [TheFile, TheFolder] {
        for ids in [ForEachObject, ForFolders, Ids::None] {
            ways.push((first, TwoWay, ids, WithNoCloud(3_000), 250));
        }
        for between in [
            Nothing,
            Works(250),
            Works(1_250),
            WithNoCloud(20_000),
            Sleeps(3_000),
        ] {
            ways.push((first, TwoWay, ForEachObject, between, 250));
        }
        ways.push((first, PushOnly, ForEachObject, WithNoCloud(3_000), 250));
    }
    ways.push((TheFile, TwoWay, ForFolders, Nothing, 20));
    ways.push((TheFile, TwoWay, Ids::None, Nothing, 1_000));
    ways.push((TheFile, PushOnly, ForEachObject, Nothing, 250));
    ways.push((TheFile, PullOnly, ForEachObject, Nothing, 250));
    // A volume that keeps capitals apart takes other ones for another name.
    let probe = tempfile::TempDir::new().expect("temp dir");
    let folds = crate::name_collision::folds_case_at(probe.path());
    let mut cases = Vec::new();
    for comes in ALL_COMES {
        for then in ALL_THEN {
            for numbers in [true, false] {
                for &(first, mode, ids, between, first_tick_ms) in &ways {
                    let is_a_case = match then {
                        Then::Nothing => first == TheFile,
                        Then::OtherCapitals => folds,
                        // Before it stops, Vapor saw the change of the file. A
                        // one-way device of these tests starts one time.
                        Then::RenamedWhileStopped => {
                            between == WithNoCloud(3_000) && mode == TwoWay
                        }
                        _ => true,
                    };
                    if is_a_case {
                        cases.push(Case {
                            comes,
                            then,
                            first,
                            numbers,
                            ids,
                            mode,
                            between,
                            first_tick_ms,
                        });
                    }
                }
            }
        }
    }
    cases
}

fn run_them(cases: Vec<Case>) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let wrong = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                loop {
                    let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(case) = cases.get(at) else {
                        return;
                    };
                    let found = std::panic::catch_unwind(|| what_is_wrong(*case))
                        .unwrap_or_else(|_| Some(format!("{case:?}: no rest")));
                    let found = match (is_a_known_gap(*case), found) {
                        (true, None) => Some(format!("{case:?}: no gap any more")),
                        (true, _) => None,
                        (false, found) => found,
                    };
                    wrong.lock().expect("wrong").extend(found);
                }
            });
        }
    });
    let mut wrong = wrong.into_inner().expect("wrong");
    wrong.sort();
    let count = (wrong.len(), cases.len());
    assert!(wrong.is_empty(), "\n{}\n{count:?}\n", wrong.join("\n"));
}

/// How much of a test runs: a few cases of each kind with every change, and all
/// of them in the release gate (`scripts/perf.sh`). Each case makes a device, and
/// that is slow where files are.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Part {
    AFew,
    All,
}

/// The part of the table in which only the watcher says that the file changed.
#[test]
fn a_write_with_the_old_date_goes_up_wherever_its_folder_goes() {
    let mut cases = all_cases();
    cases.retain(|case| {
        let only_the_watcher_tells =
            case.comes == Comes::WrittenInPlace && case.numbers && case.ids == Ids::ForEachObject;
        let with_no_cloud =
            case.mode == SyncMode::TwoWay && case.between == Between::WithNoCloud(3_000);
        let renamed = case.then == Then::Renamed && case.first == First::TheFile;
        only_the_watcher_tells && (with_no_cloud || renamed)
    });
    run_them(cases);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_of_files_that_take_the_path_of_another_one() {
    run_them(all_cases());
}

const THEIRS: &str = "module.exports = theirs, a longer one;";

/// A synced device with files of one date, on a volume with numbers or not.
fn device_in_sync(numbers: bool) -> Device {
    crate::root_identity::NOTHING_TELLS_FOLDERS_APART.set(!numbers);
    synced_device(Case {
        comes: Comes::MovedOver,
        then: Then::Nothing,
        first: First::TheFile,
        numbers,
        ids: Ids::ForEachObject,
        mode: SyncMode::TwoWay,
        between: Between::Nothing,
        first_tick_ms: 250,
    })
}

/// The file changes here, and only the watcher says so. Gives its content.
fn change_the_file(device: &mut Device, comes: Comes) -> Vec<u8> {
    the_file_comes(device, comes, AT_FIRST);
    let now_there = local_tree_state(&device.watch_root);
    device.running().watched = now_there;
    std::fs::read(device.local("lib/b/index.js")).expect("file")
}

/// Which of `bodies` a side does not have at the end.
fn lost(device: &mut Device, bodies: &[&[u8]]) -> Vec<String> {
    device.converge_in_steps_of(250);
    device.scan();
    device.converge();
    let mut lost = Vec::new();
    for root in [&device.watch_root, &device.cloud.root] {
        let there = names_and_bodies(root);
        for body in bodies {
            if !there.iter().any(|(_, there)| there == body) {
                lost.push(String::from_utf8_lossy(body).into_owned());
            }
        }
    }
    lost
}

/// Another device saves the file after it changed here. Nothing but the report
/// of the watcher says that the file here changed too, so both versions stay.
/// One that went up before the other device saved is an old version.
#[test]
fn a_file_that_another_device_saves_too_keeps_both_versions() {
    another_device_saves_the_file_too(Part::AFew);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_of_files_that_another_device_saves_too() {
    another_device_saves_the_file_too(Part::All);
}

fn another_device_saves_the_file_too(part: Part) {
    let mut wrong = Vec::new();
    for (way, comes) in ALL_COMES.into_iter().enumerate() {
        let forms = [(true, 1), (false, 0), (false, 1), (true, 6)];
        for (form, (numbers, looks)) in forms.into_iter().enumerate() {
            let is_one_of_a_few = comes == Comes::WrittenInPlace || (way + form).is_multiple_of(4);
            if part == Part::AFew && !is_one_of_a_few {
                continue;
            }
            let mut device = device_in_sync(numbers);
            let mine = change_the_file(&mut device, comes);
            for _ in 0..looks {
                device.tick(250);
            }
            let there = device.cloud.root.join("lib/b/index.js");
            let was_sent = std::fs::read(there).is_ok_and(|there| there == mine);
            device.cloud.create("lib/b/index.js", THEIRS.as_bytes());
            let mut bodies = vec![THEIRS.as_bytes()];
            if !was_sent {
                bodies.push(&mine);
            }
            let lost = lost(&mut device, &bodies);
            if !lost.is_empty() {
                wrong.push(format!(
                    "{comes:?}, numbers {numbers}, {looks} looks: {lost:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

/// What another device does with `lib/b` or with the file in it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum TheCloud {
    SavesTheFile,
    RemovesTheFile,
    RemovesTheFolder,
    RenamesTheFile,
    RenamesTheFolder,
}

/// The change of another device is on its way. A tool writes into the file here
/// between any two steps of that work, wherever the file is by then, and gives
/// it the old date. Its content stays, also when a worker compared the file
/// before, and when the version of the cloud landed a moment ago.
#[test]
fn a_write_between_any_two_steps_of_a_change_of_the_cloud_stays() {
    a_write_between_two_steps_of_the_cloud(Part::AFew);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_of_writes_between_two_steps_of_the_cloud() {
    a_write_between_two_steps_of_the_cloud(Part::All);
}

fn a_write_between_two_steps_of_the_cloud(part: Part) {
    let mut wrong = Vec::new();
    for change in [
        TheCloud::SavesTheFile,
        TheCloud::RemovesTheFile,
        TheCloud::RemovesTheFolder,
        TheCloud::RenamesTheFile,
        TheCloud::RenamesTheFolder,
    ] {
        let mut steps_after_the_end = 0;
        let (every, longest_after_the_end) = match (part, change) {
            (Part::All, _) => (1, 6),
            (Part::AFew, TheCloud::SavesTheFile) => (2, 0),
            (Part::AFew, _) => (3, 0),
        };
        for looks in (0..60).step_by(every) {
            let mut device = device_in_sync(true);
            match change {
                TheCloud::SavesTheFile => device.cloud.create("lib/b/index.js", THEIRS.as_bytes()),
                TheCloud::RemovesTheFile => device.cloud.remove("lib/b/index.js"),
                TheCloud::RemovesTheFolder => device.cloud.remove_folder("lib/b"),
                TheCloud::RenamesTheFile => device.cloud.rename("lib/b/index.js", "lib/b/main.js"),
                TheCloud::RenamesTheFolder => device.cloud.rename("lib/b", "lib/there"),
            }
            for _ in 0..looks {
                device.tick(250);
            }
            let places = ["lib/b/index.js", "lib/b/main.js", "lib/there/index.js"];
            let file = places.map(|place| device.local(place));
            let Some(file) = file.into_iter().find(|file| file.exists()) else {
                assert!(looks > 2, "{change:?}, {looks} looks");
                break;
            };
            let metadata = std::fs::metadata(&file).expect("the file");
            let has_come = metadata.len() == THEIRS.len() as u64;
            if has_come && cfg!(windows) {
                // `fs_ops::change_time` gives no time there that a program
                // cannot set back. So nothing tells this write from Vapor's.
                break;
            }
            // The old size and the old date.
            let mine = vec![b'x'; metadata.len() as usize];
            let changed = mine != std::fs::read(&file).expect("the file");
            assert!(changed);
            std::fs::write(&file, &mine).expect("the write");
            let written = std::fs::File::options().write(true).open(&file);
            written
                .and_then(|written| written.set_modified(metadata.modified()?))
                .expect("the old date");
            device.report_local_event(&file, FsEventKind::Modified);
            let now_there = local_tree_state(&device.watch_root);
            device.running().watched = now_there;
            let lost = lost(&mut device, &[&mine]);
            if !lost.is_empty() {
                wrong.push(format!("{change:?}, {looks} looks"));
            }
            // Some looks after the change came here, too.
            let is_done = has_come || file != device.local("lib/b/index.js");
            steps_after_the_end += usize::from(is_done);
            if steps_after_the_end > longest_after_the_end {
                break;
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

/// Two writes with the old date, one after the other, and then the folder moves.
/// The upload of the first one can end after the second one.
#[test]
fn two_writes_with_the_old_date_and_a_move_send_the_second_one() {
    two_writes_and_a_move(Part::AFew);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_of_two_writes_and_a_move() {
    two_writes_and_a_move(Part::All);
}

fn two_writes_and_a_move(part: Part) {
    let mut wrong = Vec::new();
    for looks in 0..12 {
        for looks_after in [0, 1, 5] {
            if part == Part::AFew && (looks + looks_after) % 4 != 1 {
                continue;
            }
            let mut device = device_in_sync(true);
            let file = device.local("lib/b/index.js");
            let write = |device: &mut Device, body: &str| {
                write_at_one_time(&file, body);
                device.report_local_event(&file, FsEventKind::Modified);
                let now_there = local_tree_state(&device.watch_root);
                device.running().watched = now_there;
            };
            write(&mut device, "module.exports = 1;");
            for _ in 0..looks {
                device.tick(250);
            }
            write(&mut device, "module.exports = 2;");
            for _ in 0..looks_after {
                device.tick(250);
            }
            the_folder_moves(&mut device, Then::MovedIntoAnother);
            let now_there = local_tree_state(&device.watch_root);
            device.running().watched = now_there;
            let lost = lost(&mut device, &[b"module.exports = 2;"]);
            if !lost.is_empty() {
                wrong.push(format!("{looks} looks, then {looks_after}"));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

/// Which change of a file comes after its upload that has no answer yet.
#[derive(Clone, Copy, Debug, PartialEq)]
enum AfterIt {
    /// The upload of the second change.
    TheUpload,
    /// The version that another device saved, and then that upload.
    TheOtherVersion,
    /// The same with nothing that orders them.
    AnyOfThem,
}

/// The cloud has the first of two changes, and its answer is not here yet. The
/// second one looks the same, and it comes where the folder is by then. The answer
/// is about the first one only, so the second one is not lost, also when another
/// device saves the file too and its version comes first.
#[test]
fn a_late_answer_says_nothing_about_a_change_after_the_upload() {
    a_change_after_an_upload_with_no_answer(Part::AFew);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_of_changes_after_an_upload() {
    a_change_after_an_upload_with_no_answer(Part::All);
}

fn a_change_after_an_upload_with_no_answer(part: Part) {
    #[derive(Clone, Copy, Debug)]
    enum Saved {
        InPlace,
        AsAnotherFile,
    }
    let save = |device: &mut Device, file: &Path, body: &str, saved: Saved| {
        if let Saved::InPlace = saved {
            write_at_one_time(file, body);
            device.report_local_event(file, FsEventKind::Modified);
        } else {
            let aside = file.with_extension("aside");
            write_at_one_time(&aside, body);
            std::fs::rename(&aside, file).expect("another file");
            device.report_local_event(&aside, FsEventKind::Renamed);
            device.report_local_event(file, FsEventKind::Renamed);
        }
        let now_there = local_tree_state(&device.watch_root);
        device.running().watched = now_there;
    };
    let mut wrong = Vec::new();
    for (name, saved, then, numbers) in [
        ("index.js", Saved::InPlace, Then::Nothing, true),
        ("index.js", Saved::InPlace, Then::Renamed, true),
        ("index.js", Saved::AsAnotherFile, Then::Nothing, false),
        ("new.js", Saved::AsAnotherFile, Then::Nothing, false),
    ] {
        for after_it in [
            AfterIt::TheUpload,
            AfterIt::TheOtherVersion,
            AfterIt::AnyOfThem,
        ] {
            if part == Part::AFew && after_it == AfterIt::AnyOfThem {
                continue;
            }
            if (then, after_it) == (Then::Renamed, AfterIt::TheOtherVersion) {
                // The folder moves in the cloud before anything comes down.
                continue;
            }
            let mut device = device_in_sync(numbers);
            let waker = Arc::new(TickWaker::default());
            let runtime = &mut device.running().runtime;
            runtime.enable_transfer_workers(Some(waker.clone()));
            let landed = OpenAtTheEnd(device.cloud.book().landed.clone());
            landed.hold();
            let passes = landed.passes();
            let file = device.local("lib/b").join(name);
            save(&mut device, &file, "module.exports = 1;", saved);
            tick_with_workers_until(&mut device, &waker, |_| landed.passes() > passes);

            the_folder_moves(&mut device, then);
            let names = names_after(then);
            let folder = device.local(names.lib).join(names.folder_b);
            let second = "module.exports = 2;";
            let file = folder.join(name);
            save(&mut device, &file, second, saved);
            for _ in 0..8 {
                device.tick(1_000);
            }
            assert_eq!(landed.passes(), passes + 1, "the answer is still away");

            let mut bodies = vec![second];
            if after_it != AfterIt::TheUpload {
                let there = format!("lib/b/{name}");
                device.cloud.create(&there, THEIRS.as_bytes());
                bodies.push(THEIRS);
            }
            landed.release();
            if after_it == AfterIt::TheOtherVersion {
                let is_down =
                    |file: &Path| std::fs::read(file).is_ok_and(|there| there == THEIRS.as_bytes());
                for _ in 0..600 {
                    if is_down(&file) {
                        break;
                    }
                    let later = timestamp_ms(device.now_ms + 2_000);
                    let state_db = device.running().runtime.state_db_mut();
                    state_db.put_off_uploads_of(&file, later);
                    device.tick(250);
                    waker.wait_for_a_worker(Duration::from_millis(20));
                }
                assert!(is_down(&file), "{name}: the other version never came");
            }
            let mut quiet_ticks = 0;
            for _ in 0..600 {
                device.tick(1_000);
                let runtime = device.runtime();
                let rests = runtime.state_db().queue_depth().expect("depth") == 0
                    && runtime.staged_executor.active_stages().is_empty();
                // A poll that is out can bring more.
                let poll_is_out = runtime.remote_poller.more_changes_expected();
                match (rests, poll_is_out) {
                    (false, _) => quiet_ticks = 0,
                    (true, false) => quiet_ticks += 1,
                    (true, true) => {}
                }
                if quiet_ticks >= 8 {
                    break;
                }
                if !rests || poll_is_out {
                    waker.wait_for_a_worker(Duration::from_millis(100));
                }
            }
            assert!(quiet_ticks >= 8, "{name}, {after_it:?}: no rest");
            for root in [&device.watch_root, &device.cloud.root] {
                let there = names_and_bodies(root);
                for body in &bodies {
                    if !there.iter().any(|(_, there)| there == body.as_bytes()) {
                        wrong.push(format!("{name}, {saved:?}, {then:?}, {after_it:?}: {body}"));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

/// Two devices get the same new content for one file, as with the same `git pull`
/// on both. It is one version, so there is no copy, whatever comes first and
/// whether the file is new.
#[test]
fn the_same_new_content_on_two_devices_makes_no_copy() {
    the_same_new_content_on_two_devices(Part::AFew);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_of_the_same_new_content_on_two_devices() {
    the_same_new_content_on_two_devices(Part::All);
}

fn the_same_new_content_on_two_devices(part: Part) {
    let mut wrong = Vec::new();
    for name in ["lib/b/index.js", "lib/b/new.js"] {
        for looks in 0..8 {
            if part == Part::AFew && looks != 2 {
                continue;
            }
            let mut device = device_in_sync(true);
            let file = device.local(name);
            if !file.exists() {
                device.report_local_event(&file, FsEventKind::Created);
            }
            std::fs::write(&file, THEIRS).expect("the write here");
            device.report_local_event(&file, FsEventKind::Modified);
            let now_there = local_tree_state(&device.watch_root);
            device.running().watched = now_there;
            for _ in 0..looks {
                device.tick(250);
            }
            device.cloud.create(name, THEIRS.as_bytes());
            let lost = lost(&mut device, &[THEIRS.as_bytes()]);
            let mut names = files_under(&device.watch_root);
            names.retain(|there| there.contains("conflict"));
            if !(lost.is_empty() && names.is_empty()) {
                wrong.push(format!("{name}, {looks} looks: {lost:?}, {names:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

/// The folder moves here with no connection, and then the user hides its new name.
/// A report names a file in it: for a tag, for a file that came, or for a write
/// with the old date. The user only hid the files, so each cloud file stays. A
/// move to a name that a rule hides already is a removal, whatever is reported.
#[test]
fn a_folder_that_moves_and_is_hidden_keeps_its_cloud_files() {
    a_folder_moves_and_is_hidden(Part::AFew);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_of_folders_that_move_and_are_hidden() {
    a_folder_moves_and_is_hidden(Part::All);
}

fn a_folder_moves_and_is_hidden(part: Part) {
    let mut wrong = Vec::new();
    for rule_first in [false, true] {
        for numbers in [true, false] {
            for told in [
                None,
                Some(FsEventKind::Attributes),
                Some(FsEventKind::Created),
                Some(FsEventKind::Modified),
            ] {
                let is_one_of_a_few = match told {
                    None => numbers,
                    Some(FsEventKind::Created) => !rule_first,
                    Some(_) => numbers && !rule_first,
                };
                if part == Part::AFew && !is_one_of_a_few {
                    continue;
                }
                let mut device = device_in_sync(numbers);
                let before = names_and_bodies(&device.cloud.root);
                let hide = |device: &Device| {
                    let filter = device.runtime().path_filter.clone().expect("a filter");
                    std::fs::write(device.local(".vaporignore"), "other/lib/\n").expect("rules");
                    filter.request_reload();
                };
                let some_looks = |device: &mut Device| {
                    let now_there = local_tree_state(&device.watch_root);
                    device.running().watched = now_there;
                    for _ in 0..12 {
                        device.tick(250);
                    }
                };
                device.cloud.book().away = true;
                if rule_first {
                    hide(&device);
                    some_looks(&mut device);
                }
                the_folder_moves(&mut device, Then::MovedIntoAnother);
                some_looks(&mut device);
                if let Some(told) = told {
                    let file = device.local("other/lib/b/index.js");
                    if told == FsEventKind::Modified {
                        write_at_one_time(&file, "module.exports = x;");
                    }
                    device.report_local_event(&file, told);
                    some_looks(&mut device);
                }
                if !rule_first {
                    hide(&device);
                    some_looks(&mut device);
                }
                device.cloud.book().away = false;
                device.converge();
                device.scan();
                device.converge();
                let after = names_and_bodies(&device.cloud.root);
                let gone = before.iter().filter(|(_, body)| {
                    let count = |files: &[(String, Vec<u8>)]| {
                        files.iter().filter(|(_, there)| there == body).count()
                    };
                    count(&after) < count(&before)
                });
                let gone: Vec<_> = gone.map(|(name, _)| name.clone()).collect();
                if gone.is_empty() == rule_first {
                    wrong.push(format!(
                        "the rule first: {rule_first}, numbers {numbers}, {told:?}: {gone:?}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

/// A file came down, and then only a tag or its mode changes. That is still the
/// file that Vapor wrote: nothing goes up.
#[test]
fn a_tag_on_a_file_that_came_down_sends_nothing() {
    for looks in [0, 2, 12] {
        let mut device = device_in_sync(true);
        let file = device.local("lib/b/index.js");
        device.cloud.create("lib/b/index.js", THEIRS.as_bytes());
        for _ in 0..80 {
            device.tick(250);
            if std::fs::read(&file).expect("file") == THEIRS.as_bytes() {
                break;
            }
        }
        for _ in 0..looks {
            device.tick(250);
        }
        let uploads = device.cloud.book().uploads;
        // The mode changes the time of the last change, as a tag does.
        let mut mode = std::fs::metadata(&file).expect("file").permissions();
        mode.set_readonly(true);
        std::fs::set_permissions(&file, mode.clone()).expect("the mode");
        #[allow(clippy::permissions_set_readonly_false)]
        mode.set_readonly(false);
        std::fs::set_permissions(&file, mode).expect("the mode");
        device.report_local_event(&file, FsEventKind::Attributes);
        let suppressed = device.running().suppressed_echoes;
        for _ in 0..12 {
            device.tick(250);
        }
        device.converge_in_steps_of(250);

        assert_eq!(device.cloud.book().uploads, uploads, "{looks} looks");
        assert_eq!(std::fs::read(&file).expect("file"), THEIRS.as_bytes());
        assert_eq!(files_under(&device.cloud.root).len(), 7, "{looks} looks");
        if looks == 12 {
            // The report of the landing is over by then.
            assert_eq!(device.running().suppressed_echoes, suppressed + 1);
        }
    }
}

/// The folder moves here with no connection. The files of a folder that came are
/// reported one by one, and none of them was written. Their rows, which are where
/// the folder was, still say which files they are: a rule that hides the new
/// name finds them by that.
#[test]
fn a_folder_that_moves_with_no_connection_leaves_its_rows_as_they_are() {
    let mut device = device_in_sync(true);
    device.cloud.book().away = true;
    the_folder_moves(&mut device, Then::MovedIntoAnother);
    let now_there = local_tree_state(&device.watch_root);
    device.running().watched = now_there;
    for _ in 0..40 {
        device.tick(250);
    }
    let rows = device
        .runtime()
        .state_db()
        .sync_index_rows_under(&device.local("lib"))
        .expect("rows");
    assert_eq!(rows.len(), 6);
    assert!(rows.iter().all(|row| row.local_modified_at.is_some()));
}
