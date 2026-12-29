//! The watcher can report a file that is exactly as it synced: one more time after
//! its upload, or with each file of a folder that changed. Such a report says
//! nothing new, and it asks the cloud nothing. Everything else that is known about
//! the file still counts.

use super::*;
use crate::state_db::{DecisionScope, HiddenBy, HiddenRows, SyncIndexEntry};

const FILES: [(&str, &[u8]); 3] = [
    ("docs/plan.txt", b"the plan"),
    ("docs/list.txt", b"the list"),
    ("top.txt", b"another file"),
];

/// A device at rest with [`FILES`] on both sides. `None` on a volume that keeps no
/// time of the last change of a file: each report counts there.
fn at_rest() -> Option<Device> {
    let mut device = Device::synced(SyncMode::TwoWay, &FILES);
    device.start();
    device.converge();
    row(&device).local_changed_at.map(|_| device)
}

fn row(device: &Device) -> SyncIndexEntry {
    let state_db = device.runtime().state_db();
    let row = state_db.synced_row(&device.local("docs/plan.txt"));
    row.expect("the index").expect("the row of the file")
}

fn is_as_it_synced(device: &Device, file: &Path) -> bool {
    let runtime = device.runtime();
    runtime.is_as_it_synced(file, runtime.paths_asked_about().as_ref())
}

/// How many questions about an object the cloud had: a look, or a read of its content.
fn asked(device: &Device) -> usize {
    let book = device.cloud.book();
    book.stats.values().sum::<usize>() + book.hashes
}

#[test]
fn a_report_about_a_file_that_is_as_it_synced_asks_the_cloud_nothing() {
    let Some(mut device) = at_rest() else { return };
    let (folder, file) = (device.local("docs"), device.local("docs/plan.txt"));
    let before = row(&device);
    let asked_before = asked(&device);
    let is_quiet = |device: &mut Device, path: &Path, kind| {
        device.report_local_event(path, kind);
        // The report of a folder is one of its own.
        let mut came_in = 0;
        for _ in 0..12 {
            came_in += device.tick(1_000).stabilized_events;
            assert!(came_in <= usize::from(path.is_dir()), "{kind:?}: {came_in}");
            let queued = device.runtime().state_db().queue_depth();
            assert_eq!(queued.expect("the queue"), 0, "{kind:?}");
            assert_eq!(
                asked(device),
                asked_before,
                "{kind:?} of {}",
                path.display()
            );
        }
    };
    use FsEventKind::{Attributes, Created, Modified, Other, Renamed};
    for kind in [Created, Modified, Attributes, Other, Renamed] {
        is_quiet(&mut device, &file, kind);
    }
    // Each file of a folder that changed is reported.
    is_quiet(&mut device, &folder, Attributes);
    assert_eq!(row(&device), before);

    // `rsync --inplace --times`: another text with the old size and the old date.
    std::fs::write(&file, b"The Plan").expect("a save");
    std::fs::File::options()
        .write(true)
        .open(&file)
        .and_then(|open| open.set_modified(before.local_modified_at.expect("its date")))
        .expect("the old date");
    device.report_local_event(&file, Modified);
    device.converge();
    let there = std::fs::read(device.cloud.root.join("docs/plan.txt"));
    assert_eq!(there.expect("the cloud file"), b"The Plan");
}

/// What makes a report count although the file has the size and the time of its row.
type Known = fn(&mut Device, &Path, SystemTime);

fn queue(device: &mut Device, path: &Path, kind: PendingIntentKind, now: SystemTime) {
    let queued = (device.running().runtime.state_db_mut()).enqueue_intent(path, kind, now);
    queued.expect("the queue");
}

fn ask(device: &mut Device, scope: DecisionScope, path: Option<&Path>, now: SystemTime) {
    let (state_db, no_evidence) = (
        device.running().runtime.state_db_mut(),
        serde_json::json!({}),
    );
    let asked =
        state_db.create_decision("a-kind", scope, path, "What now?", &[], &no_evidence, now);
    asked.expect("the question");
}

fn folder_of(file: &Path) -> &Path {
    file.parent().expect("its folder")
}

fn hide(device: &mut Device, file: &Path, by: HiddenBy, now: SystemTime) {
    let state_db = device.running().runtime.state_db_mut();
    let hidden = state_db.mark_hidden_rows(file, HiddenRows::At, by, now);
    assert_eq!(hidden.expect("the row"), 1);
}

const EACH_THING_THAT_IS_KNOWN: [(&str, Known); 25] = [
    ("its upload waits", |device, file, now| {
        queue(device, file, PendingIntentKind::Upload, now);
    }),
    ("its rename waits", |device, file, now| {
        queue(device, file, PendingIntentKind::Rename, now);
    }),
    ("its deletion waits", |device, file, now| {
        queue(device, file, PendingIntentKind::Delete, now);
    }),
    ("its removal by the cloud waits", |device, file, now| {
        queue(device, file, PendingIntentKind::ApplyRemoteDelete, now);
    }),
    ("its download runs", |device, file, now| {
        queue(device, file, PendingIntentKind::Download, now);
        let leased = device
            .running()
            .runtime
            .state_db_mut()
            .lease_next_ready(now);
        assert_eq!(leased.expect("the queue").expect("due").path, file);
    }),
    ("the deletion of its folder waits", |device, file, now| {
        queue(device, folder_of(file), PendingIntentKind::Delete, now);
    }),
    ("the removal of its folder waits", |device, file, now| {
        queue(
            device,
            folder_of(file),
            PendingIntentKind::ApplyRemoteDelete,
            now,
        );
    }),
    ("the move of its folder waits", |device, file, now| {
        queue(device, folder_of(file), PendingIntentKind::Rename, now);
    }),
    (
        "a report of its folder is not in the queue yet",
        |device, file, now| {
            let scheduler = &mut device.running().runtime.scheduler;
            scheduler.upsert_intent(
                folder_of(file).to_path_buf(),
                PendingIntentKind::Delete,
                now,
            );
        },
    ),
    ("its work failed for good", |device, file, now| {
        queue(device, file, PendingIntentKind::Upload, now);
        let state_db = device.running().runtime.state_db_mut();
        let id = state_db
            .lease_next_ready(now)
            .expect("the queue")
            .expect("due")
            .id;
        let for_good = crate::retry::RetryFailureKind::Permanent;
        let failed = state_db.finalize_leased_failure(id, for_good, "refused", now);
        failed.expect("the failure");
    }),
    (
        "an old version of it waits next to it",
        |device, file, _| {
            let aside = crate::conflict::aside_path(file, "an-old-version-1");
            std::fs::write(&aside, b"old").expect("the old version");
            let old = crate::files_aside::FileAside::at(&aside, file, "replaced");
            let waiting = device.running().runtime.files_aside.files().clone();
            waiting.add(old.expect("a look").expect("a file"));
        },
    ),
    ("the user is asked about it", |device, file, now| {
        ask(device, DecisionScope::Path, Some(file), now);
    }),
    ("the user is asked about its folder", |device, file, now| {
        ask(device, DecisionScope::Path, Some(folder_of(file)), now);
    }),
    ("the user is asked about the profile", |device, _, now| {
        ask(device, DecisionScope::Profile, None, now);
    }),
    (
        "a rule hid it, and freed it a moment ago",
        |device, file, now| {
            hide(device, file, HiddenBy::IgnoreRule, now);
        },
    ),
    ("a disk hid it", |device, file, now| {
        hide(device, file, HiddenBy::MountedDisk, now);
    }),
    (
        "nobody knows how its last upload ended",
        |device, file, now| {
            let sent = [("op-1".to_string(), "a-hash".to_string())];
            let state_db = device.running().runtime.state_db_mut();
            assert!(
                state_db
                    .set_upload_record(file, &sent, now)
                    .expect("the record")
            );
        },
    ),
    ("its object has another path", |device, file, _| {
        let state_db = device.running().runtime.state_db_mut();
        assert!(state_db.note_displaced(file).expect("the row"));
    }),
    ("its object is the one of another file", |device, _, _| {
        let object = (row(device).remote_id).expect("the id of its object");
        let other = device.local("docs/list.txt");
        let state_db = device.running().runtime.state_db_mut();
        let moved = state_db.set_sync_index_remote_id(&other, &object);
        moved.expect("the rows");
        let row = row(device);
        assert_eq!((row.remote_id, row.remote_modified_at), (None, None));
    }),
    (
        "its folder is another one than before",
        |device, file, now| {
            let folder = folder_of(file);
            let state_db = device.running().runtime.state_db_mut();
            let id = state_db.synced_folder_id(folder).expect("the index");
            let id = id.expect("the id of its folder");
            let here = crate::root_identity::what_tells_a_folder_inside(folder);
            // The folder that was there before, and then the one that is there.
            for mark in [Some("a folder that left".to_string()), here] {
                let another = state_db.record_synced_folder_as(folder, &id, mark, now);
                assert!(another.expect("the folder"));
            }
        },
    ),
    (
        "its volume keeps no time of the last change",
        |device, _, _| {
            let state_db = device.running().runtime.state_db_mut();
            assert!(state_db.forget_the_numbers_of_files().expect("the rows") > 0);
        },
    ),
    (
        "the cloud is owed the move of its folder",
        |device, file, now| {
            let at = folder_of(file).to_path_buf();
            let carry = crate::state_db::NameCarry {
                new: device.local("papers"),
                rows_at: at.clone(),
                cloud_at: at,
            };
            let state_db = device.running().runtime.state_db_mut();
            state_db.record_name_carry(&carry, now).expect("the move");
        },
    ),
    (
        "the cloud is owed a move next to it",
        |device, file, now| {
            let carry = crate::state_db::NameCarry {
                new: file.with_file_name("new"),
                rows_at: file.with_file_name("old"),
                cloud_at: file.with_file_name("old"),
            };
            let state_db = device.running().runtime.state_db_mut();
            state_db.record_name_carry(&carry, now).expect("the move");
        },
    ),
    (
        "an answer about the folders emptied the index",
        |device, file, _| {
            let state_db = device.running().runtime.state_db_mut();
            state_db.remove_sync_index(file).expect("the row");
        },
    ),
    ("another program changed its mode", |_, file, _| {
        let mut mode = std::fs::metadata(file).expect("the file").permissions();
        mode.set_readonly(true);
        std::fs::set_permissions(file, mode).expect("the mode");
    }),
];

#[test]
fn a_report_counts_when_anything_else_is_known_about_the_file() {
    for (what, make_known) in EACH_THING_THAT_IS_KNOWN {
        let Some(mut device) = at_rest() else { return };
        let file = device.local("docs/plan.txt");
        assert!(is_as_it_synced(&device, &file), "at rest");
        let now = timestamp_ms(device.now_ms);
        make_known(&mut device, &file, now);
        assert!(!is_as_it_synced(&device, &file), "{what}");
    }
}

#[test]
fn a_report_counts_in_a_mirror() {
    for mode in [SyncMode::PushOnly, SyncMode::PullOnly] {
        let mut device = Device::synced(mode, &FILES);
        device.start();
        device.converge();
        let file = device.local("docs/plan.txt");
        assert!(!is_as_it_synced(&device, &file), "{mode:?}");
    }
}

/// The folder of the user leaves the sync folder and comes back some seconds later.
/// Its files are exactly as before, the time of their last change too: no rename of
/// a folder touches it. The removal waits, runs, or is over by then.
#[test]
fn a_folder_that_comes_back_as_it_was_stays_in_the_cloud() {
    let mut came_back_in_time = 0;
    for seconds in 0..10 {
        let Some(mut device) = at_rest() else { return };
        let (docs, away) = (device.local("docs"), device.temp.path().join("away"));
        let changed_at = |device: &Device| {
            let file = std::fs::metadata(device.local("docs/plan.txt")).expect("the file");
            vapor_platform::fs_ops::change_time(&file)
        };
        let before = changed_at(&device);
        std::fs::rename(&docs, &away).expect("it leaves");
        for _ in 0..seconds {
            device.tick(1_000);
        }
        let queued = device.runtime().state_db().queue_depth().expect("depth");
        came_back_in_time += usize::from(queued > 0);
        std::fs::rename(&away, &docs).expect("it comes back");
        assert_eq!(
            changed_at(&device),
            before,
            "nothing tells that it was away"
        );
        device.converge();
        let sides = [&device.watch_root, &device.cloud.root].map(|root| names_and_bodies(root));
        let mut expected = FILES.map(|(name, body)| (name.to_string(), body.to_vec()));
        expected.sort();
        assert_eq!(
            sides,
            [expected.to_vec(), expected.to_vec()],
            "after {seconds} s"
        );
        assert!(device.trash_is_empty(), "after {seconds} s");
    }
    assert!(came_back_in_time > 0, "no removal waited when it came back");
}
