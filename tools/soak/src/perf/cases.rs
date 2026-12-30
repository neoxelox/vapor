//! The cases: what a user waits for, each one timed from the moment the
//! change is complete to the moment the other folder shows it. A light
//! case runs seven times and a heavy one three times, and the median is
//! its figure. A sample that does not arrive in time ends its group
//! with a failure; nothing runs a second time.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use vapor_e2e::wait;
use vapor_providers::{
    FilesystemProvider, PlannedHash, Provider, RemotePath, RemotePrecondition, TransferStep,
    UploadRequest,
};
use vapor_shared::constants;

use crate::Failure;
use crate::perf::Round;
use crate::perf::bench::{
    Bench, Dir, count_files, holds, is_large, payload, put_in_place, rss_bytes, write_file,
    write_large,
};
use crate::perf::budgets::{median, percentile};
use crate::throttle_file::Station;

/// The window over which an idle daemon is read: the one that the idle
/// targets name.
const IDLE_WINDOW: Duration = Duration::from_secs(600);

/// Samples of a case that costs seconds.
const LIGHT_SAMPLES: usize = 7;
/// Samples of a case that costs tens of seconds or gigabytes.
const HEAVY_SAMPLES: usize = 3;
/// The time between two samples, so no burst rule of the daemon sees
/// two samples as one event.
const GAP: Duration = Duration::from_millis(1_500);

const MEBIBYTE: f64 = 1024.0 * 1024.0;

/// The size of the large file of the `file-5mb` cases.
const LARGE_FILE: usize = 5_000_000;
/// What the link must give in each direction for the cases with Google
/// Drive. The daemon takes 80 percent of the link on an idle host, so a
/// [`LARGE_FILE`] costs it 0.8 s at this speed: less than the room
/// between the median and the budget of `drive-file-5mb-up`.
const LINK_MEGABITS: f64 = 60.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Change {
    New,
    Edit,
    FiveMegabytes,
    Rename,
    Delete,
}

impl Change {
    const ALL: [Change; 5] = [
        Change::New,
        Change::Edit,
        Change::FiveMegabytes,
        Change::Rename,
        Change::Delete,
    ];

    fn id(self) -> &'static str {
        match self {
            Change::New => "new-file",
            Change::Edit => "edit",
            Change::FiveMegabytes => "file-5mb",
            Change::Rename => "rename",
            Change::Delete => "delete",
        }
    }
}

/// Makes one change in the folder `dir` starts from and returns the
/// seconds until the other folder shows it. For a change on this device
/// it also returns the seconds until the durable queue holds a row for
/// it.
fn one_change(
    bench: &mut Bench,
    change: Change,
    dir: Dir,
    folder: &str,
    index: usize,
) -> Result<(f64, Option<f64>), Failure> {
    let (source, target) = bench.roots(dir);
    let stamp = format!(
        "{} {} {index} {:?}",
        change.id(),
        dir.label(),
        SystemTime::now()
    );
    // The count of every intent ever queued, before the change. The
    // database answers a reader at once unless it is busy for a moment.
    let mark = match dir {
        Dir::Up => Some(wait::wait_for(
            Duration::from_secs(10),
            "a reading of the durable queue",
            || bench.db.enqueue_high_water(),
        )?),
        Dir::Down => None,
    };
    let (from, mut arrived): (Instant, Box<dyn FnMut() -> bool>) = match change {
        Change::New | Change::Edit | Change::FiveMegabytes => {
            let (name, size) = match change {
                Change::New => (format!("{folder}/f{index}.ts"), 300),
                Change::Edit => (format!("{folder}/edited.ts"), 300 + index),
                _ => (format!("{folder}/f{index}.bin"), LARGE_FILE),
            };
            let bytes = payload(&stamp, size);
            if change == Change::FiveMegabytes && dir == Dir::Down {
                // A file of megabytes reaches the cloud folder
                // complete, as a cloud shows it.
                let staged = bench.staging(&name);
                write_file(&staged, &bytes)?;
                put_in_place(&staged, &source.join(&name))?;
            } else {
                write_file(&source.join(&name), &bytes)?;
            }
            let there = target.join(&name);
            (Instant::now(), Box::new(move || holds(&there, &bytes)))
        }
        Change::Rename => {
            let old = format!("{folder}/victim{index}.ts");
            let new = format!("{folder}/renamed{index}.ts");
            let bytes = fs::read(source.join(&old))?;
            fs::rename(source.join(&old), source.join(&new))?;
            let (gone, there) = (target.join(&old), target.join(&new));
            (
                Instant::now(),
                Box::new(move || holds(&there, &bytes) && !gone.exists()),
            )
        }
        Change::Delete => {
            let name = format!("{folder}/victim{index}.ts");
            fs::remove_file(source.join(&name))?;
            let gone = target.join(&name);
            (Instant::now(), Box::new(move || !gone.exists()))
        }
    };
    let db = bench.db.clone();
    let mut queued = None;
    let seconds = bench.until(
        from,
        &format!("{} {} sample {index}", change.id(), dir.label()),
        || {
            if queued.is_none()
                && let Some(mark) = mark
                && db.enqueue_high_water().is_some_and(|now| now > mark)
            {
                queued = Some(from.elapsed().as_secs_f64());
            }
            arrived()
        },
    )?;
    Ok((seconds, queued))
}

/// How often a case looks at the cloud folder in Google Drive. Each
/// look costs requests of the test account, which other runs share.
const DRIVE_LOOK: Duration = Duration::from_millis(500);

/// Looks at Google Drive at most once in [`DRIVE_LOOK`] and gives the
/// last answer in between. An error of a look ends the wait and is
/// kept for the case to return.
#[derive(Default)]
struct Paced {
    last: Option<Instant>,
    answer: bool,
    error: Option<Failure>,
}

impl Paced {
    fn look(&mut self, ask: impl FnOnce() -> Result<bool, Failure>) -> bool {
        if self.last.is_none_or(|at| at.elapsed() >= DRIVE_LOOK) {
            self.last = Some(Instant::now());
            match ask() {
                Ok(answer) => self.answer = answer,
                Err(error) => {
                    self.error = Some(error);
                    return true;
                }
            }
        }
        self.answer
    }

    fn into_result(self) -> Result<(), Failure> {
        self.error.map_or(Ok(()), Err)
    }
}

/// What a change in Google Drive must show on the other side.
enum Shows {
    /// A file with these bytes, of this MD5.
    File {
        path: String,
        bytes: Vec<u8>,
        md5: Option<String>,
    },
    /// The file under a new name, and no file under the old one.
    Moved {
        gone: String,
        path: String,
        bytes: Vec<u8>,
        md5: Option<String>,
    },
    /// No file at the path.
    Gone(String),
}

impl Shows {
    /// Whether the cloud folder in Google Drive shows the change.
    fn in_drive(&self, side: &vapor_e2e::cloud::CloudSide) -> Result<bool, Failure> {
        let holds = |path: &str, md5: &Option<String>| -> Result<bool, Failure> {
            Ok(side
                .entry(path)?
                .is_some_and(|entry| entry.content_hash.is_some() && entry.content_hash == *md5))
        };
        Ok(match self {
            Shows::File { path, md5, .. } => holds(path, md5)?,
            Shows::Moved {
                gone, path, md5, ..
            } => holds(path, md5)? && side.entry(gone)?.is_none(),
            Shows::Gone(path) => side.entry(path)?.is_none(),
        })
    }

    /// Whether this device shows the change.
    fn on_device(&self, local: &Path) -> bool {
        match self {
            Shows::File { path, bytes, .. } => holds(&local.join(path), bytes),
            Shows::Moved {
                gone, path, bytes, ..
            } => holds(&local.join(path), bytes) && !local.join(gone).exists(),
            Shows::Gone(path) => !local.join(path).exists(),
        }
    }
}

/// Makes one change in Google Drive or on this device and returns the
/// seconds until the other side shows it. A change in Google Drive is
/// timed from the answer of the request that made it.
fn one_drive_change(
    bench: &mut Bench,
    drive: &crate::drive::DriveCloud,
    change: Change,
    dir: Dir,
    folder: &str,
    index: usize,
) -> Result<f64, Failure> {
    let local = bench.local();
    let side = drive.side();
    let stamp = format!(
        "{} {} {index} {:?}",
        change.id(),
        dir.label(),
        SystemTime::now()
    );
    let md5_here = |path: &str| crate::drive::md5_of_file(&local.join(path)).map(Some);
    let (from, shows) = match change {
        Change::New | Change::Edit | Change::FiveMegabytes => {
            let (path, size) = match change {
                Change::New => (format!("{folder}/f{index}.ts"), 300),
                Change::Edit => (format!("{folder}/edited.ts"), 300 + index),
                _ => (format!("{folder}/f{index}.bin"), LARGE_FILE),
            };
            let bytes = payload(&stamp, size);
            match dir {
                Dir::Up => write_file(&local.join(&path), &bytes)?,
                Dir::Down => side.write(&path, &bytes)?,
            }
            let from = Instant::now();
            let md5 = match dir {
                Dir::Up => md5_here(&path)?,
                Dir::Down => None,
            };
            (from, Shows::File { path, bytes, md5 })
        }
        Change::Rename => {
            let gone = format!("{folder}/victim{index}.ts");
            let path = format!("{folder}/renamed{index}.ts");
            let bytes = fs::read(local.join(&gone))?;
            match dir {
                Dir::Up => fs::rename(local.join(&gone), local.join(&path))?,
                Dir::Down => side.rename(&gone, &path)?,
            }
            let from = Instant::now();
            let md5 = match dir {
                Dir::Up => md5_here(&path)?,
                Dir::Down => None,
            };
            (
                from,
                Shows::Moved {
                    gone,
                    path,
                    bytes,
                    md5,
                },
            )
        }
        Change::Delete => {
            let path = format!("{folder}/victim{index}.ts");
            match dir {
                Dir::Up => fs::remove_file(local.join(&path))?,
                Dir::Down => side.remove(&path)?,
            }
            (Instant::now(), Shows::Gone(path))
        }
    };
    let what = format!("drive {} {} sample {index}", change.id(), dir.label());
    let mut paced = Paced::default();
    let seconds = match dir {
        Dir::Up => bench.until(from, &what, || paced.look(|| shows.in_drive(side)))?,
        Dir::Down => bench.until(from, &what, || shows.on_device(&local))?,
    };
    paced.into_result()?;
    Ok(seconds)
}

/// The one-change cases with the cloud folder in Google Drive: a new
/// file, an edit, a file of 5 MB, a rename, and a deletion, each made
/// on this device and in Google Drive. The other device works through
/// the provider, as another device of the account does.
pub fn drive_changes(bench: &mut Bench, round: &mut Round) -> Result<(), Failure> {
    let drive = bench
        .drive
        .take()
        .ok_or_else(|| Failure::new("the bench has no cloud folder in Google Drive"))?;
    let outcome = drive_changes_with(bench, &drive, round);
    bench.drive = Some(drive);
    outcome
}

/// The speed of the link in Mbit/s, from the seconds that a small file and
/// a [`LARGE_FILE`] took. What both cost is the requests, and the rest is
/// the link. A link that is too fast to tell from the requests reads as
/// 1 000 Mbit/s.
fn megabits(small: &[f64], large: &[f64]) -> Option<f64> {
    let transfer = median(large)? - median(small)?;
    Some(LARGE_FILE as f64 * 8.0 / 1e6 / transfer.max(0.04))
}

/// Whether more samples of a direction would change nothing: the best of two or
/// more is ten times too slow, and the verdict on all of them is "too slow".
/// One sample says too little, because one slow answer or one refused request
/// takes as long.
fn is_far_too_slow(small: &[f64], large: &[f64]) -> bool {
    let best = |values: &[f64]| values.iter().copied().min_by(f64::total_cmp);
    large.len() > 1
        && megabits(small, large).is_some_and(|speed| speed < LINK_MEGABITS)
        && best(small)
            .zip(best(large))
            .and_then(|(small, large)| megabits(&[small], &[large]))
            .is_some_and(|speed| speed < LINK_MEGABITS / 10.0)
}

/// Measures the link with no daemon on it, and puts it into the report. On
/// a slow link the figures tell how slow the link is and nothing about the
/// build, so the cases do not start.
fn the_link_is_fast_enough(
    side: &vapor_e2e::cloud::CloudSide,
    round: &mut Round,
) -> Result<(), Failure> {
    let files = [("link/small.bin", 300), ("link/large.bin", LARGE_FILE)];
    let mut up = [Vec::new(), Vec::new()];
    let mut down = [Vec::new(), Vec::new()];
    for index in 0..HEAVY_SAMPLES {
        for (slot, (path, size)) in files.into_iter().enumerate() {
            let bytes = payload(&format!("{path} {index} {:?}", SystemTime::now()), size);
            let began = Instant::now();
            side.write(path, &bytes)?;
            up[slot].push(began.elapsed().as_secs_f64());
            let began = Instant::now();
            side.read(path)?;
            down[slot].push(began.elapsed().as_secs_f64());
        }
        if is_far_too_slow(&up[0], &up[1]) || is_far_too_slow(&down[0], &down[1]) {
            break;
        }
    }
    side.remove("link")?;
    let (up, down) = megabits(&up[0], &up[1])
        .zip(megabits(&down[0], &down[1]))
        .ok_or_else(|| Failure::new("the link has no sample"))?;
    round.notes.push(format!(
        "drive-changes: the link gave {up:.0} Mbit/s up and {down:.0} Mbit/s down"
    ));
    if up.min(down) < LINK_MEGABITS {
        return Err(Failure::new(format!(
            "the link is too slow to judge the build: {up:.0} Mbit/s up and {down:.0} Mbit/s \
             down, and the cases need {LINK_MEGABITS:.0} in each direction. Run them again on a \
             faster link"
        )));
    }
    Ok(())
}

fn drive_changes_with(
    bench: &mut Bench,
    drive: &crate::drive::DriveCloud,
    round: &mut Round,
) -> Result<(), Failure> {
    the_link_is_fast_enough(drive.side(), round)?;
    bench.start_running()?;
    let local = bench.local();
    let side = drive.side();

    // The files that the edit, rename, and deletion cases change are
    // there and synced before the first sample.
    let mut seeded = Vec::new();
    for dir in Dir::BOTH {
        let mut paths = vec![format!("{}/edited.ts", folder_of("", Change::Edit, dir))];
        for index in 0..LIGHT_SAMPLES {
            for change in [Change::Rename, Change::Delete] {
                paths.push(format!("{}/victim{index}.ts", folder_of("", change, dir)));
            }
        }
        for path in paths {
            let bytes = payload(&format!("seed {path}"), 300);
            match dir {
                Dir::Up => write_file(&local.join(&path), &bytes)?,
                Dir::Down => side.write(&path, &bytes)?,
            }
            seeded.push((dir, path, bytes));
        }
    }
    let mut paced = Paced::default();
    bench.until(Instant::now(), "the seed files of the cases", || {
        paced.look(|| {
            let listing = side.listing()?;
            Ok(seeded.iter().all(|(dir, path, bytes)| match dir {
                Dir::Up => listing
                    .files
                    .get(path)
                    .is_some_and(|file| file.size == bytes.len() as u64),
                Dir::Down => holds(&local.join(path), bytes),
            }))
        })
    })?;
    paced.into_result()?;
    bench.settle(Duration::from_secs(120))?;

    for change in Change::ALL {
        let mut seconds = [Vec::new(), Vec::new()];
        for index in 0..LIGHT_SAMPLES {
            for (slot, dir) in Dir::BOTH.into_iter().enumerate() {
                let folder = folder_of("", change, dir);
                seconds[slot].push(one_drive_change(bench, drive, change, dir, &folder, index)?);
                bench.pause(GAP)?;
            }
        }
        let [up, down] = seconds;
        round.median(&format!("drive-{}-up", change.id()), up)?;
        round.median(&format!("drive-{}-down", change.id()), down)?;
    }
    bench.settle(Duration::from_secs(120))
}

/// Writes `count` small files under `folder` on each side and returns
/// the count of them that are on the other side.
fn changes_on_both_sides(
    bench: &Bench,
    folder: &str,
    count: usize,
) -> Result<impl FnMut() -> usize + use<>, Failure> {
    let mut expected = Vec::new();
    for dir in Dir::BOTH {
        let (source, target) = bench.roots(dir);
        for index in 0..count {
            let name = format!("{folder}/{}{index}.ts", dir.label());
            let bytes = payload(&format!("{folder} {} {index}", dir.label()), 300);
            write_file(&source.join(&name), &bytes)?;
            expected.push((target.join(&name), bytes));
        }
    }
    Ok(move || {
        expected
            .iter()
            .filter(|(path, bytes)| holds(path, bytes))
            .count()
    })
}

fn folder_of(prefix: &str, change: Change, dir: Dir) -> String {
    format!("{prefix}{}-{}", change.id(), dir.label())
}

/// One change at a time, the catch-ups, the restart, and the daemon
/// with open questions.
pub fn changes(bench: &mut Bench, round: &mut Round) -> Result<(), Failure> {
    bench.start_running()?;

    // The files that the edit, rename, and deletion cases change are
    // there and synced before the first sample.
    let mut seeded = Vec::new();
    for dir in Dir::BOTH {
        let (source, target) = bench.roots(dir);
        let mut names = vec![format!("{}/edited.ts", folder_of("", Change::Edit, dir))];
        for index in 0..LIGHT_SAMPLES {
            for change in [Change::Rename, Change::Delete] {
                names.push(format!("{}/victim{index}.ts", folder_of("", change, dir)));
            }
        }
        for name in names {
            let bytes = payload(&format!("seed {name}"), 300);
            write_file(&source.join(&name), &bytes)?;
            seeded.push((target.join(&name), bytes));
        }
    }
    bench.until(Instant::now(), "the seed files of the cases", || {
        seeded.iter().all(|(path, bytes)| holds(path, bytes))
    })?;
    bench.settle(Duration::from_secs(120))?;

    let mut queued = Vec::new();
    for change in Change::ALL {
        let mut seconds = [Vec::new(), Vec::new()];
        for index in 0..LIGHT_SAMPLES {
            for (slot, dir) in Dir::BOTH.into_iter().enumerate() {
                let folder = folder_of("", change, dir);
                let (took, row) = one_change(bench, change, dir, &folder, index)?;
                seconds[slot].push(took);
                queued.extend(row);
                bench.pause(GAP)?;
            }
        }
        let [up, down] = seconds;
        round.median(&format!("{}-up", change.id()), up)?;
        round.median(&format!("{}-down", change.id()), down)?;
    }
    // A change whose row was never seen is a sample the percentile
    // would leave out, and the slow ones are the likeliest.
    let changes_up = Change::ALL.len() * LIGHT_SAMPLES;
    if queued.len() != changes_up {
        return Err(Failure::new(format!(
            "queued-p95: {} of {changes_up} changes on this device have no reading of their row in the durable queue",
            changes_up - queued.len()
        )));
    }
    let p95 = percentile(&queued, 95.0)
        .ok_or_else(|| Failure::new("no change on this device was seen in the durable queue"))?;
    round.value("queued-p95", p95, queued);
    bench.settle(Duration::from_secs(120))?;

    // A user at the device: the throttle inputs say so, through the
    // file the daemon reads them from in a test.
    bench.station(Station::UserActive, constants::throttle_state::THROTTLED)?;
    let mut seconds = [Vec::new(), Vec::new()];
    for index in 0..LIGHT_SAMPLES {
        for (slot, dir) in Dir::BOTH.into_iter().enumerate() {
            let folder = folder_of("in-use-", Change::New, dir);
            seconds[slot].push(one_change(bench, Change::New, dir, &folder, index)?.0);
            bench.pause(GAP)?;
        }
    }
    let [up, down] = seconds;
    round.median("in-use-new-file-up", up)?;
    round.median("in-use-new-file-down", down)?;
    bench.station(Station::Idle, constants::throttle_state::IDLE)?;
    bench.settle(Duration::from_secs(120))?;

    // Changes made during a pause, timed from the resume.
    let mut seconds = Vec::new();
    for sample in 0..HEAVY_SAMPLES {
        bench.cli.pause()?;
        let mut there = changes_on_both_sides(bench, &format!("pause-{sample}"), 20)?;
        bench.pause(Duration::from_secs(3))?;
        // The figure is the time after the resume only when the pause
        // held every change until then.
        let early = there();
        if early > 0 {
            return Err(Failure::new(format!(
                "{early} of 40 changes synced while the daemon was paused"
            )));
        }
        let from = Instant::now();
        bench.cli.resume()?;
        seconds.push(bench.until(from, "the changes of a pause", || there() == 40)?);
        bench.settle(Duration::from_secs(120))?;
    }
    round.median("catch-up-pause", seconds)?;

    // Changes made while the daemon was stopped, timed from its start.
    let mut seconds = Vec::new();
    for sample in 0..HEAVY_SAMPLES {
        bench.stop()?;
        let mut there = changes_on_both_sides(bench, &format!("stop-{sample}"), 20)?;
        let from = bench.start()?;
        seconds.push(bench.until(from, "the changes of a stop", || there() == 40)?);
        bench.wait_running()?;
        bench.settle(Duration::from_secs(120))?;
    }
    round.median("catch-up-stop", seconds)?;

    // A kill. The tool starts the daemon at once, which is what the
    // supervisor of an install does about a second after the exit.
    let mut running = Vec::new();
    let mut synced = Vec::new();
    for sample in 0..HEAVY_SAMPLES {
        bench.kill()?;
        let mut there = changes_on_both_sides(bench, &format!("kill-{sample}"), 1)?;
        let from = bench.start()?;
        let cli = bench.cli.clone();
        let mut answered = None;
        let mut arrived = None;
        bench.until(from, "a change made while the daemon was dead", || {
            if answered.is_none() && cli.run_state_is(constants::run_state::RUNNING) {
                answered = Some(from.elapsed().as_secs_f64());
            }
            if arrived.is_none() && there() == 2 {
                arrived = Some(from.elapsed().as_secs_f64());
            }
            answered.is_some() && arrived.is_some()
        })?;
        running.extend(answered);
        synced.extend(arrived);
        bench.settle(Duration::from_secs(120))?;
    }
    round.median("restart-running", running)?;
    round.median("restart-first-sync", synced)?;
    bench.same_trees()?;

    // Two open questions and nothing to sync: a name that is a file
    // here and a folder in the cloud, which holds the work on it, and
    // a file that both sides changed while the daemon was stopped.
    bench.stop()?;
    write_file(
        &bench.local().join("ask/notes"),
        b"the file of this device\n",
    )?;
    write_file(
        &bench.cloud().join("ask/notes/inner.txt"),
        b"inside the folder of the cloud\n",
    )?;
    let both = format!("{}/edited.ts", folder_of("", Change::Edit, Dir::Up));
    write_file(&bench.local().join(&both), b"the edit of this device\n")?;
    write_file(
        &bench.cloud().join(&both),
        b"the edit of the cloud folder\n",
    )?;
    bench.start_running()?;
    let cli = bench.cli.clone();
    wait::wait_until(Duration::from_secs(90), "the two open questions", || {
        let Ok(report) = cli.json(&["decisions", "list", "--json"]) else {
            return false;
        };
        let open = |kind: &str| {
            report["decisions"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|decision| decision["kind"] == kind && decision["choice"].is_null())
        };
        open(constants::decision::KIND_TYPE_MISMATCH) && open(constants::decision::KIND_CONFLICT)
    })?;
    bench.settle(Duration::from_secs(120))?;
    let watch = bench.watch(Duration::from_secs(90), |_, _| {})?;
    round.value("question-cpu", watch.cpu_avg_percent, watch.cpu_percent);
    // Memory that the daemon gave back is no growth.
    round.value(
        "question-rss-growth",
        (watch.rss_last_bytes.saturating_sub(watch.rss_first_bytes)) as f64 / MEBIBYTE,
        vec![
            watch.rss_first_bytes as f64 / MEBIBYTE,
            watch.rss_last_bytes as f64 / MEBIBYTE,
        ],
    );
    Ok(())
}

/// A burst is timed from its last write, which is when the user who
/// made it starts to wait. A daemon that moved files before that moment
/// gives a better figure, and a reader must know it: the clock started
/// late for them.
fn early_note(round: &mut Round, case: &str, already_there: usize) {
    if already_there > 0 {
        round.notes.push(format!(
            "{case}: {already_there} file(s) were in the cloud folder before the last write, and the figure counts from that write"
        ));
    }
}

/// The busy folder, the bursts, and the large files.
pub fn bulk(bench: &mut Bench, round: &mut Round) -> Result<(), Failure> {
    bench.start_running()?;
    let (local, cloud) = (bench.local(), bench.cloud());

    // One save next to a folder that takes a storm of writes: 300
    // files, written again twice a second. Each pass writes another
    // size, as a tool that rewrites a file with new content does.
    let busy = local.join("code/demo");
    let seed = payload("seed of the quiet project", 300);
    write_file(&local.join("code/other-project/seed.ts"), &seed)?;
    fs::create_dir_all(&busy)?;
    let there = cloud.join("code/other-project/seed.ts");
    bench.until(Instant::now(), "the seed of the quiet project", || {
        holds(&there, &seed)
    })?;
    let stop = Arc::new(AtomicBool::new(false));
    let writer = std::thread::spawn({
        let stop = stop.clone();
        let busy = busy.clone();
        move || {
            let mut pass = 0u64;
            while !stop.load(Ordering::Relaxed) {
                for index in 0..300 {
                    let _ = fs::write(
                        busy.join(format!("gen{index}.ts")),
                        format!(
                            "pass {pass} file {index}\n{}",
                            "#".repeat((pass % 64) as usize)
                        ),
                    );
                }
                pass += 1;
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    });
    let saves = (|| -> Result<Vec<f64>, Failure> {
        // The daemon has seen the storm before the first save.
        bench.pause(Duration::from_secs(5))?;
        let mut seconds = Vec::new();
        for index in 0..=LIGHT_SAMPLES {
            let name = format!("code/other-project/save{index}.ts");
            let bytes = payload(&format!("save {index}"), 300);
            write_file(&local.join(&name), &bytes)?;
            let there = cloud.join(&name);
            seconds.push(
                bench.until(Instant::now(), "a save next to a busy folder", || {
                    holds(&there, &bytes)
                })?,
            );
            bench.pause(GAP)?;
        }
        Ok(seconds)
    })();
    stop.store(true, Ordering::Relaxed);
    let _ = writer.join();
    // The first save is a figure of its own. It comes in the first
    // seconds of the storm, when a compaction of the folder above the
    // storm would hold it until the scan that the storm put off.
    let mut saves = saves?;
    let first = saves.remove(0);
    round.value("busy-neighbour-first", first, Vec::new());
    round.median("busy-neighbour-save", saves)?;
    // The scan of the busy folder starts when the storm is over.
    let (busy_local, busy_cloud) = (busy.clone(), cloud.join("code/demo"));
    bench.until(Instant::now(), "the busy folder in the cloud", || {
        (0..300).all(|index| {
            let name = format!("gen{index}.ts");
            fs::read(busy_local.join(&name))
                .is_ok_and(|bytes| holds(&busy_cloud.join(&name), &bytes))
        })
    })?;
    bench.settle(Duration::from_secs(180))?;

    // A burst of 1 500 small files, timed from its last write.
    let mut firsts = Vec::new();
    let mut lasts = Vec::new();
    for sample in 0..HEAVY_SAMPLES {
        let folder = format!("burst-{sample}");
        for index in 0..1_500 {
            write_file(
                &local.join(format!("{folder}/f{index:04}.ts")),
                &payload(&format!("burst {sample} {index}"), 300),
            )?;
        }
        let from = Instant::now();
        let there = cloud.join(&folder);
        early_note(round, "burst", count_files(&there));
        let mut first = None;
        let last = bench.until(from, "a burst of 1 500 files", || {
            let count = count_files(&there);
            if first.is_none() && count > 0 {
                first = Some(from.elapsed().as_secs_f64());
            }
            count >= 1_500
        })?;
        firsts.extend(first);
        lasts.push(last);
        bench.settle(Duration::from_secs(180))?;
    }
    round.median("burst-first", firsts)?;
    round.median("burst-last", lasts)?;

    // 6 000 files of 100 bytes, then the time until the queue is empty.
    // The rate at which the host itself takes small files is read just
    // before each sample, so a figure can be set against it.
    let mut rates = Vec::new();
    let mut drained = Vec::new();
    let mut rate_ratios = Vec::new();
    let mut drained_ratios = Vec::new();
    let mut cpu_shares = Vec::new();
    for sample in 0..HEAVY_SAMPLES {
        let create = bench.file_create_rate()?;
        let folder = format!("small-{sample}");
        let cpu_from = bench.daemon_cpu()?;
        for index in 0..6_000 {
            write_file(
                &local.join(format!(
                    "{folder}/d{:02}/f{:03}.txt",
                    index / 100,
                    index % 100
                )),
                &payload(&format!("small {sample} {index}"), 100),
            )?;
        }
        let from = Instant::now();
        let there = cloud.join(&folder);
        early_note(round, "small-files", count_files(&there));
        let arrived = bench.until(from, "6 000 small files", || count_files(&there) >= 6_000)?;
        cpu_shares.push(bench.daemon_cpu()?.share_of_host_since(&cpu_from));
        rates.push(6_000.0 / arrived);
        rate_ratios.push(6_000.0 / arrived / create);
        let db = bench.db.clone();
        let empty = bench.until(from, "an empty queue after 6 000 small files", || {
            db.queue_drained()
        })?;
        drained.push(empty);
        // The time to empty the queue, in units of the time the host
        // takes to write the same 6 000 files itself.
        drained_ratios.push(empty * create / 6_000.0);
        bench.settle(Duration::from_secs(180))?;
    }
    round.median("small-files-rate", rates)?;
    round.median("small-files-cpu", cpu_shares)?;
    round.median("storm-drained", drained)?;
    round.median("small-files-ratio", rate_ratios)?;
    round.median("storm-drained-ratio", drained_ratios)?;

    // One large file each way. On this device a program writes it in
    // place, and the time runs from the end of the write. In the cloud
    // folder it appears complete, and the time runs from there.
    // The write rate of the host's disk is read just before each
    // download, so the figure can be set against it.
    const LARGE_MEBIBYTES: usize = 256;
    let mut rates = [Vec::new(), Vec::new()];
    let mut down_ratios = Vec::new();
    for sample in 0..HEAVY_SAMPLES {
        for (slot, dir) in Dir::BOTH.into_iter().enumerate() {
            let disk = match dir {
                Dir::Down => Some(bench.disk_write_rate()?),
                Dir::Up => None,
            };
            let (source, target) = bench.roots(dir);
            let name = format!("large/{}{sample}.bin", dir.label());
            let seed = 1_000 + (sample * 2 + slot) as u64;
            let last_block = match dir {
                Dir::Up => write_large(&source.join(&name), seed, LARGE_MEBIBYTES)?,
                Dir::Down => {
                    let staged = bench.staging(&name);
                    let last_block = write_large(&staged, seed, LARGE_MEBIBYTES)?;
                    put_in_place(&staged, &source.join(&name))?;
                    last_block
                }
            };
            let from = Instant::now();
            let there = target.join(&name);
            let took = bench.until(from, &format!("a large file {}", dir.label()), || {
                is_large(&there, LARGE_MEBIBYTES, &last_block)
            })?;
            rates[slot].push(LARGE_MEBIBYTES as f64 / took);
            if let Some(disk) = disk {
                down_ratios.push(LARGE_MEBIBYTES as f64 / took / disk);
            }
            bench.settle(Duration::from_secs(180))?;
        }
    }
    let [up, down] = rates;
    round.median("large-file-up", up)?;
    round.median("large-file-down", down)?;
    round.median("large-file-down-ratio", down_ratios)?;
    bench.same_trees()
}

/// What one replay of 10 000 queued files gave.
struct Replay {
    begins: f64,
    most_there: f64,
    all: f64,
    rss_mebibytes: f64,
}

/// Puts 10 000 files into the durable queue of a daemon that never
/// ran, kills it, and times the replay of the next start.
fn replay_ten_thousand(bench: &mut Bench) -> Result<Replay, Failure> {
    const FILES: usize = 10_000;
    let (local, cloud) = (bench.local(), bench.cloud());
    // The first sync runs at full speed, also with a user at the device. It
    // ends with the empty folder here, so the files after it get the limits of
    // every other sync.
    bench.start_running()?;
    let db = bench.db.clone();
    bench.until(Instant::now(), "the end of the first sync", || {
        let ended = format!(
            "SELECT 1 FROM state_entries WHERE key = '{}' AND value = '{}'",
            constants::state::FIRST_SYNC_KEY,
            constants::state::FIRST_SYNC_ENDED
        );
        db.scalar_i64(&ended) == Some(1)
    })?;
    bench.stop()?;
    for index in 0..FILES {
        write_file(
            &local.join(format!("tree/d{:02}/f{:03}.txt", index / 100, index % 100)),
            &payload(&format!("file {index} of ten thousand"), 1024),
        )?;
    }

    // With a user at the device the scan queues the files and one
    // transfer at a time moves them, so the queue fills.
    bench.set_station(Station::UserActive)?;
    bench.start_running()?;
    // Every file is either queued or already in the cloud folder, at
    // the same moment: a queued file that moved leaves the queue as it
    // reaches the cloud, so the sum counts each file one time.
    let db = bench.db.clone();
    let queued = bench.until(
        Instant::now(),
        "the 10 000 files in the durable queue",
        || {
            db.pending_intents()
                .is_some_and(|pending| pending + count_files(&cloud) as i64 >= FILES as i64)
        },
    );
    bench.kill()?;
    queued?;
    let queued_at_kill = bench.db.pending_intents().unwrap_or(0);
    let there_at_kill = count_files(&cloud);
    if (queued_at_kill as usize) < FILES * 9 / 10 {
        return Err(Failure::new(format!(
            "the fixture needs 9 000 queued intents at the kill and got {queued_at_kill} ({there_at_kill} files were in the cloud folder already)"
        )));
    }

    bench.set_station(Station::Idle)?;
    let from = bench.start()?;
    let mut begins = None;
    let mut most_there = None;
    let mut rss_max = 0u64;
    let mut last_rss = Instant::now();
    let pid = bench.pid();
    let all = bench.until(from, "the replay of 10 000 queued files", || {
        let count = count_files(&cloud);
        if begins.is_none() && count > there_at_kill {
            begins = Some(from.elapsed().as_secs_f64());
        }
        if most_there.is_none() && count >= FILES * 95 / 100 {
            most_there = Some(from.elapsed().as_secs_f64());
        }
        if last_rss.elapsed() >= Duration::from_millis(500) {
            rss_max = rss_max.max(pid.and_then(rss_bytes).unwrap_or(0));
            last_rss = Instant::now();
        }
        count >= FILES
    })?;
    // One more reading at the end, so a replay shorter than the step
    // of the readings still has one.
    rss_max = rss_max.max(pid.and_then(rss_bytes).unwrap_or(0));
    if rss_max == 0 {
        return Err(Failure::new(
            "the replay ended with no reading of the daemon's memory",
        ));
    }
    let reading = |value: Option<f64>| {
        value.ok_or_else(|| Failure::new("the replay ended with no reading of its progress"))
    };
    bench.wait_running()?;
    bench.settle(Duration::from_secs(300))?;
    bench.same_trees()?;
    Ok(Replay {
        begins: reading(begins)?,
        most_there: reading(most_there)?,
        all,
        rss_mebibytes: rss_max as f64 / MEBIBYTE,
    })
}

/// 10 000 files that wait in the durable queue when the daemon is
/// killed: the replay after the start, the memory it takes, and what
/// the daemon costs afterwards with nothing to do.
pub fn ten_thousand(bench: &mut Bench, round: &mut Round) -> Result<(), Failure> {
    // Each sample needs a sandbox where nothing synced, so the first ones get
    // a sandbox of their own. The last one runs here, and the idle
    // window follows it.
    let mut replays = Vec::new();
    for sample in 1..HEAVY_SAMPLES {
        let mut other = bench.sibling(&format!("replay-{sample}"))?;
        replays.push(replay_ten_thousand(&mut other)?);
        bench.host.merge(other.discard()?);
    }
    replays.push(replay_ten_thousand(bench)?);
    let each = |figure: fn(&Replay) -> f64| replays.iter().map(figure).collect::<Vec<f64>>();
    round.median("replay-begins", each(|replay| replay.begins))?;
    round.median("replay-95", each(|replay| replay.most_there))?;
    round.median("sync-10k", each(|replay| replay.all))?;
    round.median("sync-10k-rss", each(|replay| replay.rss_mebibytes))?;

    // The idle cost, on the throttle inputs of the host: the one window
    // where the host decides the state, so a daemon that suspends
    // itself on a normal host shows.
    bench.stop()?;
    bench.read_host_inputs();
    bench.start_running()?;
    bench.settle(Duration::from_secs(300))?;
    wait::wait_until(
        Duration::from_secs(300),
        "the scan of the start to end",
        || {
            bench
                .cli
                .status()
                .is_some_and(|status| status.reconcile.state == constants::reconcile_state::IDLE)
        },
    )?;
    // The idle window of the targets: ten minutes.
    let mut states = Vec::new();
    let watch = bench.watch(IDLE_WINDOW, |bench, seconds| {
        if (seconds as u64).is_multiple_of(5)
            && let Some(status) = bench.cli.status()
        {
            states.push(status.throttle.state);
        }
    })?;
    if states.is_empty() {
        return Err(Failure::new(
            "the daemon gave no status during its idle window",
        ));
    }
    let suspended = states
        .iter()
        .filter(|state| *state == constants::throttle_state::SUSPENDED)
        .count();
    let p95 = percentile(&watch.cpu_percent, 95.0).unwrap_or(0.0);
    round.value("idle-10k-cpu-avg", watch.cpu_avg_percent, Vec::new());
    round.value("idle-10k-cpu-p95", p95, watch.cpu_percent);
    // A host that gives no disk bytes for a process gives no figure, and
    // a gated run then names it as missing.
    if let Some(disk) = percentile(&watch.disk_kib_per_second, 95.0) {
        round.value("idle-10k-disk-p95", disk, Vec::new());
    }
    round.value(
        "idle-suspended",
        suspended as f64 / states.len() as f64 * 100.0,
        Vec::new(),
    );
    Ok(())
}

/// 8 000 new files in the cloud folder, three times. The cost of one
/// more file must not grow with the number of files: the last quarter
/// of a batch takes as long as its second quarter. A batch reaches the
/// cloud folder whole, in one rename, as a folder that another device
/// uploaded: the daemon cannot start on it while the tool still writes,
/// and the clock starts when all of it is there.
pub fn remote_apply(bench: &mut Bench, round: &mut Round) -> Result<(), Failure> {
    const FILES: usize = 8_000;
    bench.start_running()?;
    let (local, cloud) = (bench.local(), bench.cloud());
    let mut seconds = Vec::new();
    let mut growth = Vec::new();
    // The seconds of each quarter of each batch; the first one holds
    // the wait before the first file.
    let mut quarters = Vec::new();
    for sample in 0..HEAVY_SAMPLES {
        let folder = format!("apply-{sample}");
        let staged = bench.staging(&folder);
        for index in 0..FILES {
            write_file(
                &staged.join(format!("d{:02}/f{:03}.txt", index / 200, index % 200)),
                &payload(&format!("apply {sample} {index}"), 100),
            )?;
        }
        put_in_place(&staged, &cloud.join(&folder))?;
        let from = Instant::now();
        let there = local.join(&folder);
        // When a quarter, a half, and three quarters of the batch are
        // here. The wait before the first file is in none of the two
        // quarters that are compared, and both run on the same host in
        // the same half minute.
        let mut marks: [Option<f64>; 3] = [None; 3];
        let all = bench.until(from, "8 000 new files of the cloud folder", || {
            let count = count_files(&there);
            // One reading of the clock for one look: two marks that one
            // look passes get the same time, and the check below names
            // a batch too small to tell a cost for one file.
            let now = from.elapsed().as_secs_f64();
            for (quarter, mark) in marks.iter_mut().enumerate() {
                if mark.is_none() && count >= FILES * (quarter + 1) / 4 {
                    *mark = Some(now);
                }
            }
            count >= FILES
        })?;
        let [Some(quarter), Some(half), Some(three_quarters)] = marks else {
            return Err(Failure::new(
                "a batch from the cloud folder ended with no reading of its progress",
            ));
        };
        if half <= quarter {
            return Err(Failure::new(format!(
                "the second quarter of a batch of 8 000 took no time ({quarter:.2} s to {half:.2} s): the batch is too small to tell a cost for one file"
            )));
        }
        seconds.push(all);
        growth.push((all - three_quarters) / (half - quarter));
        quarters.push(vec![
            quarter,
            half - quarter,
            three_quarters - half,
            all - three_quarters,
        ]);
        bench.settle(Duration::from_secs(300))?;
    }
    round.median("remote-apply-8k", seconds)?;
    round.median("remote-apply-growth", growth)?;
    round.parts("remote-apply-growth", quarters)?;
    bench.same_trees()
}

/// The provider against plain writes, in this process: the same bytes
/// written under a temporary name, flushed to the drive, and renamed.
pub fn adapter(dir: &Path, round: &mut Round) -> Result<(), Failure> {
    const FILES: usize = 200;
    const SAMPLES: usize = 5;
    let provider_failed = |error: vapor_providers::ProviderError| Failure::new(error.to_string());
    let cloud = dir.join("cloud");
    let plain = dir.join("plain");
    let scratch = dir.join("scratch");
    fs::create_dir_all(&cloud)?;
    let provider = FilesystemProvider::with_root(&cloud).map_err(provider_failed)?;
    let sources: Vec<_> = (0..FILES)
        .map(|index| scratch.join(format!("source{index}.txt")))
        .collect();
    // The hash that an upload names, read before the clock starts: the
    // engine reads it when it plans the upload, on another worker, and
    // the figure is the cost of the provider alone.
    let mut planned = Vec::with_capacity(FILES);
    for (index, source) in sources.iter().enumerate() {
        write_file(source, &payload(&format!("adapter {index}"), 1024))?;
        let hash = vapor_providers::filesystem::hash_hex_of_file(source)?;
        planned.push(
            PlannedHash::new(hash)
                .ok_or_else(|| Failure::new(format!("no hash of {}", source.display())))?,
        );
    }
    let mut uploads_ms = Vec::new();
    let mut ratios = Vec::new();
    for sample in 0..SAMPLES {
        let started = Instant::now();
        for (index, source) in sources.iter().enumerate() {
            let remote = format!("sample{sample}/f{index}.txt");
            let mut session = provider
                .begin_upload(UploadRequest {
                    folder_known: None,
                    local_source: source.clone(),
                    remote_path: RemotePath::new(&remote)
                        .map_err(|error| Failure::new(format!("{remote}: {error}")))?,
                    op_id: format!("perf-{sample}-{index}"),
                    precondition: RemotePrecondition::Absent,
                    planned_hash: planned[index].clone(),
                })
                .map_err(provider_failed)?;
            let step_bytes = session.step_bytes();
            while let TransferStep::Progressed { .. } =
                session.step(step_bytes).map_err(provider_failed)?
            {}
        }
        let through_provider = started.elapsed().as_secs_f64();

        let folder = plain.join(format!("sample{sample}"));
        fs::create_dir_all(&folder)?;
        let started = Instant::now();
        for (index, source) in sources.iter().enumerate() {
            let temp = folder.join(format!("temp{index}"));
            let file = fs::File::create(&temp)?;
            let mut writer = &file;
            std::io::copy(&mut fs::File::open(source)?, &mut writer)?;
            file.sync_all()?;
            fs::rename(&temp, folder.join(format!("f{index}.txt")))?;
        }
        let plain_writes = started.elapsed().as_secs_f64();

        uploads_ms.push(through_provider / FILES as f64 * 1_000.0);
        ratios.push(through_provider / plain_writes);
    }
    round.median("adapter-upload", uploads_ms)?;
    round.median("adapter-overhead", ratios)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_speed_of_the_link_leaves_out_what_the_requests_cost() {
        // 5 MB are 40 Mbit. The requests cost 1.2 s in both files.
        let speed = |small: &[f64], large: &[f64]| megabits(small, large).expect("a speed");
        assert!((speed(&[1.2, 1.2, 1.2], &[1.7, 1.7, 1.7]) - 80.0).abs() < 0.01);
        // One slow answer of Google Drive is not the link.
        assert!((speed(&[1.2, 9.0, 1.2], &[1.7, 1.7, 30.0]) - 80.0).abs() < 0.01);
        assert_eq!(speed(&[1.2], &[1.1]).round(), 1_000.0);
        assert_eq!(megabits(&[], &[]), None);
    }

    #[test]
    fn only_a_link_that_stays_slow_ends_the_measurement_early() {
        // The first large file met a busy Google Drive. The link is fast.
        assert!(!is_far_too_slow(&[1.2], &[9.2]));
        assert!(!is_far_too_slow(&[1.2, 1.2], &[9.2, 1.7]));
        // The weak link of a day on which a build looked three times slower.
        assert!(is_far_too_slow(&[1.2, 1.2], &[9.2, 11.4]));
        // One slow small file hides the slow link, so the third sample decides.
        assert!(!is_far_too_slow(&[1.2, 16.0], &[8.0, 8.0]));
        // Too slow for the cases, and not so slow that a third sample costs much.
        assert!(!is_far_too_slow(&[1.2, 1.2], &[3.2, 3.4]));
    }
}
