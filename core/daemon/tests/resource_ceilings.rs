//! The resource ceilings in the daemon as it is composed: one profile,
//! a budget, a workload, an idle-boost setting, and the place a lowered
//! value is written. Each test reads what the daemon then holds to (the
//! published ceilings, the throttle state, the worker caps, the cache
//! trim) and checks that the work still reaches the cloud.
//!
//! The inputs are scripted, the clock and the idle signal are manual,
//! and the transfers run inline, so a run is the same on every host.
//! The local folder has no watcher: the files are written before the
//! start and the scan of the start finds them. The cloud folder's own
//! watcher sees only Vapor's uploads, so an event of it that comes late
//! adds a planning pass and changes no result.
//!
//! Which cells of the cross-product run, and why the others repeat
//! them: `docs/performance/acceptance-budgets-and-benchmark-harness.md`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use vapor_daemon::clock::{Clock, ManualClock};
use vapor_daemon::metrics::MetricsSampler;
use vapor_daemon::multi_runtime::MultiProfileRuntime;
use vapor_daemon::path_filter::EventPathFilterOptions;
use vapor_daemon::profiles::resolve_profiles;
use vapor_daemon::resource_budget::EffectiveBudgetConfig;
use vapor_daemon::throttle::{ThrottleCaps, idle_concurrency};
use vapor_platform::ManualIdleNotifier;
use vapor_shared::config::{ProfileConfig, VaporConfig};
use vapor_shared::{ThrottleInputs, ThrottleState};

const GIB: u64 = 1024 * 1024 * 1024;
const DEVICE_MEMORY: u64 = 16 * GIB;
const PROFILE: &str = "only";
const TICK: Duration = Duration::from_secs(6);
/// Two minutes: past the 30 s ramp of idle boost, and past the one
/// worker a sample that the CPU regulator takes from an 8-wide tier.
const SETTLE_TICKS: usize = 20;
const CONVERGE_TICKS: usize = 400;
const IDLE_FOR_A_DAY: Duration = Duration::from_secs(86_400);

/// The host's readings: one sample, which holds until a test changes it.
struct Host(Mutex<ThrottleInputs>);

impl MetricsSampler for Host {
    fn sample(&self) -> ThrottleInputs {
        *self.0.lock().expect("host readings")
    }
}

#[derive(Clone, Copy, Debug)]
enum Budget {
    Default,
    Cpu5,
    Memory5,
}

#[derive(Clone, Copy, Debug)]
enum Workload {
    /// Nobody at the device for a day; the daemon uses 2% of the CPU
    /// and 1 GiB, which is under the default memory share (10%) and
    /// over a share of 5%.
    Idle,
    /// The user types: a lasting condition.
    Active,
    /// A burst of queued work on an idle device, from the first
    /// sample: the daemon's own CPU (20%) and memory (2.5 GiB) are over
    /// both base ceilings, while the rest of the device stays quiet
    /// (10%).
    Storm,
    /// The daemon works at 40% of the CPU, over the base ceiling and
    /// under the boosted one, while the rest of the device uses 5%.
    Heavy,
    /// Other programs use 25% of the CPU and the daemon its base
    /// ceiling of 15%; nobody is at the device.
    Shared,
    /// The daemon's own CPU (60%) is over even the boosted ceiling,
    /// while the rest of the device uses 5%.
    Overload,
}

/// Where the lowered value is written: for the whole daemon, or in the
/// one profile's override.
#[derive(Clone, Copy, Debug)]
enum Written {
    Global,
    Profile,
}

#[derive(Clone, Copy, Debug)]
struct Cell {
    budget: Budget,
    workload: Workload,
    boost: bool,
    written: Written,
}

impl Cell {
    fn global(budget: Budget, workload: Workload, boost: bool) -> Self {
        Self {
            budget,
            workload,
            boost,
            written: Written::Global,
        }
    }

    /// What the host reads at every sample. The system CPU counts the
    /// daemon's own.
    fn inputs(self) -> ThrottleInputs {
        let sample = |user_active, system_cpu, own_cpu, resident| ThrottleInputs {
            user_active,
            system_cpu_load_percent: system_cpu,
            vapor_cpu_load_percent: own_cpu,
            vapor_memory_bytes: Some(resident),
            device_memory_bytes: Some(DEVICE_MEMORY),
            ..ThrottleInputs::default()
        };
        match self.workload {
            Workload::Idle => sample(false, 10, 2, GIB),
            Workload::Active => sample(true, 10, 2, GIB),
            Workload::Storm => sample(false, 30, 20, 5 * GIB / 2),
            Workload::Heavy => sample(false, 45, 40, GIB),
            Workload::Shared => sample(false, 40, 15, GIB),
            Workload::Overload => sample(false, 65, 60, GIB),
        }
    }

    fn idle_for(self) -> Duration {
        match self.workload {
            Workload::Active => Duration::ZERO,
            _ => IDLE_FOR_A_DAY,
        }
    }

    fn file_count(self) -> usize {
        match self.workload {
            Workload::Storm => 120,
            _ => 4,
        }
    }

    fn config(self, local: &Path, cloud: &Path) -> VaporConfig {
        let mut config = VaporConfig::default();
        let mut profile = serde_json::json!({
            "id": PROFILE,
            "provider": "filesystem",
            "localRoot": local,
            "cloudRoot": cloud,
        });
        match self.written {
            Written::Global => {
                match self.budget {
                    Budget::Default => {}
                    Budget::Cpu5 => config.resource_limits.cpu_percent = 5,
                    Budget::Memory5 => config.resource_limits.memory_percent = 5,
                }
                config.idle_boost.enabled = self.boost;
            }
            Written::Profile => {
                match self.budget {
                    Budget::Default => {}
                    Budget::Cpu5 => {
                        profile["resourceLimits"] = serde_json::json!({"cpuPercent": 5})
                    }
                    Budget::Memory5 => {
                        profile["resourceLimits"] = serde_json::json!({"memoryPercent": 5});
                    }
                }
                if !self.boost {
                    profile["idleBoost"] = serde_json::json!({"enabled": false});
                }
            }
        }
        let profile: ProfileConfig = serde_json::from_value(profile).expect("profile");
        config.profiles = vec![profile];
        config
    }
}

/// What the daemon holds to once the workload has run for a while.
#[derive(Debug, PartialEq, Eq)]
struct Held {
    state: ThrottleState,
    reason: String,
    caps: ThrottleCaps,
    cpu_percent: u8,
    memory_percent: u8,
    bandwidth_percent: u8,
    boost: String,
    workers_taken: usize,
    caches_trimmed: bool,
}

struct Daemon {
    _temp: tempfile::TempDir,
    clock: Arc<ManualClock>,
    host: Arc<Host>,
    idle: Arc<ManualIdleNotifier>,
    multi: MultiProfileRuntime,
    local: PathBuf,
    cloud: PathBuf,
    files: Vec<PathBuf>,
    timeline_capacity: usize,
    cell: Cell,
}

impl Daemon {
    fn start(cell: Cell) -> Self {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let local = temp.path().join("local");
        let cloud = temp.path().join("cloud");
        std::fs::create_dir_all(&local).expect("local root");
        std::fs::create_dir_all(&cloud).expect("cloud root");
        let files: Vec<PathBuf> = (0..cell.file_count())
            .map(|index| PathBuf::from(format!("work/file-{index:03}.txt")))
            .collect();
        std::fs::create_dir_all(local.join("work")).expect("work folder");
        for file in &files {
            std::fs::write(
                local.join(file),
                format!("the content of {}", file.display()),
            )
            .expect("seed file");
        }

        let config = cell.config(&local, &cloud);
        let clock = Arc::new(ManualClock::at_now());
        let host = Arc::new(Host(Mutex::new(cell.inputs())));
        let idle = Arc::new(ManualIdleNotifier::new(cell.idle_for()));
        let mut multi = MultiProfileRuntime::start_with_state_root(
            resolve_profiles(&config),
            EventPathFilterOptions::from_config(&config),
            host.clone(),
            clock.clone(),
            vapor_shared::device_id::DeviceId::stored("ceilings"),
            false,
            Some(temp.path().join("state")),
            EffectiveBudgetConfig::resolve(&config),
        )
        .expect("daemon");
        multi.set_idle_notifier(idle.clone());
        let timeline_capacity = multi.timeline().max_entries();
        Self {
            _temp: temp,
            clock,
            host,
            idle,
            multi,
            local,
            cloud,
            files,
            timeline_capacity,
            cell,
        }
    }

    /// One tick. In no state, at no moment, does the daemon stop: a
    /// ceiling and a lasting condition slow sync down, and only
    /// critical thermal pressure, which no cell has, suspends it.
    fn tick(&mut self) {
        self.clock.advance(TICK);
        self.clock.advance_system(TICK);
        self.multi.tick_all(self.clock.now_system());
        let cell = self.cell;
        let runtime = self.multi.runtime_for(PROFILE).expect("profile");
        let state = runtime.app().snapshot().throttle_state;
        let caps = runtime.app().workgate_snapshot().caps;
        assert_ne!(state, ThrottleState::Suspended, "{cell:?}");
        assert!(
            caps.allow_uploads
                && caps.allow_downloads
                && caps.allow_hashing
                && caps.allow_reconcile
                && caps.upload_concurrency >= 1
                && caps.download_concurrency >= 1
                && caps.planner_workers >= 1,
            "{cell:?}: sync stopped: {caps:?}"
        );
    }

    fn settle(&mut self) -> Held {
        for _ in 0..SETTLE_TICKS {
            self.tick();
        }
        self.held()
    }

    /// The user comes back to the device: input now, and the host
    /// reads it.
    fn user_returns(&self) {
        self.idle.set(Duration::ZERO);
        self.host.0.lock().expect("host readings").user_active = true;
    }

    fn held(&mut self) -> Held {
        let caches_trimmed = self.multi.timeline().max_entries() < self.timeline_capacity;
        let runtime = self.multi.runtime_for(PROFILE).expect("profile");
        let resources = runtime.resources_status().expect("ceilings are published");
        let snapshot = runtime.app().snapshot();
        Held {
            state: snapshot.throttle_state,
            reason: snapshot.throttle_reason.clone(),
            caps: runtime.app().workgate_snapshot().caps,
            cpu_percent: resources.cpu.limit_percent,
            memory_percent: resources.memory.limit_percent,
            bandwidth_percent: resources.bandwidth.limit_percent,
            boost: resources.idle_boost.state,
            workers_taken: runtime.app().cpu_regulation_steps(),
            caches_trimmed,
        }
    }

    fn widest_cap(&mut self) -> usize {
        let runtime = self.multi.runtime_for(PROFILE).expect("profile");
        let caps = runtime.app().workgate_snapshot().caps;
        caps.planner_workers
            .max(caps.hash_workers)
            .max(caps.upload_concurrency)
            .max(caps.download_concurrency)
    }

    /// One tick in which the daemon's CPU follows its workers, at
    /// `cost` percent each, up to what the 5% of other load leaves.
    /// Gives the CPU that the host read.
    fn tick_at(&mut self, cost: f64) -> u8 {
        let own = (self.widest_cap() as f64 * cost).round().min(95.0) as u8;
        {
            let mut inputs = self.host.0.lock().expect("host readings");
            inputs.vapor_cpu_load_percent = own;
            inputs.system_cpu_load_percent = own + 5;
        }
        self.tick();
        own
    }

    /// Ticks under the same workload until every file is in the cloud
    /// with its content.
    fn converge(&mut self) {
        for _ in 0..CONVERGE_TICKS {
            if self
                .files
                .iter()
                .all(|file| self.cloud.join(file).is_file())
            {
                break;
            }
            self.tick();
        }
        for file in &self.files {
            assert_eq!(
                std::fs::read(self.cloud.join(file)).ok(),
                std::fs::read(self.local.join(file)).ok(),
                "{:?}: {} did not reach the cloud",
                self.cell,
                file.display()
            );
        }
    }
}

/// Settles a cell, checks that its work converges, and gives what the
/// daemon held to.
fn run(cell: Cell) -> Held {
    let mut daemon = Daemon::start(cell);
    let held = daemon.settle();
    daemon.converge();
    held
}

fn base_ceilings(held: &Held) -> (u8, u8, u8) {
    (
        held.cpu_percent,
        held.memory_percent,
        held.bandwidth_percent,
    )
}

#[test]
fn on_an_idle_device_boost_raises_every_ceiling_and_widens_the_idle_tier() {
    let held = run(Cell::global(Budget::Default, Workload::Idle, true));
    assert_eq!(held.boost, "active", "{held:?}");
    assert_eq!(base_ceilings(&held), (50, 20, 80), "{held:?}");
    assert_eq!(held.state, ThrottleState::Idle, "{held:?}");
    assert!(held.caps.planner_workers > idle_concurrency(), "{held:?}");
    assert!(
        held.caps.upload_concurrency > idle_concurrency(),
        "{held:?}"
    );
    assert!(!held.caches_trimmed, "{held:?}");
}

#[test]
fn with_boost_off_an_idle_device_keeps_the_base_ceilings_and_the_idle_tier() {
    let held = run(Cell::global(Budget::Default, Workload::Idle, false));
    assert_eq!(held.boost, "off", "{held:?}");
    assert_eq!(base_ceilings(&held), (15, 10, 25), "{held:?}");
    assert_eq!(held.state, ThrottleState::Idle, "{held:?}");
    assert_eq!(held.caps.planner_workers, idle_concurrency(), "{held:?}");
    assert_eq!(held.caps.upload_concurrency, idle_concurrency(), "{held:?}");
    assert_eq!(held.workers_taken, 0, "{held:?}");
    assert!(!held.caches_trimmed, "{held:?}");
}

#[test]
fn a_user_at_the_device_slows_sync_to_the_throttled_tier_and_keeps_boost_off() {
    let held = run(Cell::global(Budget::Default, Workload::Active, true));
    assert_eq!(held.state, ThrottleState::Throttled, "{held:?}");
    assert!(held.reason.contains("user activity"), "{held:?}");
    assert_eq!(held.boost, "off", "{held:?}");
    assert_eq!(base_ceilings(&held), (15, 10, 25), "{held:?}");
    assert!(
        held.caps.upload_concurrency < idle_concurrency(),
        "{held:?}"
    );
    assert!(held.caps.planner_workers < idle_concurrency(), "{held:?}");
}

#[test]
fn boost_holds_a_burst_under_its_raised_cpu_ceiling_with_no_worker_taken() {
    let held = run(Cell::global(Budget::Default, Workload::Storm, true));
    assert_eq!(held.boost, "active", "{held:?}");
    assert_eq!(held.cpu_percent, 50, "{held:?}");
    assert_eq!(held.state, ThrottleState::Idle, "{held:?}");
    assert_eq!(held.workers_taken, 0, "{held:?}");
    assert!(held.caps.planner_workers > idle_concurrency(), "{held:?}");
    // Early in the ramp the memory was over the share of that moment.
    // The boosted share is not twice the resident size, so the trim
    // holds.
    assert!(held.caches_trimmed, "{held:?}");
}

#[test]
fn without_boost_a_burst_over_its_cpu_ceiling_loses_workers_then_is_throttled_never_stopped() {
    let held = run(Cell::global(Budget::Default, Workload::Storm, false));
    assert_eq!(held.boost, "off", "{held:?}");
    assert_eq!(base_ceilings(&held), (15, 10, 25), "{held:?}");
    assert_eq!(held.state, ThrottleState::Throttled, "{held:?}");
    assert!(held.reason.contains("above its ceiling of 15%"), "{held:?}");
    assert!(held.workers_taken > 0, "{held:?}");
    assert!(
        held.caps.upload_concurrency < idle_concurrency(),
        "{held:?}"
    );
    assert!(held.caches_trimmed, "{held:?}");
}

#[test]
fn boost_lets_the_daemon_hold_its_raised_cpu_ceiling_with_no_flap() {
    let cell = Cell::global(Budget::Default, Workload::Heavy, true);
    let mut daemon = Daemon::start(cell);
    let settled = daemon.settle();
    assert_eq!(settled.boost, "active", "{settled:?}");
    // Every sample of a minute more: the daemon's own 40% never trips
    // the thresholds of how busy the device is, so neither the state
    // nor the ceiling moves.
    for _ in 0..SETTLE_TICKS {
        daemon.tick();
        let held = daemon.held();
        assert_eq!(held.state, ThrottleState::Idle, "{held:?}");
        assert_eq!(held.cpu_percent, 50, "{held:?}");
        assert_eq!(held.boost, "active", "{held:?}");
    }
    daemon.converge();
}

#[test]
fn other_load_under_its_threshold_leaves_the_idle_tier_and_the_daemon_held_at_its_ceiling() {
    let held = run(Cell::global(Budget::Default, Workload::Shared, false));
    assert_eq!(held.state, ThrottleState::Idle, "{held:?}");
    assert_eq!(held.reason, "idle, plugged in, and cool", "{held:?}");
    assert_eq!(base_ceilings(&held), (15, 10, 25), "{held:?}");
    assert_eq!(held.caps.upload_concurrency, idle_concurrency(), "{held:?}");
    assert_eq!(held.workers_taken, 0, "{held:?}");
}

#[test]
fn over_its_boosted_ceiling_the_daemon_is_throttled_at_that_ceiling_and_boost_stays() {
    let held = run(Cell::global(Budget::Default, Workload::Overload, true));
    assert_eq!(held.state, ThrottleState::Throttled, "{held:?}");
    assert_eq!(
        held.reason, "Vapor CPU load is 60%, above its ceiling of 50%",
        "{held:?}"
    );
    assert_eq!(held.boost, "active", "{held:?}");
    assert_eq!(base_ceilings(&held), (50, 20, 80), "{held:?}");
}

/// A daemon that holds its boosted ceiling with the widest tier of
/// this host.
fn boosted() -> Daemon {
    let mut daemon = Daemon::start(Cell::global(Budget::Default, Workload::Heavy, true));
    let held = daemon.settle();
    assert_eq!(held.state, ThrottleState::Idle, "{held:?}");
    assert_eq!(held.boost, "active", "{held:?}");
    assert_eq!(held.cpu_percent, 50, "{held:?}");
    daemon
}

#[test]
fn a_boosted_tier_over_its_ceiling_is_back_under_it_within_two_samples_and_stays() {
    let mut daemon = boosted();
    // The whole tier would take 90% of the CPU.
    let cost = 90.0 / daemon.widest_cap() as f64;
    let mut over = 0;
    while daemon.tick_at(cost) > 50 {
        over += 1;
        assert!(over <= 2, "{over} samples over the ceiling");
    }
    let mut caps = Vec::new();
    for _ in 0..SETTLE_TICKS {
        assert!(daemon.tick_at(cost) <= 50);
        caps.push(daemon.widest_cap());
        let held = daemon.held();
        assert_eq!(held.state, ThrottleState::Idle, "{held:?}");
        assert_eq!(held.boost, "active", "{held:?}");
    }
    let low = caps.iter().min().unwrap();
    let high = caps.iter().max().unwrap();
    assert!(high - low <= 1, "the cap swings from {low} to {high}");
    daemon.converge();
}

#[test]
fn a_saturated_cpu_halves_a_boosted_tier_each_sample_down_to_one_worker() {
    let mut daemon = boosted();
    let widest = daemon.widest_cap();
    let halvings = usize::BITS - (widest - 1).leading_zeros();
    // One worker alone is over the ceiling, so the whole device is
    // busy and the reading hides how far over the work is.
    let mut samples = 0;
    while daemon.widest_cap() > 1 {
        daemon.tick_at(60.0);
        samples += 1;
        assert!(
            samples <= halvings as usize,
            "{samples} samples from {widest} workers"
        );
    }
    daemon.tick_at(60.0);
    let held = daemon.held();
    assert_eq!(held.state, ThrottleState::Throttled, "{held:?}");
    assert_eq!(
        held.reason, "Vapor CPU load is 60%, above its ceiling of 50%",
        "{held:?}"
    );
    assert_eq!(held.boost, "active", "{held:?}");
    daemon.converge();
}

#[test]
fn when_the_user_comes_back_the_boosted_ceilings_snap_to_base_in_the_same_tick() {
    let cell = Cell::global(Budget::Default, Workload::Overload, true);
    let mut daemon = Daemon::start(cell);
    let boosted = daemon.settle();
    assert_eq!(boosted.state, ThrottleState::Throttled, "{boosted:?}");
    assert_eq!(boosted.boost, "active", "{boosted:?}");

    // The state was `Throttled` already, for the daemon's own CPU; the
    // host leaves idle all the same.
    daemon.user_returns();
    daemon.tick();
    let held = daemon.held();
    assert_eq!(held.boost, "off", "{held:?}");
    assert_eq!(base_ceilings(&held), (15, 10, 25), "{held:?}");
    assert_eq!(held.state, ThrottleState::Throttled, "{held:?}");
}

#[test]
fn a_cpu_ceiling_of_five_narrows_the_idle_tier_without_a_throttle() {
    let held = run(Cell::global(Budget::Cpu5, Workload::Idle, false));
    assert_eq!(base_ceilings(&held), (5, 10, 25), "{held:?}");
    assert_eq!(held.state, ThrottleState::Idle, "{held:?}");
    assert!(held.caps.planner_workers < idle_concurrency(), "{held:?}");
    assert!(
        held.caps.upload_concurrency < idle_concurrency(),
        "{held:?}"
    );
    assert_eq!(held.workers_taken, 0, "{held:?}");
}

#[test]
fn a_cpu_ceiling_of_five_is_the_one_a_burst_is_throttled_at() {
    let held = run(Cell::global(Budget::Cpu5, Workload::Storm, false));
    assert_eq!(held.cpu_percent, 5, "{held:?}");
    assert_eq!(held.state, ThrottleState::Throttled, "{held:?}");
    assert!(held.reason.contains("above its ceiling of 5%"), "{held:?}");
}

#[test]
fn a_memory_ceiling_of_five_trims_the_caches_at_a_size_the_default_keeps_and_throttles_nothing() {
    let held = run(Cell::global(Budget::Memory5, Workload::Idle, false));
    assert_eq!(base_ceilings(&held), (15, 5, 25), "{held:?}");
    assert!(held.caches_trimmed, "{held:?}");
    assert_eq!(held.state, ThrottleState::Idle, "{held:?}");
    assert_eq!(held.caps.upload_concurrency, idle_concurrency(), "{held:?}");
}

#[test]
fn boost_raises_the_memory_ceiling_and_the_trimmed_caches_come_back() {
    let held = run(Cell::global(Budget::Memory5, Workload::Idle, true));
    assert_eq!(held.boost, "active", "{held:?}");
    assert_eq!(held.memory_percent, 20, "{held:?}");
    assert!(!held.caches_trimmed, "{held:?}");
}

/// A profile only lowers, into one budget for the daemon: a value
/// lowered in the profile holds as the same value written for the
/// daemon does, in the cells where that value changes what is held.
#[test]
fn a_value_lowered_in_a_profile_holds_as_if_it_were_written_for_the_daemon() {
    for (budget, boost) in [
        (Budget::Cpu5, false),
        (Budget::Memory5, false),
        (Budget::Default, false),
    ] {
        let global = Cell::global(budget, Workload::Idle, boost);
        let in_profile = Cell {
            written: Written::Profile,
            ..global
        };
        assert_eq!(run(in_profile), run(global), "{in_profile:?}");
    }
}
