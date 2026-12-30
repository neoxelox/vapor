//! Both sides changed what is at one folder. Each state of the cloud meets each
//! state of this device. One rule holds for all of them: no content that
//! somebody wrote is lost, the work ends, and both sides are equal then.
//!
//! Each run takes a third of the combinations, the same ones each time, with
//! each state of the cloud against each one of this device. The release gate
//! runs all of them (`scripts/perf.sh`).

use super::*;

/// What another device did with `in` in the cloud.
#[derive(Clone, Copy, Debug, PartialEq)]
enum There {
    AsBefore,
    MovedAway,
    MovedAwayWithANewOne,
    /// Each file alone. The folder stays, with nothing in it.
    FilesMovedAway,
    Removed,
    RemovedWithANewOne,
    RemovedWithAFile,
}

/// What is at `in` on this device.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Here {
    AsBefore,
    /// A new folder with a new file.
    New,
    /// A new folder with a new file of an old name.
    NewWithAnOldName,
    /// A copy with the old times.
    Copy,
    /// The same, with more files than go up at one time.
    LargeCopy,
    /// The folder is the old one. Only the folder `sub` in it is a copy.
    CopyBelow,
    AFile,
    Nothing,
}

/// Where the old folder of this device is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum OldOne {
    /// The user removed it, or it is still at `in`.
    NotElsewhere,
    /// The user moved it to `mine`, and the cloud does not answer to the move
    /// for a while.
    Mine,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Learns {
    Feed,
    /// Vapor did not run, and the feed lost its place.
    Scan,
    /// The same, and the cloud is owed the move of one file in the folder.
    ScanWithAFileOwed,
}

const NEW_HERE: &[u8] = b"here: a new file";
const NEW_A_HERE: &[u8] = b"here: another a";
const FILE_HERE: &[u8] = b"here: a file at the place";
const NEW_THERE: &[u8] = b"there: a new file";
const NEW_A_THERE: &[u8] = b"there: another a";
const FILE_THERE: &[u8] = b"there: a file at the place";

fn bodies_under(root: &Path) -> Vec<Vec<u8>> {
    let mut bodies = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).expect("folder").flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else {
                bodies.push(std::fs::read(&path).expect("file"));
            }
        }
    }
    bodies
}

/// Ticks until nothing is left to do, or only a question to the user is.
fn comes_to_rest(device: &mut Device) -> Result<(), String> {
    let mut quiet = 0;
    for _ in 0..900 {
        let report = device.tick(1_000);
        let queue = device.runtime().state_db().queue_depth().expect("depth");
        let rests = report.staged_executor.active_total == 0
            && !device.runtime().remote_poller.more_changes_expected()
            && (queue == 0 || !open_questions(device).is_empty());
        quiet = if rests { quiet + 1 } else { 0 };
        if quiet == 15 {
            return Ok(());
        }
    }
    let queue = device.runtime().state_db().list_queue_intents(4);
    let queue: Vec<_> = queue
        .expect("queue")
        .into_iter()
        .map(|intent| {
            (
                intent.kind,
                intent.path.file_name().map(ToOwned::to_owned),
                intent.last_error,
            )
        })
        .collect();
    Err(format!("no rest: {queue:?}"))
}

/// What is wrong at the end of one combination.
fn what_is_wrong(
    mode: SyncMode,
    there: There,
    here: Here,
    old_one: OldOne,
    learns: Learns,
) -> Option<String> {
    let mut old: Vec<(String, Vec<u8>)> = vec![
        ("a.txt".to_string(), b"old a".to_vec()),
        ("x.raw".to_string(), b"old x, longer".to_vec()),
    ];
    if here == Here::CopyBelow {
        old.push(("sub/s.txt".to_string(), b"old s, the longest".to_vec()));
    }
    if here == Here::LargeCopy {
        old.extend((0..20).map(|n| (format!("f{n:02}.txt"), format!("old page {n}").into_bytes())));
    }
    let paths: Vec<String> = old.iter().map(|(name, _)| format!("in/{name}")).collect();
    let mut files: Vec<(&str, &[u8])> = paths
        .iter()
        .zip(&old)
        .map(|(path, (_, body))| (path.as_str(), body.as_slice()))
        .collect();
    files.push(("third/t.txt", b"a folder that stays"));
    let ids = IDS.get();
    let mut device = Device::synced_on(mode, &files, ids != Ids::ForEachObject);
    // As Google Drive. A cloud folder on a disk lists none.
    device.cloud.book().lists_hashes = ids == Ids::ForEachObject;
    // The index knew the folders with no id until now, as at the first start
    // of a version that has ids for them.
    device.cloud.book().folders_have_ids = ids == Ids::ForFolders;
    device.start();
    device.converge();
    let names_there = |names: &[(String, Vec<u8>)]| -> Vec<String> {
        names.iter().map(|(name, _)| name.clone()).collect()
    };
    let (mut in_the_cloud, mut here_now) = (names_there(&old), names_there(&old));
    if learns == Learns::ScanWithAFileOwed {
        device.cloud.rename("in/x.raw", "in/y.raw");
        std::fs::rename(device.local("in/x.raw"), device.local("in/z.raw")).expect("rename");
        the_cloud_makes_no_move(&mut device, 10);
        (in_the_cloud[1], here_now[1]) = ("y.raw".to_string(), "z.raw".to_string());
    }
    if learns != Learns::Feed {
        device.stop();
    }

    let cloud = &device.cloud;
    let new_one = |cloud: &IdCloud| {
        std::fs::create_dir(cloud.root.join("in")).expect("folder");
        cloud.create("in/theirs.txt", NEW_THERE);
        cloud.create("in/a.txt", NEW_A_THERE);
    };
    match there {
        There::AsBefore => {}
        There::MovedAway => cloud.rename("in", "third/in"),
        There::MovedAwayWithANewOne => {
            cloud.rename("in", "third/in");
            new_one(cloud);
        }
        There::FilesMovedAway => {
            std::fs::create_dir(cloud.root.join("third/in")).expect("folder");
            for name in in_the_cloud.iter().filter(|name| !name.contains('/')) {
                cloud.rename(&format!("in/{name}"), &format!("third/in/{name}"));
            }
        }
        There::Removed => cloud.remove_folder("in"),
        There::RemovedWithANewOne => {
            cloud.remove_folder("in");
            new_one(cloud);
        }
        There::RemovedWithAFile => {
            cloud.remove_folder("in");
            cloud.create("in", FILE_THERE);
        }
    }
    // A provider gives a removal the time of the poll that names it. An older
    // one than the last sync of a file does not count for the file.
    let polled_at = timestamp_ms(device.now_ms + 1_000);
    for change in &mut cloud.book().feed {
        if change.kind == RemoteChangeKind::Removed {
            change.observed_at = polled_at;
        }
    }
    if learns != Learns::Feed {
        cloud.lose_the_feed_history();
    }

    let (folder, backup) = (device.local("in"), device.temp.path().join("backup"));
    if here == Here::CopyBelow {
        copy_with_times(&folder.join("sub"), &backup, &["s.txt"]);
        std::fs::remove_dir_all(folder.join("sub")).expect("removal");
        std::fs::rename(&backup, folder.join("sub")).expect("copy");
    } else {
        let names: Vec<&str> = here_now.iter().map(String::as_str).collect();
        copy_with_times(&folder, &backup, &names);
    }
    if !matches!(here, Here::AsBefore | Here::CopyBelow) {
        match old_one {
            OldOne::Mine => std::fs::rename(&folder, device.local("mine")).expect("move"),
            OldOne::NotElsewhere => std::fs::remove_dir_all(&folder).expect("removal"),
        }
    }
    let new_file = |name: &str, body: &[u8]| {
        std::fs::create_dir(&folder).expect("folder");
        std::fs::write(folder.join(name), body).expect("file");
    };
    match here {
        Here::AsBefore | Here::CopyBelow | Here::Nothing => {}
        Here::New => new_file("mine.txt", NEW_HERE),
        Here::NewWithAnOldName => new_file("a.txt", NEW_A_HERE),
        Here::Copy | Here::LargeCopy => std::fs::rename(&backup, &folder).expect("copy"),
        Here::AFile => std::fs::write(&folder, FILE_HERE).expect("file"),
    }
    let _ = std::fs::remove_dir_all(&backup);

    match learns {
        Learns::Feed => device.deliver_local_tree_changes(),
        Learns::Scan | Learns::ScanWithAFileOwed => device.start(),
    }
    if old_one == OldOne::Mine || learns == Learns::ScanWithAFileOwed {
        the_cloud_makes_no_move(&mut device, 40);
    }
    let mut wrong = Vec::new();
    wrong.extend(comes_to_rest(&mut device).err());
    let asks = !open_questions(&device).is_empty();
    let on_the_sides = |device: &Device| {
        (
            names_and_bodies(&device.watch_root),
            names_and_bodies(&device.cloud.root),
        )
    };
    let sides = on_the_sides(&device);
    if !asks {
        if sides.0 != sides.1 {
            let only = |one: &[(String, Vec<u8>)], other: &[(String, Vec<u8>)]| -> Vec<String> {
                let only = one.iter().filter(|file| !other.contains(file));
                only.map(|(name, _)| name.clone()).collect()
            };
            let (here, there) = (only(&sides.0, &sides.1), only(&sides.1, &sides.0));
            wrong.push(format!(
                "the sides differ, only here {here:?}, only in the cloud {there:?}"
            ));
        }
        let now = timestamp_ms(device.now_ms);
        let scan = (
            device.watch_root.clone(),
            PendingIntentKind::ReconcileSubtree,
            now,
        );
        let source = crate::safeguards::IntentSource::Fresh;
        let state_db = device.running().runtime.state_db_mut();
        state_db
            .enqueue_intents_coalesced(&[scan], source)
            .expect("scan");
        wrong.extend(comes_to_rest(&mut device).err());
        if on_the_sides(&device) != sides {
            wrong.push("a scan changes it".to_string());
        }
    }

    // Who wrote what, and who removed it.
    let moved = matches!(
        there,
        There::MovedAway | There::MovedAwayWithANewOne | There::FilesMovedAway
    );
    let removed_there = !moved && there != There::AsBefore;
    let old_bodies = || old.iter().map(|(_, body)| body.clone());
    let mut by_this_device: Vec<Vec<u8>> = match here {
        Here::New => vec![NEW_HERE.to_vec()],
        Here::NewWithAnOldName => vec![NEW_A_HERE.to_vec()],
        Here::AFile => vec![FILE_HERE.to_vec()],
        Here::Copy | Here::LargeCopy => old_bodies().collect(),
        Here::CopyBelow => vec![old[2].1.clone()],
        Here::AsBefore | Here::Nothing => Vec::new(),
    };
    // What the user put into a new folder is in that folder. Where the cloud
    // still has the folder, a copy of it here counts as the same one, and its
    // files follow those of the cloud.
    let new_folder = match here {
        Here::New | Here::NewWithAnOldName => true,
        Here::Copy | Here::LargeCopy => there != There::FilesMovedAway,
        _ => false,
    };
    let asks_less = only_the_files_tell(there, here);
    if mode == SyncMode::TwoWay && new_folder && !asks && !asks_less {
        let in_it = |body: &Vec<u8>| {
            let there = |(name, held): &(String, Vec<u8>)| name.starts_with("in/") && held == body;
            sides.0.iter().any(there)
        };
        let gone = by_this_device.iter().filter(|body| !in_it(body)).count();
        if gone > 0 {
            wrong.push(format!("{gone} files of the user left their folder"));
        }
    }
    let mut by_the_cloud: Vec<Vec<u8>> = match there {
        There::MovedAwayWithANewOne | There::RemovedWithANewOne => {
            vec![NEW_THERE.to_vec(), NEW_A_THERE.to_vec()]
        }
        There::RemovedWithAFile => vec![FILE_THERE.to_vec()],
        _ => Vec::new(),
    };
    let still_here = matches!(here, Here::AsBefore | Here::CopyBelow) || old_one == OldOne::Mine;
    let mut in_a_trash_at_least: Vec<Vec<u8>> = Vec::new();
    if removed_there && still_here {
        in_a_trash_at_least.extend(old_bodies());
        // The new `a.txt` of the cloud is a new version of this one.
        if there == There::RemovedWithANewOne && matches!(here, Here::AsBefore | Here::CopyBelow) {
            in_a_trash_at_least.remove(0);
        }
    } else if still_here {
        by_this_device.extend(old_bodies());
    }
    if moved || (there == There::AsBefore && still_here) {
        by_the_cloud.extend(old_bodies());
    }
    let on_a_side: Vec<Vec<u8>> = sides
        .0
        .iter()
        .chain(&sides.1)
        .map(|(_, body)| body.clone())
        .collect();
    let anywhere = bodies_under(device.temp.path());
    let must_be_on_a_side: Vec<&Vec<u8>> = match mode {
        SyncMode::TwoWay => by_this_device.iter().chain(&by_the_cloud).collect(),
        SyncMode::PullOnly => by_the_cloud.iter().collect(),
        SyncMode::PushOnly => by_this_device.iter().collect(),
    };
    let show = |body: &Vec<u8>| String::from_utf8_lossy(body).into_owned();
    let mut lost: Vec<String> = must_be_on_a_side
        .into_iter()
        .filter(|body| !on_a_side.contains(body))
        .filter(|body| !asks_less || !(anywhere.contains(body) || **body == old[0].1))
        .map(|body| match anywhere.contains(body) {
            true => format!("{} (in a trash)", show(body)),
            false => show(body),
        })
        .collect();
    if mode == SyncMode::TwoWay {
        lost.extend(
            in_a_trash_at_least
                .iter()
                .filter(|body| !anywhere.contains(body))
                .map(show),
        );
    }
    lost.sort();
    lost.dedup();
    if !lost.is_empty() {
        let more = lost.len().saturating_sub(3);
        lost.truncate(3);
        wrong.push(format!("LOST {lost:?} and {more} more"));
    }
    (!wrong.is_empty()).then(|| {
        let asks = if asks { ", asks" } else { "" };
        format!(
            "{mode:?} there {there:?}, here {here:?}, old one {old_one:?}, {learns:?}{asks}: {}",
            wrong.join("; ")
        )
    })
}

const ALL_HERE: [Here; 8] = [
    Here::AsBefore,
    Here::New,
    Here::NewWithAnOldName,
    Here::Copy,
    Here::LargeCopy,
    Here::CopyBelow,
    Here::AFile,
    Here::Nothing,
];

const ALL_THERE: [There; 7] = [
    There::AsBefore,
    There::MovedAway,
    There::MovedAwayWithANewOne,
    There::FilesMovedAway,
    There::Removed,
    There::RemovedWithANewOne,
    There::RemovedWithAFile,
];

/// Which cases of a table run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Part {
    /// One case of each kind, and each case that found a fault.
    TierOne,
    /// All of them, in the release gate (`scripts/perf.sh`).
    All,
}

/// The cases of a table with so many kinds in each direction, as numbers. Tier 1
/// runs one in `every` of them: the first direction goes on by one with each step
/// of the others, so each kind of each direction has its turn.
pub(super) fn cases<const N: usize>(
    part: Part,
    kinds: [usize; N],
    every: usize,
) -> Vec<[usize; N]> {
    let mut cases = vec![[0; N]];
    for (direction, count) in kinds.into_iter().enumerate() {
        cases = (cases.into_iter())
            .flat_map(|case| {
                (0..count).map(move |kind| {
                    let mut case = case;
                    case[direction] = kind;
                    case
                })
            })
            .collect();
    }
    cases.retain(|case| {
        let others = (1..N).fold(0, |number, at| number * kinds[at] + case[at]);
        part == Part::All || (case[0] + others).is_multiple_of(every)
    });
    cases
}

/// How many cases a table has and how many of them Tier 1 runs. Panics when Tier 1
/// leaves out a kind.
pub(super) fn count_of<const N: usize>(kinds: [usize; N], every: usize) -> (usize, usize) {
    let tier_one = cases(Part::TierOne, kinds, every);
    for (direction, count) in kinds.into_iter().enumerate() {
        for kind in 0..count {
            assert!(
                tier_one.iter().any(|case| case[direction] == kind),
                "kind {kind} of direction {direction} of {kinds:?} is not in Tier 1"
            );
        }
    }
    (cases(Part::All, kinds, every).len(), tier_one.len())
}

/// Combinations that found a fault, and that no part leaves out.
const ALWAYS: [(There, Here, Learns); 3] = [
    (There::RemovedWithAFile, Here::CopyBelow, Learns::Feed),
    (There::FilesMovedAway, Here::NewWithAnOldName, Learns::Feed),
    (
        There::RemovedWithANewOne,
        Here::Copy,
        Learns::ScanWithAFileOwed,
    ),
];

/// Where the old folder is, and how the device learns of the cloud.
fn ways(here: Here) -> Vec<(OldOne, Learns)> {
    // A folder that is still at its place is not at `mine`.
    let old_ones: &[OldOne] = match here {
        Here::AsBefore | Here::CopyBelow => &[OldOne::NotElsewhere],
        _ => &[OldOne::NotElsewhere, OldOne::Mine],
    };
    let each = [Learns::Feed, Learns::Scan, Learns::ScanWithAFileOwed];
    (old_ones.iter())
        .flat_map(|&old_one| each.map(|learns| (old_one, learns)))
        .collect()
}

impl Part {
    /// Tier 1 runs each pair of the two sides one time, and the ways by turns.
    fn has(self, there: There, here: Here, old_one: OldOne, learns: Learns) -> bool {
        let ways = ways(here);
        let turn = (there as usize + here as usize) % ways.len();
        self == Self::All
            || ways[turn] == (old_one, learns)
            || (old_one == OldOne::NotElsewhere && ALWAYS.contains(&(there, here, learns)))
    }

    /// Tier 1 runs a quarter of the pairs in a mirror, another one for each mode.
    fn has_in_a_mirror(self, mode: SyncMode, there: There, here: Here) -> bool {
        let first = if mode == SyncMode::PushOnly { 2 } else { 0 };
        self == Self::All
            || (there as usize + here as usize + first).is_multiple_of(4)
            || ALWAYS.contains(&(there, here, Learns::Feed))
    }
}

type Case = (There, Here, OldOne, Learns);

/// Tier 1 leaves out no kind and no pair of kinds, and the release gate no case.
#[test]
fn tier_one_runs_each_kind_of_the_table_at_one_folder() {
    let mut all = 0;
    let mut kept = Vec::new();
    for there in ALL_THERE {
        for here in ALL_HERE {
            for (old_one, learns) in ways(here) {
                assert!(Part::All.has(there, here, old_one, learns));
                all += 1;
                if Part::TierOne.has(there, here, old_one, learns) {
                    kept.push((there, here, old_one, learns));
                }
            }
        }
    }
    assert_eq!((all, kept.len()), (294, 58));
    let has = |pair: &dyn Fn(&Case) -> bool| kept.iter().any(pair);
    for there in ALL_THERE {
        for here in ALL_HERE {
            assert!(has(&|case| (case.0, case.1) == (there, here)));
            for (old_one, learns) in ways(here) {
                assert!(has(&|case| (case.0, case.3) == (there, learns)));
                assert!(has(&|case| (case.0, case.2) == (there, old_one)));
                assert!(has(&|case| (case.1, case.3) == (here, learns)));
                assert!(has(&|case| (case.1, case.2) == (here, old_one)));
            }
        }
    }
    for mode in [SyncMode::PullOnly, SyncMode::PushOnly] {
        let pairs = ALL_THERE.map(|there| ALL_HERE.map(|here| (there, here)));
        let (all, kept): (Vec<_>, Vec<_>) = pairs
            .into_iter()
            .flatten()
            .map(|(there, here)| {
                (
                    (there, here),
                    Part::TierOne.has_in_a_mirror(mode, there, here),
                )
            })
            .unzip();
        assert_eq!(
            (all.len(), kept.iter().filter(|kept| **kept).count()),
            (56, 16)
        );
        let kept: Vec<_> = all
            .into_iter()
            .zip(kept)
            .filter(|(_, kept)| *kept)
            .collect();
        assert!(
            ALL_THERE
                .iter()
                .all(|there| kept.iter().any(|(case, _)| case.0 == *there))
        );
        assert!(
            ALL_HERE
                .iter()
                .all(|here| kept.iter().any(|(case, _)| case.1 == *here))
        );
    }
}

/// Known gaps of a cloud that gives no ids: nothing says that the cloud folder at
/// a path is another one than before, and a copy at its place counts as the old
/// folder.
fn is_a_known_gap(ids: Ids, there: There, here: Here, learns: Learns) -> bool {
    ids == Ids::None
        && matches!(
            there,
            There::RemovedWithANewOne | There::MovedAwayWithANewOne
        )
        && matches!(here, Here::Copy | Here::LargeCopy)
        && learns != Learns::Feed
}

/// Where the volume does not tell two folders at one path apart, the files say
/// which folder it is. A copy counts as the old folder then, and a new file with
/// an old name counts as the old one when the cloud moves single files. The
/// table asks for less then: each content is on a side or in a trash, but for
/// the one of `a.txt`, which the new `a.txt` replaces as an edit does.
fn only_the_files_tell(there: There, here: Here) -> bool {
    let as_the_old_one = match here {
        Here::Copy | Here::LargeCopy | Here::CopyBelow => true,
        Here::NewWithAnOldName => there == There::FilesMovedAway,
        _ => false,
    };
    let probe = tempfile::TempDir::new().expect("temp dir");
    as_the_old_one && crate::root_identity::what_tells_a_folder_inside(probe.path()).is_none()
}

/// Every state of this device against one of the cloud, in `two-way`. A named gap
/// that is none any more is wrong too: the list would hide the next fault there.
fn all_against(there: There, part: Part) {
    let mut wrong = Vec::new();
    for here in ALL_HERE {
        for (old_one, learns) in ways(here) {
            if part.has(there, here, old_one, learns) {
                let found = what_is_wrong(SyncMode::TwoWay, there, here, old_one, learns);
                if !is_a_known_gap(IDS.get(), there, here, learns) {
                    wrong.extend(found);
                } else if found.is_none() {
                    wrong.push(format!(
                        "there {there:?}, here {here:?}, old one {old_one:?}, {learns:?}: no gap any more"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

#[test]
fn nothing_is_lost_where_the_cloud_changed_nothing() {
    all_against(There::AsBefore, Part::TierOne);
}

#[test]
fn nothing_is_lost_where_the_cloud_moved_the_folder_away() {
    all_against(There::MovedAway, Part::TierOne);
}

#[test]
fn nothing_is_lost_where_the_cloud_moved_the_folder_away_and_has_a_new_one() {
    all_against(There::MovedAwayWithANewOne, Part::TierOne);
}

#[test]
fn nothing_is_lost_where_the_cloud_moved_each_file_away() {
    all_against(There::FilesMovedAway, Part::TierOne);
}

#[test]
fn nothing_is_lost_where_the_cloud_removed_the_folder() {
    all_against(There::Removed, Part::TierOne);
}

#[test]
fn nothing_is_lost_where_the_cloud_removed_the_folder_and_has_a_new_one() {
    all_against(There::RemovedWithANewOne, Part::TierOne);
}

#[test]
fn nothing_is_lost_where_the_cloud_has_a_file_at_the_place_of_the_folder() {
    all_against(There::RemovedWithAFile, Part::TierOne);
}

/// A mirror ends equal to the side that it follows, and that side keeps all.
fn all_in_a_mirror(mode: SyncMode, part: Part) {
    let mut wrong = Vec::new();
    let (old_one, learns) = (OldOne::NotElsewhere, Learns::Feed);
    for there in ALL_THERE {
        for here in ALL_HERE {
            if part.has_in_a_mirror(mode, there, here) {
                wrong.extend(what_is_wrong(mode, there, here, old_one, learns));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

#[test]
fn a_pull_only_mirror_ends_as_the_cloud_whatever_is_at_the_folder() {
    all_in_a_mirror(SyncMode::PullOnly, Part::TierOne);
}

#[test]
fn a_push_only_mirror_ends_as_this_device_whatever_is_at_the_folder() {
    all_in_a_mirror(SyncMode::PushOnly, Part::TierOne);
}

/// What a cloud gives an id.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Ids {
    /// As Google Drive.
    ForEachObject,
    /// As a cloud folder on a disk that tells its folders apart.
    ForFolders,
    /// As one on exFAT, FAT32, or a network share.
    None,
}

impl Ids {
    pub(super) const ALL: [Self; 3] = [Self::ForEachObject, Self::ForFolders, Self::None];
}

thread_local! {
    /// The ids of the cloud of this thread.
    static IDS: std::cell::Cell<Ids> = const { std::cell::Cell::new(Ids::ForEachObject) };
}

/// A cloud folder on a disk: only its folders have an id, and the id says that
/// another folder is at the path.
#[test]
fn nothing_is_lost_where_only_the_folders_of_the_cloud_have_ids() {
    IDS.set(Ids::ForFolders);
    all_against(There::MovedAwayWithANewOne, Part::TierOne);
    all_against(There::RemovedWithANewOne, Part::TierOne);
}

fn the_whole_table(nothing_tells_folders_apart: bool, ids: Ids) {
    let switch = move || {
        crate::root_identity::NOTHING_TELLS_FOLDERS_APART.set(nothing_tells_folders_apart);
        IDS.set(ids);
    };
    std::thread::scope(|scope| {
        for there in ALL_THERE {
            scope.spawn(move || {
                switch();
                all_against(there, Part::All);
            });
        }
        for mode in [SyncMode::PullOnly, SyncMode::PushOnly] {
            scope.spawn(move || {
                switch();
                all_in_a_mirror(mode, Part::All);
            });
        }
    });
}

#[test]
#[ignore = "406 combinations: the release gate runs them (scripts/perf.sh)"]
fn the_whole_table_of_both_sides_at_one_folder() {
    the_whole_table(false, Ids::ForEachObject);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_where_only_the_files_tell_folders_apart() {
    the_whole_table(true, Ids::ForEachObject);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_with_a_cloud_that_gives_no_ids() {
    the_whole_table(false, Ids::None);
}

#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_with_a_cloud_that_gives_ids_for_folders_only() {
    the_whole_table(false, Ids::ForFolders);
}

/// Ticks in which the cloud does not make the move that it is owed.
fn the_cloud_makes_no_move(device: &mut Device, ticks: usize) {
    for _ in 0..ticks {
        device.cloud.book().next_move = Some(MoveFault::NotMade);
        device.tick(1_000);
    }
    device.cloud.book().next_move = None;
}

/// Both sides moved the folder. Another device then makes a new one at the old
/// place, with a copy of a file that has the same bytes. Nobody removed it.
#[test]
fn a_copy_in_the_cloud_at_the_old_place_of_an_owed_move_stays() {
    let mut device = Device::synced(
        SyncMode::TwoWay,
        &[
            ("in/a.txt", b"old a"),
            ("in/x.raw", b"old x, longer"),
            ("third/t.txt", b"a folder that stays"),
        ],
    );
    device.cloud.book().lists_hashes = true;
    device.start();
    device.converge();
    device.cloud.rename("in", "third/in");
    std::fs::rename(device.local("in"), device.local("mine")).expect("move");
    the_cloud_makes_no_move(&mut device, 10);
    std::fs::create_dir(device.local("in")).expect("folder");
    std::fs::write(device.local("in/mine.txt"), NEW_HERE).expect("file");
    std::fs::create_dir_all(device.cloud.root.join("in")).expect("folder");
    device.cloud.create("in/a.txt", b"old a");
    the_cloud_makes_no_move(&mut device, 40);
    comes_to_rest(&mut device).expect("the work ends");

    let there = files_under(&device.cloud.root);
    assert!(there.contains(&"in/a.txt".to_string()), "{there:?}");
    assert_eq!(files_under(&device.watch_root), there);
}

/// A device in `two-way` with the synced folder `in`, on a cloud with `ids`.
fn device_on_a_cloud_with(ids: Ids) -> Device {
    let files: [(&str, &[u8]); 3] = [
        ("in/a.txt", b"old a"),
        ("in/x.raw", b"old x, longer"),
        ("third/t.txt", b"a folder that stays"),
    ];
    let mut device = Device::synced_on(SyncMode::TwoWay, &files, ids != Ids::ForEachObject);
    device.cloud.book().lists_hashes = ids == Ids::ForEachObject;
    device.cloud.book().folders_have_ids = ids == Ids::ForFolders;
    device.start();
    device.converge();
    device
}

/// While Vapor does not run, both sides give the folder the same new place, and
/// the user puts a copy of it back at the old one. The copy stays.
#[test]
fn a_copy_stays_at_the_place_that_the_folder_left_on_both_sides() {
    for ids in [Ids::ForEachObject, Ids::ForFolders] {
        let mut device = device_on_a_cloud_with(ids);
        let folder = device.local("in");
        if crate::root_identity::what_tells_a_folder_inside(&folder).is_none() {
            return;
        }
        device.stop();
        device.cloud.rename("in", "third/in");
        device.cloud.lose_the_feed_history();
        let backup = device.temp.path().join("backup");
        copy_with_times(&folder, &backup, &["a.txt", "x.raw"]);
        std::fs::rename(&folder, device.local("third/in")).expect("the same move");
        std::fs::rename(&backup, &folder).expect("the copy");
        device.start();
        comes_to_rest(&mut device).expect("the work ends");

        let both = [
            "in/a.txt",
            "in/x.raw",
            "third/in/a.txt",
            "third/in/x.raw",
            "third/t.txt",
        ];
        assert_eq!(files_under(&device.watch_root), both);
        assert_eq!(files_under(&device.cloud.root), both);
    }
}

/// The same, and another device makes a new folder at the old place too. The
/// scan sees the new place first, whose name sorts before the old one. The rows
/// of the folder that left say nothing about the new one.
#[test]
fn a_copy_stays_next_to_a_new_cloud_folder_at_the_old_place() {
    for ids in [Ids::ForEachObject, Ids::ForFolders] {
        let mut device = device_on_a_cloud_with(ids);
        let folder = device.local("in");
        if crate::root_identity::what_tells_a_folder_inside(&folder).is_none() {
            return;
        }
        device.stop();
        device.cloud.rename("in", "archive");
        std::fs::create_dir(device.cloud.root.join("in")).expect("folder");
        device.cloud.create("in/theirs.txt", NEW_THERE);
        device.cloud.lose_the_feed_history();
        let backup = device.temp.path().join("backup");
        copy_with_times(&folder, &backup, &["a.txt", "x.raw"]);
        std::fs::rename(&folder, device.local("archive")).expect("the same move");
        std::fs::rename(&backup, &folder).expect("the copy");
        device.start();
        comes_to_rest(&mut device).expect("the work ends");

        let all = [
            "archive/a.txt",
            "archive/x.raw",
            "in/a.txt",
            "in/theirs.txt",
            "in/x.raw",
            "third/t.txt",
        ];
        assert_eq!(files_under(&device.watch_root), all);
        assert_eq!(files_under(&device.cloud.root), all);
    }
}

/// Another device replaces the folder with one whose file has the same name,
/// size, and time, as a package tool does. This device gets the new content.
#[test]
fn a_new_cloud_folder_with_files_of_the_same_shape_comes_down() {
    let mut device = device_on_a_cloud_with(Ids::ForFolders);
    if crate::root_identity::what_tells_a_folder_inside(&device.local("in")).is_none() {
        return;
    }
    device.stop();
    let there = device.cloud.root.join("in/a.txt");
    let time = std::fs::metadata(&there)
        .and_then(|metadata| metadata.modified())
        .expect("time");
    device.cloud.remove_folder("in");
    std::fs::create_dir(device.cloud.root.join("in")).expect("folder");
    device.cloud.create("in/a.txt", b"new a");
    let file = std::fs::File::options().write(true).open(&there);
    file.and_then(|file| file.set_modified(time)).expect("time");
    device.cloud.lose_the_feed_history();
    device.start();
    comes_to_rest(&mut device).expect("the work ends");

    let here = std::fs::read(device.local("in/a.txt")).expect("file");
    assert_eq!(here, b"new a");
    assert_eq!(files_under(&device.watch_root), ["in/a.txt", "third/t.txt"]);
}

/// Another device gives two folders the name of each other. A file in the one
/// has the name, the size, and the time of a file in the other. Each folder
/// here ends with the content that the cloud has at its name.
#[test]
fn two_cloud_folders_that_swap_their_names_bring_their_content() {
    let files: [(&str, &[u8]); 2] = [("in/a.txt", b"one"), ("next/a.txt", b"two")];
    let mut device = Device::synced_on(SyncMode::TwoWay, &files, true);
    if crate::root_identity::what_tells_a_folder_inside(&device.local("in")).is_none() {
        return;
    }
    device.cloud.book().folders_have_ids = true;
    device.start();
    device.converge();
    device.stop();
    let there = ["in/a.txt", "next/a.txt"].map(|path| device.cloud.root.join(path));
    let times = there.clone().map(|file| {
        let metadata = std::fs::metadata(file).expect("file");
        metadata.modified().expect("time")
    });
    for (from, to) in [("in", "third"), ("next", "in"), ("third", "next")] {
        device.cloud.rename(from, to);
    }
    for (file, time) in there.iter().zip(times) {
        let file = std::fs::File::options().write(true).open(file);
        file.and_then(|file| file.set_modified(time)).expect("time");
    }
    device.cloud.lose_the_feed_history();
    device.start();
    comes_to_rest(&mut device).expect("the work ends");

    let swapped = [
        ("in/a.txt".to_string(), b"two".to_vec()),
        ("next/a.txt".to_string(), b"one".to_vec()),
    ];
    assert_eq!(names_and_bodies(&device.cloud.root), swapped);
    assert_eq!(names_and_bodies(&device.watch_root), swapped);
}

/// The user puts the folder back from a backup, and a file of another device lands
/// in it. `is_killed` ends the daemon in the tick of the landing, before the index
/// has a word of it. `None` where nothing tells the folder from the one before.
fn a_file_lands_in_a_restored_folder(ids: Ids, is_killed: bool) -> Option<Device> {
    let lands_after = |ticks: Option<usize>| {
        let mut device = device_on_a_cloud_with(ids);
        let folder = device.local("in");
        crate::root_identity::what_tells_a_folder_inside(&folder)?;
        let backup = device.temp.path().join("backup");
        copy_with_times(&folder, &backup, &["a.txt", "x.raw"]);
        std::fs::remove_dir_all(&folder).expect("removal");
        std::fs::rename(&backup, &folder).expect("the copy");
        device.cloud.create("in/theirs.txt", NEW_THERE);
        let lands = device.local("in/theirs.txt");
        let mut done = 0;
        while !lands.exists() && ticks != Some(done) {
            device.tick(1_000);
            done += 1;
            assert!(done < 60, "the file lands");
        }
        Some((device, done))
    };
    let (device, ticks) = lands_after(None)?;
    if !is_killed {
        return Some(device);
    }
    let (mut device, _) = lands_after(Some(ticks - 1))?;
    device.tick_that_is_not_saved(1_000);
    assert!(device.local("in/theirs.txt").exists(), "it landed");
    assert!(!device.has_row("in/theirs.txt"), "the index knows nothing");
    device.stop();
    device.start();
    Some(device)
}

fn both_sides_hold(device: &Device, files: &[(&str, &[u8])], what: &str) {
    let files = files
        .iter()
        .map(|(name, body)| (name.to_string(), body.to_vec()));
    let files: Vec<_> = files.collect();
    for root in [&device.watch_root, &device.cloud.root] {
        assert_eq!(names_and_bodies(root), files, "{what}: {}", root.display());
    }
}

/// A landing tells the index which folder is there now. It speaks for the file that
/// landed, and not for those that the user put back: until a scan saw both sides, a
/// removal in the cloud takes none of them. After it the folder follows the other
/// devices again.
#[test]
fn a_landing_in_a_restored_folder_speaks_for_its_own_file_only() {
    let (restored, landed) = (Some("in/a.txt"), Some("in/theirs.txt"));
    // A file whose landing the index does not know is one of the user.
    let cases = [
        (None, false),
        (restored, false),
        (landed, false),
        (None, true),
        (restored, true),
    ];
    for ids in Ids::ALL {
        for (removed_before_the_scan, is_killed) in cases {
            let Some(mut device) = a_file_lands_in_a_restored_folder(ids, is_killed) else {
                return;
            };
            let what = format!("{ids:?}, {removed_before_the_scan:?}, killed: {is_killed}");
            if let Some(removed) = removed_before_the_scan {
                device.cloud.remove(removed);
                let removal = PendingIntentKind::ApplyRemoteDelete;
                let removal = (device.local(removed), removal, timestamp_ms(device.now_ms));
                (device.running().runtime.state_db_mut())
                    .enqueue_intents_coalesced(&[removal], crate::safeguards::IntentSource::Fresh)
                    .expect("the removal is known before the scan");
            }
            let mut files: Vec<(&str, &[u8])> = vec![
                ("in/a.txt", b"old a"),
                ("in/theirs.txt", NEW_THERE),
                ("in/x.raw", b"old x, longer"),
                ("third/t.txt", b"a folder that stays"),
            ];
            let all_stay = removed_before_the_scan != landed;
            files.retain(|(name, _)| all_stay || Some(*name) != landed);
            comes_to_rest(&mut device).expect("the work ends");
            both_sides_hold(&device, &files, &what);
            assert_eq!(device.trash_is_empty(), all_stay, "{what}");

            device.cloud.remove("in/x.raw");
            device.cloud.create("in/a.txt", b"a new version of a");
            files.retain(|(name, _)| *name != "in/x.raw");
            files[0].1 = b"a new version of a";
            comes_to_rest(&mut device).expect("the work ends");
            both_sides_hold(&device, &files, &what);
        }
    }
}
