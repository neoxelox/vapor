//! Another device gives a folder another place, and this device cannot follow it as
//! one rename: it works file by file. The user works on in the old folder. The next
//! rename of the cloud folder leaves the folder of the user where it is.

use super::*;

const FILES: &[(&str, &[u8])] = &[
    ("a/details/one.txt", b"the first"),
    ("a/details/two.txt", b"the second"),
    ("a/x.txt", b"stays in a"),
    ("b/y.txt", b"stays in b"),
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ids {
    ForEachObject,
    ForFolders,
}

/// Why this device does not follow the folder as one rename.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Why {
    /// The user made a folder with the new name.
    TheNameIsTaken,
    /// The same, in other capitals.
    TakenInOtherCapitals,
    /// An upload under the old name runs. The folder waits for it, and is one rename then.
    AnUploadRuns,
    /// Nothing stops it: Vapor renames the folder here.
    Nothing,
}

impl Why {
    const EACH: [Self; 4] = [
        Self::TheNameIsTaken,
        Self::TakenInOtherCapitals,
        Self::AnUploadRuns,
        Self::Nothing,
    ];

    fn new_place(self) -> &'static str {
        match self {
            Self::TakenInOtherCapitals => "b/DETAILS",
            _ => "b/details",
        }
    }
}

/// How this device hears of a rename in the cloud.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Heard {
    FromTheFeed,
    /// The feed names the folder at its old and its new place, whatever ids the cloud has.
    AsOneMove,
    FromAScan,
    /// The daemon stopped before the rename, and starts after it.
    AfterAStart,
}

impl Heard {
    const EACH: [Self; 3] = [Self::FromTheFeed, Self::FromAScan, Self::AfterAStart];
}

/// When the cloud folder gets the next name.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Next {
    /// At once: the file of the user is new, and not in the cloud.
    AtOnce,
    /// The file of the user is in the cloud, in a new folder with the old name.
    WhenTheFileIsThere,
}

fn renamed_there(device: &mut Device, ids: Ids, heard: Heard, from: &str, to: &str) {
    if matches!(heard, Heard::FromAScan | Heard::AfterAStart) {
        device.cloud.rename_with_no_feed_entry(from, to);
        if heard == Heard::FromAScan {
            ask_for_a_scan(device);
        }
        return;
    }
    if ids == Ids::ForEachObject || heard == Heard::AsOneMove {
        device.cloud.rename(from, to);
        return;
    }
    let old = names_and_bodies(&device.cloud.root.join(from));
    device.cloud.rename_with_no_feed_entry(from, to);
    for (name, _) in &old {
        (device.cloud).announce_removal(&format!("{from}/{name}"), None, device.cloud.now());
    }
    (device.cloud).announce_removal(from, None, device.cloud.now());
    device.cloud.announce_folder(to);
    for (name, _) in &old {
        device.cloud.announce_file(&format!("{to}/{name}"));
    }
}

/// The folders that hold the id of a cloud folder which is at another path, or at none.
fn wrong_ids(device: &Device) -> Vec<String> {
    let mut wrong = Vec::new();
    for path in [
        "a",
        "a/Details",
        "b/other",
        "b",
        "a/details",
        "b/details",
        "b/DETAILS",
        "b/again",
        "a/again",
    ] {
        let known = device
            .runtime()
            .state_db()
            .synced_folder_id(&device.local(path));
        let Some(known) = known.expect("the row of a folder") else {
            continue;
        };
        let there = stored_as_named(&device.cloud.root, path)
            .then(|| device.cloud.book().id_for(path, true))
            .flatten();
        if there.as_deref() != Some(known.as_str()) {
            wrong.push(path.to_string());
        }
    }
    wrong
}

/// Whether the folder at `path` has exactly this name on the disk.
fn stored_as_named(root: &Path, path: &str) -> bool {
    let mut folder = root.to_path_buf();
    path.split('/').all(|name| {
        let is_there = std::fs::read_dir(&folder)
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| entry.file_name().to_str() == Some(name));
        folder.push(name);
        is_there
    })
}

/// What the state database notes about the ignore rules. It is another text while the
/// rows of a folder wait for the question whether a rule hides them.
fn note_about_the_rules(device: &Device) -> Option<String> {
    let note =
        (device.runtime().state_db()).state(vapor_shared::constants::state::RULES_MARKED_KEY);
    note.expect("the note").map(|note| note.value)
}

fn start_with_workers(device: &mut Device) -> Arc<TickWaker> {
    device.start();
    let waker = Arc::new(TickWaker::default());
    (device.running().runtime).enable_transfer_workers(Some(waker.clone()));
    waker
}

fn the_user_works_on(
    ids: Ids,
    why: Why,
    first: Heard,
    next: Next,
    second: Heard,
) -> Result<(), String> {
    let mut device = Device::synced_on(SyncMode::TwoWay, FILES, ids != Ids::ForEachObject);
    device.cloud.book().folders_have_ids = ids == Ids::ForFolders;
    let mut waker = start_with_workers(&mut device);
    ask_for_a_scan(&mut device);
    rest_with_workers(&mut device, &waker, "both sides know the folders");
    let mut wrong = String::new();
    let mut note = |device: &Device, when: &str| {
        let ids = wrong_ids(device);
        if !ids.is_empty() {
            wrong += &format!(" {when}: the id is wrong at {ids:?};");
        }
    };
    note(&device, "before");
    let no_question_is_open = note_about_the_rules(&device);

    let files: Vec<(&str, &[u8])> = vec![
        ("a/x.txt", FILES[2].1),
        ("b/y.txt", FILES[3].1),
        ("b/again/one.txt", FILES[0].1),
        ("b/again/two.txt", FILES[1].1),
        ("a/details/mine.txt", b"a file of the user"),
    ];
    // The upload waits here with no file open: Windows would refuse the rename.
    let uploads = OpenAtTheEnd(device.cloud.book().writes.clone());
    match why {
        Why::TheNameIsTaken | Why::TakenInOtherCapitals => {
            std::fs::create_dir_all(device.local("b/details")).expect("a folder of the user");
            std::fs::write(device.local("b/details/own.txt"), b"own").expect("its file");
        }
        Why::AnUploadRuns => {
            let before = uploads.passes();
            uploads.hold();
            std::fs::write(device.local("a/details/sent.txt"), b"on its way").expect("a new file");
            tick_with_workers_until(&mut device, &waker, |_| uploads.passes() > before);
        }
        Why::Nothing => {}
    }
    if first == Heard::AfterAStart {
        uploads.release();
        device.stop();
    }
    renamed_there(&mut device, ids, first, "a/details", why.new_place());
    if first == Heard::AfterAStart {
        waker = start_with_workers(&mut device);
    }
    if why == Why::AnUploadRuns && first != Heard::AfterAStart {
        for _ in 0..10 {
            device.tick(5_000);
            waker.wait_timeout(Duration::from_millis(1));
        }
        uploads.release();
    }
    // The file of the user in the folder with the taken name is in the cloud too. An
    // upload of it that runs at the next rename would make that folder again. And the
    // old files left: a folder that still has them is the one that moved.
    let has_a_folder_there = matches!(why, Why::TheNameIsTaken | Why::TakenInOtherCapitals);
    tick_with_workers_until(&mut device, &waker, |device| {
        let (old, new) = (device.local("a/details"), device.local(why.new_place()));
        ["one.txt", "two.txt"]
            .iter()
            .all(|name| new.join(name).exists() && !old.join(name).exists())
            && (!has_a_folder_there
                || ["b/details/own.txt", "b/DETAILS/own.txt"].map(|name| device.has_row(name))
                    != [false; 2])
    });
    if second == Heard::AfterAStart {
        // A start that finds the question open carries no removal over, so files that
        // left the cloud meanwhile stay.
        tick_with_workers_until(&mut device, &waker, |device| {
            note_about_the_rules(device) == no_question_is_open
        });
    }
    if !is_told_file_by_file(ids, first) {
        note(&device, "when the files are at the new place");
    }
    // The user works on in the old folder.
    std::fs::create_dir_all(device.local("a/details")).expect("the old folder");
    std::fs::write(device.local("a/details/mine.txt"), b"a file of the user").expect("a file");
    if next == Next::WhenTheFileIsThere {
        tick_with_workers_until(&mut device, &waker, |device| {
            device.cloud.root.join("a/details/mine.txt").exists()
        });
        rest_with_workers(&mut device, &waker, "the file of the user went up");
        note(&device, "when the file of the user is in the cloud");
    }

    if second == Heard::AfterAStart {
        device.stop();
    }
    renamed_there(&mut device, ids, second, why.new_place(), "b/again");
    if second == Heard::AfterAStart {
        waker = start_with_workers(&mut device);
    }
    rest_with_workers(&mut device, &waker, "after the second rename");
    note(&device, "at the end");
    let sides = [&device.watch_root, &device.cloud.root].map(|root| names_and_bodies(root));
    let mut expected: Vec<(String, Vec<u8>)> = (files.iter())
        .map(|(name, body)| (name.to_string(), body.to_vec()))
        .collect();
    expected.sort();
    let has_another_file = has_a_folder_there || why == Why::AnUploadRuns;
    let is_right = |there: &Vec<(String, Vec<u8>)>| {
        // A file that was not in the cloud at a rename can be at either place.
        let (others, known): (Vec<_>, Vec<_>) = (there.iter())
            .partition(|(name, _)| name.ends_with("/own.txt") || name.ends_with("/sent.txt"));
        known == expected.iter().collect::<Vec<_>>() && others.is_empty() != has_another_file
    };
    if sides[0] != sides[1] || !is_right(&sides[0]) {
        let [here, there] =
            sides.map(|files| -> Vec<String> { files.into_iter().map(|(name, _)| name).collect() });
        let rows = (device.runtime().state_db()).sync_index_rows_under(&device.watch_root);
        let rows: Vec<PathBuf> = (rows.expect("the index").into_iter())
            .map(|row| row.path)
            .collect();
        wrong += &format!(
            " here {here:?}, in the cloud {there:?}, in the trash {:?}, in the index {rows:?}, \
             failed for good {:?};",
            trashed(&device),
            device.runtime().state_db().failed_summaries()
        );
    }
    match wrong.is_empty() {
        true => Ok(()),
        false => Err(wrong),
    }
}

/// Each way to hear of the two renames, for each reason. A feed that tells of each file
/// with the next name at once is left out: the old folder has the id of the cloud folder
/// until a scan, or until the file of the user is in the cloud. A scan that sees the next
/// name in that time takes the folder of the user along. Which one is first is luck.
fn works_on(ids: Ids) {
    let mut wrong = String::new();
    for why in Why::EACH {
        for first in Heard::EACH {
            for (next, second) in [
                (Next::AtOnce, Heard::FromTheFeed),
                (Next::AtOnce, Heard::FromAScan),
                (Next::AtOnce, Heard::AfterAStart),
                (Next::WhenTheFileIsThere, Heard::FromAScan),
            ] {
                // The others are here for comparison.
                let is_a_side_case =
                    why != Why::TakenInOtherCapitals && second != Heard::FromTheFeed;
                let is_luck = is_told_file_by_file(ids, first) && next == Next::AtOnce;
                if is_a_side_case || is_luck {
                    continue;
                }
                if let Err(found) = the_user_works_on(ids, why, first, next, second) {
                    wrong += &format!("{why:?}, first {first:?}, {next:?} {second:?}:{found}\n");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{wrong}");
}

/// The feed of a cloud that gives its files no id tells of each file, and of the folder
/// last.
fn is_told_file_by_file(ids: Ids, heard: Heard) -> bool {
    ids == Ids::ForFolders && heard == Heard::FromTheFeed
}

#[test]
fn a_folder_of_the_user_stays_when_its_old_cloud_folder_moves_on() {
    works_on(Ids::ForEachObject);
}

#[test]
fn a_folder_of_the_user_stays_on_a_cloud_with_ids_for_folders_only() {
    works_on(Ids::ForFolders);
}

/// Another device gives the folder other capitals while work under it waits here, and a
/// new name after that. It is the same folder all the time, and it follows as one.
#[test]
fn a_folder_whose_capitals_changed_keeps_its_id() {
    for ids in [Ids::ForEachObject, Ids::ForFolders] {
        let mut device = Device::synced_on(SyncMode::TwoWay, FILES, ids != Ids::ForEachObject);
        device.cloud.book().folders_have_ids = ids == Ids::ForFolders;
        if !device.local("a/DETAILS").exists() {
            // Two spellings are two folders on this volume.
            return;
        }
        let waker = start_with_workers(&mut device);
        ask_for_a_scan(&mut device);
        rest_with_workers(&mut device, &waker, "both sides know the folders");
        // It is due long after the scan: work that runs would write the id again.
        let later = timestamp_ms(device.now_ms + 60_000);
        let waits = device.local("a/details/two.txt");
        (device.running().runtime.state_db_mut())
            .enqueue_intents_coalesced(
                &[(waits, PendingIntentKind::Upload, later)],
                crate::safeguards::IntentSource::Fresh,
            )
            .expect("work that waits");
        renamed_there(&mut device, ids, Heard::FromAScan, "a/details", "a/Details");
        // At once: one more scan would write the id again.
        tick_with_workers_until(&mut device, &waker, |device| {
            stored_as_named(&device.watch_root, "a/Details")
        });
        let known = device
            .runtime()
            .state_db()
            .synced_folder_id(&device.local("a/Details"));
        assert!(
            known.expect("the row").is_some(),
            "{ids:?}: the folder kept its id"
        );
        rest_with_workers(&mut device, &waker, "the work that waited is over");
        let before = device.cloud.traffic();
        renamed_there(&mut device, ids, Heard::AsOneMove, "a/Details", "b/other");
        rest_with_workers(&mut device, &waker, "the new name is here");
        let traffic = traffic_since(&device, &before);
        assert_eq!(traffic, (0, 0, 0, Vec::new()), "{ids:?}");
        let names: Vec<String> = (names_and_bodies(&device.watch_root).into_iter())
            .map(|(name, _)| name)
            .collect();
        let expected = ["a/x.txt", "b/other/one.txt", "b/other/two.txt", "b/y.txt"];
        assert_eq!(names, expected, "{ids:?}");
    }
}
