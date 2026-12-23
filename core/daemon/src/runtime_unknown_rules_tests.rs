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
    let mut device = Device::synced(sync_mode, PROJECT);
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
    device.stop();
    device.start();
    device.some_minutes_pass();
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
    device.an_ignore_file_is_reported();
    device.write("secret.env", SECRET);
    device.write("other/new.txt", b"new");
    device.some_minutes_pass();
    let state = device.runtime().app().snapshot();
    assert_eq!(state.run_state, RunState::Error);
    assert!(
        state.reason.starts_with("cannot read the ignore file ")
            && state.reason.contains(".vaporignore: permission denied"),
        "{}",
        state.reason
    );
    assert!(device.cloud_file("other/new.txt").is_none());
    assert!(device.cloud_file("secret.env").is_none());

    drop(lock);
    device.an_ignore_file_is_reported();
    device.converge();
    assert_eq!(
        device.runtime().app().snapshot().run_state,
        RunState::Running
    );
    assert!(device.cloud_file("other/new.txt").is_some());
    assert!(device.cloud_file("secret.env").is_none());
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
