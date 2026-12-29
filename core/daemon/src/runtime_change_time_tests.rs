//! A program can write into a file and give it its old size and its old date
//! (`rsync --inplace --times`, `touch -r`). The time of its last change moves all
//! the same, and no program can set it back. So the file itself says that somebody
//! wrote into it, wherever its folder is by then and whoever reported it.

use super::same_folder::{Part, cases};
use super::*;

/// The date that npm gives each file of a package.
const ONE_TIME: Duration = Duration::from_secs(499_162_500);
const SYNCED: &str = "module.exports = 1;";
const EDITED: &str = "module.exports = 2;";
const OF_ANOTHER: &str = "module.exports = a;";

/// What happened to the folder of the file between its last sync and the write.
/// The cloud does not have it yet.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Before {
    Nothing,
    /// `lib/b` was `lib/b.new`.
    ItGotAnotherName,
    /// `lib/b` was `lib/b.new`, and another folder had the name before. That one
    /// is `lib/b.old` now.
    ItTookTheNameOfAnotherOne,
    /// The same, and the other folder is gone.
    ItReplacedAnotherOne,
}

/// What happens to it right after the write.
#[derive(Clone, Copy, Debug, PartialEq)]
enum After {
    Nothing,
    /// `lib` gets another name.
    TheFolderAboveGetsAnotherName,
    /// It gets another name, and another folder takes the one that it had.
    AnotherFolderTakesItsPlace,
    /// It leaves the sync folder and comes back.
    ItLeavesAndComesBack,
}

/// Who says that somebody wrote into the file.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Told {
    ByTheWatcher,
    /// A storm of changes became one scan, or the system lost the report.
    ByNobody,
    /// Vapor does not run from the write to the end.
    VaporIsStopped,
}

/// How long each step waits for the next one, in looks of Vapor, and what the
/// cloud does in that time.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pace {
    before_the_write: usize,
    after_the_write: usize,
    /// The cloud is away from the first step to some looks after the last one.
    /// So the moves of the folders are the first things that it gets.
    with_no_cloud: bool,
    /// The folder that had the name before is in the cloud under its new one.
    the_other_folder_rests: bool,
}

/// Whether a program can hide a write into a file on this system.
pub(super) fn a_write_shows(device: &Device) -> bool {
    !cfg!(windows) && vapor_platform::fs_ops::volume_keeps_change_times(&device.watch_root)
}

fn write_with_the_old_date(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
    std::fs::write(path, body).expect("the write");
    let file = std::fs::File::options().write(true).open(path);
    file.and_then(|file| file.set_modified(SystemTime::UNIX_EPOCH + ONE_TIME))
        .expect("the old date");
}

/// Tells a watcher that runs what happened at `path`, and nothing else.
fn tell(device: &mut Device, path: &Path, kind: FsEventKind) {
    if device.running.is_some() {
        device.report_local_event(path, kind);
        let now_there = local_tree_state(&device.watch_root);
        device.running().watched = now_there;
    }
}

fn rename_here(device: &mut Device, from: &str, to: &str) {
    let [from, to] = [from, to].map(|name| device.local(name));
    std::fs::rename(&from, &to).expect("another name");
    for path in [&from, &to] {
        tell(device, path, FsEventKind::Renamed);
    }
}

/// A device whose files all went up, so each row is one that Vapor wrote.
fn device_in_sync(before: Before) -> Device {
    let mut device = Device::new(SyncMode::TwoWay);
    let first = match before {
        Before::Nothing => "lib/b",
        _ => "lib/b.new",
    };
    let mut files = vec![(first, SYNCED), ("lib/a", OF_ANOTHER)];
    if matches!(
        before,
        Before::ItTookTheNameOfAnotherOne | Before::ItReplacedAnotherOne
    ) {
        files.push(("lib/b", "module.exports = 0;"));
    }
    for (folder, body) in files {
        write_with_the_old_date(&device.local(folder).join("index.js"), body);
        write_with_the_old_date(&device.local(folder).join("LICENSE"), "the same for all");
    }
    device.start();
    device.converge();
    device.scan();
    device
}

/// What is wrong at the end of one case, after a rest and a scan of everything.
fn what_is_wrong(before: Before, told: Told, after: After, pace: Pace) -> Option<String> {
    let mut device = device_in_sync(before);
    // Each change here is told as it is made ([`tell`]), or nobody tells it.
    let wait = |device: &mut Device, looks: usize| {
        for _ in 0..looks {
            device.tick_right_after_another(250);
        }
    };
    device.cloud.book().away = pace.with_no_cloud && !pace.the_other_folder_rests;
    if before != Before::Nothing {
        if before != Before::ItGotAnotherName {
            rename_here(&mut device, "lib/b", "lib/b.old");
            if pace.the_other_folder_rests {
                device.converge();
                device.cloud.book().away = pace.with_no_cloud;
            }
        }
        rename_here(&mut device, "lib/b.new", "lib/b");
        if before == Before::ItReplacedAnotherOne {
            let old = device.local("lib/b.old");
            std::fs::remove_dir_all(&old).expect("the other folder");
            tell(&mut device, &old, FsEventKind::Removed);
        }
        wait(&mut device, pace.before_the_write);
    }
    if told == Told::VaporIsStopped {
        device.stop();
    }
    let file = device.local("lib/b/index.js");
    write_with_the_old_date(&file, EDITED);
    if told == Told::ByTheWatcher {
        tell(&mut device, &file, FsEventKind::Modified);
    }
    if told != Told::VaporIsStopped {
        wait(&mut device, pace.after_the_write);
    }
    match after {
        After::Nothing => {}
        After::TheFolderAboveGetsAnotherName => rename_here(&mut device, "lib", "lib-new"),
        After::AnotherFolderTakesItsPlace => {
            rename_here(&mut device, "lib/b", "lib/c");
            rename_here(&mut device, "lib/a", "lib/b");
        }
        After::ItLeavesAndComesBack => {
            let (place, away) = (device.local("lib/b"), device.temp.path().join("away"));
            std::fs::rename(&place, &away).expect("it leaves");
            tell(&mut device, &place, FsEventKind::Renamed);
            std::fs::rename(&away, &place).expect("it comes back");
            tell(&mut device, &place, FsEventKind::Renamed);
        }
    }
    if told == Told::VaporIsStopped {
        device.cloud.book().away = false;
        device.start();
    }
    if pace.with_no_cloud {
        wait(&mut device, 12);
        device.cloud.book().away = false;
    }
    // Short looks for as long as a removal waits for the other half of a rename.
    wait(&mut device, 8);
    device.converge_in_steps_of(1_000);
    device.scan();
    let [here, there] = [&device.watch_root, &device.cloud.root].map(|root| {
        let files = names_and_bodies(root).into_iter();
        files
            .map(|(name, body)| (name, String::from_utf8_lossy(&body).into_owned()))
            .collect::<Vec<_>>()
    });
    let is_here = here.iter().any(|(_, body)| body == EDITED);
    assert!(is_here, "the write is not here any more: {here:?}");
    let only_there: Vec<_> = there.iter().filter(|file| !here.contains(file)).collect();
    (here != there).then(|| format!("only in the cloud {only_there:?}"))
}

type Case = (Before, Told, After, Pace);

const ALL_BEFORE: [Before; 4] = [
    Before::Nothing,
    Before::ItGotAnotherName,
    Before::ItTookTheNameOfAnotherOne,
    Before::ItReplacedAnotherOne,
];
/// The looks before the write, and those after it.
const LOOKS: [(usize, usize); 6] = [(0, 0), (1, 0), (0, 1), (4, 4), (12, 0), (0, 12)];
/// Whether the cloud is away, and whether the other folder rests.
const CLOUDS: [(bool, bool); 3] = [(false, false), (true, false), (true, true)];

/// The cases of a table. Tier 1 runs one in `every` of them, and the release gate
/// runs all (`scripts/perf.sh`).
fn cases_of(part: Part, told: &[Told], after: &[After], every: usize) -> Vec<Case> {
    let kinds = [
        LOOKS.len(),
        CLOUDS.len(),
        told.len(),
        ALL_BEFORE.len(),
        after.len(),
    ];
    let cases = cases(part, kinds, every).into_iter();
    let cases = cases.map(|[looks, cloud, by, before, then]| {
        let (before_the_write, after_the_write) = LOOKS[looks];
        let (with_no_cloud, the_other_folder_rests) = CLOUDS[cloud];
        let pace = Pace {
            before_the_write,
            after_the_write,
            with_no_cloud,
            the_other_folder_rests,
        };
        (ALL_BEFORE[before], told[by], after[then], pace)
    });
    let says_the_same = |(before, told, _, pace): &Case| {
        let has_another_folder = matches!(
            before,
            Before::ItTookTheNameOfAnotherOne | Before::ItReplacedAnotherOne
        );
        (*before == Before::Nothing && pace.before_the_write > 0)
            || (*told == Told::VaporIsStopped && pace.after_the_write > 0)
            || (pace.the_other_folder_rests && !has_another_folder)
    };
    cases.filter(|case| !says_the_same(case)).collect()
}

fn all_wrong(cases: &[Case]) -> Vec<String> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let wrong = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let Some(&(before, told, after, pace)) =
                    cases.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    let found =
                        std::panic::catch_unwind(|| what_is_wrong(before, told, after, pace))
                            .unwrap_or_else(|_| Some("no rest".to_string()));
                    if let Some(found) = found {
                        let case = format!("{before:?}, {told:?}, {after:?}, {pace:?}: {found}");
                        wrong.lock().expect("wrong").push(case);
                    }
                }
            });
        }
    });
    let mut wrong = wrong.into_inner().expect("wrong");
    wrong.sort();
    wrong.push(format!("{} wrong of {} cases", wrong.len(), cases.len()));
    wrong
}

fn assert_that_the_write_goes_up(cases: &[Case]) {
    if !a_write_shows(&Device::new(SyncMode::TwoWay)) {
        return;
    }
    let wrong = all_wrong(cases);
    assert!(wrong.len() == 1, "\n{}\n", wrong.join("\n"));
}

/// A table in which the watcher tells of the write.
fn told_by_the_watcher(part: Part, after: After) -> Vec<Case> {
    cases_of(part, &[Told::ByTheWatcher], &[after], 3)
}

fn told_by_nobody(part: Part) -> Vec<Case> {
    let after = [After::Nothing, After::TheFolderAboveGetsAnotherName];
    cases_of(part, &[Told::ByNobody, Told::VaporIsStopped], &after, 5)
}

const ALL_AFTER: [After; 4] = [
    After::Nothing,
    After::TheFolderAboveGetsAnotherName,
    After::AnotherFolderTakesItsPlace,
    After::ItLeavesAndComesBack,
];

/// Tier 1 leaves out no kind, and the release gate no case.
#[test]
fn tier_one_runs_each_kind_of_the_write_tables() {
    let assert_each_kind = |part: Vec<Case>, all: Vec<Case>| {
        for (before, told, after, pace) in all {
            let looks = |pace: Pace| (pace.before_the_write, pace.after_the_write);
            let cloud = |pace: Pace| (pace.with_no_cloud, pace.the_other_folder_rests);
            let has = |is_it: &dyn Fn(&Case) -> bool| part.iter().any(is_it);
            assert!(has(&|case| (case.1, case.2) == (told, after)));
            assert!(has(&|case| (case.0, cloud(case.3)) == (before, cloud(pace))));
            assert!(has(&|case| looks(case.3) == looks(pace)));
        }
    };
    for after in ALL_AFTER {
        let [part, all] = [Part::TierOne, Part::All].map(|part| told_by_the_watcher(part, after));
        assert_eq!((part.len(), all.len()), (19, 54));
        assert_each_kind(part, all);
    }
    let [part, all] = [Part::TierOne, Part::All].map(told_by_nobody);
    assert_eq!((part.len(), all.len()), (32, 160));
    assert_each_kind(part, all);
}

#[test]
#[ignore = "376 cases: the release gate runs them (scripts/perf.sh)"]
fn the_whole_table_of_writes_with_the_old_date() {
    let watched = ALL_AFTER.map(|after| told_by_the_watcher(Part::All, after));
    let all: Vec<_> = (watched.into_iter().flatten())
        .chain(told_by_nobody(Part::All))
        .collect();
    assert_eq!(all.len(), 376);
    assert_that_the_write_goes_up(&all);
}

/// 19 of the 54 cases, with each kind. The release gate runs all of them
/// ([`the_whole_table_of_writes_with_the_old_date`]).
#[test]
fn a_write_in_a_folder_that_took_the_name_of_another_one_goes_up() {
    assert_that_the_write_goes_up(&told_by_the_watcher(Part::TierOne, After::Nothing));
}

/// 19 of the 54 cases, with each kind. The release gate runs all of them
/// ([`the_whole_table_of_writes_with_the_old_date`]).
#[test]
fn a_write_goes_up_when_the_folder_above_gets_another_name_right_after() {
    let after = After::TheFolderAboveGetsAnotherName;
    assert_that_the_write_goes_up(&told_by_the_watcher(Part::TierOne, after));
}

/// 19 of the 54 cases, with each kind. The release gate runs all of them
/// ([`the_whole_table_of_writes_with_the_old_date`]).
#[test]
fn a_write_goes_up_when_another_folder_takes_the_path_right_after() {
    let after = After::AnotherFolderTakesItsPlace;
    assert_that_the_write_goes_up(&told_by_the_watcher(Part::TierOne, after));
}

/// 19 of the 54 cases, with each kind. The release gate runs all of them
/// ([`the_whole_table_of_writes_with_the_old_date`]).
#[test]
fn a_write_goes_up_when_its_folder_leaves_and_comes_back() {
    let after = After::ItLeavesAndComesBack;
    assert_that_the_write_goes_up(&told_by_the_watcher(Part::TierOne, after));
}

/// 32 of the 160 cases, with each kind. The release gate runs all of them
/// ([`the_whole_table_of_writes_with_the_old_date`]).
#[test]
fn a_write_that_nobody_reports_goes_up_with_the_next_scan() {
    assert_that_the_write_goes_up(&told_by_nobody(Part::TierOne));
}

/// Moves the time of the last change of the file and nothing else, as the Finder
/// does with the tag that it gives a file when the user opens it.
fn open_in_the_finder(path: &Path) {
    let before = std::fs::metadata(path).expect("the file").permissions();
    let mut for_a_moment = before.clone();
    for_a_moment.set_readonly(true);
    for permissions in [for_a_moment, before] {
        std::fs::set_permissions(path, permissions).expect("permissions");
    }
}

/// The files of the index whose time of the last change is another one than the
/// file has here. No file may be without one.
pub(super) fn rows_that_say_another_time(device: &Device) -> Vec<PathBuf> {
    let rows = (device.runtime().state_db()).sync_index_rows_under(&device.watch_root);
    let says_another = |row: &crate::state_db::SyncIndexEntry| {
        let metadata = std::fs::metadata(&row.path).expect("the file");
        row.local_changed_at.is_none()
            || row.local_changed_at != vapor_platform::fs_ops::change_time(&metadata)
    };
    let rows = rows.expect("rows").into_iter();
    rows.filter(says_another).map(|row| row.path).collect()
}

/// What the cloud was asked about the files of `pkg`: the looks at an object and the
/// reads of its hash.
fn asked_of_the_cloud(device: &Device) -> (usize, usize) {
    let book = device.cloud.book();
    let of_the_files = |asked: &BTreeMap<String, usize>| {
        let asked = asked.iter().filter(|(path, _)| path.starts_with("pkg/"));
        asked.map(|(_, count)| count).sum()
    };
    (of_the_files(&book.stats), of_the_files(&book.hash_reads))
}

/// The user opens many files, or a tool changes the permissions of a folder, while
/// Vapor does not run. The next scan reads each of these files here one time, and
/// asks the cloud nothing. After that they rest. The reads stop in the state that
/// stops each read, and wait behind what the user does.
#[test]
fn many_files_that_something_touched_are_read_one_time_and_a_save_goes_first() {
    let Some(mut device) = file_numbers::device_with(1, SyncMode::TwoWay, false) else {
        return;
    };
    if !a_write_shows(&device) {
        return;
    }
    const FILES: usize = 300;
    file_numbers::add_synced_files(&device, FILES - 1);
    device.start();
    device.converge();
    let none: [PathBuf; 0] = [];
    assert_eq!(rows_that_say_another_time(&device), none);
    device.stop();
    for (file, _) in names_and_bodies(&device.watch_root) {
        open_in_the_finder(&device.local(&file));
    }
    let (traffic, asked) = (device.cloud.traffic(), asked_of_the_cloud(&device));
    device.host.thermal_pressure = crate::throttle::ThermalPressure::Critical;
    device.start();
    let reads = crate::local_hash::content_reads_on_this_thread;
    let before = reads();
    for _ in 0..40 {
        device.tick(1_000);
    }
    assert_eq!(
        reads(),
        before,
        "nothing is read while the device is too hot"
    );

    // The user is at the device: one file is read at a time.
    device.host = ThrottleInputs::default();
    device.host.user_active = true;
    let waiting = |device: &Device| {
        let queue = device.runtime().state_db().list_queue_intents(1_000);
        let compares =
            |intent: &DurableIntentRecord| intent.kind == PendingIntentKind::CompareContent;
        queue
            .expect("queue")
            .iter()
            .filter(|intent| compares(intent))
            .count()
    };
    let is_queued = (0..200).any(|_| {
        device.tick(100);
        waiting(&device) > 100
    });
    assert!(is_queued, "the scan queued the files");
    std::fs::write(device.local("saved.txt"), b"a save of the user").expect("a save");
    let there = device.cloud.root.join("saved.txt");
    let left = (0..200).find_map(|_| {
        device.tick(100);
        there.exists().then(|| waiting(&device))
    });
    let left = left.expect("the save goes up");
    assert!(left > 0, "the save waited for all of them");
    device.host = ThrottleInputs::default();
    device.converge_in_steps_of(1_000);
    // The save is read one time too, before it goes up.
    assert_eq!(reads() - before, FILES + 1, "each file is read one time");
    assert_eq!(rows_that_say_another_time(&device), none);
    let (uploads, downloads, deletes, moves) = device.cloud.traffic();
    assert_eq!((uploads - 1, downloads, deletes, moves), traffic);
    assert_eq!(asked_of_the_cloud(&device), asked);

    let before = reads();
    device.scan();
    assert_eq!(reads(), before, "a second scan reads nothing");
}

/// The user opened the files, and another device removes them. A look at the
/// content says that they are what synced, so they go: they do not stay, and they
/// do not come back. A mirror to the cloud puts them there again.
#[test]
fn files_that_the_user_only_opened_go_when_another_device_removes_them() {
    const ALL: [&str; 6] = [
        "gone/0.js",
        "gone/1.js",
        "gone/2.js",
        "one-left/0.js",
        "one-left/1.js",
        "one-left/2.js",
    ];
    let mut wrong = Vec::new();
    for mode in [SyncMode::TwoWay, SyncMode::PullOnly, SyncMode::PushOnly] {
        for (vapor_runs, the_feed_tells_it) in [(true, true), (false, true), (false, false)] {
            let mut device = Device::new(SyncMode::TwoWay);
            if !a_write_shows(&device) {
                return;
            }
            for file in ALL {
                write_with_the_old_date(&device.local(file), SYNCED);
            }
            device.start();
            device.converge();
            device.scan();
            device.stop();
            device.sync_mode = mode;
            if vapor_runs {
                device.start();
                device.converge();
            }
            for file in ALL {
                open_in_the_finder(&device.local(file));
            }
            device.cloud.remove_folder("gone");
            device.cloud.remove("one-left/0.js");
            if !the_feed_tells_it {
                device.cloud.lose_the_feed_history();
            }
            if !vapor_runs {
                device.start();
            }
            device.converge();
            device.scan();
            let left = match mode {
                SyncMode::PushOnly => &ALL[..],
                _ => &ALL[4..],
            };
            for root in [&device.watch_root, &device.cloud.root] {
                let there = files_under(root);
                if there != left {
                    wrong.push(format!(
                        "{mode:?}, runs {vapor_runs}, feed {the_feed_tells_it}: {there:?}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

/// The user opened a large file while Vapor did not run, and another device
/// changes or removes it. The worker of the download reads the file for that: no
/// conflict copy of a file that nobody changed here, and no file that stays. A
/// write that kept the size and the date is a change, and that version stays.
#[test]
fn a_large_file_that_the_user_only_opened_is_no_version_of_its_own() {
    let large = |mark: &str| {
        let size = constants::engine::HASH_STAGE_STEP_BYTES as usize + 1;
        format!("{mark}{}", ".".repeat(size))
    };
    // One file for each case, with a content of its own: none is taken for another.
    const FILES: [(&str, bool, bool); 4] = [
        ("opened, changed there", false, false),
        ("opened, removed there", false, true),
        ("written, changed there", true, false),
        ("written, removed there", true, true),
    ];
    for mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
        let mut device = Device::new(SyncMode::TwoWay);
        if !a_write_shows(&device) {
            return;
        }
        for (name, ..) in FILES {
            write_with_the_old_date(&device.local(name).join("movie.bin"), &large(name));
        }
        device.start();
        device.converge();
        device.scan();
        device.stop();
        device.sync_mode = mode;
        for (name, is_written, is_removed) in FILES {
            let file = device.local(name).join("movie.bin");
            match is_written {
                true => write_with_the_old_date(&file, &large(&name.to_uppercase())),
                false => open_in_the_finder(&file),
            }
            let there = format!("{name}/movie.bin");
            match is_removed {
                true => device.cloud.remove(&there),
                false => theirs(&device, &there, format!("another {name}").as_bytes()),
            }
        }
        device.start();
        device.converge();
        device.scan();

        for (name, is_written, is_removed) in FILES {
            let mut wanted = Vec::new();
            if is_written && mode == SyncMode::TwoWay {
                wanted.push(large(&name.to_uppercase()).into_bytes());
            }
            if !is_removed {
                wanted.push(format!("another {name}").into_bytes());
            }
            for root in [&device.watch_root, &device.cloud.root] {
                let there = names_and_bodies(root).into_iter();
                let mut there: Vec<_> = there
                    .filter(|(file, _)| file.starts_with(name))
                    .map(|(_, body)| body)
                    .collect();
                there.sort_by_key(|body| std::cmp::Reverse(body.len()));
                assert!(there == wanted, "{mode:?}, {name}: {:?}", files_under(root));
            }
        }
    }
}

/// The user gives a large file other capitals while Vapor does not run, and another
/// device changes it. Its new name moves the time of its last change, and that is no
/// other version of it.
#[test]
fn a_large_file_with_other_capitals_is_no_version_of_its_own() {
    let mut device = Device::new(SyncMode::TwoWay);
    let folds = crate::name_collision::folds_case_at(&device.watch_root);
    if !a_write_shows(&device) || !folds {
        return;
    }
    let large = ".".repeat(constants::engine::HASH_STAGE_STEP_BYTES as usize + 1);
    std::fs::write(device.local("movie.bin"), large).expect("a large file");
    device.start();
    device.converge();
    device.scan();
    device.stop();
    std::fs::rename(device.local("movie.bin"), device.local("Movie.bin")).expect("capitals");
    theirs(&device, "movie.bin", b"another version");
    device.start();
    device.converge();
    device.scan();
    let here = names_and_bodies(&device.watch_root);
    assert_eq!(here, names_and_bodies(&device.cloud.root));
    let versions: Vec<_> = here.iter().map(|(_, body)| body.as_slice()).collect();
    assert_eq!(
        versions,
        [b"another version"],
        "{:?}",
        files_under(&device.watch_root)
    );
}

/// A download of a new version takes minutes, and the user opens the old one in that
/// time. A program does that again and again. Nobody edited the file, so the new
/// version replaces it, and the download comes to an end.
#[test]
fn a_large_file_that_is_opened_during_its_download_makes_no_copy() {
    for a_program_does_it_all_the_time in [false, true] {
        let mut device = Device::new(SyncMode::TwoWay);
        if !a_write_shows(&device) {
            return;
        }
        let large = ".".repeat(constants::engine::HASH_STAGE_STEP_BYTES as usize + 1);
        let file = device.local("movie.bin");
        std::fs::write(&file, &large).expect("a large file");
        device.start();
        device.converge();
        device.scan();
        let waker = Arc::new(TickWaker::default());
        let runtime = &mut device.running().runtime;
        runtime.enable_transfer_workers(Some(waker.clone()));
        let downloaded = OpenAtTheEnd(device.cloud.book().downloaded.clone());
        downloaded.hold();
        let passes = downloaded.passes();
        theirs(&device, "movie.bin", b"another version");
        tick_with_workers_until(&mut device, &waker, |_| {
            if a_program_does_it_all_the_time {
                open_in_the_finder(&file);
            }
            downloaded.passes() > passes
        });
        open_in_the_finder(&file);
        downloaded.release();
        let mut quiet_ticks = 0;
        tick_with_workers_until(&mut device, &waker, |device| {
            let runtime = device.runtime();
            let rests = runtime.state_db().queue_depth().expect("depth") == 0
                && runtime.staged_executor.active_stages().is_empty();
            quiet_ticks = if rests { quiet_ticks + 1 } else { 0 };
            quiet_ticks >= 8
        });
        for root in [&device.watch_root, &device.cloud.root] {
            let there = names_and_bodies(root);
            let wanted = [("movie.bin".to_string(), b"another version".to_vec())];
            assert!(there == wanted, "{:?}", files_under(root));
        }
        let downloads = downloaded.passes() - passes;
        assert_eq!(
            downloads, 1,
            "all the time: {a_program_does_it_all_the_time}"
        );
    }
}

/// iCloud had the content of a new file when Vapor sent it for the first time. The
/// read brought it back, and nobody knows the time of its last change. A write in
/// the time in which Vapor does not run is found all the same, whatever another
/// device does with the file in that time.
#[test]
fn a_write_after_a_first_upload_from_icloud_is_not_lost() {
    use crate::local_version::CONTENT_IS_AWAY;
    let mut wrong = Vec::new();
    for another_device in ["does nothing", "changes it", "removes it", "renames it"] {
        for without_ids in [false, true] {
            let mut device = Device::new(SyncMode::TwoWay);
            device.cloud.book().without_ids = without_ids;
            if !a_write_shows(&device) {
                return;
            }
            let file = device.local("notes.txt");
            write_with_the_old_date(&file, SYNCED);
            write_with_the_old_date(&device.local("other.txt"), "stays");
            let metadata = std::fs::metadata(&file).expect("the file");
            let number = vapor_platform::fs_ops::number_of_a_file(&metadata).expect("a number");
            CONTENT_IS_AWAY.with_borrow_mut(|away| away.insert(number, u32::MAX));
            device.start();
            device.converge();
            device.stop();
            CONTENT_IS_AWAY.with_borrow_mut(|away| away.remove(&number));
            write_with_the_old_date(&file, EDITED);
            match another_device {
                "changes it" => theirs(&device, "notes.txt", b"another version"),
                "removes it" => device.cloud.remove("notes.txt"),
                "renames it" => device.cloud.rename("notes.txt", "renamed.txt"),
                _ => {}
            }
            device.start();
            device.converge();
            device.scan();
            for root in [&device.watch_root, &device.cloud.root] {
                let there = names_and_bodies(root);
                if !there.iter().any(|(_, body)| body == EDITED.as_bytes()) {
                    wrong.push(format!(
                        "{another_device}, no ids {without_ids}: {:?}",
                        files_under(root)
                    ));
                }
            }
            let others = rows_that_say_another_time(&device);
            if !others.is_empty() {
                wrong.push(format!(
                    "{another_device}, no ids {without_ids}: {others:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

/// A cloud with no ids says of a rename that one file left and another one came. The
/// user had opened the file here. It gets the new name and moves no byte, and a
/// write that kept the size and the date goes up under that name.
#[test]
fn a_file_that_the_user_only_opened_takes_its_new_name_with_no_download() {
    for is_written in [false, true] {
        let Some(mut device) = file_numbers::device_with(2, SyncMode::TwoWay, true) else {
            return;
        };
        if !a_write_shows(&device) {
            return;
        }
        let body = match is_written {
            true => "version 1.1",
            false => "version 1.0",
        };
        match is_written {
            true => write_with_the_old_date(&device.local("pkg/0.js"), body),
            false => open_in_the_finder(&device.local("pkg/0.js")),
        }
        device.cloud.rename("pkg/0.js", "pkg/main.js");
        let (_, downloads, ..) = device.cloud.traffic();
        device.start();
        device.converge();
        device.scan();
        let (_, downloads_after, ..) = device.cloud.traffic();
        assert_eq!(downloads_after, downloads, "written: {is_written}");
        for root in [&device.watch_root, &device.cloud.root] {
            let there = std::fs::read_to_string(root.join("pkg/main.js"));
            assert_eq!(there.expect("the file"), body, "written: {is_written}");
            assert_eq!(files_under(root), ["pkg/1.js", "pkg/main.js"]);
        }
        assert_eq!(rows_that_say_another_time(&device), [] as [PathBuf; 0]);
    }
}

/// Another device renames a file. Vapor gives it the name here, which moves the
/// time of its last change. The row takes that along, so a rename reads as much of
/// a large file as on a disk that keeps no such time.
#[test]
fn a_rename_from_the_cloud_reads_no_more_for_the_new_time() {
    const RENAMES: [(&str, &str); 3] = [
        ("pkg/movie.bin", "pkg/film.bin"),
        ("pkg", "package"),
        ("package/film.bin", "film.bin"),
    ];
    let mut reads = Vec::new();
    for no_time in [true, false] {
        // Each round has its own disk from the first sync on.
        crate::root_identity::NO_CHANGE_TIMES.set(no_time);
        let Some(mut device) = file_numbers::device_with(3, SyncMode::TwoWay, false) else {
            return;
        };
        if !no_time && !a_write_shows(&device) {
            return;
        }
        let large = ".".repeat(constants::engine::HASH_STAGE_STEP_BYTES as usize + 1);
        std::fs::write(device.local("pkg/movie.bin"), large).expect("a large file");
        device.start();
        device.converge();
        device.scan();
        for (from, to) in RENAMES {
            let before = crate::local_hash::content_reads_on_this_thread();
            device.cloud.rename(from, to);
            device.converge();
            device.scan();
            let read = crate::local_hash::content_reads_on_this_thread() - before;
            reads.push((from, read));
            assert!(device.local(to).exists(), "{from} to {to}");
        }
    }
    let (with_no_time, with_the_time) = reads.split_at(RENAMES.len());
    let reads_no_more =
        |((_, with), (_, without)): (&(&str, usize), &(&str, usize))| with <= without;
    assert!(
        with_the_time.iter().zip(with_no_time).all(reads_no_more),
        "{with_the_time:?} {with_no_time:?}"
    );
}

/// iCloud takes the content of a file off the disk to save room, and that moves
/// the time of the last change. A look at the content would fetch it again, iCloud
/// would take it off again, and so on for ever. So the time says nothing then. When
/// the content is back, one look finds what changed in the meantime.
#[test]
fn a_file_whose_content_is_not_on_the_disk_is_not_read() {
    use crate::local_version::CONTENT_IS_AWAY;
    for is_written in [false, true] {
        let Some(mut device) = file_numbers::device_with(2, SyncMode::TwoWay, false) else {
            return;
        };
        if !a_write_shows(&device) {
            return;
        }
        device.start();
        device.converge();
        device.stop();
        let file = device.local("pkg/0.js");
        match is_written {
            true => write_with_the_old_date(&file, "version 1.1"),
            false => open_in_the_finder(&file),
        }
        let metadata = std::fs::metadata(&file).expect("the file");
        let number = vapor_platform::fs_ops::number_of_a_file(&metadata).expect("a number");
        CONTENT_IS_AWAY.with_borrow_mut(|away| away.insert(number, u32::MAX));
        device.start();
        let reads = crate::local_hash::content_reads_on_this_thread;
        let before = reads();
        device.converge();
        for _ in 0..3 {
            device.scan();
        }
        let while_it_is_away = reads() - before;
        // A look for another reason writes the version of the file into its row.
        let version = crate::local_version::LocalVersion::of(&metadata).expect("a version");
        assert_eq!(version.changed_at, None);
        let state_db = device.running().runtime.state_db_mut();
        (state_db.set_sync_index_local_version(&file, version)).expect("write");
        CONTENT_IS_AWAY.with_borrow_mut(|away| away.remove(&number));
        assert_eq!(while_it_is_away, 0, "written: {is_written}");

        let before = reads();
        device.scan();
        device.scan();
        let looks = reads() - before;
        assert!(looks >= 1, "written: {is_written}");
        assert!(is_written || looks == 1, "it was read {looks} times");
        let there = std::fs::read(device.cloud.root.join("pkg/0.js")).expect("the file");
        let here = std::fs::read(&file).expect("the file");
        assert_eq!(there, here, "written: {is_written}");
        assert_eq!(rows_that_say_another_time(&device), [] as [PathBuf; 0]);
    }
}

/// The user takes every permission off a file, an ignore file too. That moves the
/// time of its last change, and nobody can say if its content changed. It is no
/// failure: nothing waits for a try, and nothing goes up. When the file can be read
/// again, one look finds a write from before.
#[cfg(unix)]
#[test]
fn a_file_that_vapor_may_not_read_is_no_failure() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |file: &Path, mode| {
        let permissions = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(file, permissions).expect("permissions");
    };
    let mut wrong = Vec::new();
    for name in ["pkg/0.js", "pkg/.gitignore"] {
        for vapor_runs in [true, false] {
            let case = format!("{name}, Vapor runs: {vapor_runs}");
            let mut device = Device::new(SyncMode::TwoWay);
            if !a_write_shows(&device) {
                return;
            }
            let file = device.local(name);
            write_with_the_old_date(&device.local("pkg/1.js"), SYNCED);
            write_with_the_old_date(&file, "*.log # 1");
            device.start();
            device.converge();
            device.scan();
            if !vapor_runs {
                device.stop();
            }
            write_with_the_old_date(&file, "*.log # 2");
            mode(&file, 0o000);
            if std::fs::read(&file).is_ok() {
                return; // Permissions do not stop this user.
            }
            let before = device.cloud.traffic();
            if vapor_runs {
                // Nobody reported it, so the scan is the first to see it.
                device.running().watched = local_tree_state(&device.watch_root);
            } else {
                device.start();
            }
            // The folder of an ignore file that nobody can read waits, and that is
            // no try either.
            for _ in 0..2 {
                let root = device.watch_root.clone();
                let now = timestamp_ms(device.now_ms);
                let scan = [(root, PendingIntentKind::ReconcileSubtree, now)];
                let state_db = device.running().runtime.state_db_mut();
                state_db
                    .enqueue_intents_coalesced(&scan, crate::safeguards::IntentSource::Fresh)
                    .expect("queue a scan");
                for _ in 0..12 {
                    device.tick(1_000);
                }
                let state_db = device.runtime().state_db();
                let queue = state_db.list_queue_intents(16).expect("queue").into_iter();
                let tries = queue.filter(|intent| intent.attempt_count > 0);
                wrong.extend(tries.map(|intent| format!("{case}: {:?}", intent.kind)));
                assert_eq!(state_db.failed_depth().expect("failed"), 0, "{case}");
            }
            assert_eq!(device.cloud.traffic(), before, "{case}");

            mode(&file, 0o644);
            device.converge();
            device.scan();
            let there = std::fs::read_to_string(device.cloud.root.join(name));
            assert_eq!(there.expect("the file"), "*.log # 2", "{case}");
            assert_eq!(rows_that_say_another_time(&device), [] as [PathBuf; 0]);
        }
    }
    assert!(wrong.is_empty(), "a try was counted: {wrong:#?}");
}

/// A program touches a file again and again. Each scan reads it one time, and no
/// comparison asks for the next one.
#[test]
fn a_file_that_a_program_always_touches_is_read_one_time_for_each_scan() {
    let Some(mut device) = file_numbers::device_with(2, SyncMode::TwoWay, false) else {
        return;
    };
    if !a_write_shows(&device) {
        return;
    }
    device.start();
    device.converge();
    let (root, file) = (device.watch_root.clone(), device.local("pkg/0.js"));
    for _ in 0..3 {
        let before = crate::local_hash::content_reads_on_this_thread();
        open_in_the_finder(&file);
        let now = timestamp_ms(device.now_ms);
        let state_db = device.running().runtime.state_db_mut();
        state_db
            .enqueue_intent(&root, PendingIntentKind::ReconcileSubtree, now)
            .expect("a scan");
        for _ in 0..60 {
            device.tick(1_000);
            open_in_the_finder(&file);
        }
        let reads = crate::local_hash::content_reads_on_this_thread() - before;
        assert_eq!(reads, 1);
        assert_eq!(device.runtime().state_db().queue_depth().expect("depth"), 0);
    }
}

/// After the restore of a disk the rows hold no number, and the scan gives each row the
/// one of the file that it finds, and the time of its last change. A program wrote into
/// one of them a moment before, with the old size and the old date. The report of it
/// comes after the scan passed the file. Or Vapor starts again before that, or another
/// device gave the file another name, and the user opens the file some time later.
#[test]
fn a_write_that_a_scan_passes_before_its_report_goes_up() {
    for then in ["its report comes", "a start", "a rename in the cloud"] {
        // With no ids the new name is found by the content of the file.
        let without_ids = then == "a rename in the cloud";
        let Some(mut device) = file_numbers::device_with(3, SyncMode::TwoWay, without_ids) else {
            return;
        };
        if !a_write_shows(&device) {
            return;
        }
        device.start();
        device.converge();
        let state_db = device.running().runtime.state_db_mut();
        assert!(state_db.forget_the_numbers_of_files().expect("the rows") > 0);
        let mut file = device.local("pkg/0.js");
        let date = std::fs::metadata(&file).and_then(|known| known.modified());
        let mut content = std::fs::read(&file).expect("the file");
        content[0] ^= 1;
        std::fs::write(&file, &content).expect("the write");
        let written = std::fs::File::options().write(true).open(&file);
        (written.and_then(|written| written.set_modified(date.expect("its date"))))
            .expect("the old date");
        let now_there = local_tree_state(&device.watch_root);
        device.running().watched = now_there;
        let mut there = device.cloud.root.join("pkg/0.js");
        if then == "a rename in the cloud" {
            device.cloud.rename("pkg/0.js", "pkg/9.js");
            (file, there) = (device.local("pkg/9.js"), device.cloud.root.join("pkg/9.js"));
        }
        device.scan();
        if then == "a start" {
            device.stop();
            device.start();
            device.converge();
        }
        let report = match then {
            "its report comes" => FsEventKind::Modified,
            _ => FsEventKind::Attributes,
        };
        device.report_local_event(&file, report);
        device.converge();
        assert_eq!(
            std::fs::read(there).expect("the cloud file"),
            content,
            "{then}"
        );

        // The files were compared or read since, or a report of them asks one time.
        let other = device.local("pkg/1.js");
        device.report_local_event(&other, FsEventKind::Attributes);
        device.converge();
        let runtime = device.runtime();
        let asked_about = runtime.paths_asked_about();
        for file in [&file, &other] {
            assert!(
                runtime.is_as_it_synced(file, asked_about.as_ref()),
                "{file:?}"
            );
        }
    }
}

/// A disk that keeps no such time, or one in whole seconds, says nothing by it.
/// The rows hold none, and no scan reads a file for it, however often it comes.
#[test]
fn a_disk_with_no_time_of_the_last_change_costs_no_read() {
    let Some(mut device) = file_numbers::device_with(3, SyncMode::TwoWay, false) else {
        return;
    };
    crate::root_identity::NO_CHANGE_TIMES.set(true);
    device.start();
    device.converge();
    let state_db = device.running().runtime.state_db_mut();
    state_db.forget_the_numbers_of_files().expect("write");
    device.scan();
    let before = crate::local_hash::content_reads_on_this_thread();
    for _ in 0..3 {
        open_in_the_finder(&device.local("pkg/0.js"));
        device.scan();
    }
    let reads = crate::local_hash::content_reads_on_this_thread() - before;
    crate::root_identity::NO_CHANGE_TIMES.set(false);
    assert_eq!(reads, 0);
    let rows = (device.runtime().state_db()).sync_index_rows_under(&device.watch_root);
    let rows = rows.expect("rows");
    assert!(
        rows.iter()
            .all(|row| row.local_changed_at.is_none() && row.local_number.is_some())
    );
}
