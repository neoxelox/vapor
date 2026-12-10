//! One sandbox with one daemon, and the clock the cases time with.
//!
//! A case makes a change and polls the other folder until it shows the
//! change. Each poll sleeps 20 ms, and how late each sleep ends is one
//! of the host controls: on a host whose CPUs are taken, the tool wakes
//! late and so does the daemon. The other controls time the drive: a
//! small write with a flush, taken between the cases, and the rates of
//! a large write and of many small files, taken before the cases that
//! lean on the disk.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use vapor_e2e::cli::Cli;
use vapor_e2e::daemon::{Daemon, DaemonKind};
use vapor_e2e::db::StateDb;
use vapor_e2e::oracle::{OracleOptions, TreeOracle};
use vapor_e2e::runner::RunPaths;
use vapor_e2e::sandbox::{Home, Sandbox};
use vapor_e2e::scenario::{SHUTDOWN_GRACE, STARTUP_TIMEOUT};
use vapor_e2e::wait;
use vapor_shared::constants;

use crate::Failure;
use crate::drive::DriveCloud;
use crate::health::{ProcessUsage, process_usage};
use crate::perf::RateLimited;
use crate::reaper::Reaped;
use crate::rng::Rng;
use crate::throttle_file::{Station, ThrottleScript};

/// How long the tool sleeps between two looks at a folder.
pub const POLL: Duration = Duration::from_millis(20);
/// The longest one change may take. A change that takes longer fails
/// its case; nothing is tried a second time.
pub const SAMPLE_TIMEOUT: Duration = Duration::from_secs(180);
/// How long the queue stays empty, with nothing new in it, before a
/// case ends. Longer than the quiet window of a file that was written
/// in one go.
const SETTLE_QUIET: Duration = Duration::from_secs(3);

/// How the host behaved while the cases ran.
#[derive(Clone, Debug, Default)]
pub struct HostControls {
    /// How late each 20 ms sleep ended, in milliseconds.
    pub timer_delays_ms: Vec<f64>,
    /// How long each small write with a flush took, in milliseconds.
    pub flushes_ms: Vec<f64>,
    /// The rate of each sequential write with a flush, in MiB/s.
    pub disk_write_mib_s: Vec<f64>,
    /// The rate of each burst of small files with a flush, in files/s.
    pub file_create_per_s: Vec<f64>,
}

impl HostControls {
    /// Sleeps one poll interval and records how late it ended.
    pub fn nap(&mut self) {
        let started = Instant::now();
        std::thread::sleep(POLL);
        self.timer_delays_ms
            .push(started.elapsed().saturating_sub(POLL).as_secs_f64() * 1_000.0);
    }

    /// Writes 4 KiB into `dir` and flushes it to the drive, the way a
    /// transfer ends.
    pub fn flush_probe(&mut self, dir: &Path) -> Result<(), Failure> {
        fs::create_dir_all(dir)?;
        let path = dir.join("flush-probe.bin");
        let started = Instant::now();
        let mut file = fs::File::create(&path)?;
        file.write_all(&[0x5Au8; 4096])?;
        file.sync_all()?;
        self.flushes_ms
            .push(started.elapsed().as_secs_f64() * 1_000.0);
        Ok(())
    }

    /// Writes 128 MiB into `dir` and flushes it, as a large transfer
    /// does, and returns the rate in MiB/s.
    pub fn disk_write_probe(&mut self, dir: &Path) -> Result<f64, Failure> {
        const MEBIBYTES: usize = 128;
        let path = dir.join("disk-probe.bin");
        drain_the_drive(dir)?;
        let started = Instant::now();
        write_large(&path, 7, MEBIBYTES)?;
        fs::File::open(&path)?.sync_all()?;
        let rate = MEBIBYTES as f64 / started.elapsed().as_secs_f64();
        fs::remove_file(&path)?;
        self.disk_write_mib_s.push(rate);
        Ok(rate)
    }

    /// Writes 1 000 files of 100 bytes into a new folder of `dir`, then
    /// flushes the drive one time through the first of them, and returns
    /// the rate in files/s.
    pub fn file_create_probe(&mut self, dir: &Path) -> Result<f64, Failure> {
        const FILES: usize = 1_000;
        let folder = dir.join("create-probe");
        fs::create_dir_all(&folder)?;
        drain_the_drive(dir)?;
        let started = Instant::now();
        for index in 0..FILES {
            fs::write(
                folder.join(format!("f{index:04}.txt")),
                payload("probe", 100),
            )?;
        }
        fs::File::open(folder.join("f0000.txt"))?.sync_all()?;
        let rate = FILES as f64 / started.elapsed().as_secs_f64();
        fs::remove_dir_all(&folder)?;
        self.file_create_per_s.push(rate);
        Ok(rate)
    }

    pub fn merge(&mut self, other: HostControls) {
        self.timer_delays_ms.extend(other.timer_delays_ms);
        self.flushes_ms.extend(other.flushes_ms);
        self.disk_write_mib_s.extend(other.disk_write_mib_s);
        self.file_create_per_s.extend(other.file_create_per_s);
    }
}

/// Which way a change travels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Dir {
    /// From this device to the cloud folder.
    Up,
    /// From the cloud folder to this device.
    Down,
}

impl Dir {
    pub const BOTH: [Dir; 2] = [Dir::Up, Dir::Down];

    pub fn label(self) -> &'static str {
        match self {
            Dir::Up => "up",
            Dir::Down => "down",
        }
    }
}

/// CPU and memory of the daemon over a window with nothing to sync.
#[derive(Clone, Debug, Default)]
pub struct Watch {
    /// One reading for each second of the window.
    pub cpu_percent: Vec<f64>,
    /// CPU time over the whole window against its length.
    pub cpu_avg_percent: f64,
    /// Bytes read and written in each second of the window, in KiB/s.
    /// Empty where the host does not account them for a process.
    pub disk_kib_per_second: Vec<f64>,
    pub rss_first_bytes: u64,
    pub rss_last_bytes: u64,
}

pub struct Bench {
    paths: RunPaths,
    label: String,
    /// The folder of the round, which holds this sandbox.
    round_root: PathBuf,
    /// Where the daemon log goes when the sandbox ends.
    log_dir: PathBuf,
    pub root: PathBuf,
    pub home: Home,
    pub cli: Cli,
    pub db: StateDb,
    throttle: ThrottleScript,
    daemon: Option<Reaped>,
    pub host: HostControls,
    /// The cloud root in the Google Drive test account, when the bench
    /// has one, and the store of the sandbox that holds the sign-in.
    pub drive: Option<DriveCloud>,
    secrets: Option<vapor_e2e::secret_agent::SandboxSecrets>,
    /// On Google Drive, the requests of the daemons of this bench that
    /// Drive refused for its rate limit or its quota, read before each
    /// daemon stopped: a new daemon counts from zero.
    daemon_rate_limited: u64,
}

/// Where the cloud root of a bench is in the Google Drive test account.
#[derive(Clone, Debug)]
pub struct DrivePlace {
    pub repo_root: PathBuf,
    /// What the name of the run folder starts with.
    pub prefix: String,
}

impl Bench {
    /// A sandbox under `run_root` with the two roots configured and no
    /// daemon yet. The daemon gets what a user's daemon has: the
    /// default settings, the default log level, and a link that it
    /// measures. Only its throttle inputs come from a file, so the run
    /// is not shaped by who types on the host.
    pub fn create(
        paths: &RunPaths,
        round_root: &Path,
        label: &str,
        log_dir: &Path,
    ) -> Result<Self, Failure> {
        Self::create_in(paths, round_root, label, log_dir, false, None)
    }

    /// A sandbox whose cloud root is a new folder of the Google Drive
    /// test account, signed in through the store of the sandbox.
    pub fn create_on_drive(
        paths: &RunPaths,
        round_root: &Path,
        label: &str,
        log_dir: &Path,
        place: &DrivePlace,
    ) -> Result<Self, Failure> {
        Self::create_in(paths, round_root, label, log_dir, false, Some(place))
    }

    /// A sandbox whose processes keep the user's home directory, where
    /// the service manager reads its jobs. Only the supervisor case
    /// takes one, on a GitHub-hosted runner that is thrown away.
    pub fn create_keeping_user_home(
        paths: &RunPaths,
        round_root: &Path,
        label: &str,
        log_dir: &Path,
    ) -> Result<Self, Failure> {
        Self::create_in(paths, round_root, label, log_dir, true, None)
    }

    fn create_in(
        paths: &RunPaths,
        round_root: &Path,
        label: &str,
        log_dir: &Path,
        keep_user_home: bool,
        drive_place: Option<&DrivePlace>,
    ) -> Result<Self, Failure> {
        let root = round_root.join(label);
        let sandbox = Sandbox::create(&root)?;
        let sandbox = if keep_user_home {
            sandbox.keeping_user_home()
        } else {
            sandbox
        };
        let mut home = sandbox.home("primary")?;
        // A folder on a disk needs no secret: the daemon gets a store
        // that holds none. A folder in Google Drive gets a store in the
        // memory of this process, for the sign-in of the test account.
        // Neither reaches a keychain or a secret program of the person.
        let (drive, secrets) = match drive_place {
            Some(place) => {
                let run_id = vapor_e2e::runner::new_run_id("perf");
                let drive = DriveCloud::start(&place.repo_root, &root, &run_id, &place.prefix)?;
                let secrets = vapor_e2e::secret_agent::SandboxSecrets::start()?;
                home.extra_env.insert(
                    constants::env::VAPOR_SECRETS_COMMAND.to_string(),
                    secrets.command()?,
                );
                home.cloud = PathBuf::from(&drive.cloud_root);
                (Some(drive), Some(secrets))
            }
            None => {
                home.extra_env.insert(
                    constants::env::VAPOR_SECRETS_COMMAND.to_string(),
                    vapor_e2e::secret_agent::NO_STORE.to_string(),
                );
                (None, None)
            }
        };
        let throttle = ThrottleScript::new(&root.join("throttle-inputs.json"));
        throttle.set(Station::Idle)?;
        home.extra_env.insert(
            constants::env::VAPOR_THROTTLE_INPUTS.to_string(),
            throttle.env_value(),
        );
        home.extra_env.insert(
            constants::env::VAPOR_LOG_LEVEL.to_string(),
            "info".to_string(),
        );
        let cli = Cli::new(&paths.cli_bin, &home);
        if drive.is_some() {
            cli.config_set(constants::config::KEY_PROVIDER, constants::provider::GDRIVE)?;
        }
        cli.config_set("localRoot", &home.local.to_string_lossy())?;
        cli.config_set("cloudRoot", &home.cloud.to_string_lossy())?;
        if let (Some(drive), Some(secrets)) = (&drive, &secrets) {
            let document = drive.sign_in_document()?;
            drive.watch_sign_in(&document)?;
            crate::driver::sign_in(&cli, &home, secrets, &document)?;
        }
        Ok(Self {
            paths: paths.clone(),
            label: label.to_string(),
            round_root: round_root.to_path_buf(),
            log_dir: log_dir.to_path_buf(),
            root,
            db: StateDb::at(&home.state_db()),
            home,
            cli,
            throttle,
            daemon: None,
            host: HostControls::default(),
            drive,
            secrets,
            daemon_rate_limited: 0,
        })
    }

    /// Ends the folder in Google Drive of a bench that has one: it goes
    /// to the trash, or stays for a person to look at with `keep`. Then
    /// fails when a secret of the run is in a file of the sandbox or in
    /// a kept daemon log; such a file is removed.
    pub fn end_drive(&mut self, keep: bool) -> Result<(), Failure> {
        let Some(drive) = &self.drive else {
            return Ok(());
        };
        // The daemon refreshed its access token on its own; the search
        // looks for the one that its store holds now too.
        if let Some(document) = self
            .secrets
            .as_ref()
            .and_then(|store| store.the_one_value())
        {
            drive.watch_sign_in(&document)?;
        }
        let ended = drive.finish(keep);
        let leaks = drive.leaks(&[&self.root, &self.log_dir]);
        for leak in &leaks {
            let _ = fs::remove_file(&leak.path);
        }
        if let Some(leak) = leaks.first() {
            return Err(Failure::new(format!(
                "{} file(s) held a secret of the run and were removed; the first held {}",
                leaks.len(),
                leak.what
            )));
        }
        ended
    }

    /// Another sandbox next to this one, for a sample that needs a
    /// daemon that never ran.
    pub fn sibling(&self, label: &str) -> Result<Bench, Failure> {
        Bench::create(&self.paths, &self.round_root, label, &self.log_dir)
    }

    /// Stops the daemon and keeps its log next to the report, where it
    /// outlives the sandbox: a figure over its budget is read against
    /// the log of the daemon that gave it. Returns the host controls.
    pub fn finish(&mut self) -> Result<HostControls, Failure> {
        let stopped = self.stop();
        let log = self.home.daemon_log();
        if log.is_file() {
            fs::create_dir_all(&self.log_dir)?;
            fs::copy(&log, self.log_dir.join(format!("{}.log", self.label)))?;
        }
        stopped.map(|()| std::mem::take(&mut self.host))
    }

    /// Ends a sandbox that a case made for one sample, and removes it.
    pub fn discard(mut self) -> Result<HostControls, Failure> {
        let controls = self.finish()?;
        vapor_e2e::sandbox::remove_tree(&self.root)?;
        Ok(controls)
    }

    pub fn local(&self) -> PathBuf {
        self.home.local.clone()
    }

    pub fn cloud(&self) -> PathBuf {
        self.home.cloud.clone()
    }

    /// Where a large file is written before a rename puts it into the
    /// cloud folder: on the same volume, outside both roots. A cloud
    /// shows an object when it is complete, and so does this.
    pub fn staging(&self, name: &str) -> PathBuf {
        self.root.join("staging").join(name)
    }

    /// The folder a change is made in, then the folder it must reach.
    pub fn roots(&self, dir: Dir) -> (PathBuf, PathBuf) {
        match dir {
            Dir::Up => (self.local(), self.cloud()),
            Dir::Down => (self.cloud(), self.local()),
        }
    }

    // ----- the daemon -----

    /// Starts `vapord`, the binary a user gets, and returns the moment
    /// of the start.
    pub fn start(&mut self) -> Result<Instant, Failure> {
        let started = Instant::now();
        self.daemon = Some(Reaped::new(Daemon::spawn(
            DaemonKind::Vapord,
            &self.paths.cli_bin,
            &self.paths.vapord_bin,
            &self.home,
            &self.root,
        )?));
        Ok(started)
    }

    pub fn start_running(&mut self) -> Result<(), Failure> {
        self.start()?;
        self.wait_running()
    }

    pub fn wait_running(&self) -> Result<(), Failure> {
        self.cli
            .wait_run_state(constants::run_state::RUNNING, STARTUP_TIMEOUT)
    }

    pub fn stop(&mut self) -> Result<(), Failure> {
        self.read_rate_limited();
        if let Some(mut daemon) = self.daemon.take() {
            daemon.terminate(SHUTDOWN_GRACE)?;
        }
        Ok(())
    }

    pub fn kill(&mut self) -> Result<(), Failure> {
        self.read_rate_limited();
        if let Some(mut daemon) = self.daemon.take() {
            daemon.kill()?;
        }
        Ok(())
    }

    /// On Google Drive, adds the rate-limited answers of the daemon that
    /// runs, from its status, before it stops. It reads nothing while a
    /// case holds `drive`: a case that restarts the daemon must read the
    /// count before the restart.
    fn read_rate_limited(&mut self) {
        if self.drive.is_none() || self.pid().is_none() {
            return;
        }
        if let Some(status) = self.cli.status() {
            self.daemon_rate_limited += status
                .profiles
                .iter()
                .flat_map(|profile| &profile.requests)
                .map(|count| count.rate_limited)
                .sum::<u64>();
        }
    }

    /// On Google Drive, the rate-limited answers of the daemons of this
    /// bench and of the harness so far.
    pub fn rate_limited(&self) -> Option<RateLimited> {
        let drive = self.drive.as_ref()?;
        Some(RateLimited {
            daemon: self.daemon_rate_limited,
            harness: drive
                .request_counts()
                .iter()
                .map(|count| count.rate_limited)
                .sum(),
        })
    }

    pub fn pid(&mut self) -> Option<u32> {
        let daemon = self.daemon.as_mut()?;
        daemon.is_alive().then(|| daemon.pid())
    }

    /// The CPU time that the daemon used so far, and when it was read.
    pub fn daemon_cpu(&mut self) -> Result<CpuReading, Failure> {
        let pid = self
            .pid()
            .ok_or_else(|| Failure::new("no daemon runs to read its CPU time"))?;
        let usage = process_usage(pid)
            .ok_or_else(|| Failure::new("this host gives no CPU time for the daemon's process"))?;
        Ok(CpuReading {
            at: Instant::now(),
            cpu: usage.cpu,
        })
    }

    /// The next daemon reads the throttle inputs of the host, as an
    /// installed daemon does.
    pub fn read_host_inputs(&mut self) {
        self.home.extra_env.insert(
            constants::env::VAPOR_THROTTLE_INPUTS.to_string(),
            constants::engine::THROTTLE_INPUTS_HOST.to_string(),
        );
    }

    /// Writes the throttle inputs of `station`. The daemon reads them
    /// at its next sample.
    pub fn set_station(&self, station: Station) -> Result<(), Failure> {
        self.throttle.set(station)
    }

    /// Sets the inputs of `station` and waits for the daemon to report
    /// the throttle state `state`.
    pub fn station(&self, station: Station, state: &str) -> Result<(), Failure> {
        self.set_station(station)?;
        wait::wait_until(
            Duration::from_secs(90),
            &format!("the daemon to report the throttle state {state}"),
            || {
                self.cli
                    .status()
                    .is_some_and(|status| status.throttle.state == state)
            },
        )
    }

    // ----- the clock -----

    /// The seconds from `from` until `done` holds. Fails when that
    /// takes longer than [`SAMPLE_TIMEOUT`].
    pub fn until(
        &mut self,
        from: Instant,
        what: &str,
        mut done: impl FnMut() -> bool,
    ) -> Result<f64, Failure> {
        loop {
            if done() {
                return Ok(from.elapsed().as_secs_f64());
            }
            if from.elapsed() >= SAMPLE_TIMEOUT {
                let daemon = if self.pid().is_some() {
                    "runs"
                } else {
                    "does not run"
                };
                return Err(Failure::new(format!(
                    "{what}: not within {} s (the daemon {daemon}, {} intent(s) queued)",
                    SAMPLE_TIMEOUT.as_secs(),
                    self.db.pending_intents().unwrap_or(-1)
                )));
            }
            self.host.nap();
        }
    }

    /// Waits `length` between two samples, and takes one reading of the
    /// drive.
    pub fn pause(&mut self, length: Duration) -> Result<(), Failure> {
        let until = Instant::now() + length;
        while Instant::now() < until {
            self.host.nap();
        }
        let probes = self.root.join("probes");
        self.host.flush_probe(&probes)
    }

    /// Measures the sequential write rate of the disk, next to a sample.
    pub fn disk_write_rate(&mut self) -> Result<f64, Failure> {
        let probes = self.root.join("probes");
        fs::create_dir_all(&probes)?;
        self.host.disk_write_probe(&probes)
    }

    /// Measures the rate at which the disk takes small files, next to a
    /// sample.
    pub fn file_create_rate(&mut self) -> Result<f64, Failure> {
        let probes = self.root.join("probes");
        fs::create_dir_all(&probes)?;
        self.host.file_create_probe(&probes)
    }

    /// Waits until the daemon has nothing left to do: the queue is
    /// empty and nothing joined it for three seconds. Then takes one
    /// reading of the drive.
    pub fn settle(&mut self, timeout: Duration) -> Result<(), Failure> {
        let deadline = Instant::now() + timeout;
        loop {
            while !self.db.queue_drained() {
                if Instant::now() >= deadline {
                    return Err(Failure::new(format!(
                        "the daemon did not go quiet within {} s ({} intent(s) queued)",
                        timeout.as_secs(),
                        self.db.pending_intents().unwrap_or(-1)
                    )));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let high_water = self.db.enqueue_high_water();
            let quiet_until = Instant::now() + SETTLE_QUIET;
            let mut quiet = true;
            while Instant::now() < quiet_until {
                std::thread::sleep(Duration::from_millis(100));
                if self.db.enqueue_high_water() != high_water || !self.db.queue_drained() {
                    quiet = false;
                    break;
                }
            }
            if quiet {
                let probes = self.root.join("probes");
                return self.host.flush_probe(&probes);
            }
        }
    }

    /// Fails unless both folders hold the same files. A figure of a run
    /// that lost or kept a file apart is no figure.
    pub fn same_trees(&self) -> Result<(), Failure> {
        let oracle = TreeOracle::new(&OracleOptions {
            extra_ignore_rules: Vec::new(),
            compare_mode: false,
        })?;
        let report = oracle.compare(&self.home.local, &self.home.cloud)?;
        if report.is_clean() {
            Ok(())
        } else {
            Err(Failure::new(report.summary(8)))
        }
    }

    /// Reads the CPU and the memory of the daemon each second for
    /// `window`. `each` runs after every reading with the seconds so
    /// far.
    pub fn watch(
        &mut self,
        window: Duration,
        mut each: impl FnMut(&Bench, f64),
    ) -> Result<Watch, Failure> {
        let pid = self
            .pid()
            .ok_or_else(|| Failure::new("no daemon runs to watch"))?;
        let usage = |pid: u32| {
            process_usage(pid)
                .ok_or_else(|| Failure::new("this host gives no CPU time for the daemon's process"))
        };
        let started = Instant::now();
        let first: ProcessUsage = usage(pid)?;
        let mut previous = (started, first);
        let rss = |pid: u32| {
            rss_bytes(pid)
                .ok_or_else(|| Failure::new("this host gives no resident memory for the daemon"))
        };
        let mut watch = Watch {
            rss_first_bytes: rss(pid)?,
            ..Watch::default()
        };
        while started.elapsed() < window {
            std::thread::sleep(Duration::from_secs(1));
            let now = Instant::now();
            let current = usage(pid)?;
            let wall = now.duration_since(previous.0).as_secs_f64();
            watch
                .cpu_percent
                .push(current.cpu.saturating_sub(previous.1.cpu).as_secs_f64() / wall * 100.0);
            if let (Some(now_bytes), Some(then_bytes)) = (current.disk_bytes, previous.1.disk_bytes)
            {
                watch
                    .disk_kib_per_second
                    .push(now_bytes.saturating_sub(then_bytes) as f64 / wall / 1024.0);
            }
            previous = (now, current);
            each(self, started.elapsed().as_secs_f64());
        }
        watch.cpu_avg_percent = previous.1.cpu.saturating_sub(first.cpu).as_secs_f64()
            / previous.0.duration_since(started).as_secs_f64()
            * 100.0;
        watch.rss_last_bytes = rss(pid)?;
        Ok(watch)
    }
}

/// The CPU time of the daemon at one moment.
#[derive(Clone, Copy, Debug)]
pub struct CpuReading {
    at: Instant,
    cpu: Duration,
}

impl CpuReading {
    /// The CPU that the daemon used from `earlier` to this reading, in
    /// percent of the whole host: the unit of `resourceLimits.cpuPercent`.
    pub fn share_of_host_since(&self, earlier: &CpuReading) -> f64 {
        let capacity = self.at.duration_since(earlier.at).as_secs_f64() * super::host_cpus() as f64;
        if capacity <= 0.0 {
            return 0.0;
        }
        self.cpu.saturating_sub(earlier.cpu).as_secs_f64() / capacity * 100.0
    }
}

/// A flush of the drive before a probe starts its clock: the drive then
/// writes out what earlier writes left in its own cache, so the probe
/// does not pay for the case before it.
fn drain_the_drive(dir: &Path) -> Result<(), Failure> {
    let path = dir.join("drain.bin");
    fs::write(&path, b"drain")?;
    fs::File::open(&path)?.sync_all()?;
    fs::remove_file(&path)?;
    Ok(())
}

/// Resident memory of `pid`, from `ps`.
pub fn rss_bytes(pid: u32) -> Option<u64> {
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "rss="])
        .output()
        .ok()?;
    let kib: u64 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .ok()?;
    Some(kib * 1024)
}

// ----- files -----

pub fn write_file(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)?;
    Ok(())
}

/// Moves a complete file from its staging place to `path`.
pub fn put_in_place(staged: &Path, path: &Path) -> Result<(), Failure> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(staged, path)?;
    Ok(())
}

/// `size` bytes that begin with `tag`, so each sample writes content
/// no other sample wrote.
pub fn payload(tag: &str, size: usize) -> Vec<u8> {
    let line = format!("{tag}\n").into_bytes();
    line.iter().copied().cycle().take(size).collect()
}

/// Whether the file at `path` holds exactly `bytes`.
pub fn holds(path: &Path, bytes: &[u8]) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.len() == bytes.len() as u64)
        && fs::read(path).is_ok_and(|found| found == bytes)
}

/// The files under `dir`, without the names Vapor keeps for itself. A
/// transfer writes under a temporary name and renames, so a file that
/// counts is complete.
pub fn count_files(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| {
            let name = entry.file_name();
            if vapor_providers::filesystem::is_internal_file_name(&name.to_string_lossy()) {
                return 0;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => count_files(&entry.path()),
                Ok(kind) if kind.is_file() => 1,
                _ => 0,
            }
        })
        .sum()
}

const LARGE_BLOCK: usize = 1024 * 1024;

/// Writes `mebibytes` of bytes that do not repeat, and returns the last
/// block, which tells this file from any other.
pub fn write_large(path: &Path, seed: u64, mebibytes: usize) -> Result<Vec<u8>, Failure> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut rng = Rng::new(seed);
    let mut file = fs::File::create(path)?;
    let mut block = vec![0u8; LARGE_BLOCK];
    for _ in 0..mebibytes {
        for chunk in block.as_chunks_mut::<8>().0 {
            *chunk = rng.next_u64().to_le_bytes();
        }
        file.write_all(&block)?;
    }
    Ok(block)
}

/// Whether the file at `path` has `mebibytes` of content that ends
/// with `last_block`.
pub fn is_large(path: &Path, mebibytes: usize, last_block: &[u8]) -> bool {
    let size = (mebibytes * LARGE_BLOCK) as u64;
    if !fs::metadata(path).is_ok_and(|metadata| metadata.len() == size) {
        return false;
    }
    let read_tail = || -> std::io::Result<Vec<u8>> {
        let mut file = fs::File::open(path)?;
        file.seek(SeekFrom::Start(size - last_block.len() as u64))?;
        let mut tail = vec![0u8; last_block.len()];
        file.read_exact(&mut tail)?;
        Ok(tail)
    };
    read_tail().is_ok_and(|tail| tail == last_block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_count_leaves_out_the_names_vapor_keeps_for_itself() {
        let dir = tempfile::TempDir::new().expect("dir");
        let root = dir.path();
        write_file(&root.join("a.txt"), b"a").expect("write");
        write_file(&root.join("sub/b.txt"), b"b").expect("write");
        // A transfer that is not complete, and Vapor's own folder.
        write_file(
            &root.join(format!("sub/{}op", constants::provider::TEMP_FILE_PREFIX)),
            b"half",
        )
        .expect("write");
        write_file(&root.join(".vapor/cloud-trash/old.txt"), b"old").expect("write");
        assert_eq!(count_files(root), 2);
        assert_eq!(count_files(&root.join("missing")), 0);
    }

    #[test]
    fn a_large_file_is_told_by_its_size_and_its_last_block() {
        let dir = tempfile::TempDir::new().expect("dir");
        let path = dir.path().join("large.bin");
        let last = write_large(&path, 7, 2).expect("write");
        assert!(is_large(&path, 2, &last));
        let other = write_large(&dir.path().join("other.bin"), 8, 2).expect("write");
        assert!(!is_large(&path, 2, &other), "another file of the same size");
        assert!(!is_large(&path, 3, &last), "another size");
    }

    #[test]
    fn a_payload_has_its_size_and_holds_tells_content_apart() {
        let dir = tempfile::TempDir::new().expect("dir");
        let path = dir.path().join("f.ts");
        let bytes = payload("sample 3", 300);
        assert_eq!(bytes.len(), 300);
        write_file(&path, &bytes).expect("write");
        assert!(holds(&path, &bytes));
        assert!(!holds(&path, &payload("sample 4", 300)));
        assert!(!holds(&dir.path().join("missing.ts"), &bytes));
    }
}
