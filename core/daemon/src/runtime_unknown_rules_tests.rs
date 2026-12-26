//! A folder that holds an ignore file that the daemon cannot read, or
//! that the daemon cannot list. Nothing in it syncs in any direction
//! until its rules are known, the rest of the profile goes on, and the
//! status names the file.

use super::*;
use crate::path_filter::UnknownRules;
use std::os::unix::fs::PermissionsExt;

const PROJECT: &[(&str, &[u8])] = &[
    ("work/project/notes.txt", b"the notes"),
    ("work/project/README.md", b"read me"),
    ("work/project/src/main.rs", b"fn main() {}"),
    ("work/project/config.env", b"synced before the rule"),
    ("work/plan.txt", b"the plan"),
    ("other/todo.txt", b"the list"),
];

/// What the user keeps on this device alone.
const SECRET: &[u8] = b"TOKEN=not-for-the-cloud";

/// A file or a folder with no permission, until the guard goes.
struct NoPermission {
    path: PathBuf,
    mode: u32,
}

impl NoPermission {
    /// `None` when the tests run as a user that permissions do not stop.
    fn on(path: PathBuf) -> Option<Self> {
        let metadata = std::fs::metadata(&path).expect("there");
        let mode = metadata.permissions().mode();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("lock");
        let guard = Self { path, mode };
        let refused = if metadata.is_dir() {
            std::fs::read_dir(&guard.path).is_err()
        } else {
            std::fs::read(&guard.path).is_err()
        };
        refused.then_some(guard)
    }
}

impl Drop for NoPermission {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode));
    }
}

impl Device {
    /// What the watcher bridge does with a report of an ignore file.
    fn an_ignore_file_is_reported(&self) {
        self.runtime()
            .path_filter
            .as_ref()
            .expect("filter")
            .request_reload();
    }

    /// Four minutes of ticks: longer than each wait that ends by itself.
    fn some_minutes_pass(&mut self) {
        for _ in 0..40 {
            self.tick(6_000);
        }
    }

    /// Each row that `vapor blocked` shows: the path below the local
    /// root, the action, the tries, and the reason.
    fn cannot_sync(&self) -> Vec<(String, &'static str, u32, String)> {
        self.runtime()
            .state_db()
            .files_that_cannot_sync(64)
            .expect("list")
            .files
            .into_iter()
            .map(|file| {
                let below = file.path.strip_prefix(&self.watch_root).expect("below");
                (
                    below.to_string_lossy().into_owned(),
                    file.kind.wire_action(),
                    file.tries,
                    file.reason,
                )
            })
            .collect()
    }

    /// What the status says of the folders that wait for their rules.
    fn folders_with_unread_rules(&self) -> Option<u64> {
        let blocked = self
            .runtime()
            .state_db()
            .blocked_depth()
            .expect("blocked rows");
        self.runtime().folders_with_unread_rules(blocked as u64)
    }

    /// The one row that a folder with an unread `.gitignore` gives.
    fn waits_for_the_rules_of(&self, folder: &str) -> Vec<(String, &'static str, u32, String)> {
        let folder_here = self.local(folder);
        let unknown = UnknownRules {
            ignore_file: Some(folder_here.join(".gitignore")),
            folder: folder_here,
            cause: "permission denied".to_string(),
        };
        vec![(folder.to_string(), "reconcile", 0, unknown.reason())]
    }

    fn cloud_file(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.cloud.root.join(name)).ok()
    }

    fn write(&self, name: &str, body: &[u8]) {
        let path = self.local(name);
        std::fs::create_dir_all(path.parent().expect("folder")).expect("folders");
        std::fs::write(path, body).expect("write");
    }
}

/// A device with [`PROJECT`] synced. Then the user hid `config.env` and
/// `secret.env` of the project, wrote [`SECRET`] into both, and the
/// rules of the project lost their permissions. `None` as root.
fn device_with_unread_rules(sync_mode: SyncMode) -> Option<(Device, NoPermission)> {
    device_with_unread_rules_on(sync_mode, false)
}

/// [`device_with_unread_rules`], on a cloud that has no id for its
/// objects when `without_ids` says so.
fn device_with_unread_rules_on(
    sync_mode: SyncMode,
    without_ids: bool,
) -> Option<(Device, NoPermission)> {
    let mut device = Device::synced_on(sync_mode, PROJECT, without_ids);
    device.write("work/project/.gitignore", b"*.env\n.gitignore\n");
    device.start();
    device.converge();
    device.write("work/project/config.env", SECRET);
    device.write("work/project/secret.env", SECRET);
    device.converge();
    assert!(
        device.cloud_file("work/project/secret.env").is_none(),
        "the rules work"
    );
    let lock = NoPermission::on(device.local("work/project/.gitignore"))?;
    device.an_ignore_file_is_reported();
    device.some_minutes_pass();
    Some((device, lock))
}

/// The hidden files are as the user left them, and [`SECRET`] is in no
/// file of the cloud.
fn nothing_hidden_left_the_device(device: &Device) {
    for name in ["work/project/config.env", "work/project/secret.env"] {
        assert_eq!(
            std::fs::read(device.local(name)).expect(name),
            SECRET,
            "{name} stays as the user left it"
        );
    }
    let leaked: Vec<_> = files_under(&device.cloud.root)
        .into_iter()
        .filter(|name| device.cloud_file(name).as_deref() == Some(SECRET))
        .collect();
    assert_eq!(leaked, Vec::<String>::new());
}

#[test]
fn a_folder_whose_rules_can_no_longer_be_read_waits_and_the_rest_syncs() {
    let Some((mut device, lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    nothing_hidden_left_the_device(&device);
    assert_eq!(
        device.cannot_sync(),
        device.waits_for_the_rules_of("work/project")
    );

    device.write("work/project/notes.txt", b"the notes, edited");
    device.write("work/project/new/page.txt", b"a page");
    device.write("work/plan.txt", b"the plan, edited");
    device
        .cloud
        .create("work/project/from-the-cloud.txt", b"new there");
    device
        .cloud
        .create("other/from-the-cloud.txt", b"new there");
    device.some_minutes_pass();
    device.scan_that_does_not_end();

    nothing_hidden_left_the_device(&device);
    assert_eq!(
        device.cloud_file("work/project/notes.txt").as_deref(),
        Some(&b"the notes"[..])
    );
    assert!(device.cloud_file("work/project/new/page.txt").is_none());
    assert!(!device.local("work/project/from-the-cloud.txt").exists());
    assert_eq!(
        device.cloud_file("work/plan.txt").as_deref(),
        Some(&b"the plan, edited"[..])
    );
    assert!(device.local("other/from-the-cloud.txt").is_file());
    assert_eq!(
        device.cannot_sync(),
        device.waits_for_the_rules_of("work/project"),
        "one item, whatever changed in the folder"
    );
    assert!(device.trash_is_empty());

    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    nothing_hidden_left_the_device(&device);
    assert_eq!(
        device.cloud_file("work/project/notes.txt").as_deref(),
        Some(&b"the notes, edited"[..])
    );
    assert!(device.cloud_file("work/project/new/page.txt").is_some());
    assert!(device.local("work/project/from-the-cloud.txt").is_file());
    assert_eq!(device.cannot_sync(), vec![]);
}

impl Device {
    /// A scan of everything, while a folder of it waits.
    fn scan_that_does_not_end(&mut self) {
        let now = timestamp_ms(self.now_ms);
        self.running()
            .runtime
            .enqueue_whole_scope_reconcile(now)
            .expect("queue a scan");
        self.some_minutes_pass();
    }
}

/// A repair can come with no report: permissions of a folder above, a
/// disk that answers again. A look on a worker finds it within a minute.
#[test]
fn a_repair_that_nothing_reports_ends_the_wait() {
    let Some((mut device, lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    let filter = device.runtime().path_filter.clone().expect("filter");
    let reads = filter.rebuilds_landed();
    device.some_minutes_pass();
    assert_eq!(
        filter.rebuilds_landed(),
        reads,
        "a look that finds nothing new reads no tree"
    );

    drop(lock);
    device.write("work/project/notes.txt", b"the notes, edited");
    device.converge();
    assert_eq!(
        device.cloud_file("work/project/notes.txt").as_deref(),
        Some(&b"the notes, edited"[..])
    );
    nothing_hidden_left_the_device(&device);
}

/// The hold outlives the daemon: its row is durable, and the first read
/// of the rules runs before any other work.
#[test]
fn a_restart_keeps_the_wait_and_a_repair_while_stopped_ends_it() {
    let Some((mut device, lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    device.write("work/project/new.txt", b"new");
    assert_eq!(device.folders_with_unread_rules(), Some(1));
    device.stop();
    device.start();
    assert_eq!(
        device.folders_with_unread_rules(),
        None,
        "nobody knows it before the first read of the ignore files"
    );
    device.some_minutes_pass();
    assert_eq!(device.folders_with_unread_rules(), Some(1));
    nothing_hidden_left_the_device(&device);
    assert!(device.cloud_file("work/project/new.txt").is_none());
    assert_eq!(
        device.cannot_sync(),
        device.waits_for_the_rules_of("work/project")
    );

    device.stop();
    drop(lock);
    device.start();
    device.converge();
    nothing_hidden_left_the_device(&device);
    assert!(device.cloud_file("work/project/new.txt").is_some());
    assert_eq!(device.cannot_sync(), vec![]);
}

/// The work that was in the queue when the rules became unknown stays
/// there, spends no try, and says why it waits.
#[test]
fn queued_work_of_the_folder_waits_with_no_try_spent() {
    let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
    device.write("work/project/.gitignore", b"*.env\n");
    let Some(lock) = NoPermission::on(device.local("work/project/.gitignore")) else {
        return;
    };
    device.cloud.create("work/project/down.txt", b"new there");
    device.write("work/project/up.txt", b"new here");
    std::fs::remove_file(device.local("work/project/src/main.rs")).expect("removed");
    device.start();
    let queued = [
        ("work/project/up.txt", PendingIntentKind::Upload),
        ("work/project/down.txt", PendingIntentKind::Download),
        ("work/project/src/main.rs", PendingIntentKind::Delete),
        (
            "work/project/notes.txt",
            PendingIntentKind::ApplyRemoteDelete,
        ),
    ];
    let now = timestamp_ms(device.now_ms);
    let rows: Vec<_> = queued
        .iter()
        .map(|(name, kind)| (device.local(name), *kind, now))
        .collect();
    device
        .running()
        .runtime
        .state_db_mut()
        .enqueue_intents_coalesced(&rows, crate::safeguards::IntentSource::Fresh)
        .expect("queue");
    device.some_minutes_pass();

    let reason = device.waits_for_the_rules_of("work/project")[0].3.clone();
    let mut waiting = device.cannot_sync();
    waiting.sort();
    let row = |name: &str, action| (name.to_string(), action, 0, reason.clone());
    assert_eq!(
        waiting,
        vec![
            row("work/project", "reconcile"),
            row("work/project/down.txt", "download"),
            row(
                "work/project/notes.txt",
                PendingIntentKind::ApplyRemoteDelete.wire_action()
            ),
            row(
                "work/project/src/main.rs",
                PendingIntentKind::Delete.wire_action()
            ),
            row("work/project/up.txt", "upload"),
        ]
    );
    assert!(device.cloud_file("work/project/src/main.rs").is_some());
    assert!(device.local("work/project/notes.txt").is_file());
    let work = device
        .runtime()
        .work_items("default", 8, timestamp_ms(device.now_ms));
    assert_eq!(work.len(), 5);
    assert!(work.iter().all(|item| item.reason == reason), "{work:?}");

    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    assert!(device.cloud_file("work/project/up.txt").is_some());
    assert!(device.local("work/project/down.txt").is_file());
    assert!(device.cloud_file("work/project/src/main.rs").is_none());
}

/// Another device removes the folder above the project. On this device
/// the removal would take the files that the rules may hide along.
#[test]
fn a_removal_in_the_cloud_of_a_folder_above_waits() {
    for mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
        let Some((mut device, lock)) = device_with_unread_rules(mode) else {
            return;
        };
        device.cloud.remove_folder("work");
        device.some_minutes_pass();
        device.scan_that_does_not_end();
        nothing_hidden_left_the_device(&device);
        for name in ["work/project/notes.txt", "work/project/src/main.rs"] {
            assert!(device.local(name).is_file(), "{mode:?}: {name}");
        }

        drop(lock);
        device.an_ignore_file_is_reported();
        device.converge();
        assert!(!device.local("work/project/notes.txt").exists(), "{mode:?}");
        if mode == SyncMode::TwoWay {
            nothing_hidden_left_the_device(&device);
        }
    }
}

/// A mirror changes nothing in the folder, on either side, and counts
/// nothing.
#[test]
fn a_mirror_reverts_nothing_in_the_folder() {
    for mode in [SyncMode::PullOnly, SyncMode::PushOnly] {
        let Some((mut device, lock)) = device_with_unread_rules(mode) else {
            return;
        };
        let counted = device.runtime().mirror_counters();
        device.write("work/project/only-here.txt", b"here");
        device.cloud.create("work/project/only-there.txt", b"there");
        device.some_minutes_pass();
        device.scan_that_does_not_end();
        nothing_hidden_left_the_device(&device);
        assert!(device.local("work/project/only-here.txt").is_file());
        assert!(device.cloud_file("work/project/only-there.txt").is_some());
        assert_eq!(device.runtime().mirror_counters(), counted, "{mode:?}");
        assert!(device.trash_is_empty());

        drop(lock);
        device.an_ignore_file_is_reported();
        device.converge();
        nothing_hidden_left_the_device(&device);
        let (here, there) = (
            device.local("work/project/only-there.txt").exists(),
            device.cloud_file("work/project/only-here.txt").is_some(),
        );
        assert_eq!(
            (here, there),
            (mode == SyncMode::PullOnly, mode == SyncMode::PushOnly),
            "{mode:?}: the mirror goes on when the rules are known"
        );
    }
}

/// The user removes a file during the wait that the rules hide. It was
/// not removed from sync, so the cloud copy stays.
#[test]
fn a_hidden_file_removed_during_the_wait_stays_in_the_cloud() {
    let Some((mut device, lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    std::fs::remove_file(device.local("work/project/config.env")).expect("removed");
    std::fs::remove_file(device.local("work/project/notes.txt")).expect("removed");
    device.some_minutes_pass();
    assert!(device.cloud_file("work/project/notes.txt").is_some());

    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    assert_eq!(
        device.cloud_file("work/project/config.env").as_deref(),
        Some(&b"synced before the rule"[..])
    );
    assert!(
        device.cloud_file("work/project/notes.txt").is_none(),
        "a removal of a file that syncs is carried out"
    );
}

/// The cloud moves a file out of the folder. The file here holds what
/// the user hid: a rename would take it to a folder where it uploads.
#[test]
fn a_cloud_move_out_of_the_folder_takes_no_local_file_along() {
    let Some((mut device, lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    device
        .cloud
        .rename("work/project/config.env", "other/config.env");
    device.cloud.rename("work/project/src", "other/src");
    device.some_minutes_pass();
    device.scan_that_does_not_end();
    nothing_hidden_left_the_device(&device);
    assert_eq!(
        std::fs::read(device.local("other/config.env")).expect("comes down"),
        b"synced before the rule"
    );
    assert!(device.local("other/src/main.rs").is_file());
    assert!(
        device.local("work/project/src/main.rs").is_file(),
        "the removal of the old place waits"
    );

    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    nothing_hidden_left_the_device(&device);
    assert!(!device.local("work/project/src").exists());
}

/// The folder itself, and one above it, keep their renames: a name
/// belongs to the folder above, and no content moves. A rename that the
/// index cannot prove, because too many files changed since they synced,
/// waits: the removal of the old name would leave the cloud with no copy.
#[test]
fn a_rename_of_the_folder_takes_the_wait_along_and_removes_no_cloud_copy() {
    for proved in [true, false] {
        let Some((mut device, lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
            return;
        };
        let uploads = device.cloud.book().uploads;
        device.cloud.rename("work", "office");
        device.some_minutes_pass();
        assert_eq!(
            std::fs::read(device.local("office/project/secret.env")).expect("renamed here"),
            SECRET
        );
        assert_eq!(
            device.cannot_sync(),
            device.waits_for_the_rules_of("office/project")
        );

        if !proved {
            device.write("office/project/notes.txt", b"the notes, edited");
            device.write("office/project/README.md", b"read me, edited");
        }
        std::fs::rename(device.local("office/project"), device.local("office/app"))
            .expect("rename");
        device.some_minutes_pass();
        let kept = if proved {
            "office/app"
        } else {
            "office/project"
        };
        for name in ["notes.txt", "README.md", "src/main.rs"] {
            assert!(
                device.cloud_file(&format!("{kept}/{name}")).is_some(),
                "proved: {proved}: {name}: {:?}",
                files_under(&device.cloud.root)
            );
        }
        assert_eq!(device.cloud.root.join("office/project").exists(), !proved);
        let waiting = device.cannot_sync();
        assert!(
            waiting.contains(&device.waits_for_the_rules_of("office/app")[0]),
            "{waiting:?}"
        );
        assert_eq!(device.cloud.book().uploads, uploads);

        // The guard knows the old path of the file.
        std::mem::forget(lock);
        std::fs::set_permissions(
            device.local("office/app/.gitignore"),
            std::fs::Permissions::from_mode(0o644),
        )
        .expect("repair");
        device.an_ignore_file_is_reported();
        device.converge();
        assert_eq!(device.cannot_sync(), vec![]);
        assert!(device.cloud_file("office/app/secret.env").is_none());
        assert_eq!(
            device.cloud_file("office/app/notes.txt"),
            std::fs::read(device.local("office/app/notes.txt")).ok(),
            "proved: {proved}"
        );
        assert!(device.cloud_file("office/project/notes.txt").is_none());
    }
}

/// The user moves files on this device. One that leaves the folder syncs
/// at its new place. One that goes in leaves its old place, as the user
/// asked, and goes up when the rules are known.
#[test]
fn a_local_move_out_syncs_and_a_local_move_in_waits() {
    let Some((mut device, lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    std::fs::rename(
        device.local("work/project/notes.txt"),
        device.local("other/notes.txt"),
    )
    .expect("out");
    std::fs::rename(
        device.local("other/todo.txt"),
        device.local("work/project/todo.txt"),
    )
    .expect("in");
    device.some_minutes_pass();
    assert_eq!(
        device.cloud_file("other/notes.txt").as_deref(),
        Some(&b"the notes"[..])
    );
    assert!(
        device.cloud_file("work/project/notes.txt").is_some(),
        "the cloud copy in the folder is not touched"
    );
    assert!(device.cloud_file("other/todo.txt").is_none());
    assert!(device.cloud_file("work/project/todo.txt").is_none());

    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    assert!(device.cloud_file("work/project/notes.txt").is_none());
    assert_eq!(
        device.cloud_file("work/project/todo.txt").as_deref(),
        Some(&b"the list"[..])
    );
    nothing_hidden_left_the_device(&device);
}

/// The user removes the folder with its ignore file: nothing is left to
/// wait for, and the removal goes to the cloud.
#[test]
fn a_removal_of_the_folder_by_the_user_ends_the_wait() {
    let Some((mut device, lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    std::fs::remove_dir_all(device.local("work/project")).expect("removed");
    drop(lock);
    device.converge();
    assert!(device.cloud_file("work/project/notes.txt").is_none());
    assert_eq!(device.cannot_sync(), vec![]);
}

/// The ignore file at the top of the local folder holds the whole
/// profile, and the state of the profile says so.
#[test]
fn unread_rules_at_the_top_stop_the_profile_and_give_the_reason() {
    let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
    device.write(".vaporignore", b"*.env\n");
    device.start();
    device.converge();
    let Some(lock) = NoPermission::on(device.local(".vaporignore")) else {
        return;
    };
    // A scan walks when the wait starts, and the user asks for one more.
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .enqueue_whole_scope_reconcile(now)
        .expect("queue a scan");
    device.tick(100);
    device.an_ignore_file_is_reported();
    device.write("secret.env", SECRET);
    device.write("other/new.txt", b"new");
    let now = timestamp_ms(device.now_ms);
    device.cloud.remove_seen_at("work/plan.txt", now);
    device.scan_that_does_not_end();
    let state = device.runtime().app().snapshot().clone();
    assert_eq!(state.run_state, RunState::Error);
    assert!(
        state.reason.starts_with("cannot read the ignore file ")
            && state.reason.contains(".vaporignore: permission denied"),
        "{}",
        state.reason
    );
    assert!(device.cloud_file("other/new.txt").is_none());
    assert!(device.cloud_file("secret.env").is_none());
    assert_eq!(
        device.cannot_sync(),
        vec![],
        "nothing else syncs, so no one file is the one that cannot"
    );
    assert_eq!(
        device.folders_with_unread_rules(),
        Some(1),
        "the local root counts, although no item stands for it"
    );
    assert!(device.local("work/plan.txt").is_file());
    assert!(
        !device.runtime().nothing_is_in_memory_only(),
        "the scan that finds the dropped changes is owed"
    );
    // Work of before the wait stays in the queue, and says why.
    let (queued, now) = (device.local("other/new.txt"), timestamp_ms(device.now_ms));
    device
        .running()
        .runtime
        .state_db_mut()
        .enqueue_intents_coalesced(
            &[(queued, PendingIntentKind::Upload, now)],
            crate::safeguards::IntentSource::Fresh,
        )
        .expect("queue");
    device.some_minutes_pass();
    let work = device
        .runtime()
        .work_items("default", 8, timestamp_ms(device.now_ms));
    // The scan that ran when the wait began waits too.
    assert_eq!(work.len(), 2, "{work:?}");
    assert!(
        work.iter()
            .all(|item| item.reason == state.reason && item.attempts == 0),
        "{work:?}"
    );
    assert!(device.cloud_file("other/new.txt").is_none());

    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    assert_eq!(
        device.runtime().app().snapshot().run_state,
        RunState::Running
    );
    assert!(device.cloud_file("other/new.txt").is_some());
    assert!(device.cloud_file("secret.env").is_none());
    assert!(!device.local("work/plan.txt").exists());
}

/// A folder that cannot be listed can hold an ignore file that nobody
/// sees. It waits the same way and says why, also where the daemon looks
/// for no ignore file (`.git`).
#[test]
fn a_folder_that_cannot_be_listed_waits_and_says_why() {
    for folder in ["work/project", "work/.git"] {
        let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
        device.write("work/.git/config", b"[core]");
        device.start();
        device.converge();
        let Some(lock) = NoPermission::on(device.local(folder)) else {
            return;
        };
        device.cloud.create(&format!("{folder}/new.txt"), b"new");
        device.an_ignore_file_is_reported();
        device.scan_that_does_not_end();
        let reason =
            UnknownRules::unlisted_folder(&device.local(folder), "permission denied".to_string())
                .reason();
        assert!(
            device
                .cannot_sync()
                .contains(&(folder.to_string(), "reconcile", 0, reason)),
            "{folder}: {:?}",
            device.cannot_sync()
        );
        assert_eq!(
            device.folders_with_unread_rules(),
            Some(1),
            "{folder}: only a walk finds what the read of the ignore files skips"
        );
        let known = if folder == "work/.git" {
            "config"
        } else {
            "notes.txt"
        };
        assert!(
            device.cloud_file(&format!("{folder}/{known}")).is_some(),
            "a folder that nobody could list is not empty"
        );

        drop(lock);
        device.an_ignore_file_is_reported();
        device.scan();
        assert!(device.local(&format!("{folder}/new.txt")).is_file());
        assert_eq!(device.cannot_sync(), vec![], "{folder}");
        assert_eq!(device.folders_with_unread_rules(), Some(0), "{folder}");
    }
}

/// A storm in the folder leaves its one row, and nothing in memory.
#[test]
fn a_storm_in_the_folder_leaves_one_row() {
    let Some((mut device, _lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    for number in 0..300 {
        device.write(&format!("work/project/out/{number}.txt"), b"x");
    }
    device.some_minutes_pass();
    assert_eq!(
        device.cannot_sync(),
        device.waits_for_the_rules_of("work/project")
    );
    let runtime = device.runtime();
    assert_eq!(runtime.state_db().queue_depth().expect("depth"), 1);
    assert!(runtime.events_waiting_for_rules.is_empty());
    assert!(runtime.nothing_is_in_memory_only());
}

/// An ignore file can be a link: its rules are the ones of the file that
/// it names. A link to nothing is an ignore file that cannot be read.
#[test]
fn the_rules_of_a_linked_ignore_file_hold_and_a_broken_link_waits() {
    let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
    let shared = device.temp.path().join("shared-rules");
    std::fs::write(&shared, "*.env\n").expect("rules");
    std::os::unix::fs::symlink(&shared, device.local("work/project/.gitignore")).expect("link");
    device.write("work/project/secret.env", SECRET);
    device.start();
    device.converge();
    assert!(device.cloud_file("work/project/secret.env").is_none());

    std::fs::remove_file(&shared).expect("the link leads to nothing");
    device.write("work/project/new.txt", b"new");
    device.some_minutes_pass();
    assert!(device.cloud_file("work/project/new.txt").is_none());
    assert!(device.cloud_file("work/project/secret.env").is_none());
    let waiting = device.cannot_sync();
    assert!(
        waiting.len() == 1 && waiting[0].3.contains(".gitignore: it is a link to nothing"),
        "{waiting:?}"
    );

    std::fs::write(&shared, "*.env\n").expect("rules");
    device.converge();
    assert!(device.cloud_file("work/project/new.txt").is_some());
    assert!(device.cloud_file("work/project/secret.env").is_none());
}

/// The cloud renames a folder above the project and removes it before the
/// next look at the unread file. The rename on this device takes the wait
/// along at once.
#[test]
fn a_removal_right_after_a_rename_in_the_cloud_waits() {
    for mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
        let Some((mut device, _lock)) = device_with_unread_rules(mode) else {
            return;
        };
        device.cloud.rename("work", "office");
        // The feed names the folder alone, and not what it held.
        let gone = device.cloud.root.join("office");
        std::fs::remove_dir_all(gone).expect("cloud folder");
        let id = device.cloud.book().id_of("office");
        device.cloud.book().forget("office");
        device
            .cloud
            .announce_removal("office", Some(id), device.cloud.now());
        device.some_minutes_pass();
        for (name, body) in [
            ("config.env", SECRET),
            ("secret.env", SECRET),
            ("notes.txt", b"the notes"),
        ] {
            assert_eq!(
                std::fs::read(device.local(&format!("office/project/{name}"))).ok(),
                Some(body.to_vec()),
                "{mode:?}: {name}"
            );
        }
        // `plan.txt`, next to the project, can go.
        let trashed = device.runtime().trash().expect("trash").list();
        assert!(
            trashed
                .iter()
                .all(|entry| entry.original_path == device.local("office/plan.txt")),
            "{mode:?}"
        );
        let waiting = device.cannot_sync();
        assert!(
            waiting.contains(&device.waits_for_the_rules_of("office/project")[0]),
            "{waiting:?}"
        );
    }
}

/// One page of the feed renames the folder above the project, and then
/// moves a file out of the project. The file here holds what the user hid.
/// The second change names it by the new path of the project, which waits
/// already.
#[test]
fn a_cloud_move_out_right_after_a_rename_takes_no_local_file_along() {
    for mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
        let Some((mut device, _lock)) = device_with_unread_rules(mode) else {
            return;
        };
        device.cloud.rename("work", "office");
        device
            .cloud
            .rename("office/project/config.env", "other/config.env");
        device.some_minutes_pass();
        for name in ["config.env", "secret.env"] {
            assert_eq!(
                std::fs::read(device.local(&format!("office/project/{name}"))).ok(),
                Some(SECRET.to_vec()),
                "{mode:?}: {name}"
            );
        }
        assert_eq!(
            std::fs::read(device.local("other/config.env")).expect("comes down"),
            b"synced before the rule",
            "{mode:?}"
        );
        let leaked = files_under(&device.cloud.root)
            .into_iter()
            .any(|name| device.cloud_file(&name).as_deref() == Some(SECRET));
        assert!(!leaked, "{mode:?}");
    }
}

/// The user hides a file with a new rule, then edits it. The read of the
/// ignore file is not over when the cloud moves the file to another
/// folder, and the rules in force do not have the new rule. The move waits
/// for the read. It finds that the file cannot be read, and the edit stays
/// where it is.
#[test]
fn a_cloud_move_out_waits_while_the_rules_are_read_again() {
    for mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
        let mut device = Device::synced(mode, PROJECT);
        device.write("work/project/.gitignore", b".gitignore\n");
        device.start();
        device.converge();
        device.write("work/project/.gitignore", b"*.env\n.gitignore\n");
        let Some(_lock) = NoPermission::on(device.local("work/project/.gitignore")) else {
            return;
        };
        // A read that fails is not over: it is tried again later. On a
        // worker, which catches the fault, as in the daemon.
        let filter = device.runtime().path_filter.clone().expect("filter");
        filter.fail_the_next_rebuild();
        filter.request_reload();
        crate::test_wait::until("the read that fails", || {
            filter.drive_rebuild(&crate::provider_jobs::ProviderCallMode::Threaded { waker: None });
            filter.waits_for_a_retry()
        });
        device.write("work/project/config.env", SECRET);
        device
            .cloud
            .rename("work/project/config.env", "other/config.env");
        device.some_minutes_pass();
        let config = device.local("work/project/config.env");
        assert_eq!(
            std::fs::read(&config).ok().as_deref(),
            Some(SECRET),
            "{mode:?}"
        );
        assert!(!device.local("other/config.env").exists(), "{mode:?}");

        device.an_ignore_file_is_reported();
        device.some_minutes_pass();
        assert_eq!(
            std::fs::read(&config).ok().as_deref(),
            Some(SECRET),
            "{mode:?}"
        );
        assert_eq!(
            std::fs::read(device.local("other/config.env")).expect("comes down"),
            b"synced before the rule",
            "{mode:?}"
        );
    }
}

/// The user moves the project to another folder. Nothing in it goes up
/// yet, so the removal of its old place waits: the cloud keeps its copies.
#[test]
fn a_move_of_the_folder_to_another_place_removes_no_cloud_copy() {
    let Some((mut device, lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    std::fs::rename(device.local("work/project"), device.local("other/project")).expect("move");
    device.some_minutes_pass();
    for name in ["notes.txt", "README.md", "src/main.rs"] {
        assert!(
            device.cloud_file(&format!("work/project/{name}")).is_some(),
            "{name}"
        );
    }

    // The guard knows the old path of the file.
    std::mem::forget(lock);
    std::fs::set_permissions(
        device.local("other/project/.gitignore"),
        std::fs::Permissions::from_mode(0o644),
    )
    .expect("repair");
    device.an_ignore_file_is_reported();
    device.converge();
    assert!(device.cloud_file("other/project/notes.txt").is_some());
    assert!(device.cloud_file("other/project/secret.env").is_none());
    assert!(device.cloud_file("work/project/notes.txt").is_none());
    assert_eq!(device.cannot_sync(), vec![]);
}

/// A walk of the project stopped between two steps when the wait starts.
/// It ends: the walk that waits starts from the beginning later, and the
/// walks of the other folders do not wait behind it.
#[test]
fn a_walk_that_stopped_in_the_folder_starts_again_after_the_wait() {
    let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
    // Rules that hide nothing: no scan of everything follows a change of
    // them, so nothing else finds what the walk leaves out.
    device.write("work/project/.gitignore", b"# no rule yet\n");
    // More folders than one step of a walk compares.
    for number in 0..2 * constants::engine::RECONCILE_DIRS_PER_SLICE_IDLE {
        device.write(&format!("work/project/many/{number:03}/a.txt"), b"a");
    }
    device.start();
    device.converge();
    device.queue_a_walk_after_a_storm("work/project");
    crate::test_wait::until("a walk between two steps", || {
        // A walk stops when it used its time.
        device.tick(2 * constants::engine::RECONCILE_SLICE_MILLIS);
        let runtime = device.runtime();
        runtime.reconcile_walker.is_some() && runtime.running_reconcile_intent_id.is_none()
    });
    let Some(lock) = NoPermission::on(device.local("work/project/.gitignore")) else {
        return;
    };
    device.an_ignore_file_is_reported();
    device.tick(10);
    assert!(device.runtime().reconcile_walker.is_none(), "the walk ends");

    // What the walk compared already changes now, and so does another
    // folder that only a scan finds.
    device.write("work/project/notes.txt", b"the notes, edited");
    device.some_minutes_pass();
    std::fs::write(device.cloud.root.join("other/quiet.txt"), b"no feed entry").expect("cloud");
    device.scan_that_does_not_end();
    assert!(device.local("other/quiet.txt").is_file(), "other walks run");

    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    assert_eq!(
        device.cloud_file("work/project/notes.txt").as_deref(),
        Some(&b"the notes, edited"[..])
    );
}

/// A scan of everything runs when the ignore file at the top becomes
/// unreadable. It ends as a scan that did not compare everything: what it
/// guards stays, and the scan after the wait has it.
#[test]
fn a_scan_that_the_hold_of_the_profile_ends_does_not_count_as_done() {
    let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
    device.write(".vaporignore", b"# no rule yet\n");
    // More folders than one step of a walk compares.
    for number in 0..2 * constants::engine::RECONCILE_DIRS_PER_SLICE_IDLE {
        device.write(&format!("many/{number:03}/a.txt"), b"a");
    }
    device.start();
    device.converge();
    let now = timestamp_ms(device.now_ms);
    let runtime = &mut device.running().runtime;
    runtime
        .state_db_mut()
        .set_state(constants::state::MERGE_WITHOUT_DELETIONS_KEY, "1", now)
        .expect("the record of an answer about a root");
    runtime
        .enqueue_whole_scope_reconcile(now)
        .expect("queue a scan");
    crate::test_wait::until("a scan between two steps", || {
        device.tick(10);
        device.runtime().reconcile_walker.is_some()
    });
    let Some(lock) = NoPermission::on(device.local(".vaporignore")) else {
        return;
    };
    device.an_ignore_file_is_reported();
    device.some_minutes_pass();
    let merges = |device: &Device| {
        device
            .runtime()
            .state_db()
            .state(constants::state::MERGE_WITHOUT_DELETIONS_KEY)
            .expect("read")
            .is_some()
    };
    assert!(merges(&device), "no scan compared everything");
    assert!(device.runtime().reconcile_walker.is_none());

    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    assert!(!merges(&device), "the scan after the wait did");
}

/// Two walks are due at the same time: one of a folder in the project,
/// and the one of the project that waits. One row is left.
#[test]
fn two_walks_that_are_due_together_leave_one_row() {
    let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
    device.write("work/project/.gitignore", b"*.env\n");
    device.start();
    device.converge();
    // Due before the walk that waits, so it is taken up first.
    let (folder, later) = (
        device.local("work/project/src"),
        timestamp_ms(device.now_ms + 600_000),
    );
    device
        .running()
        .runtime
        .state_db_mut()
        .enqueue_intents_coalesced(
            &[(folder, PendingIntentKind::ReconcileSubtree, later)],
            crate::safeguards::IntentSource::Fresh,
        )
        .expect("queue");
    let Some(lock) = NoPermission::on(device.local("work/project/.gitignore")) else {
        return;
    };
    device.an_ignore_file_is_reported();
    device.some_minutes_pass();
    device.tick(3_000_000);
    device.some_minutes_pass();
    assert_eq!(
        device.cannot_sync(),
        device.waits_for_the_rules_of("work/project")
    );
    assert_eq!(device.runtime().state_db().queue_depth().expect("depth"), 1);
    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
}

/// The cloud gives the project, or the folder above it, other capitals.
/// The rename on this device takes the wait along: the folder has one
/// row, under its new name, and nothing of it is removed.
#[test]
fn other_capitals_from_the_cloud_take_the_wait_along() {
    for mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
        for (from, to, folder) in [
            ("work", "WORK", "WORK/project"),
            ("work/project", "work/PROJECT", "work/PROJECT"),
        ] {
            let Some((mut device, _lock)) = device_with_unread_rules(mode) else {
                return;
            };
            if !crate::name_collision::folds_case_at(&device.watch_root) {
                return;
            }
            device.cloud.rename_with_no_feed_entry(from, to);
            let now = timestamp_ms(device.now_ms);
            device
                .running()
                .runtime
                .enqueue_whole_scope_reconcile(now)
                .expect("queue a scan");
            // The steps of a daemon at work, then its minutes.
            for _ in 0..3 {
                device.tick(100);
            }
            device.some_minutes_pass();
            let case = format!("{mode:?}: {to}");
            nothing_hidden_left_the_device(&device);
            assert!(crate::name_collision::exactly_present(
                &device.local(folder)
            ));
            assert!(device.trash_is_empty(), "{case}");
            assert_eq!(
                device.cannot_sync(),
                device.waits_for_the_rules_of(folder),
                "{case}"
            );
        }
    }
}

/// The cloud gives the project other capitals. A `push-only` mirror takes
/// the other spelling out of the cloud, and on this volume that spelling
/// is the project itself: its files are the only copies in the cloud
/// while nothing in the project goes up.
#[test]
fn a_removal_under_other_capitals_of_the_folder_waits() {
    // With no ids, the cloud is not asked for one move of the folder.
    let Some((mut device, lock)) = device_with_unread_rules_on(SyncMode::PushOnly, true) else {
        return;
    };
    if !crate::name_collision::folds_case_at(&device.watch_root) {
        return;
    }
    device
        .cloud
        .rename_with_no_feed_entry("work/project", "work/PROJECT");
    let deletes = device.cloud.traffic().2;
    device.scan_that_does_not_end();
    assert_eq!(device.cloud.traffic().2, deletes);
    for name in ["notes.txt", "src/main.rs"] {
        assert!(
            device.cloud_file(&format!("work/PROJECT/{name}")).is_some(),
            "{name}"
        );
    }

    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    nothing_hidden_left_the_device(&device);
    assert_eq!(
        names_in(&device.cloud.root.join("work")),
        vec!["plan.txt", "project"]
    );
    assert!(device.cloud_file("work/project/notes.txt").is_some());
}

/// The same, with rules that are known and hide a file of the project under
/// each spelling. The hidden file in the cloud goes with the other spelling,
/// and the removal comes to its end.
#[test]
fn a_removal_under_other_capitals_takes_the_hidden_file_and_ends() {
    let mut device = Device::synced_on(SyncMode::PushOnly, PROJECT, true);
    device.write(".vaporignore", b"*.env\n");
    device.start();
    device.converge();
    device
        .cloud
        .rename_with_no_feed_entry("work/project", "work/PROJECT");
    device.scan_that_does_not_end();
    device.converge();
    assert_eq!(
        names_in(&device.cloud.root.join("work")),
        vec!["plan.txt", "project"]
    );
    assert!(device.cloud_file("work/project/notes.txt").is_some());
    assert!(device.cloud_file("work/project/config.env").is_none());
}

/// Two folders with names that differ in capitals only are two folders
/// on a volume that keeps them apart. The wait of one is no wait of the
/// other.
#[test]
fn the_wait_of_a_folder_is_not_the_wait_of_its_twin_in_other_capitals() {
    let Some((mut device, _lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    if crate::name_collision::folds_case_at(&device.watch_root) {
        return;
    }
    device.write("work/PROJECT/notes.txt", b"of the twin");
    device.some_minutes_pass();
    assert!(device.cloud_file("work/PROJECT/notes.txt").is_some());
}

/// The user answered a question about a name in the project, or above
/// it. The answer would move or remove what the rules may hide, so it is
/// carried out when they are known.
#[test]
fn an_answer_about_a_name_of_the_folder_waits() {
    for clash in ["work/project/src", "work"] {
        let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
        device.write("work/project/.gitignore", b"*.env\n");
        device.write("work/project/secret.env", SECRET);
        device.start();
        device.converge();
        // Another device puts a file where this one has a folder.
        std::fs::remove_dir_all(device.cloud.root.join(clash)).expect("cloud folder");
        device.cloud.book().forget(clash);
        device.write(&format!("{clash}/new-here.txt"), b"new here");
        device.cloud.create(clash, b"a file there");
        device.scan_that_does_not_end();
        let question = open_questions(&device).pop().expect("the question");
        assert_eq!(question.path, Some(device.local(clash)));

        let Some(lock) = NoPermission::on(device.local("work/project/.gitignore")) else {
            return;
        };
        device.an_ignore_file_is_reported();
        device.some_minutes_pass();
        let now = timestamp_ms(device.now_ms);
        device
            .running()
            .runtime
            .state_db_mut()
            .resolve_decision(question.id, crate::type_mismatch::OPTION_PREFER_CLOUD, now)
            .expect("answer");
        device.some_minutes_pass();
        assert!(device.trash_is_empty(), "{clash}");
        assert!(device.local(clash).is_dir(), "{clash}");
        assert_eq!(
            std::fs::read(device.local("work/project/secret.env")).expect("stays"),
            SECRET,
            "{clash}"
        );

        // A try before the wait failed at the folder, and the next one is
        // hours away. The end of the wait brings it forward.
        let next_attempt = timestamp_ms(device.now_ms + 36_000_000);
        device.running().runtime.decision_retries.insert(
            question.id,
            DecisionRetry {
                next_attempt,
                ..DecisionRetry::default()
            },
        );
        drop(lock);
        device.an_ignore_file_is_reported();
        device.converge();
        assert_eq!(
            std::fs::read(device.local(clash)).expect("the file of the cloud"),
            b"a file there",
            "{clash}: the answer is carried out"
        );
    }
}

/// The cloud moves a synced file into the project. On this device it is
/// one rename, which sends nothing. A `push-only` mirror moves the cloud
/// object back, and that takes it out of the project: it waits.
#[test]
fn a_cloud_move_into_the_folder_changes_nothing_in_the_cloud() {
    for mode in [SyncMode::TwoWay, SyncMode::PullOnly, SyncMode::PushOnly] {
        let Some((mut device, lock)) = device_with_unread_rules(mode) else {
            return;
        };
        let before = device.cloud.traffic();
        device
            .cloud
            .rename("other/todo.txt", "work/project/todo.txt");
        device.some_minutes_pass();
        let after = device.cloud.traffic();
        assert_eq!(
            (after.0, after.2, &after.3),
            (before.0, before.2, &before.3),
            "{mode:?}"
        );
        assert!(device.cloud_file("work/project/todo.txt").is_some());
        assert_eq!(
            (
                device.local("work/project/todo.txt").is_file(),
                device.local("other/todo.txt").is_file()
            ),
            (mode != SyncMode::PushOnly, mode == SyncMode::PushOnly),
            "{mode:?}"
        );
        assert!(device.trash_is_empty());

        drop(lock);
        device.an_ignore_file_is_reported();
        device.converge();
        nothing_hidden_left_the_device(&device);
        let kept = if mode == SyncMode::PushOnly {
            "other/todo.txt"
        } else {
            "work/project/todo.txt"
        };
        assert_eq!(
            device.cloud_file(kept).as_deref(),
            Some(&b"the list"[..]),
            "{mode:?}"
        );
        assert!(device.local(kept).is_file(), "{mode:?}");
    }
}

/// The state database refuses a write in the tick that takes in the read
/// of the rules. The next tick takes it in again: the walk of the folder
/// stands for each change that is dropped from now on.
#[test]
fn a_failed_write_at_the_start_of_the_wait_loses_no_change() {
    let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
    device.write("work/project/.gitignore", b"# no rule yet\n");
    device.start();
    device.converge();
    let Some(lock) = NoPermission::on(device.local("work/project/.gitignore")) else {
        return;
    };
    device.an_ignore_file_is_reported();
    let state_db = device.running().runtime.state_db_mut();
    for event in ["INSERT", "UPDATE"] {
        state_db.fail_writes(event, "queue_intents", "NEW.kind = 'reconcile_subtree'");
    }
    device.now_ms += 6_000;
    device.cloud.book().now_ms = device.now_ms;
    let now = timestamp_ms(device.now_ms);
    let running = device.running();
    running.clock.advance(Duration::from_millis(6_000));
    let failed = running
        .runtime
        .tick_with_inputs(now, ThrottleInputs::default());
    assert!(failed.is_err(), "the write is refused");
    device.running().runtime.state_db_mut().clear_write_faults();

    device.write("work/project/notes.txt", b"the notes, edited");
    device.some_minutes_pass();
    assert_eq!(
        device.cannot_sync(),
        device.waits_for_the_rules_of("work/project")
    );
    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    assert_eq!(
        device.cloud_file("work/project/notes.txt").as_deref(),
        Some(&b"the notes, edited"[..])
    );
}

impl Device {
    /// A tick in which the state database refuses to queue any new walk,
    /// and whether the tick got through.
    fn tick_that_queues_no_walk(&mut self, advance_ms: u64) -> bool {
        let state_db = self.running().runtime.state_db_mut();
        state_db.fail_writes("INSERT", "queue_intents", "NEW.kind = 'reconcile_subtree'");
        self.now_ms += advance_ms;
        self.cloud.book().now_ms = self.now_ms;
        let now = timestamp_ms(self.now_ms);
        let running = self.running();
        running.clock.advance(Duration::from_millis(advance_ms));
        let outcome = running
            .runtime
            .tick_with_inputs(now, ThrottleInputs::default());
        self.running().runtime.state_db_mut().clear_write_faults();
        outcome.is_ok()
    }
}

/// The walk that waits is due, and the database takes no new row. The row
/// of the walk goes on as it is: with none, nothing would find what
/// changed in the folder.
#[test]
fn a_walk_that_is_due_and_still_waits_keeps_its_row() {
    let Some((mut device, lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    device.write("work/project/notes.txt", b"the notes, edited");
    device.some_minutes_pass();
    assert!(device.tick_that_queues_no_walk(1_000_000));
    assert_eq!(
        device.cannot_sync(),
        device.waits_for_the_rules_of("work/project")
    );
    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    assert_eq!(
        device.cloud_file("work/project/notes.txt").as_deref(),
        Some(&b"the notes, edited"[..])
    );
}

/// The folder left this device, and the database refuses the walk of the
/// folder above it that takes the place of its own. No wait is over then:
/// a walk of the folder itself would read each file in it as removed.
#[test]
fn a_failed_write_at_the_end_of_the_wait_ends_no_wait() {
    let Some((mut device, lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    let waits = device.waits_for_the_rules_of("work/project");
    let outside = device.temp.path().join("moved-out");
    std::fs::rename(device.local("work/project"), &outside).expect("move out");
    std::mem::forget(lock);
    device.an_ignore_file_is_reported();
    assert!(
        !device.tick_that_queues_no_walk(6_000),
        "the write is refused"
    );
    assert_eq!(device.cannot_sync(), waits);

    device.converge();
    assert_eq!(device.cannot_sync(), vec![]);
    assert!(device.cloud_file("work/project/notes.txt").is_none());
}

/// The rules are read again, and that read is not over. An answer waits
/// for it, as every other piece of work does: a rule that nobody can read
/// may come out of it.
#[test]
fn an_answer_waits_while_the_rules_are_read_again() {
    let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
    device.write("work/project/.gitignore", b"*.env\n");
    device.write("work/project/secret.env", SECRET);
    device.start();
    device.converge();
    std::fs::remove_dir_all(device.cloud.root.join("work")).expect("cloud folder");
    device.cloud.book().forget("work");
    device.write("work/new-here.txt", b"new here");
    device.cloud.create("work", b"a file there");
    device.scan_that_does_not_end();
    let question = open_questions(&device).pop().expect("the question");
    let Some(_lock) = NoPermission::on(device.local("work/project/.gitignore")) else {
        return;
    };
    // The read runs on a worker, as in the daemon. It fails, and runs
    // again after a minute.
    let filter = device.runtime().path_filter.clone().expect("filter");
    device.running().runtime.provider_call_mode =
        crate::provider_jobs::ProviderCallMode::Threaded { waker: None };
    filter.fail_the_next_rebuild();
    device.an_ignore_file_is_reported();
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .resolve_decision(question.id, crate::type_mismatch::OPTION_PREFER_CLOUD, now)
        .expect("answer");
    crate::test_wait::until("the failed read", || {
        device.tick(10);
        filter.waits_for_a_retry()
    });
    for _ in 0..3 {
        device.tick(1_000);
    }
    assert!(filter.waits_for_a_retry(), "the read is not over");
    assert!(device.trash_is_empty());
    assert_eq!(
        std::fs::read(device.local("work/project/secret.env")).expect("stays"),
        SECRET
    );
}

/// A folder that nobody can list is moved in, alone or in another
/// folder. The status names it right away, not at the next scan.
#[test]
fn an_unreadable_folder_that_moves_in_is_named_right_away() {
    for (moved, unlisted) in [("incoming", "incoming"), ("incoming", "incoming/sub")] {
        let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
        device.start();
        device.converge();
        let outside = device.temp.path().join(moved);
        std::fs::create_dir_all(outside.join("sub")).expect("folders");
        std::fs::write(outside.join("page.txt"), b"a page").expect("file");
        std::fs::rename(&outside, device.local(moved)).expect("move in");
        let Some(_lock) = NoPermission::on(device.local(unlisted)) else {
            return;
        };
        device.some_minutes_pass();
        let reason =
            UnknownRules::unlisted_folder(&device.local(unlisted), "permission denied".to_string())
                .reason();
        assert_eq!(
            device.cannot_sync(),
            vec![(unlisted.to_string(), "reconcile", 0, reason)]
        );
        assert_eq!(
            device.cloud_file("incoming/page.txt").is_some(),
            unlisted != moved
        );
    }
}

/// The cloud does not answer while the folder waits. The walk of the
/// folder keeps its reason: it has nothing to ask the cloud.
#[test]
fn a_walk_that_waits_asks_the_cloud_for_nothing() {
    let Some((mut device, lock)) = device_with_unread_rules(SyncMode::TwoWay) else {
        return;
    };
    device.cloud.take_listings();
    // Past the longest wait of the row.
    device.tick(1_000_000);
    device.some_minutes_pass();
    assert_eq!(
        device.cloud.take_listings().get("work/project"),
        None,
        "no listing of a folder that waits"
    );
    assert_eq!(
        device.cannot_sync(),
        device.waits_for_the_rules_of("work/project")
    );
    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
}

/// The user removes one of two folders that wait. The other one still
/// holds back a removal of the folder above them.
#[test]
fn a_folder_that_left_hides_no_other_that_waits() {
    let Some((mut device, _lock)) = device_with_unread_rules(SyncMode::PullOnly) else {
        return;
    };
    device.write("work/area/.gitignore", b"*.env\n");
    device.write("work/area/more.txt", b"more");
    let area = NoPermission::on(device.local("work/area/.gitignore")).expect("no permission");
    device.an_ignore_file_is_reported();
    device.some_minutes_pass();
    assert_eq!(device.cannot_sync().len(), 2);

    let filter = device.runtime().path_filter.clone().expect("filter");
    std::fs::remove_dir_all(device.local("work/area")).expect("removed");
    std::mem::forget(area);
    let held = filter
        .unknown_rules_at_or_under(&device.local("work"))
        .expect("the project waits");
    assert_eq!(held.folder, device.local("work/project"));
    assert!(
        filter.rebuild_pending(),
        "the folder that left is read again"
    );
}

/// A path can hold a text that the log takes for a secret. The reason
/// stays one that the wait is found by.
#[test]
fn a_folder_with_the_name_of_a_secret_waits_like_any_other() {
    let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
    device.write("work/session=1/.gitignore", b"*.env\n");
    device.write("work/session=1/page.txt", b"a page");
    device.start();
    device.converge();
    let Some(lock) = NoPermission::on(device.local("work/session=1/.gitignore")) else {
        return;
    };
    device.an_ignore_file_is_reported();
    device.write("work/session=1/page.txt", b"a page, edited");
    device.some_minutes_pass();
    let waiting = device.cannot_sync();
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(
        (waiting[0].0.as_str(), waiting[0].1),
        ("work/session=1", "reconcile")
    );
    assert!(
        waiting[0].3.starts_with("cannot read the ignore file "),
        "{waiting:?}"
    );
    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    assert_eq!(
        device.cloud_file("work/session=1/page.txt").as_deref(),
        Some(&b"a page, edited"[..])
    );
}

/// A folder holds two ignore files that cannot be read. The user repairs
/// the one that the status names. The status names the other one then, on
/// the folder and on each file that waits in it.
#[test]
fn a_repair_of_one_of_two_files_names_the_other() {
    let mut device = Device::synced(SyncMode::TwoWay, PROJECT);
    device.write("work/project/.gitignore", b"*.env\n");
    device.write("work/project/.vaporignore", b"*.tmp\n");
    let Some(git) = NoPermission::on(device.local("work/project/.gitignore")) else {
        return;
    };
    let vapor = NoPermission::on(device.local("work/project/.vaporignore")).expect("locked");
    device.write("work/project/up.txt", b"new here");
    device.start();
    let (path, now) = (
        device.local("work/project/up.txt"),
        timestamp_ms(device.now_ms),
    );
    device
        .running()
        .runtime
        .state_db_mut()
        .enqueue_intents_coalesced(
            &[(path, PendingIntentKind::Upload, now)],
            crate::safeguards::IntentSource::Fresh,
        )
        .expect("queue");
    device.some_minutes_pass();
    let names = |device: &Device, file: &str| {
        let waiting = device.cannot_sync();
        assert_eq!(waiting.len(), 2, "{waiting:?}");
        for (path, _, tries, reason) in waiting {
            assert!(
                reason.contains(&format!("{file}: permission denied")) && tries == 0,
                "{path}: {reason}"
            );
        }
    };
    names(&device, ".gitignore");

    drop(git);
    device.an_ignore_file_is_reported();
    device.tick(6_000);
    device.tick(6_000);
    names(&device, ".vaporignore");

    drop(vapor);
    device.an_ignore_file_is_reported();
    device.converge();
    assert!(device.cloud_file("work/project/up.txt").is_some());
}

/// The file synced, and a rule hides it since then. Another device removes
/// its folder in the cloud. The file stays here: a hidden name syncs in no
/// direction, as when the cloud removes the file alone.
#[test]
fn a_synced_file_that_a_rule_hides_now_stays_when_the_cloud_removes_its_folder() {
    let mut device = Device::synced(SyncMode::TwoWay, PHOTOS);
    device.write("Photos/notes.txt", b"it syncs");
    device.start();
    device.converge();
    assert!(device.cloud_file("Photos/notes.txt").is_some());
    device.write(".gitignore", b"notes.txt\n");
    device.an_ignore_file_is_reported();
    device.converge();

    std::fs::remove_dir_all(device.cloud.root.join("Photos")).expect("cloud removal");
    {
        let mut book = device.cloud.book();
        let now = timestamp_ms(book.now_ms);
        let id = book.id_of("Photos");
        book.forget("Photos");
        book.feed.push(RemoteChange {
            path: RemotePath::new("Photos").expect("path"),
            kind: RemoteChangeKind::Removed,
            observed_at: now,
            op_id: None,
            content_hash: None,
            size_bytes: None,
            modified_at: None,
            id: Some(id),
            changed_at: None,
        });
    }
    device.converge();

    assert_eq!(
        files_under(&device.watch_root),
        vec![".gitignore", "Photos/notes.txt", "report.txt"]
    );
    assert_eq!(
        files_under(&device.cloud.root),
        vec![".gitignore", "report.txt"]
    );
}

/// A file that synced, and that the rules hide from now on, is no removal
/// in any mode. It stays on both sides as it is, also in a mirror, after a
/// scan of everything and after an edit.
#[test]
fn a_synced_file_that_a_rule_hides_from_now_on_stays_on_both_sides_in_each_mode() {
    for sync_mode in [SyncMode::TwoWay, SyncMode::PullOnly, SyncMode::PushOnly] {
        let mut device = Device::synced(sync_mode, PROJECT);
        device.start();
        device.converge();
        device
            .runtime()
            .path_filter
            .as_ref()
            .expect("filter")
            .replace_options(EventPathFilterOptions {
                post_user_rules: vec!["config.env".to_string(), "src/".to_string()],
                ..EventPathFilterOptions::default()
            });
        device.converge();
        device.write("work/project/config.env", SECRET);
        device.scan();
        device.converge();

        let mut all: Vec<_> = PROJECT.iter().map(|(name, _)| name.to_string()).collect();
        all.sort();
        assert_eq!(files_under(&device.watch_root), all, "{sync_mode:?}");
        assert_eq!(files_under(&device.cloud.root), all, "{sync_mode:?}");
        assert_eq!(
            device.cloud_file("work/project/config.env").as_deref(),
            Some(&b"synced before the rule"[..]),
            "{sync_mode:?}"
        );
        assert_eq!(
            std::fs::read(device.local("work/project/config.env")).expect("read"),
            SECRET,
            "{sync_mode:?}"
        );
        assert!(device.trash_is_empty(), "{sync_mode:?}");
    }
}

/// A rule, a name in the cloud, and a name on this device, each in another
/// spelling of one hidden name. Nothing goes up, nothing comes down, and
/// nothing is removed, in any mode.
#[test]
fn a_hidden_name_has_one_answer_under_three_spellings() {
    const HIDDEN: &[(&str, &str, &str)] = &[
        // The rule, the file here, and the file in the cloud.
        ("straße/", "Straße/here.txt", "STRASSE/there.txt"),
        ("οδος/", "Οδος/here.txt", "ΟΔΟΣ/there.txt"),
        (
            "contrase\u{f1}as.txt",
            "work/contrasen\u{303}as.txt",
            "work/CONTRASE\u{d1}AS.txt",
        ),
    ];
    for sync_mode in [SyncMode::TwoWay, SyncMode::PullOnly, SyncMode::PushOnly] {
        let mut device = Device::synced(sync_mode, PROJECT);
        if !crate::name_collision::folds_case_at(&device.watch_root) {
            // Three spellings are three names on this volume.
            return;
        }
        device.start();
        let rules = HIDDEN.iter().map(|(rule, _, _)| rule.to_string());
        device
            .runtime()
            .path_filter
            .as_ref()
            .expect("filter")
            .replace_options(EventPathFilterOptions {
                post_user_rules: rules.collect(),
                ..EventPathFilterOptions::default()
            });
        device.converge();
        for (_, here, there) in HIDDEN {
            device.write(here, SECRET);
            let folder = device.cloud.root.join(there);
            std::fs::create_dir_all(folder.parent().expect("folder")).expect("cloud folder");
            device.cloud.create(there, b"of another device");
        }
        device.converge();
        device.scan();
        device.converge();

        let with = |other: fn(&(&str, &str, &str)) -> String| {
            let synced = PROJECT.iter().map(|(name, _)| name.to_string());
            let mut all: Vec<_> = synced.chain(HIDDEN.iter().map(other)).collect();
            all.sort();
            all
        };
        assert_eq!(
            files_under(&device.watch_root),
            with(|(_, here, _)| here.to_string()),
            "{sync_mode:?}"
        );
        assert_eq!(
            files_under(&device.cloud.root),
            with(|(_, _, there)| there.to_string()),
            "{sync_mode:?}"
        );
        for (_, here, _) in HIDDEN {
            assert_eq!(std::fs::read(device.local(here)).expect(here), SECRET);
        }
        assert!(device.trash_is_empty(), "{sync_mode:?}");
    }
}

/// Another device moves a synced file into a folder that this device holds
/// under another spelling, and the rules hide only that one. The move is no
/// rename here: the file would land in the hidden folder, and its row would
/// take it out of the cloud later. That is so when the last folder on the
/// way is not here yet, and when it is.
#[test]
fn a_cloud_move_into_a_folder_hidden_under_another_spelling_lands_nowhere() {
    let cases: [(&[&str], &str, &str); 2] = [
        (&["[!a-z]hotos/"], "Photos", "photos"),
        (&["/*", "!/work/", "!/Strasse/"], "Straße", "Strasse"),
    ];
    for sync_mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
        for (rules, hidden, there) in cases {
            for is_the_last_folder_here in [false, true] {
                let case = format!("{sync_mode:?} {rules:?} {is_the_last_folder_here}");
                let mut device = Device::synced(sync_mode, &PROJECT[..2]);
                if !crate::name_collision::folds_case_at(&device.watch_root) {
                    // Two spellings are two folders on this volume.
                    return;
                }
                device.start();
                device
                    .runtime()
                    .path_filter
                    .as_ref()
                    .expect("filter")
                    .replace_options(EventPathFilterOptions {
                        post_user_rules: rules.iter().map(|rule| rule.to_string()).collect(),
                        ..EventPathFilterOptions::default()
                    });
                device.converge();
                device.write(&format!("{hidden}/mine.txt"), SECRET);
                if is_the_last_folder_here {
                    device.write(&format!("{hidden}/new/notes.txt"), SECRET);
                }
                device.converge();
                let before = files_under(&device.local(hidden));

                let moved = format!("{there}/new/notes.txt");
                device.cloud.rename("work/project/notes.txt", &moved);
                device.converge();
                device.scan();
                device.converge();

                assert_eq!(files_under(&device.local(hidden)), before, "{case}");
                for name in &before {
                    let file = device.local(hidden).join(name);
                    assert_eq!(std::fs::read(file).expect(name), SECRET, "{case}: {name}");
                }
                assert_eq!(
                    device.cloud_file(&moved).as_deref(),
                    Some(&b"the notes"[..]),
                    "{case}: the cloud keeps the file"
                );
                // The file left its old place in the cloud, so it leaves it
                // here too, for the trash.
                assert!(!device.local("work/project/notes.txt").exists(), "{case}");
                assert!(!device.trash_is_empty(), "{case}");
            }
        }
    }
}

/// The user gives a synced folder a name that only the volume takes for the
/// same one, and the rules hide the new name. At that time another device
/// moves a file out of the folder. The file here is out of sync: it stays,
/// and an edit of it goes nowhere.
#[test]
fn a_cloud_move_leaves_a_file_in_a_folder_that_got_a_hidden_spelling() {
    for sync_mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
        for (without_ids, edited) in [(false, true), (false, false), (true, true), (true, false)] {
            let case = format!("{sync_mode:?}, no ids: {without_ids}, edited: {edited}");
            let synced: [(&str, &[u8]); 2] =
                [("Strasse/a.txt", b"the first"), ("work/plan.txt", b"plan")];
            let mut device = Device::synced_on(sync_mode, &synced, without_ids);
            device.start();
            device
                .runtime()
                .path_filter
                .as_ref()
                .expect("filter")
                .replace_options(EventPathFilterOptions {
                    post_user_rules: ["/*", "!/work/", "!/Strasse/"].map(str::to_string).to_vec(),
                    ..EventPathFilterOptions::default()
                });
            device.converge();
            std::fs::rename(device.local("Strasse"), device.local("Straße")).expect("rename");
            if !device.local("Strasse").exists() {
                // Two spellings are two folders on this volume.
                return;
            }
            let body: &[u8] = if edited { SECRET } else { b"the first" };
            if edited {
                device.write("Straße/a.txt", body);
            }
            // Both changes come before either syncs.
            device.cloud.rename("Strasse/a.txt", "work/a.txt");
            device.converge();
            device.scan();
            device.converge();

            let here = std::fs::read(device.local("Straße/a.txt")).ok();
            assert_eq!(here.as_deref(), Some(body), "{case}: the hidden file stays");
            for name in files_under(&device.cloud.root) {
                assert_ne!(
                    device.cloud_file(&name).as_deref(),
                    Some(SECRET),
                    "{case}: {name}"
                );
            }
        }
    }
}

/// One side gives a synced folder a name that only the volume takes for the
/// same one, and no rule hides it. That is a change of the spelling: the
/// other side gets it as one rename of the folder, live and after a stop,
/// and no file is sent, fetched, or removed.
#[test]
fn a_folder_with_a_spelling_that_only_the_volume_joins_is_one_rename() {
    let synced: [(&str, &[u8]); 2] = [
        ("Strasse/a.txt", b"the first"),
        ("Strasse/sub/b.txt", b"the second"),
    ];
    let renamed = vec!["Straße/a.txt".to_string(), "Straße/sub/b.txt".to_string()];
    for (sync_mode, by_the_user_here) in [
        (SyncMode::TwoWay, true),
        (SyncMode::PushOnly, true),
        (SyncMode::TwoWay, false),
        (SyncMode::PullOnly, false),
    ] {
        for (without_ids, stopped) in [(false, false), (false, true), (true, false), (true, true)] {
            let case = format!(
                "{sync_mode:?}, here: {by_the_user_here}, no ids: {without_ids}, stopped: {stopped}"
            );
            let mut device = Device::synced_on(sync_mode, &synced, without_ids);
            if !stopped {
                device.start();
                device.converge();
            }
            let before = device.cloud.traffic();
            if by_the_user_here {
                std::fs::rename(device.local("Strasse"), device.local("Straße")).expect("rename");
                if !device.local("Strasse").exists() {
                    // Two spellings are two folders on this volume.
                    return;
                }
            } else {
                device.cloud.rename("Strasse", "Straße");
            }
            if stopped {
                device.start();
            }
            device.converge();
            device.scan();
            device.converge();

            assert_eq!(files_under(&device.watch_root), renamed, "{case}: here");
            assert_eq!(
                files_under(&device.cloud.root),
                renamed,
                "{case}: the cloud"
            );
            let moves = match by_the_user_here {
                true => one_move("Strasse", "Straße"),
                false => Vec::new(),
            };
            assert_eq!(traffic_since(&device, &before), (0, 0, 0, moves), "{case}");
            assert!(device.trash_is_empty(), "{case}");
            assert_eq!(device.runtime().conflict_count(), 0, "{case}");
        }
    }
}

/// `Masse` and `Maße` are two folders on a disk that keeps the names apart.
/// The user removes one of them: only that one leaves the cloud, and no
/// folder is moved.
#[test]
fn a_removal_of_a_folder_leaves_its_twin_that_only_some_volumes_join() {
    let synced: [(&str, &[u8]); 2] = [
        ("Masse/one.txt", b"of the one"),
        ("Maße/two.txt", b"of the other"),
    ];
    let probe = TempDir::new().expect("temp dir");
    std::fs::create_dir(probe.path().join("Masse")).expect("folder");
    if probe.path().join("Maße").exists() {
        // This volume takes the two names for one.
        return;
    }
    for sync_mode in [SyncMode::TwoWay, SyncMode::PushOnly] {
        for (without_ids, stopped) in [(false, false), (false, true), (true, false), (true, true)] {
            let case = format!("{sync_mode:?}, no ids: {without_ids}, stopped: {stopped}");
            let mut device = Device::synced_on(sync_mode, &synced, without_ids);
            if !stopped {
                device.start();
                device.converge();
            }
            std::fs::remove_dir_all(device.local("Masse")).expect("removal");
            if stopped {
                device.start();
            }
            device.converge();
            device.scan();
            device.converge();

            let left = vec!["Maße/two.txt".to_string()];
            assert_eq!(files_under(&device.watch_root), left, "{case}: here");
            assert_eq!(files_under(&device.cloud.root), left, "{case}: the cloud");
            assert!(device.cloud.traffic().3.is_empty(), "{case}: no move");
        }
    }
}
