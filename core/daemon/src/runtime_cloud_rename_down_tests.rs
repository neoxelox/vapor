//! A file that gets another name in a cloud folder that has no id for
//! its objects, such as a folder on a disk. The cloud reports the old
//! name as removed and the new name as a new file, and this device
//! renames its own file when the new object is that file.

use super::*;

/// Another device makes the file `path` with `body` and the time
/// `modified_at` in the cloud, and this device downloads it.
fn comes_down(device: &mut Device, path: &str, body: &[u8], modified_at: SystemTime) {
    let target = device.cloud.root.join(path);
    std::fs::create_dir_all(target.parent().expect("folder")).expect("folders");
    std::fs::write(&target, body).expect("cloud file");
    std::fs::File::options()
        .write(true)
        .open(&target)
        .and_then(|file| file.set_modified(modified_at))
        .expect("time");
    device.cloud.announce_file(path);
    device.converge();
}

#[test]
fn a_cloud_rename_pairs_with_the_file_whose_old_name_left_the_cloud() {
    let mut device = Device::new(SyncMode::TwoWay);
    device.cloud.book().without_ids = true;
    device.start();
    device.converge();
    // Two files of one size with one time, as a burst of small files
    // has. The second one came down first, so its index row is the
    // first one written.
    let modified_at = SystemTime::UNIX_EPOCH + Duration::from_millis(1_765_000_000_123);
    comes_down(&mut device, "notes/b.txt", b"the second", modified_at);
    comes_down(&mut device, "notes/a.txt", b"the first!", modified_at);
    let before = device.cloud.traffic();

    // The cloud gives the first one another name, and reports the old
    // name as removed and the new name as a new file.
    device
        .cloud
        .rename_with_no_feed_entry("notes/a.txt", "notes/c.txt");
    device
        .cloud
        .announce_removal("notes/a.txt", None, SystemTime::UNIX_EPOCH);
    device.cloud.announce_file("notes/c.txt");
    device.converge();

    assert_eq!(
        files_under(&device.watch_root),
        vec!["notes/b.txt", "notes/c.txt"]
    );
    assert_eq!(
        std::fs::read(device.local("notes/c.txt")).expect("renamed file"),
        b"the first!"
    );
    // This device renamed its file: nothing came down, and nothing went
    // to the trash.
    assert_eq!(device.cloud.traffic(), before, "no request for the rename");
    assert!(device.trash_is_empty());
    assert!(device.has_row("notes/c.txt") && !device.has_row("notes/a.txt"));
}

/// A folder that gets another name in the cloud, on a provider with ids,
/// becomes one rename on this device. A watcher reports that rename as
/// the folder that left and the folder that came, at a moment of its
/// own. The tests below report exactly that, and what the user did in
/// the folder at the moment of the rename.
impl Device {
    /// A tick in which the watcher reports nothing. What changed in the
    /// local tree until then is not reported later either.
    fn tick_unwatched(&mut self, advance_ms: u64) -> RuntimeTickReport {
        self.now_ms += advance_ms;
        let (now, watch_root) = (timestamp_ms(self.now_ms), self.watch_root.clone());
        let running = self.running();
        running.clock.advance(Duration::from_millis(advance_ms));
        let report = running
            .runtime
            .tick_with_inputs(now, ThrottleInputs::default())
            .expect("runtime tick");
        running.suppressed_echoes += report.suppressed_local_echoes;
        running.watched = local_tree_state(&watch_root);
        report
    }

    /// The cloud gives the folder `from` the name `to`, and this device
    /// renames its folder, with no report of the watcher.
    fn renames_unwatched(&mut self, from: &str, to: &str) {
        self.cloud.rename(from, to);
        for _ in 0..120 {
            if self.local(to).exists() {
                return;
            }
            self.tick_unwatched(500);
        }
        panic!("this device did not rename {from} to {to}");
    }

    /// The watcher reports `events` now, and nothing else.
    fn report(&mut self, events: &[(&str, FsEventKind)]) {
        let (watch_root, now) = (self.watch_root.clone(), timestamp_ms(self.now_ms));
        let running = self.running();
        let recorder = running.runtime.recorder.clone().expect("recorder");
        for (path, kind) in events {
            FsEventRecording::record_event(
                recorder.as_ref(),
                FsEventRecord {
                    path: watch_root.join(path),
                    kind: *kind,
                    observed_at: now,
                },
            );
        }
        running.watched = local_tree_state(&watch_root);
    }

    /// The watcher reports the rename of `from` to `to` that this device
    /// made, and `also`.
    fn report_the_rename(&mut self, from: &str, to: &str, also: &[(&str, FsEventKind)]) {
        let mut events = vec![(from, FsEventKind::Renamed), (to, FsEventKind::Renamed)];
        events.extend_from_slice(also);
        self.report(&events);
    }
}

const DOCS: &[(&str, &[u8])] = &[
    ("docs/a.txt", b"the first page"),
    ("docs/b.txt", b"the second page, longer"),
];

#[test]
fn a_rename_that_the_watcher_reports_late_is_still_known() {
    let mut device = Device::synced(SyncMode::TwoWay, DOCS);
    device.start();
    device.converge();
    device.renames_unwatched("docs", "papers");
    let before = device.cloud.traffic();

    // A watcher that folds a burst into a scan reports the rename more
    // than 30 seconds after it.
    for _ in 0..8 {
        device.tick_unwatched(5_000);
    }
    device.report_the_rename("docs", "papers", &[]);
    let (mut suppressed, mut queued) = (0, 0);
    for _ in 0..12 {
        let report = device.tick_unwatched(1_000);
        suppressed += report.suppressed_local_echoes;
        queued += report.durable_enqueues;
    }

    // Both paths are the daemon's own: no file under the new name is
    // looked up or hashed again.
    assert_eq!((suppressed, queued), (2, 0));
    assert_eq!(device.cloud.traffic(), before);
    assert_eq!(
        files_under(&device.watch_root),
        vec!["papers/a.txt", "papers/b.txt"]
    );
}

#[test]
fn a_file_removed_under_the_old_name_at_the_rename_leaves_the_cloud() {
    let mut device = Device::synced(SyncMode::TwoWay, DOCS);
    device.start();
    device.converge();

    // The user removes a file just as the cloud renames its folder. The
    // watcher reports the removal under the old name, with the rename.
    std::fs::remove_file(device.local("docs/b.txt")).expect("remove");
    device.renames_unwatched("docs", "papers");
    device.report_the_rename("docs", "papers", &[("docs/b.txt", FsEventKind::Removed)]);
    device.converge();

    assert_eq!(files_under(&device.cloud.root), vec!["papers/a.txt"]);
    assert_eq!(files_under(&device.watch_root), vec!["papers/a.txt"]);
    assert!(!device.has_row("papers/b.txt"));
}

#[test]
fn a_folder_moved_in_under_the_old_name_at_the_rename_goes_up() {
    let mut device = Device::synced(SyncMode::TwoWay, DOCS);
    device.start();
    device.converge();

    // The user moves a folder into the folder just as the cloud renames
    // it. The watcher reports the folder under the old name.
    std::fs::create_dir_all(device.local("docs/drafts")).expect("folder");
    std::fs::write(device.local("docs/drafts/c.txt"), b"a draft").expect("file");
    device.renames_unwatched("docs", "papers");
    device.report_the_rename("docs", "papers", &[("docs/drafts", FsEventKind::Renamed)]);
    device.converge();

    assert_eq!(
        files_under(&device.cloud.root),
        vec!["papers/a.txt", "papers/b.txt", "papers/drafts/c.txt"]
    );
    assert!(device.has_row("papers/drafts/c.txt"));
}

#[test]
fn a_file_changed_under_the_old_name_at_the_rename_is_restored_in_pull_only() {
    let mut device = Device::synced(SyncMode::PullOnly, DOCS);
    device.start();
    device.converge();

    // The user changes a file just as the cloud renames its folder. The
    // watcher reports the change under the old name.
    std::fs::write(device.local("docs/b.txt"), b"an edit of this device").expect("edit");
    device.renames_unwatched("docs", "papers");
    device.report_the_rename("docs", "papers", &[("docs/b.txt", FsEventKind::Modified)]);
    device.converge();

    assert_eq!(
        std::fs::read(device.local("papers/b.txt")).expect("restored file"),
        b"the second page, longer"
    );
    assert_eq!(
        files_under(&device.watch_root),
        vec!["papers/a.txt", "papers/b.txt"]
    );
}

/// Another device saves `notes.txt` the safe way: the old version gets
/// another name, and a new file takes the name. This device renames its
/// file and downloads the new one, with no report of the watcher.
fn safe_save_unwatched(device: &mut Device) {
    device.cloud.rename("notes.txt", "notes-old.txt");
    device
        .cloud
        .create("notes.txt", b"the new notes, a longer text");
    for _ in 0..120 {
        if device.local("notes-old.txt").exists()
            && std::fs::read(device.local("notes.txt")).ok().as_deref()
                == Some(b"the new notes, a longer text".as_slice())
            && device.has_row("notes.txt")
        {
            return;
        }
        device.tick_unwatched(500);
    }
    panic!("this device did not follow the safe save");
}

#[test]
fn a_file_that_took_the_old_name_after_a_rename_leaves_the_cloud_when_removed() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("notes.txt", b"the first notes")]);
    device.start();
    device.converge();
    safe_save_unwatched(&mut device);

    // The user removes the new file more than 30 seconds later, while
    // the record of the rename still waits for its report.
    for _ in 0..7 {
        device.tick_unwatched(5_000);
    }
    std::fs::remove_file(device.local("notes.txt")).expect("remove");
    device.report(&[("notes.txt", FsEventKind::Removed)]);
    device.converge();

    assert_eq!(files_under(&device.cloud.root), vec!["notes-old.txt"]);
    assert_eq!(files_under(&device.watch_root), vec!["notes-old.txt"]);
}

#[test]
fn a_rename_report_that_was_the_echo_of_a_download_still_ends_the_record() {
    let mut device = Device::synced(SyncMode::TwoWay, &[("notes.txt", b"the first notes")]);
    device.start();
    device.converge();
    safe_save_unwatched(&mut device);

    // The watcher reports the old name, where the download landed, and
    // the new name.
    device.report(&[
        ("notes.txt", FsEventKind::Modified),
        ("notes-old.txt", FsEventKind::Renamed),
    ]);
    let mut suppressed = 0;
    for _ in 0..16 {
        suppressed += device.tick_unwatched(1_000).suppressed_local_echoes;
    }

    // Both reports are echoes, and together they end the record.
    assert_eq!(suppressed, 2);
    assert!(!device.runtime().local_echoes.remembers_a_rename());
}
