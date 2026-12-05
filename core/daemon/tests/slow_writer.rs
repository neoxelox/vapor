//! A file that a program writes slowly into a cloud folder on a disk,
//! through the whole runtime: the scan of a start asks for its download
//! while the program writes, the download waits, and it starts when
//! the changes feed reports the file as one that stays the same, not
//! at the end of a wait that grew while the program wrote.
//!
//! The runtime starts a watcher of the host on the local folder, so the
//! test runs where the daemon has one.

#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use vapor_daemon::clock::{Clock, ManualClock};
use vapor_daemon::event_intents::PendingIntentKind;
use vapor_daemon::metrics::StaticMetricsSampler;
use vapor_daemon::runtime::DaemonRuntime;
use vapor_daemon::state_db::DurableStateDb;
use vapor_daemon::sync_directories::SyncScope;
use vapor_providers::FilesystemProvider;
use vapor_providers::filesystem::ManualFeedHandle;

const TICK: Duration = Duration::from_millis(250);

fn append(path: &Path, byte: u8) {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("open for append")
        .write_all(&[byte; 4096])
        .expect("append");
}

struct Run {
    runtime: DaemonRuntime,
    clock: Arc<ManualClock>,
    feed: ManualFeedHandle,
}

impl Run {
    /// One tick, a quarter of a second after the last one. The feed
    /// takes the clock of the daemon.
    fn tick(&mut self) {
        self.clock.advance(TICK);
        self.clock.advance_system(TICK);
        let now = self.clock.now_system();
        self.feed.set_poll_time(now);
        self.runtime.tick(now).expect("tick");
    }

    fn download_row(&self, target: &Path) -> Option<vapor_daemon::state_db::DurableIntentRecord> {
        self.runtime
            .state_db()
            .list_queue_intents(100)
            .expect("queue rows")
            .into_iter()
            .find(|row| row.path == target && row.kind == PendingIntentKind::Download)
    }
}

#[test]
fn a_download_that_waited_for_a_writer_starts_when_the_file_stays_the_same() {
    let temp = tempfile::TempDir::new().expect("temp dir");
    let local = temp.path().join("local");
    let cloud = temp.path().join("cloud");
    std::fs::create_dir_all(&local).expect("local root");
    std::fs::create_dir_all(&cloud).expect("cloud root");
    let cloud = vapor_shared::paths::canonicalize(&cloud).expect("canonical cloud root");
    let source = cloud.join("big.bin");
    let clock = Arc::new(ManualClock::at_now());

    // A program writes the file before the daemon starts, and goes on.
    append(&source, 1);
    let caps: Arc<dyn vapor_platform::fs_caps::FilesystemCapabilities> =
        Arc::new(vapor_platform::fs_caps::NativeFilesystemCapabilities::for_current_host());
    let (provider, feed) =
        FilesystemProvider::with_manual_feed(&cloud, caps).expect("manual-feed provider");
    feed.set_poll_time(clock.now_system());
    feed.emit_created(&source, clock.now_system());
    let runtime = DaemonRuntime::start_with_sampler_and_clock(
        SyncScope {
            local_root: Some(local.clone()),
            cloud_root: cloud.to_string_lossy().into_owned(),
            sync_mode: vapor_shared::SyncMode::TwoWay,
        },
        DurableStateDb::open(temp.path().join("state/vapor.sqlite")).expect("state db"),
        Box::new(provider),
        Arc::new(StaticMetricsSampler::default()),
        clock.clone(),
    )
    .expect("runtime");
    let mut run = Run {
        runtime,
        clock,
        feed,
    };
    let target = vapor_shared::paths::canonicalize(&local)
        .expect("canonical local root")
        .join("big.bin");

    // The program writes a piece each second. The scan of the start
    // asks for the download, and each try is refused: a wait with no try
    // spent, which doubles each time. The program stops right after the
    // fifth refusal: the feed finds the file quiet a few seconds later,
    // inside the grace in which the engine takes a new change for the
    // trace of a failed try and not as a reason to try again.
    let mut tick = 0u64;
    let row = loop {
        if tick.is_multiple_of(4) {
            append(&source, 2);
            run.feed.emit_modified(&source, run.clock.now_system());
        }
        let waits_before = run.download_row(&target).map_or(0, |row| row.wait_count);
        run.tick();
        tick += 1;
        assert!(
            !target.exists(),
            "no copy of a file that a program still writes comes down"
        );
        if let Some(row) = run.download_row(&target)
            && row.wait_count >= 5
            && row.wait_count > waits_before
        {
            break row;
        }
        assert!(
            tick < 120 * 4,
            "the download was not refused five times in two minutes"
        );
    };
    assert_eq!(row.attempt_count, 0, "a refusal spends no try: {row:?}");
    assert_eq!(
        run.runtime
            .state_db()
            .blocked_depth()
            .expect("blocked rows"),
        0,
        "a file that a program writes is not a file that cannot sync"
    );
    let retry_due = row.available_at;
    let written = run.clock.now_system();
    assert!(
        retry_due
            .duration_since(written)
            .is_ok_and(|wait| wait > Duration::from_secs(20)),
        "the setup needs a retry delay that is longer than the wait for the feed: {row:?}"
    );

    // The program has stopped. The feed reports the file once it stayed
    // the same for its quiet window, and that report starts the
    // download, long before the retry delay ends.
    let size = std::fs::metadata(&source).expect("source").len();
    let mut arrived = None;
    for _ in 0..(20 * 4) {
        run.tick();
        if std::fs::metadata(&target).is_ok_and(|metadata| metadata.len() == size) {
            arrived = Some(run.clock.now_system());
            break;
        }
    }
    let arrived = arrived.expect("the file arrived within 20 seconds after the program stopped");
    assert!(
        arrived < retry_due,
        "the download started with the report of the feed, not at the end of its retry delay"
    );
    assert_eq!(
        std::fs::read(&target).expect("local copy"),
        std::fs::read(&source).expect("cloud copy"),
        "the file on this device is the whole file"
    );
}
