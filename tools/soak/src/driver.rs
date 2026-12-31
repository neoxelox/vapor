//! The soak loop: provision, seed, then cycle through phases until the
//! planned duration elapses. Every phase writes on one side (or both,
//! on disjoint paths), waits for the daemon to go quiet, and asks the
//! model whether both trees hold what they must. Faults fire between
//! operations or around a phase. The first violation freezes the run
//! unless told otherwise.

mod cut_moves;
mod rounds;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use vapor_e2e::cli::Cli;
use vapor_e2e::daemon::{Daemon, DaemonKind, Signal};
use vapor_e2e::db::StateDb;
use vapor_e2e::diskimage::{DiskImage, ImageFs};
use vapor_e2e::host::{Host, Need, Provider};
use vapor_e2e::logs;
use vapor_e2e::oracle::{FileFacts, OracleOptions, TreeOracle};
use vapor_e2e::runner::{self, RunPaths};
use vapor_e2e::sandbox::{Home, Sandbox};
use vapor_e2e::scenario::{SHUTDOWN_GRACE, STARTUP_TIMEOUT};
use vapor_e2e::wait;
use vapor_shared::logging::rotated_path;

use crate::Failure;
use crate::drive::{DriveCloud, Outcome};
use crate::faults::{FaultKind, FaultPlan};
use crate::health::{HealthMonitor, MemoryVerdict};
use crate::model::{Expected, Model, SyncMode, Violation, directories_of};
use crate::proxy::CutProxy;
use crate::reaper::Reaped;
use crate::report::{
    Attempts, DriveRecord, FaultRecord, NetworkCutRecord, PhaseRecord, PhaseRequests, Report,
    RunState, SloChecks, Status, StormRecord, StormSummary, unix_now, write_text,
};
use crate::request_minutes::{self, Read, RequestMinute, RequestMinutes};
use crate::rng::Rng;
use crate::throttle_file::{Station, ThrottleScript};
use crate::workload::{
    LoadShape, NotApplied, Op, Side, SizeClass, Storm, apply, content_for, plan_storm, sha256_hex,
    size_for, storm_write,
};

pub use rounds::{RoundRecord, summary as summary_of_rounds, too_many_beside};

/// Daemon warnings a soak expects to see; anything else is listed in
/// the report for a human to triage (never a violation by itself).
const EXPECTED_WARNINGS: &[&str] = &[
    "Resolved concurrent divergence by keeping both versions",
    "Remote changed since last sync; preserving it over a local deletion",
    "A one-way mode needs the user's confirmation",
    "Sync root is missing",
    "Cloud root",
    "Configuration keys changed",
    "collides with a differently-cased local file",
    "differ only by case",
    "Reconcile found a file/directory type mismatch",
    "Remote changes cursor expired",
    "Cleared startup reconstruction barrier",
    "Recorded filesystem watcher error",
    "Emitting a watch event optimistically",
    // The throttle walk drives the daemon into Suspended on purpose.
    "Updated throttle state",
];

/// RSS budget from the performance SLO doc (SLO-3, storm scenario).
const RSS_BUDGET_BYTES: u64 = 350 * 1024 * 1024;
/// CPU average budget under active load (SLO-2).
const CPU_BUDGET_PERCENT: f64 = 5.0;
/// How long the daemon gets to apply a change of `vapor.json`. It looks
/// at the file each second.
const CONFIG_APPLIES_WITHIN: Duration = Duration::from_secs(30);
/// The line of the daemon for a change that it applied.
const CONFIG_APPLIED_LINE: &str = "Applied a live configuration change";
/// How long the driver waits after an operation that Google Drive
/// refused as busy at every try, and how many such waits a run takes.
/// One more stops the run: the account is too busy for a verdict.
const BUSY_PAUSE: Duration = Duration::from_secs(60);
const BUSY_PAUSES: u32 = 3;
/// The shortest and the longest cut of the network.
const SHORTEST_CUT_SECONDS: u64 = 60;
const LONGEST_CUT_SECONDS: u64 = 300;
/// SLO-4: in the tenth minute after the route comes back, less than 5 %
/// of the attempts of the daemon fail.
const RECOVERY_MINUTES: u64 = 10;
const FAILED_ATTEMPTS_BUDGET: f64 = 0.05;

/// A cut of the route between the daemon and Google Drive.
struct Cut {
    began: Instant,
    began_ms: u64,
    hold: Duration,
    /// When the route came back, in Unix milliseconds.
    ended_ms: Option<u64>,
    /// The tunnels that the proxy had refused before the cut.
    refused_before: u64,
    record: NetworkCutRecord,
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThrottleMode {
    Static,
    Walk,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub repo_root: PathBuf,
    pub seed: u64,
    pub duration: Duration,
    pub mode: SyncMode,
    pub load: LoadShape,
    pub faults: FaultPlan,
    pub throttle: ThrottleMode,
    pub daemon_kind: DaemonKind,
    pub skip_build: bool,
    /// Build and run the release profile of the product binaries.
    pub release: bool,
    pub keep: bool,
    pub continue_on_violation: bool,
    pub status_interval: Duration,
    /// Mount the cloud root on a throwaway disk image of this size.
    pub cloud_image_mb: Option<u32>,
    pub cloud_image_fs: ImageFs,
    /// Mount the local root on a throwaway disk image of this size.
    pub local_image_mb: Option<u32>,
    pub local_image_fs: ImageFs,
    /// Longest a phase may take to converge.
    pub converge_deadline: Duration,
    /// How many full cycles of churn phases the run has to end, or rounds with
    /// the `person` load. One with fewer is red: a machine that is too slow
    /// checks less than the run is for.
    pub least_cycles: usize,
    /// The cloud root is a folder of the Google Drive test account,
    /// in a run folder whose name starts with this prefix.
    pub drive_prefix: Option<String>,
    /// Which rounds the `person` load runs.
    pub rounds: RoundPlan,
    /// Where the report of one of the people goes who work side by side. The
    /// process that started them reads it, also when a round was red.
    pub report_of_a_person: Option<PathBuf>,
}

/// The rounds of a `person` run. Its rounds have numbers from 1.
#[derive(Clone, Copy, Debug)]
pub struct RoundPlan {
    /// The first round of this process, and the step to its next one: people who
    /// work side by side share the numbers.
    pub share: (u64, u64),
    /// This round alone.
    pub only: Option<u64>,
    /// No round after this one.
    pub most: Option<u64>,
    /// Nobody works on the other device.
    pub one_device: bool,
}

/// The name of the load whose rounds [`crate::person`] draws.
pub const PERSON: &str = "person";

/// What one side may touch in a phase. Inside a phase a path has one
/// writer, and a folder operation writes every path under its folder.
#[derive(Clone, Copy, Debug)]
enum Scope<'a> {
    /// Every file and every folder: the phase has one writer.
    All,
    /// These files, in folders that the other side writes in too, so
    /// no folder is the side's alone.
    Files(&'a [String]),
    /// These files and the folders above them. The side owns whole
    /// top-level folders, so its folder operations and the files it
    /// makes stay out of the other side's folders.
    Folders(&'a [String]),
}

/// The longest wait of a storm for the transfers of its folder. A
/// compacted folder is scanned 1.5 s after its storm in `Idle` and 30 s
/// after it in the other throttle states; `Suspended` starts none.
const STORM_TRANSFER_WAIT: Duration = Duration::from_secs(45);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PhaseKind {
    Seed,
    LocalChurn,
    CloudChurn,
    BothChurn,
    Conflicts,
    Quiet,
}

impl PhaseKind {
    fn name(self) -> &'static str {
        match self {
            PhaseKind::Seed => "seed",
            PhaseKind::LocalChurn => "local-churn",
            PhaseKind::CloudChurn => "cloud-churn",
            PhaseKind::BothChurn => "both-churn",
            PhaseKind::Conflicts => "conflicts",
            PhaseKind::Quiet => "quiet",
        }
    }

    const CYCLE: &'static [PhaseKind] = &[
        PhaseKind::LocalChurn,
        PhaseKind::CloudChurn,
        PhaseKind::BothChurn,
        PhaseKind::Conflicts,
        PhaseKind::Quiet,
    ];
}

pub struct Driver {
    cfg: Config,
    rng: Rng,
    model: Model,
    paths: RunPaths,
    sandbox: Sandbox,
    home: Home,
    daemon: Option<Reaped>,
    /// The one-way mode of this run was confirmed to the daemon.
    one_way_confirmed: bool,
    cli: Cli,
    db: StateDb,
    health: HealthMonitor,
    /// The readings of the `quiet` phases alone, a second apart: what
    /// the daemon costs a device with nothing to sync.
    quiet_health: HealthMonitor,
    /// How the memory went, once the run is over.
    memory: MemoryVerdict,
    throttle: Option<ThrottleScript>,
    image: Option<DiskImage>,
    local_image: Option<DiskImage>,
    started: Instant,
    run_id: String,
    status_path: PathBuf,
    report_path: PathBuf,
    model_path: PathBuf,
    /// Append-only record of every operation, fault, and phase
    /// boundary, one JSON object per line, for triage.
    op_log: fs::File,
    last_status_write: Instant,
    last_health_sample: Instant,
    phases: Vec<PhaseRecord>,
    faults: Vec<FaultRecord>,
    violations: Vec<Violation>,
    daemon_errors: Vec<String>,
    /// The log files that the daemon set aside, kept for the whole run.
    set_aside_logs: SetAsideLogs,
    warnings_seen: std::collections::BTreeSet<String>,
    /// From when to when the driver held the cloud volume full, in
    /// Unix ms: from the fill to the end of the phase. The last span is
    /// open while its phase runs.
    full_cloud_spans: Vec<(u64, Option<u64>)>,
    ops_done: u64,
    /// The operations that applied, by side and kind.
    op_counts: std::collections::BTreeMap<String, u64>,
    storms: Vec<StormRecord>,
    /// The rounds of the `person` load.
    rounds: Vec<RoundRecord>,
    cycles_done: usize,
    /// Where the throttle walk holds the inputs now.
    throttle_station: Option<Station>,
    crashes: u32,
    /// How often the daemon was gone and no fault had ended it.
    ended_by_itself: u32,
    /// The `config-reload` faults whose two changes the daemon applied.
    config_reloads_applied: u64,
    phase_index: usize,
    phase_name: String,
    last_verdict: Option<String>,
    state: RunState,
    message: String,
    /// Set while the cloud root is parked so the workload never writes
    /// into a directory that does not exist.
    cloud_parked: Option<PathBuf>,
    /// The cloud root's permissions before the permissions fault took
    /// them away; `Some` while the root is unreadable.
    cloud_locked_mode: Option<u32>,
    /// The disk-full fault ended and the daemon may hold uploads until
    /// this instant. A full cloud makes an upload wait one retry
    /// interval, and the run state is `error` with a reason that says
    /// so until the uploads that waited went through
    /// (`docs/architecture/data-flow.md`, "What stops a whole
    /// profile"). That is the product working as documented, not a
    /// daemon to give up on.
    cloud_full_hold_until: Option<Instant>,
    /// The cloud side in Google Drive, when the run has one.
    drive: Option<DriveCloud>,
    /// The secret store of the sandbox, which holds the sign-in of
    /// the test account for the daemon. Alive while the run is.
    _secrets: Option<vapor_e2e::secret_agent::SandboxSecrets>,
    busy_pauses: u32,
    /// The proxy that carries the route of the daemon to Google Drive,
    /// when the run cuts that route.
    proxy: Option<CutProxy>,
    /// Each cut of the route; the last one is in effect while it has no
    /// end.
    cuts: Vec<Cut>,
    /// On Google Drive, the requests of the phase minute by minute.
    request_minutes: RequestMinutes,
    /// When the last read of the requests ran, in Unix milliseconds.
    request_read_ms: u64,
    /// The daemon is stopped by a signal: a read of its status would
    /// wait for the timeout of the command.
    daemon_frozen: bool,
}

/// How the daemon's run reason starts while uploads wait for room in
/// the cloud.
const UPLOADS_WAIT_REASON: &str = "uploads wait";

/// Most starts take less than half a second, also with eleven cells next to each
/// other on one Mac.
const SLOW_START: Duration = Duration::from_secs(5);

impl Driver {
    /// Provisions the sandbox and starts the daemon. Nothing is written
    /// to the trees yet.
    /// The host needs this cell cannot do without, each unmet one
    /// named: the daemon's native watcher for the OS, Unix signals for
    /// the crash and freeze faults, a disk image for the disk-full
    /// fault. A runner that lacks one skips the cell by name, the way
    /// the e2e harness skips a scenario, instead of failing it.
    pub fn host_blockers(cfg: &Config) -> Vec<String> {
        let root = runner::e2e_root(&cfg.repo_root);
        let _ = fs::create_dir_all(&root);
        let host = Host::detect(&root, false, Provider::Filesystem);
        let mut needs = vec![Need::NativeWatcher];
        if cfg.drive_prefix.is_some() {
            needs.push(Need::SecretStore);
        }
        if [
            FaultKind::Crash,
            FaultKind::CrashMidTransfer,
            FaultKind::Freeze,
            FaultKind::CloudRootPermissions,
        ]
        .into_iter()
        .any(|kind| cfg.faults.has(kind))
        {
            needs.push(Need::Unix);
        }
        if cfg.cloud_image_mb.is_some() || cfg.local_image_mb.is_some() {
            needs.push(Need::DiskImage);
        }
        needs
            .into_iter()
            .filter_map(|need| {
                let reason = host.check(need).err()?;
                Some(if need == Need::DiskImage {
                    format!("{reason}. The soak workflow runs a cell with a disk image, on a GitHub-hosted runner")
                } else {
                    reason
                })
            })
            .collect()
    }

    pub fn provision(mut cfg: Config) -> Result<Self, Failure> {
        // A load with few operations in a phase would fire no per-op
        // fault in a whole run. Its chance rises so that about one
        // fires in each churn phase.
        cfg.faults.per_op_percent = cfg
            .faults
            .per_op_percent
            .max(100 / Self::base_ops(&cfg.load.name) as u64);
        if !cfg.skip_build {
            runner::build_product_profile(&cfg.repo_root, cfg.release)?;
        }
        let paths = runner::product_paths_profile(&cfg.repo_root, cfg.daemon_kind, cfg.release)?;
        let run_id = runner::new_run_id("soak");
        let root = runner::e2e_root(&cfg.repo_root).join(&run_id);
        let sandbox = Sandbox::create(&root)?;
        runner::refuse_built_in_oauth_client(&paths.cli_bin, &root)?;
        let _host = Host::detect(&root, false, Provider::Filesystem);
        let mut home = sandbox.home("primary")?;
        let drive = match &cfg.drive_prefix {
            Some(prefix) => Some(DriveCloud::start(&cfg.repo_root, &root, &run_id, prefix)?),
            None => None,
        };
        // A soak on a disk needs no secret: the daemon gets a store that
        // holds none. A soak on Google Drive gives it a store in the
        // memory of this process, for the sign-in of the test account.
        // Neither reaches a keychain or a secret program of the person.
        let secrets = match &drive {
            Some(drive) => {
                let secrets = vapor_e2e::secret_agent::SandboxSecrets::start()?;
                home.extra_env.insert(
                    vapor_shared::constants::env::VAPOR_SECRETS_COMMAND.to_string(),
                    secrets.command()?,
                );
                home.cloud = PathBuf::from(&drive.cloud_root);
                Some(secrets)
            }
            None => {
                home.extra_env.insert(
                    vapor_shared::constants::env::VAPOR_SECRETS_COMMAND.to_string(),
                    vapor_e2e::secret_agent::NO_STORE.to_string(),
                );
                None
            }
        };

        let proxy = match &drive {
            Some(_) if cfg.faults.has(FaultKind::NetworkCut) || cfg.load.name == PERSON => {
                Some(CutProxy::start(crate::proxy::is_google_api)?)
            }
            _ => None,
        };

        let image = match cfg.cloud_image_mb {
            Some(size_mb) => {
                let image = DiskImage::create(&root, "cloud-volume", size_mb, cfg.cloud_image_fs)?;
                home.cloud = image.mount_point.join("Vapor");
                Some(image)
            }
            None => None,
        };
        // In a folder of the volume, so the volume's own trash folder is
        // not part of the tree that the oracle reads.
        let local_image = match cfg.local_image_mb {
            Some(size_mb) => {
                let image = DiskImage::create(&root, "local-volume", size_mb, cfg.local_image_fs)?;
                home.local = image.mount_point.join("local");
                fs::create_dir_all(&home.local)?;
                Some(image)
            }
            None => None,
        };
        let throttle = match cfg.throttle {
            ThrottleMode::Static => None,
            ThrottleMode::Walk => {
                let script = ThrottleScript::new(&root.join("throttle-inputs.json"));
                script.set(Station::Idle)?;
                home.extra_env.insert(
                    vapor_shared::constants::env::VAPOR_THROTTLE_INPUTS.to_string(),
                    script.env_value(),
                );
                Some(script)
            }
        };
        let cli = Cli::new(&paths.cli_bin, &home);
        if drive.is_some() {
            cli.config_set(
                vapor_shared::constants::config::KEY_PROVIDER,
                vapor_shared::constants::provider::GDRIVE,
            )?;
        }
        cli.config_set("localRoot", &home.local.to_string_lossy())?;
        cli.config_set("cloudRoot", &home.cloud.to_string_lossy())?;
        cli.config_set("syncMode", cfg.mode.label())?;
        // Vapor does not make the folder that a mirror copies from. The
        // one on Google Drive is there already.
        match cfg.mode.authority() {
            Some(Side::Local) => fs::create_dir_all(&home.local)?,
            Some(Side::Cloud) if drive.is_none() => fs::create_dir_all(&home.cloud)?,
            _ => {}
        }
        if let (Some(drive), Some(secrets)) = (&drive, &secrets) {
            sign_in(&cli, &home, secrets, &drive.sign_in_document()?)?;
        }
        let db = StateDb::at(&home.state_db());
        let now = Instant::now();
        let status_path = root.join("soak-status.json");
        let report_path = root.join("soak-report.json");
        let model_path = root.join("model.json");
        let set_aside_logs = SetAsideLogs::new(root.join("daemon-logs"))?;
        let op_log = fs::File::options()
            .create(true)
            .append(true)
            .open(root.join("ops.jsonl"))?;
        let mut driver = Self {
            rng: Rng::new(cfg.seed),
            model: Model::new(cfg.seed, cfg.mode),
            cfg,
            paths,
            sandbox,
            home,
            daemon: None,
            one_way_confirmed: false,
            cli,
            db,
            health: HealthMonitor::new(),
            quiet_health: HealthMonitor::new(),
            memory: MemoryVerdict::default(),
            throttle,
            image,
            local_image,
            started: now,
            run_id,
            status_path,
            report_path,
            model_path,
            op_log,
            last_status_write: now - Duration::from_secs(3600),
            last_health_sample: now - Duration::from_secs(3600),
            phases: Vec::new(),
            faults: Vec::new(),
            violations: Vec::new(),
            daemon_errors: Vec::new(),
            set_aside_logs,
            warnings_seen: std::collections::BTreeSet::new(),
            full_cloud_spans: Vec::new(),
            ops_done: 0,
            op_counts: std::collections::BTreeMap::new(),
            storms: Vec::new(),
            rounds: Vec::new(),
            cycles_done: 0,
            throttle_station: None,
            crashes: 0,
            ended_by_itself: 0,
            config_reloads_applied: 0,
            phase_index: 0,
            phase_name: "provision".to_string(),
            last_verdict: None,
            state: RunState::Starting,
            message: "provisioning".to_string(),
            cloud_parked: None,
            cloud_locked_mode: None,
            cloud_full_hold_until: None,
            drive,
            _secrets: secrets,
            busy_pauses: 0,
            proxy,
            cuts: Vec::new(),
            request_minutes: RequestMinutes::default(),
            request_read_ms: 0,
            daemon_frozen: false,
        };
        driver.start_daemon()?;
        driver.state = RunState::Running;
        driver.write_status(true)?;
        println!(
            "[soak] run {}: sandbox {}",
            driver.run_id,
            driver.sandbox.root.display()
        );
        println!("[soak] status: {}", driver.status_path.display());
        Ok(driver)
    }

    pub fn sandbox_root(&self) -> &Path {
        &self.sandbox.root
    }

    // ----- daemon control -----

    fn start_daemon(&mut self) -> Result<(), Failure> {
        // The daemon alone goes through the proxy. A host that the
        // person lists as going around a proxy would go around this one.
        let daemon_env = match &self.proxy {
            Some(proxy) => vec![
                ("HTTPS_PROXY".to_string(), Some(proxy.url())),
                ("NO_PROXY".to_string(), None),
                ("no_proxy".to_string(), None),
            ],
            None => Vec::new(),
        };
        let daemon = Daemon::spawn_with_env(
            self.cfg.daemon_kind,
            &self.paths.cli_bin,
            &self.paths.vapord_bin,
            &self.home,
            &self.sandbox.root,
            &daemon_env,
        )?;
        self.daemon = Some(Reaped::new(daemon));
        self.health.reset_process();
        let began = Instant::now();
        self.confirm_one_way_mode()?;
        self.wait_started(STARTUP_TIMEOUT)?;
        // The limit grows with the runs on the host, and a slow start is worth
        // a look also when it is within it. The log of the daemon says which
        // step it waited for.
        if began.elapsed() > SLOW_START {
            let seconds = began.elapsed().as_secs_f64();
            self.note(format!("slow start: the daemon needed {seconds:.0} s"));
        }
        Ok(())
    }

    /// Waits for a daemon that just started, or that a fault just let
    /// go, to report the state the driver expects. A daemon started
    /// while the cloud root is parked or locked blocks (Error) until
    /// the root is usable again. One whose uploads found the cloud
    /// volume full says Error with the `uploads wait` reason, which a
    /// poll can meet before it ever sees `running`. One that starts
    /// while its route to Google Drive is cut waits for its cloud
    /// folder ([`Driver::waits_for_route`]).
    fn wait_started(&self, timeout: Duration) -> Result<(), Failure> {
        let expected = if self.cloud_unavailable() {
            "error"
        } else {
            "running"
        };
        wait::wait_until(
            timeout,
            &format!("the daemon to report run_state={expected}"),
            || {
                self.cli.status().is_some_and(|status| {
                    status.run.state == expected
                        || (self.uploads_may_wait()
                            && status.run.state == "error"
                            && status.run.reason.starts_with(UPLOADS_WAIT_REASON))
                        || self.waits_for_route(&status.run)
                })
            },
        )
    }

    /// The filler of the disk-full fault: on the volume of the cloud
    /// root and outside the root, because a full cloud volume is other
    /// people's data, which Vapor does not sync.
    fn filler_path(&self) -> Option<PathBuf> {
        self.image
            .as_ref()
            .map(|image| image.mount_point.join(".soak-filler.bin"))
    }

    /// The cloud volume is full now, or was until a moment ago.
    fn uploads_may_wait(&self) -> bool {
        self.filler_path().is_some_and(|filler| filler.exists())
            || self
                .cloud_full_hold_until
                .is_some_and(|until| Instant::now() < until)
    }

    /// A profile in a one-way mode holds until the user confirms the
    /// mode. The run chose the mode, so the driver says yes at the first
    /// start: the daemon remembers the answer for this mode and these two
    /// roots. The driver answers until the profile runs, because a yes can
    /// be refused.
    fn confirm_one_way_mode(&mut self) -> Result<(), Failure> {
        if self.cfg.mode.authority().is_none() || self.one_way_confirmed {
            return Ok(());
        }
        let started = Instant::now();
        let mut answered = false;
        loop {
            let open = self
                .cli
                .json(&["decisions", "list", "--json"])
                .ok()
                .and_then(|report| {
                    report["decisions"].as_array().and_then(|decisions| {
                        decisions
                            .iter()
                            .find(|decision| {
                                decision["kind"]
                                    == vapor_shared::constants::decision::KIND_ONE_WAY_MODE
                                    && decision["choice"].is_null()
                            })
                            .and_then(|decision| decision["id"].as_i64())
                    })
                });
            if let Some(id) = open {
                // A yes is refused when the daemon starts to use the
                // folder in that moment.
                let yes = self.cli.run(&[
                    "decisions",
                    "resolve",
                    &id.to_string(),
                    "--choose",
                    vapor_shared::constants::decision::OPTION_ENABLE,
                ])?;
                answered |= yes.success();
            } else if answered
                && self
                    .cli
                    .status()
                    .is_some_and(|status| status.run.state == "running")
            {
                self.one_way_confirmed = true;
                return Ok(());
            }
            if started.elapsed() > wait::scaled(STARTUP_TIMEOUT) {
                return Err(Failure::new(if answered {
                    "the profile does not run after its one-way mode was confirmed"
                } else {
                    "the daemon never asked to confirm the one-way mode"
                }));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The cloud root cannot take the driver's writes right now: parked
    /// away or stripped of its permissions by a phase fault.
    fn cloud_unavailable(&self) -> bool {
        self.cloud_parked.is_some() || self.cloud_locked_mode.is_some()
    }

    /// The route of the daemon to Google Drive is cut now. The driver
    /// keeps its own route: it is the other device, which works on.
    fn route_cut(&self) -> bool {
        self.cuts.last().is_some_and(|cut| cut.ended_ms.is_none())
    }

    /// The route came back lately. A daemon that started while it was
    /// cut checks its cloud folder again on the cadence of a root that
    /// is not ready, and says `starting` until then.
    fn route_came_back_lately(&self) -> bool {
        let cadence = vapor_shared::constants::engine::CLOUD_ROOT_ENSURE_RETRY_SECONDS
            + STARTUP_TIMEOUT.as_secs();
        self.cuts
            .last()
            .and_then(|cut| cut.ended_ms)
            .is_some_and(|ended| unix_ms() < ended + cadence * 1000)
    }

    /// A daemon that started while its route was cut says `starting`
    /// until a check of its cloud folder gets through after the cut. A
    /// cloud that cannot be reached is no error, and a daemon that lost
    /// its route while it ran keeps `running`.
    fn waits_for_route(&self, run: &vapor_ipc::StateReason) -> bool {
        (self.route_cut() || self.route_came_back_lately()) && run.state == "starting"
    }

    fn daemon_pid(&mut self) -> Option<u32> {
        let daemon = self.daemon.as_mut()?;
        daemon.is_alive().then(|| daemon.pid())
    }

    /// Keeps the daemon of a frozen run up after the driver ends, for
    /// triage against it. Its pid goes to `daemon.pid` in the sandbox,
    /// where `./scripts/clean.sh` finds it.
    fn leave_daemon_running(&mut self) -> bool {
        let Some(pid) = self.daemon_pid() else {
            return false;
        };
        if fs::write(self.sandbox.root.join("daemon.pid"), pid.to_string()).is_err() {
            return false;
        }
        if let Some(daemon) = self.daemon.take() {
            daemon.leave_running();
        }
        true
    }

    /// What the daemon does when the driver gives up. A wait that ended in
    /// vain can mean that the daemon ended, that it stands still, or that
    /// the driver looked in the wrong place.
    fn daemon_at_the_end(&mut self) -> String {
        let Some(daemon) = self.daemon.as_mut() else {
            return "the driver had started no daemon or had stopped it".to_string();
        };
        if let Some(status) = daemon.exit_status() {
            return format!("the daemon had ended ({status})");
        }
        let pid = daemon.pid();
        let threads = self.sandbox.root.join("daemon-threads.txt");
        let threads = match crate::health::save_threads(pid, &threads) {
            Ok(()) => "its threads are in daemon-threads.txt".to_string(),
            Err(error) => format!("its threads could not be read ({error})"),
        };
        let says = match self.cli.status() {
            Some(status) => format!("says {} ({})", status.run.state, status.run.reason),
            None => "does not answer `vapor status`".to_string(),
        };
        format!("the daemon runs (pid {pid}) and {says}; {threads}")
    }

    fn stop_daemon(&mut self) -> Result<(), Failure> {
        if let Some(mut daemon) = self.daemon.take() {
            daemon.terminate(SHUTDOWN_GRACE)?;
        }
        Ok(())
    }

    // ----- status and health -----

    fn write_status(&mut self, force: bool) -> Result<(), Failure> {
        if !force && self.last_status_write.elapsed() < self.cfg.status_interval {
            return Ok(());
        }
        if force || self.last_health_sample.elapsed() >= Duration::from_secs(10) {
            let with_files = self.health.samples.len().is_multiple_of(6);
            if let Some(pid) = self.daemon_pid() {
                self.health.sample(pid, with_files);
            }
            self.last_health_sample = Instant::now();
        }
        self.keep_set_aside_logs();
        if self.request_minutes.due(Instant::now())
            && let Some(read) = self.request_read()?
        {
            self.request_minutes.read(read);
        }
        let path = self.status_path.clone();
        let status = self.status();
        if self.write_scrubbed(&path, &status)? {
            let status = self.status();
            self.write_scrubbed(&path, &status)?;
        }
        self.last_status_write = Instant::now();
        Ok(())
    }

    /// Writes `value` as JSON to `path`. In Google Drive mode every
    /// secret of the test account goes out of the text first, and each
    /// one that was in it is a `secret-leak` violation, so the file never
    /// holds one. `true` when that added a violation: the caller writes
    /// the file again, with it.
    fn write_scrubbed<T: serde::Serialize>(
        &mut self,
        path: &Path,
        value: &T,
    ) -> Result<bool, Failure> {
        let text = serde_json::to_string_pretty(value)?;
        let text = self.scrubbed(text, &path.display().to_string());
        let added = self.violations.len();
        write_text(path, &text)?;
        Ok(self.violations.len() > added)
    }

    /// `text` with every secret of the test account replaced by a note.
    /// Each one that was in it is a `secret-leak` violation at `place`.
    fn scrubbed(&mut self, text: String, place: &str) -> String {
        let Some(drive) = &self.drive else {
            return text;
        };
        let (clean, kinds) = drive.scrub(&text);
        for what in kinds {
            let violation = Violation {
                kind: "secret-leak".to_string(),
                path: place.to_string(),
                detail: format!("would have held {what}; the driver left it out"),
            };
            if !self.violations.contains(&violation) {
                self.violations.push(violation);
            }
        }
        clean
    }

    fn status(&mut self) -> Status {
        Status {
            schema_version: 1,
            run_id: self.run_id.clone(),
            state: self.state,
            message: self.message.clone(),
            seed: self.cfg.seed,
            mode: self.cfg.mode.label().to_string(),
            load: self.cfg.load.name.clone(),
            faults: self
                .cfg
                .faults
                .kinds
                .iter()
                .map(|kind| kind.label().to_string())
                .collect(),
            throttle: match self.cfg.throttle {
                ThrottleMode::Static => "static".to_string(),
                ThrottleMode::Walk => "walk".to_string(),
            },
            provider: if self.drive.is_some() {
                vapor_shared::constants::provider::GDRIVE.to_string()
            } else {
                vapor_shared::constants::provider::FILESYSTEM.to_string()
            },
            sandbox: self.sandbox.root.display().to_string(),
            daemon: match self.cfg.daemon_kind {
                DaemonKind::CliRun => "vapor-run".to_string(),
                DaemonKind::Vapord => "vapord".to_string(),
            },
            daemon_pid: self.daemon_pid(),
            started_at_unix: unix_now().saturating_sub(self.started.elapsed().as_secs()),
            updated_at_unix: unix_now(),
            elapsed_seconds: self.started.elapsed().as_secs_f64(),
            planned_seconds: self.cfg.duration.as_secs_f64(),
            phase_index: self.phase_index,
            phase_name: self.phase_name.clone(),
            phases_done: self.phases.len(),
            cycles_done: self.cycles_done,
            ops_done: self.ops_done,
            files_live: self.model.live_files(),
            crashes: self.crashes,
            faults_injected: self.faults.len(),
            violations_total: self.violations.len(),
            storms: StormSummary::of(&self.storms),
            last_verdict: self.last_verdict.clone(),
            health_latest: self.health.samples.last().cloned(),
            health: self.health.summary(),
        }
    }

    fn write_report(&mut self) -> Result<(), Failure> {
        let path = self.report_path.clone();
        let report = self.report()?;
        if self.write_scrubbed(&path, &report)? {
            let report = self.report()?;
            self.write_scrubbed(&path, &report)?;
        }
        self.model.save(&self.model_path)?;
        Ok(())
    }

    fn report(&mut self) -> Result<Report, Failure> {
        let health = self.health.summary();
        let daemon_requests = self
            .drive
            .as_ref()
            .map(|_| crate::drive::daemon_requests(&self.home.daemon_log()))
            .transpose()?;
        let crash_phases_clean = self
            .phases
            .iter()
            .filter(|phase| phase.faults.iter().any(|f| f.starts_with("crash")))
            .all(|phase| phase.violations.is_empty());
        let report = Report {
            status: self.status(),
            phases: self.phases.clone(),
            faults: self.faults.clone(),
            config_reloads_applied: self.config_reloads_applied,
            violations: self.violations.clone(),
            quiet_health: self.quiet_health.summary(),
            slo: SloChecks {
                rss_p95_within_budget: health.rss_p95_bytes <= RSS_BUDGET_BYTES,
                rss_budget_bytes: RSS_BUDGET_BYTES,
                cpu_avg_within_budget: health.cpu_avg_percent <= CPU_BUDGET_PERCENT,
                cpu_budget_percent: CPU_BUDGET_PERCENT,
                memory: self.memory.clone(),
                crashes_recovered_without_loss: crash_phases_clean,
                every_phase_converged: !self
                    .violations
                    .iter()
                    .any(|violation| violation.kind == "no-convergence"),
                failed_attempts_recovered: {
                    let mut judged = self.cuts.iter().filter_map(|cut| cut.record.recovered);
                    judged
                        .next()
                        .map(|first| first && judged.all(|recovered| recovered))
                },
            },
            daemon_errors: self.daemon_errors.clone(),
            op_counts: self.op_counts.clone(),
            storms: self.storms.clone(),
            rounds: self.rounds.clone(),
            drive: self.drive.as_ref().zip(daemon_requests).map(
                |(drive, (daemon_requests, daemon_requests_complete))| {
                    let minutes = (self.started.elapsed().as_secs_f64() / 60.0).max(1.0 / 60.0);
                    DriveRecord {
                        folder: drive.folder().to_string(),
                        driver_requests: drive.requests(),
                        driver_requests_per_minute: drive.requests() as f64 / minutes,
                        daemon_requests,
                        daemon_requests_per_minute: daemon_requests as f64 / minutes,
                        daemon_requests_complete,
                        busy_pauses: self.busy_pauses,
                        network_cuts: self.cuts.iter().map(|cut| cut.record.clone()).collect(),
                    }
                },
            ),
        };
        Ok(report)
    }

    /// The line in the log says why a run with no other fault is red.
    fn judge_the_work(&mut self, done: usize, what: &str) {
        if let Some(violation) = too_little_work(self.cfg.least_cycles, done, what) {
            self.note(violation.detail.clone());
            self.violations.push(violation);
        }
    }

    fn note(&mut self, text: impl Into<String>) {
        self.message = self.scrubbed(text.into(), "the output of the driver");
        println!(
            "[soak] {:>7.1}s  {}",
            self.started.elapsed().as_secs_f64(),
            self.message
        );
        self.log_event(serde_json::json!({ "note": self.message }));
    }

    fn log_event(&mut self, mut event: serde_json::Value) {
        use std::io::Write;
        if let Some(object) = event.as_object_mut() {
            object.insert(
                "t".to_string(),
                serde_json::json!(self.started.elapsed().as_secs_f64()),
            );
            object.insert("phase".to_string(), serde_json::json!(self.phase_name));
        }
        let _ = writeln!(self.op_log, "{event}");
    }

    // ----- the run -----

    pub fn run(&mut self) -> Result<Report, Failure> {
        let result = self.run_phases();
        match &result {
            Ok(()) => {
                self.state = RunState::Finished;
                let storms = StormSummary::of(&self.storms);
                let rounds = (!self.rounds.is_empty()).then(|| summary_of_rounds(&self.rounds));
                let known = self.phases.iter().flat_map(|phase| &phase.known);
                let known: Vec<&str> = known.map(|one| one.path.as_str()).collect();
                let known = match known.len() {
                    0 => String::new(),
                    count => format!(
                        "; excused as known, files: {count} ({}): {}",
                        known.join(", "),
                        cut_moves::SAVE_IN_A_COPY
                    ),
                };
                self.message = rounds.unwrap_or_else(|| format!(
                    "finished: {} phases in {} cycles, {} ops, {} faults, {} storms ({} with a rewrite during a transfer), {} violations{known}",
                    self.phases.len(),
                    self.cycles_done,
                    self.ops_done,
                    self.faults.len(),
                    storms.storms,
                    storms.hit,
                    self.violations.len()
                ));
                let _ = self.stop_daemon();
            }
            Err(error) => {
                if self.state != RunState::Frozen {
                    self.state = RunState::Failed;
                    let daemon = self.daemon_at_the_end();
                    self.message = self.scrubbed(
                        format!("driver failed: {error}; {daemon}"),
                        "the output of the driver",
                    );
                    // The search below reads files that a daemon no
                    // longer writes.
                    let _ = self.stop_daemon();
                }
            }
        }
        self.remove_leaks(&[&self.sandbox.root.clone()]);
        // A secret that the report or the status file would hold is a
        // violation too, so both are written before the run is judged.
        self.write_report()?;
        self.write_status(true)?;
        let mut preserve = self.state != RunState::Finished
            || !self.violations.is_empty()
            || self.rounds.iter().any(|round| !round.beside.is_empty())
            || self.cfg.keep;
        if let Some(drive) = &self.drive {
            match drive.finish(preserve, !preserve) {
                Ok(()) => {}
                Err(error) => println!("[soak] {}", drive.scrub(&error.message).0),
            }
            match crate::drive::daemon_requests(&self.home.daemon_log()) {
                Ok((daemon, complete)) => println!(
                    "[soak] Google Drive: the driver sent {} requests, the daemon {}{daemon}",
                    drive.requests(),
                    if complete { "" } else { "at least " }
                ),
                Err(error) => {
                    println!("[soak] could not count the requests of the daemon: {error}")
                }
            }
            // The end of the run sent requests of its own: its log lines
            // get the last search.
            if self.remove_leaks(&[]) {
                self.write_report()?;
                self.write_status(true)?;
                preserve = true;
            }
        }
        if preserve {
            // A preserved sandbox keeps its trees: the volumes stay
            // mounted (`./scripts/clean.sh` detaches them).
            for image in [self.image.take(), self.local_image.take()]
                .into_iter()
                .flatten()
            {
                std::mem::forget(image);
            }
        }
        println!("[soak] {}", self.message);
        println!("[soak] report: {}", self.report_path.display());
        let report_text = fs::read_to_string(&self.report_path).unwrap_or_default();
        if let Some(kept) = &self.cfg.report_of_a_person {
            fs::copy(&self.report_path, kept)?;
        } else if !preserve {
            // The report outlives the sandbox it describes.
            let kept = runner::e2e_root(&self.cfg.repo_root).join("soak-last-report.json");
            // Runs side by side can end together, and each one keeps its report
            // here. The last one stays, and it is whole.
            let own = kept.with_extension(format!("{}.json", std::process::id()));
            fs::copy(&self.report_path, &own).and_then(|_| fs::rename(&own, &kept))?;
            println!("[soak] report kept at {}", kept.display());
        }
        if !preserve {
            self.image.take();
            self.local_image.take();
            let _ = vapor_e2e::sandbox::remove_tree(&self.sandbox.root);
        } else {
            let running = self.state == RunState::Frozen && self.leave_daemon_running();
            println!(
                "[soak] sandbox preserved at {} (daemon {})",
                self.sandbox.root.display(),
                if running {
                    "still running; ./scripts/clean.sh stops it"
                } else {
                    "stopped"
                }
            );
        }
        let report: Report = serde_json::from_str(&report_text)?;
        result.map(|()| report)
    }

    fn run_phases(&mut self) -> Result<(), Failure> {
        if self.cfg.load.name == PERSON {
            return self.run_rounds();
        }
        self.run_phases_until_the_end()?;
        self.judge_the_work(self.cycles_done, "full cycle(s) of phases");
        let unjudged: Vec<usize> = self
            .cuts
            .iter()
            .filter(|cut| cut.record.recovered.is_none())
            .map(|cut| cut.record.phase)
            .collect();
        for phase in &unjudged {
            self.note(format!(
                "network-cut: the run ended before minute {RECOVERY_MINUTES} after the cut of \
                 phase {phase}; SLO-4 is not judged for that cut"
            ));
        }
        if let Some(violation) =
            no_cut_judged(self.proxy.is_some(), self.cuts.len(), unjudged.len())
        {
            self.violations.push(violation);
        }
        let run = self.started.elapsed();
        self.memory = self.health.memory_verdict(
            run,
            operations_by_half(run, &self.cfg.load.name, self.drive.is_some(), &self.phases),
            self.crashes,
            self.ended_by_itself,
        );
        self.note(format!("memory: {}", self.memory));
        if matches!(self.memory, MemoryVerdict::Grew(_)) {
            self.violations.push(Violation {
                kind: "memory-growth".to_string(),
                path: String::new(),
                detail: self.memory.to_string(),
            });
        }
        Ok(())
    }

    fn run_phases_until_the_end(&mut self) -> Result<(), Failure> {
        self.run_phase(PhaseKind::Seed)?;
        let mut cycle = 0usize;
        while self.started.elapsed() < self.cfg.duration {
            let mut ran = 0;
            for kind in PhaseKind::CYCLE {
                if self.started.elapsed() >= self.cfg.duration {
                    break;
                }
                self.run_phase(*kind)?;
                ran += 1;
            }
            cycle += 1;
            // A cycle that the end of the run cut short does not count.
            if ran == PhaseKind::CYCLE.len() {
                self.cycles_done += 1;
                self.note(format!("cycle {cycle} complete"));
            } else {
                self.note(format!(
                    "cycle {cycle} cut short by the end of the run after {ran} phases"
                ));
            }
        }
        Ok(())
    }

    /// How long the daemon has nothing to do in a `quiet` phase. The perf
    /// gate judges what the daemon reads and writes there in its cell, with the
    /// `steady` load and the cloud folder on the disk. Some of it comes at the
    /// start of a minute, so that phase is longer than two minutes. A cell on
    /// Google Drive has no such figure, and it keeps the time for its work.
    fn quiet_time(load_name: &str, on_drive: bool) -> Duration {
        let judged = load_name == "steady" && !on_drive;
        Duration::from_secs(if judged { 125 } else { 20 })
    }

    /// The operations of one churn phase of this load.
    fn base_ops(load_name: &str) -> usize {
        match load_name {
            "bulk" => 1_500,
            "large" => 6,
            "trickle" => 40,
            _ => 120,
        }
    }

    fn ops_for(&self, kind: PhaseKind) -> usize {
        let base = Self::base_ops(&self.cfg.load.name);
        match kind {
            PhaseKind::Seed => base.max(20),
            PhaseKind::Quiet => 0,
            PhaseKind::Conflicts => (base / 10).clamp(2, 40),
            _ => base,
        }
    }

    fn run_phase(&mut self, kind: PhaseKind) -> Result<(), Failure> {
        self.phase_index += 1;
        self.phase_name = kind.name().to_string();
        let index = self.phase_index;
        let started = Instant::now();
        let began_ms = unix_ms();
        let mut faults_this_phase = Vec::new();
        // A violation with no path, other than one about the daemon log,
        // means that the trees did not converge or were not compared.
        // Any other violation is about its own path.
        let last_violations = self.phases.last().map(|phase| phase.violations.as_slice());
        let converged = last_violations.unwrap_or_default().iter().all(|violation| {
            !violation.path.is_empty()
                || matches!(
                    violation.kind.as_str(),
                    "daemon-error" | "network-cut-unseen" | "failed-attempts"
                )
        });
        let unsynced = last_violations
            .unwrap_or_default()
            .iter()
            .filter(|violation| !violation.path.is_empty())
            .map(|violation| violation.path.clone())
            .collect();
        self.model.begin_phase(converged, unsynced);
        self.note(format!("phase {index} {} starting", kind.name()));

        // Phase-level faults.
        let mut phase_faults = Vec::new();
        for fault in self.cfg.faults.kinds.clone() {
            let fires = match fault {
                _ if fault.is_per_op() => false,
                FaultKind::NetworkCut => self.cut_fires(kind),
                _ => self.rng.chance(35),
            };
            if fires {
                phase_faults.push(fault);
            }
        }
        for fault in &phase_faults {
            self.begin_phase_fault(*fault, &mut faults_this_phase)?;
        }

        let ops = self.ops_for(kind);
        let ops_done_before = self.ops_done;
        let readings_before = self.health.samples.len();
        let requests_before = self.requests_so_far()?;
        if let Some(read) = self.request_read()? {
            self.request_minutes.begin_phase(read);
        }
        match kind {
            PhaseKind::Seed => {
                let seeding = self.cfg.load.seeding();
                let shape = std::mem::replace(&mut self.cfg.load, seeding);
                let result = self.churn(Side::Local, ops, false, &mut faults_this_phase);
                self.cfg.load = shape;
                result?;
            }
            PhaseKind::LocalChurn => self.churn(Side::Local, ops, true, &mut faults_this_phase)?,
            PhaseKind::CloudChurn => self.churn(Side::Cloud, ops, true, &mut faults_this_phase)?,
            PhaseKind::BothChurn => {
                // Disjoint halves of the owned set, interleaved: every
                // other file, so both sides write in the same folders,
                // or whole top-level folders, so each side can rename,
                // move, and remove folders of its own. Split file by
                // file, a folder operation or a subtree removal would
                // take the other side's files with it, so both sides
                // work file by file.
                let by_folder = self.cfg.load.moves_folders() && self.rng.chance(50);
                let shape = self.cfg.load.clone();
                if !by_folder {
                    self.cfg.load.delete_tree = 0;
                    self.cfg.load.rename_dir = 0;
                    self.cfg.load.case_rename_dir = 0;
                    self.cfg.load.move_dir = 0;
                }
                let owned = self.model.owned_paths();
                let (local_half, cloud_half) = if by_folder {
                    split_by_top_folder(owned)
                } else {
                    split_by_file(owned)
                };
                self.note(format!(
                    "both-churn: split {}",
                    if by_folder {
                        "by top-level folder"
                    } else {
                        "file by file"
                    }
                ));
                // A storm makes or takes a folder, which only a side
                // that owns whole folders may do.
                let storm_at = (by_folder && self.cfg.load.storm_files > 0 && ops > 0)
                    .then(|| self.rng.below_usize(ops));
                let result = (|| -> Result<(), Failure> {
                    for step in 0..ops {
                        let (side, subset) = if step.is_multiple_of(2) {
                            (Side::Local, &local_half)
                        } else {
                            (Side::Cloud, &cloud_half)
                        };
                        let scope = if by_folder {
                            Scope::Folders(subset)
                        } else {
                            Scope::Files(subset)
                        };
                        if storm_at == Some(step) {
                            self.storm(side, scope, &mut faults_this_phase)?;
                        }
                        self.one_op(side, scope, &mut faults_this_phase)?;
                    }
                    Ok(())
                })();
                self.cfg.load = shape;
                result?;
            }
            PhaseKind::Conflicts => self.conflicts(ops)?,
            PhaseKind::Quiet => {
                // Each window starts from a reading of its own, so what
                // the daemon did before the window is in no rate.
                self.quiet_health.reset_process();
                let until =
                    Instant::now() + Self::quiet_time(&self.cfg.load.name, self.drive.is_some());
                while Instant::now() < until {
                    if let Some(pid) = self.daemon_pid() {
                        self.quiet_health.sample(pid, false);
                    }
                    self.write_status(false)?;
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }

        for fault in &phase_faults {
            self.end_phase_fault(*fault)?;
        }

        // Quiescence, then the oracle.
        let converge_started = Instant::now();
        let converged = self.converge();
        let converge_seconds = converge_started.elapsed().as_secs_f64();
        let mut violations = match converged {
            Ok(()) => Vec::new(),
            Err(error) => vec![Violation {
                kind: "no-convergence".to_string(),
                path: String::new(),
                detail: error.message,
            }],
        };
        let mut came_back = Vec::new();
        let checked = match self.drive.as_mut() {
            Some(drive) => drive.check(&self.model, &self.home.local),
            None => self
                .model
                .check_and_list(&self.home.local, &self.home.cloud),
        };
        match checked {
            Ok((found, listed)) => {
                violations.extend(found);
                came_back = listed;
            }
            Err(error) => violations.push(Violation {
                kind: "oracle-error".to_string(),
                path: String::new(),
                detail: error.message,
            }),
        }
        let known = self.excuse_saves_in_a_copy(&mut violations, began_ms);
        let (errors, unexpected) = self.scan_daemon_log();
        if let Some((_, end @ None)) = self.full_cloud_spans.last_mut() {
            *end = Some(unix_ms());
        }
        for line in errors {
            if !self.daemon_errors.contains(&line) {
                self.daemon_errors.push(line.clone());
                violations.push(Violation {
                    kind: "daemon-error".to_string(),
                    path: String::new(),
                    detail: line,
                });
            }
        }
        violations.extend(self.judge_cuts()?);
        let drive_minutes = match self.request_read()? {
            Some(read) => self.request_minutes.end_phase(read),
            None => Vec::new(),
        };
        violations.extend(request_minutes::violations(&drive_minutes));
        self.note_busiest_minutes(&drive_minutes);

        for entry in &came_back {
            self.log_event(serde_json::json!({
                "came_back": entry.path, "reason": entry.reason,
                "removed_by": { "side": entry.side.label(), "op": entry.op },
            }));
        }
        if !came_back.is_empty() {
            self.note(format!(
                "{} removed path(s) came back by right; the phase report lists them",
                came_back.len()
            ));
        }

        // Adopt what the daemon legitimately created (conflict copies,
        // restored files) so later phases can touch them.
        if violations.is_empty() {
            let oracle = TreeOracle::new(&OracleOptions {
                extra_ignore_rules: Vec::new(),
                compare_mode: cfg!(unix),
            })?;
            let (local_tree, _) = oracle.snapshot(&self.home.local)?;
            self.model.absorb_conflicts(&local_tree);
            self.model.adopt_known_content(&local_tree);
            self.model.settle_removals(&local_tree);
            self.model.forget_the_texts_before();
        }

        let seconds = started.elapsed().as_secs_f64();
        let drive_requests = match (requests_before, self.requests_so_far()?) {
            (Some((driver_before, daemon_before)), Some((driver, daemon))) => {
                let driver = driver.saturating_sub(driver_before);
                let daemon = daemon.saturating_sub(daemon_before);
                Some(PhaseRequests {
                    driver,
                    daemon,
                    per_minute: (driver + daemon) as f64 / (seconds / 60.0).max(1.0 / 60.0),
                })
            }
            _ => None,
        };
        let readings = &self.health.samples[readings_before..];
        let record = PhaseRecord {
            index,
            name: kind.name().to_string(),
            rss_max_bytes: readings.iter().map(|reading| reading.rss_bytes).max(),
            rss_end_bytes: readings.last().map(|reading| reading.rss_bytes),
            threads_end: readings.last().map(|reading| reading.threads),
            ops: (self.ops_done - ops_done_before) as usize,
            seconds,
            converge_seconds,
            drive_requests,
            drive_minutes,
            violations: violations.clone(),
            known,
            came_back,
            faults: faults_this_phase,
            unexpected_warnings: unexpected,
        };
        self.last_verdict = Some(if violations.is_empty() {
            format!("phase {index} {} clean", kind.name())
        } else {
            format!(
                "phase {index} {}: {} violation(s)",
                kind.name(),
                violations.len()
            )
        });
        self.phases.push(record);
        self.violations.extend(violations.iter().cloned());
        self.model.save(&self.model_path)?;
        self.write_status(true)?;
        self.note(format!(
            "phase {index} {} done: {} ops, converged in {:.1}s, {} violation(s)",
            kind.name(),
            self.ops_done - ops_done_before,
            converge_seconds,
            violations.len()
        ));
        if !violations.is_empty() {
            for violation in &violations {
                println!(
                    "[soak]   {} {}: {}",
                    violation.kind, violation.path, violation.detail
                );
            }
            if !self.cfg.continue_on_violation {
                self.state = RunState::Frozen;
                self.message = format!(
                    "frozen after phase {index} {}: {} violation(s); daemon left running, sandbox preserved",
                    kind.name(),
                    violations.len()
                );
                return Err(Failure::new(self.message.clone()));
            }
        }
        Ok(())
    }

    /// Takes out of `violations` what a known fault of the product explains
    /// ([`cut_moves`]), and gives it back for the report. Without the whole log and both
    /// trees nothing is known, and each violation stays.
    fn excuse_saves_in_a_copy(
        &mut self,
        violations: &mut Vec<Violation>,
        began_ms: u64,
    ) -> Vec<Violation> {
        let can_be = self.drive.is_none() && self.cfg.mode == SyncMode::TwoWay;
        if !can_be || !violations.iter().any(|one| one.kind == "wrong-content") {
            return Vec::new();
        }
        let log = self.log_since(began_ms);
        if self.set_aside_logs.one_can_be_missing {
            return Vec::new();
        }
        let options = OracleOptions {
            extra_ignore_rules: Vec::new(),
            compare_mode: cfg!(unix),
        };
        let trees = TreeOracle::new(&options).and_then(|oracle| {
            let of = |root: &Path| oracle.snapshot(root).map(|(tree, _)| tree);
            Ok((of(&self.home.local)?, of(&self.home.cloud)?))
        });
        let (here, there) = match trees {
            Ok(trees) => trees,
            Err(error) => {
                self.note(format!("no look for a known fault: {error}"));
                return Vec::new();
            }
        };
        let known = cut_moves::excuse(&mut self.model, [&here, &there], violations, &log);
        for one in &known {
            self.note(format!(
                "known: {}: `{}`, {}",
                cut_moves::SAVE_IN_A_COPY,
                one.path,
                one.detail
            ));
        }
        known
    }

    // ----- workload -----

    /// The operations of a phase with one writer. With `storm`, one
    /// storm comes before the operation at a step that the seed picks.
    fn churn(
        &mut self,
        side: Side,
        ops: usize,
        storm: bool,
        faults: &mut Vec<String>,
    ) -> Result<(), Failure> {
        let storm_at =
            (storm && self.cfg.load.storm_files > 0 && ops > 0).then(|| self.rng.below_usize(ops));
        for step in 0..ops {
            if storm_at == Some(step) {
                self.storm(side, Scope::All, faults)?;
            }
            self.one_op(side, Scope::All, faults)?;
            if self.started.elapsed() >= self.cfg.duration + Duration::from_secs(60) {
                break;
            }
        }
        Ok(())
    }

    fn side_root(&self, side: Side) -> PathBuf {
        match side {
            Side::Local => self.home.local.clone(),
            Side::Cloud => self.home.cloud.clone(),
        }
    }

    /// The files that a side owns now: those of its scope that the
    /// model still holds.
    fn owned_in(&self, scope: Scope<'_>) -> Vec<String> {
        match scope {
            Scope::All => self.model.owned_paths(),
            Scope::Files(subset) | Scope::Folders(subset) => subset
                .iter()
                .filter(|path| self.model.files.contains_key(*path))
                .cloned()
                .collect(),
        }
    }

    fn one_op(
        &mut self,
        side: Side,
        scope: Scope<'_>,
        faults: &mut Vec<String>,
    ) -> Result<(), Failure> {
        if side == Side::Cloud && self.cloud_unavailable() {
            return Ok(());
        }
        let owned = self.owned_in(scope);
        let dirs = match scope {
            Scope::Folders(_) => directories_of(&owned),
            Scope::All | Scope::Files(_) => self.model.directories(),
        };
        let live = self.model.live_files();
        let op = crate::workload::next_op(&mut self.rng, &self.cfg.load, &owned, &dirs, live);
        let version = self.model.allocate_version();
        let size = match &op {
            Op::Create { size, .. } | Op::Overwrite { size, .. } => {
                size_for(*size, &self.cfg.load, &mut self.rng)
            }
            _ => 0,
        };
        let on_drive = match self.drive.as_mut() {
            Some(drive) if side == Side::Cloud => {
                Some(drive.apply(&op, self.cfg.seed, version, size)?)
            }
            _ => None,
        };
        let written = match on_drive {
            Some(outcome) => match outcome {
                Outcome::Applied(bytes) => {
                    bytes.map(|bytes| Expected::of(version, &bytes, false, side))
                }
                Outcome::NotApplied(error) => {
                    self.record_skipped(side, &op, version, error, Vec::new());
                    return Ok(());
                }
                Outcome::Busy(error) => {
                    self.record_skipped(side, &op, version, error, Vec::new());
                    return self.wait_out_a_busy_cloud();
                }
            },
            None => match self.apply_on_disk(side, &op, version, size)? {
                Some(written) => written,
                None => return Ok(()),
            },
        };
        self.log_event(serde_json::json!({
            "side": side.label(), "op": op, "version": version,
            "sha256": written.as_ref().map(|w| w.sha256.clone()),
            "size": written.as_ref().map(|w| w.size),
        }));
        self.model.record(side, &op, written);
        self.ops_done += 1;
        self.count_op(side, op.kind());
        if let Some(fault) = self.cfg.faults.pick_per_op(&mut self.rng) {
            self.inject_per_op(fault, side, scope, faults)?;
        }
        self.write_status(false)?;
        if self.cfg.load.op_interval_ms > 0 {
            std::thread::sleep(Duration::from_millis(self.cfg.load.op_interval_ms));
        }
        Ok(())
    }

    /// Applies `op` to the tree of `side` on this disk. `None` when it
    /// did not apply; else the facts of the file it wrote, if it wrote
    /// one.
    fn apply_on_disk(
        &mut self,
        side: Side,
        op: &Op,
        version: u64,
        size: u64,
    ) -> Result<Option<Option<Expected>>, Failure> {
        let root = self.side_root(side);
        fs::create_dir_all(&root)?;
        // What a subtree removal can remove, in case it stops part of
        // the way: only the files that were there before it.
        let under_tree: Vec<String> = match op {
            Op::DeleteTree { dir } => {
                let prefix = format!("{dir}/");
                self.model
                    .files
                    .keys()
                    .filter(|path| path.starts_with(&prefix))
                    .filter(|path| join_relative(&root, path).exists())
                    .cloned()
                    .collect()
            }
            _ => Vec::new(),
        };
        match apply(&root, op, self.cfg.seed, version, size) {
            Ok(_) => Ok(Some(self.facts_after(&root, op, version)?)),
            Err(error) => {
                // A subtree removal that stopped part of the way removed
                // the files that were there before and are not now.
                let went_away: Vec<String> = match op {
                    Op::DeleteTree { .. } => under_tree
                        .into_iter()
                        .filter(|path| !join_relative(&root, path).exists())
                        .collect(),
                    _ => Vec::new(),
                };
                self.record_skipped(side, op, version, error, went_away);
                Ok(None)
            }
        }
    }

    /// Records an operation that did not apply. The trees move
    /// underneath the generator (a delete the daemon applied, a rename
    /// in flight); an op that no longer applies is skipped, not a
    /// failure of the run.
    ///
    /// An operation that failed changed nothing, and the model must not
    /// say it did: a move the full disk refused leaves its file where
    /// it was, and a delete that found no file must not make the model
    /// forget a file the daemon lost. Two operations can fail after a
    /// part of their work. A restore that failed after its removal (a
    /// full disk) leaves a plain deletion, and `went_away` names the
    /// files that a subtree removal removed before it stopped.
    fn record_skipped(
        &mut self,
        side: Side,
        op: &Op,
        version: u64,
        error: NotApplied,
        mut went_away: Vec<String>,
    ) {
        self.note(format!(
            "skipped {} on {}: {}",
            op.kind(),
            side.label(),
            error.failure
        ));
        self.log_event(serde_json::json!({
            "side": side.label(), "op": op, "version": version,
            "skipped": error.failure.message,
        }));
        if let Op::Restore { path, .. } = op
            && error.removed_its_file
        {
            went_away.push(path.clone());
        }
        self.model.record_failed(side, &went_away);
    }

    /// Waits [`BUSY_PAUSE`] after an operation that Google Drive
    /// refused as busy at every try, and stops the run after
    /// [`BUSY_PAUSES`] such waits. A stop is no violation: the account
    /// was too busy for a verdict.
    fn wait_out_a_busy_cloud(&mut self) -> Result<(), Failure> {
        if self.busy_pauses >= BUSY_PAUSES {
            return Err(Failure::new(format!(
                "Google Drive refused operations as busy after {BUSY_PAUSES} pauses of {}s: the \
                 test account is too busy for a verdict (no violation)",
                BUSY_PAUSE.as_secs()
            )));
        }
        self.busy_pauses += 1;
        self.note(format!(
            "Google Drive refused an operation as busy at every try; pause {} of {BUSY_PAUSES}, {}s",
            self.busy_pauses,
            BUSY_PAUSE.as_secs()
        ));
        let until = Instant::now() + BUSY_PAUSE;
        while Instant::now() < until {
            self.write_status(false)?;
            std::thread::sleep(Duration::from_millis(500));
        }
        Ok(())
    }

    /// On Google Drive, the requests of the driver and of the daemon so
    /// far.
    fn requests_so_far(&self) -> Result<Option<(u64, u64)>, Failure> {
        let Some(drive) = &self.drive else {
            return Ok(None);
        };
        let (daemon, _) = crate::drive::daemon_requests(&self.home.daemon_log())?;
        Ok(Some((drive.requests(), daemon)))
    }

    /// On Google Drive, a read of the requests of the daemon, by kind,
    /// from its status, and of the driver.
    fn request_read(&mut self) -> Result<Option<Read>, Failure> {
        if self.drive.is_none() {
            return Ok(None);
        }
        let daemon = match self.daemon_pid() {
            Some(pid) if !self.daemon_frozen => match self.cli.status() {
                Some(status) => Some((pid, request_minutes::daemon_counts(&status)?)),
                None => None,
            },
            _ => None,
        };
        let previous_ms = std::mem::replace(&mut self.request_read_ms, unix_ms());
        let network_cut = self
            .cuts
            .iter()
            .any(|cut| cut.ended_ms.is_none_or(|ended| ended >= previous_ms));
        let driver = self
            .drive
            .as_ref()
            .map(DriveCloud::request_counts)
            .unwrap_or_default();
        Ok(Some(Read {
            at: Instant::now(),
            daemon,
            driver,
            network_cut,
        }))
    }

    /// Removes every file under `roots` that holds a secret of the
    /// test account, and makes each one a violation. `true` when one
    /// did.
    fn remove_leaks(&mut self, roots: &[&Path]) -> bool {
        let Some(drive) = &self.drive else {
            return false;
        };
        let mut roots = roots.to_vec();
        let harness = vapor_shared::runtime_paths::vapor_directory();
        roots.push(&harness);
        let leaks = drive.leaks(&roots);
        for leak in &leaks {
            let _ = fs::remove_file(&leak.path);
            self.violations.push(Violation {
                kind: "secret-leak".to_string(),
                path: leak.path.display().to_string(),
                detail: format!("held {}; the file was removed", leak.what),
            });
        }
        !leaks.is_empty()
    }

    fn count_op(&mut self, side: Side, kind: &str) {
        *self
            .op_counts
            .entry(format!("{} {kind}", side.label()))
            .or_default() += 1;
    }

    /// One storm on `side`: pass 0 makes or rewrites a folder of
    /// files at once, so the daemon takes the folder in as one scan.
    /// The driver waits until the transfers of that scan run (uploads
    /// in a local phase, downloads in a cloud phase), and then rewrites
    /// every file again, pass after pass, each time with the byte count
    /// it has. A rewrite that lands while the transfer of its file runs
    /// leaves a sync index row that vouches for no time of the file,
    /// and the scan after the storm must still carry the rewrite over.
    /// The seed draws the whole storm before it starts; only the moment
    /// of pass 1 waits on the daemon, and no draw depends on it. For
    /// the fault dice a storm is one operation: at most one fault
    /// fires, between two passes.
    fn storm(
        &mut self,
        side: Side,
        scope: Scope<'_>,
        faults: &mut Vec<String>,
    ) -> Result<(), Failure> {
        // A storm in Google Drive is more than a thousand uploads of the
        // other device, more than the shared test account takes.
        if side == Side::Cloud && (self.cloud_unavailable() || self.drive.is_some()) {
            return Ok(());
        }
        let owned = self.owned_in(scope);
        let storm = plan_storm(&mut self.rng, &self.cfg.load, &owned);
        let fault = self
            .cfg
            .faults
            .pick_per_op(&mut self.rng)
            .map(|fault| (fault, self.rng.below(u64::from(storm.passes)) as u32));
        self.note(format!(
            "storm on {}: {} files of {} ({}), {} more passes {} ms apart",
            side.label(),
            storm.files.len(),
            storm.dir,
            if storm.fresh() {
                "a new folder"
            } else {
                "a folder of the tree"
            },
            storm.passes,
            storm.gap_ms
        ));
        self.log_event(serde_json::json!({
            "side": side.label(), "storm": storm.dir, "files": storm.files.len(),
            "fresh": storm.fresh(), "passes": storm.passes, "gap_ms": storm.gap_ms,
            "fault": fault.map(|(fault, after)| format!("{} after pass {after}", fault.label())),
        }));
        self.count_op(side, "storm");
        let mut record = StormRecord {
            phase: self.phase_index,
            side: side.label().to_string(),
            dir: storm.dir.clone(),
            fresh: storm.fresh(),
            files: storm.files.len(),
            passes: storm.passes,
            passes_during_transfers: 0,
            transfers_stopped_by: None,
            fault: None,
        };
        let result = self.storm_passes(side, scope, &storm, fault, &mut record, faults);
        self.storms.push(record);
        result
    }

    fn storm_passes(
        &mut self,
        side: Side,
        scope: Scope<'_>,
        storm: &Storm,
        fault: Option<(FaultKind, u32)>,
        record: &mut StormRecord,
        faults: &mut Vec<String>,
    ) -> Result<(), Failure> {
        for pass in 0..=storm.passes {
            if pass == 1 {
                self.wait_for_storm_transfers(side, storm, record)?;
            }
            if self.storm_pass(side, storm, pass)? && pass > 0 {
                record.passes_during_transfers += 1;
            }
            if let Some((fault, after)) = fault
                && after == pass
            {
                self.inject_per_op(fault, side, scope, faults)?;
                record.fault = Some(format!("{} after pass {pass}", fault.label()));
            }
            if pass > 0 {
                std::thread::sleep(Duration::from_millis(storm.gap_ms));
            }
        }
        Ok(())
    }

    /// Waits, at most `STORM_TRANSFER_WAIT`, until the daemon has a
    /// transfer under the storm folder in work. Not while a fault
    /// stops every transfer: the passes then run at once, and the
    /// record says why no transfer could run.
    fn wait_for_storm_transfers(
        &mut self,
        side: Side,
        storm: &Storm,
        record: &mut StormRecord,
    ) -> Result<(), Failure> {
        if let Some(reason) = self.transfers_stopped() {
            record.transfers_stopped_by = Some(reason.clone());
            self.log_event(serde_json::json!({
                "side": side.label(), "storm": storm.dir, "transfers_stopped_by": reason,
            }));
            return Ok(());
        }
        let waited = Instant::now();
        let mut in_flight = 0;
        while waited.elapsed() < STORM_TRANSFER_WAIT {
            in_flight = self.transfers_in_flight(&storm.dir);
            if in_flight > 0 {
                break;
            }
            self.write_status(false)?;
            std::thread::sleep(Duration::from_millis(25));
        }
        self.log_event(serde_json::json!({
            "side": side.label(), "storm": storm.dir, "in_flight": in_flight,
            "waited_ms": waited.elapsed().as_millis() as u64,
        }));
        Ok(())
    }

    /// The fault of this moment that stops every transfer, if one does.
    fn transfers_stopped(&self) -> Option<String> {
        if self.route_cut() {
            return Some(FaultKind::NetworkCut.label().to_string());
        }
        if self.cloud_parked.is_some() {
            return Some(FaultKind::CloudRootVanish.label().to_string());
        }
        if self.cloud_locked_mode.is_some() {
            return Some(FaultKind::CloudRootPermissions.label().to_string());
        }
        if self.filler_path().is_some_and(|filler| filler.exists()) {
            return Some(FaultKind::DiskFull.label().to_string());
        }
        // `Suspended` stops uploads and hashing.
        if self.throttle_station == Some(Station::Overloaded) {
            return Some(format!(
                "{}:{}",
                FaultKind::ThrottleWalk.label(),
                Station::Overloaded.label()
            ));
        }
        None
    }

    /// One pass of a storm: every file of its folder, written once.
    /// Returns whether a transfer under the folder was in work when
    /// the pass began or ended.
    fn storm_pass(&mut self, side: Side, storm: &Storm, pass: u32) -> Result<bool, Failure> {
        let root = self.side_root(side);
        let in_flight_before = self.transfers_in_flight(&storm.dir);
        let creates = pass == 0 && storm.fresh();
        let mut skipped = 0usize;
        for (index, path) in storm.files.iter().enumerate() {
            // A fault's extra operation can move or remove a storm file
            // between two passes. A rewrite of that path would make a
            // file that the daemon brought back look like a new write.
            if !creates
                && !self.model.files.contains_key(path)
                && !self.model.to_be_reverted.contains_key(path)
            {
                skipped += 1;
                continue;
            }
            let op = if creates {
                Op::Create {
                    path: path.clone(),
                    size: SizeClass::Small,
                }
            } else {
                Op::SameSizeEdit { path: path.clone() }
            };
            let version = self.model.allocate_version();
            let size = creates.then(|| storm.sizes[index]);
            match storm_write(&root, path, self.cfg.seed, version, size) {
                Ok(bytes) => {
                    // A write through a new file takes the default mode,
                    // as `facts_after` reads it for an edit.
                    let written = Expected::of(version, &bytes, false, side);
                    self.log_event(serde_json::json!({
                        "side": side.label(), "op": op, "version": version,
                        "sha256": written.sha256, "size": written.size,
                        "storm": storm.dir, "pass": pass,
                    }));
                    self.model.record(side, &op, Some(written));
                    self.ops_done += 1;
                    self.count_op(side, op.kind());
                }
                Err(error) => {
                    // As for any operation that failed: the file is as
                    // it was, and the model with it.
                    skipped += 1;
                    self.log_event(serde_json::json!({
                        "side": side.label(), "op": op, "version": version,
                        "storm": storm.dir, "pass": pass, "skipped": error.message,
                    }));
                    self.model.record_failed(side, &[]);
                }
            }
        }
        let in_flight_after = self.transfers_in_flight(&storm.dir);
        self.log_event(serde_json::json!({
            "side": side.label(), "storm": storm.dir, "pass": pass,
            "in_flight_before": in_flight_before, "in_flight_after": in_flight_after,
            "skipped": skipped,
        }));
        if skipped > 0 {
            self.note(format!(
                "storm pass {pass} on {}: skipped {skipped} of {} writes",
                side.label(),
                storm.files.len()
            ));
        }
        self.write_status(false)?;
        Ok(in_flight_before > 0 || in_flight_after > 0)
    }

    /// The transfers that the daemon has in work under a folder.
    fn transfers_in_flight(&self, dir: &str) -> i64 {
        let needle = format!("/{dir}/").replace('\'', "''");
        self.db
            .scalar_i64(&format!(
                "SELECT COUNT(*) FROM queue_intents WHERE state = 'leased' \
                 AND kind IN ('upload', 'download', 'delete', 'apply_remote_delete', 'rename') \
                 AND instr(path_text, '{needle}') > 0;"
            ))
            .unwrap_or(0)
    }

    /// Reads back what an op produced, as the model must remember it.
    fn facts_after(&self, root: &Path, op: &Op, version: u64) -> Result<Option<Expected>, Failure> {
        let path = match op {
            Op::Create { path, .. }
            | Op::Overwrite { path, .. }
            | Op::SameSizeEdit { path }
            | Op::Append { path, .. }
            | Op::Chmod { path, .. } => path,
            _ => return Ok(None),
        };
        let mut full = root.to_path_buf();
        for segment in path.split('/') {
            full.push(segment);
        }
        let bytes = fs::read(&full)?;
        let writer = if root == self.home.local {
            Side::Local
        } else {
            Side::Cloud
        };
        Ok(Some(Expected::of(
            version,
            &bytes,
            executable_bit(&full),
            writer,
        )))
    }

    /// Edits the same paths on both sides at once; both payloads must
    /// survive somewhere.
    fn conflicts(&mut self, count: usize) -> Result<(), Failure> {
        if self.cfg.mode != SyncMode::TwoWay {
            // One-way modes have no keep-both; the churn phases already
            // cover reverts.
            return Ok(());
        }
        let owned = self.model.owned_paths();
        if owned.is_empty() {
            return Ok(());
        }
        for _ in 0..count.min(owned.len()) {
            let path = self.rng.pick(&owned).clone();
            if self.model.contested.contains_key(&path) || !self.model.files.contains_key(&path) {
                continue;
            }
            let local_version = self.model.allocate_version();
            let cloud_version = self.model.allocate_version();
            let size = size_for(SizeClass::Small, &self.cfg.load, &mut self.rng);
            let local_bytes = content_for(self.cfg.seed, &path, local_version, size);
            let cloud_bytes = content_for(self.cfg.seed, &path, cloud_version, size + 7);
            let local_full = join_relative(&self.home.local, &path);
            let cloud_full = join_relative(&self.home.cloud, &path);
            if self.cloud_unavailable() {
                return Ok(());
            }
            let expected = |version: u64, bytes: &[u8], writer: Side| {
                Expected::of(version, bytes, false, writer)
            };
            // The cloud side is the one a fault can fill up, so it goes
            // first: a pair whose cloud write fails is skipped whole,
            // with no local write the model would have to explain. A
            // local write that fails after the cloud one landed leaves
            // an ordinary cloud-side overwrite, recorded as such.
            let cloud_write = match self.drive.as_mut() {
                Some(drive) => {
                    let op = Op::Overwrite {
                        path: path.clone(),
                        size: SizeClass::Small,
                    };
                    match drive.apply(&op, self.cfg.seed, cloud_version, size + 7)? {
                        Outcome::Applied(_) => Ok(()),
                        Outcome::NotApplied(error) => Err((error.failure, false)),
                        Outcome::Busy(error) => Err((error.failure, true)),
                    }
                }
                None => crate::workload::write_atomically(&cloud_full, &cloud_bytes)
                    .map_err(|error| (error, false)),
            };
            if let Err((error, busy)) = cloud_write {
                self.note(format!(
                    "skipped conflict on {path}: cloud write failed: {error}"
                ));
                if busy {
                    self.wait_out_a_busy_cloud()?;
                }
                continue;
            }
            if let Err(error) = crate::workload::write_atomically(&local_full, &local_bytes) {
                self.note(format!(
                    "conflict on {path} became a cloud overwrite: local write failed: {error}"
                ));
                let op = Op::Overwrite {
                    path: path.clone(),
                    size: SizeClass::Small,
                };
                self.log_event(serde_json::json!({
                    "side": Side::Cloud.label(), "op": op, "version": cloud_version,
                    "size": cloud_bytes.len(), "sha256": sha256_hex(&cloud_bytes),
                }));
                self.model.record(
                    Side::Cloud,
                    &op,
                    Some(expected(cloud_version, &cloud_bytes, Side::Cloud)),
                );
                self.ops_done += 1;
                self.write_status(false)?;
                continue;
            }
            self.model.record_contested(
                &path,
                expected(local_version, &local_bytes, Side::Local),
                expected(cloud_version, &cloud_bytes, Side::Cloud),
            );
            self.ops_done += 2;
            self.write_status(false)?;
            std::thread::sleep(Duration::from_millis(self.cfg.load.op_interval_ms.max(200)));
        }
        Ok(())
    }

    // ----- quiescence -----

    /// Waits until the daemon has nothing left to do: queue empty and no
    /// new intent for a quiet window, a requested reconcile, and the
    /// same again. Handles the state the workload legitimately
    /// provokes (a parked cloud root).
    fn converge(&mut self) -> Result<(), Failure> {
        let mut deadline = Instant::now() + self.cfg.converge_deadline;
        // The uploads that a full cloud made wait start late, and get
        // the whole deadline from then on.
        if let Some(until) = self.cloud_full_hold_until {
            deadline = deadline.max(until + self.cfg.converge_deadline);
        }
        self.ensure_daemon_working(deadline)?;
        self.settle(deadline, "first drain")?;
        if self.cli.reconcile().is_err() {
            self.ensure_daemon_working(deadline)?;
            self.cli.reconcile()?;
        }
        self.settle(deadline, "post-reconcile drain")?;
        Ok(())
    }

    fn settle(&mut self, deadline: Instant, label: &str) -> Result<(), Failure> {
        // Longer than the longest debounce window, so a burst that is
        // still stabilizing never reads as quiet.
        let quiet = Duration::from_secs(10);
        loop {
            self.ensure_daemon_working(deadline)?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Failure::new(format!(
                    "{label}: the daemon did not go quiet within {}s (queue {:?}, enqueued {:?}, state {:?})",
                    self.cfg.converge_deadline.as_secs(),
                    self.db.pending_intents(),
                    self.db.enqueue_high_water(),
                    self.cli.run_state()
                )));
            }
            let drained_by = Instant::now() + remaining;
            let mut last_note = Instant::now();
            while !self.db.queue_drained() {
                if Instant::now() >= drained_by {
                    break;
                }
                self.ensure_daemon_working(deadline)?;
                if last_note.elapsed() > Duration::from_secs(60) {
                    // Say what the daemon is waiting on, so a watcher
                    // reading the status file sees a retrying intent
                    // instead of a silent stall.
                    let rows = self.db.rows(
                        "SELECT kind, path_text, attempt_count, last_error FROM queue_intents \
                         WHERE attempt_count > 0 ORDER BY attempt_count DESC LIMIT 3;",
                    );
                    if !rows.is_empty() {
                        self.note(format!(
                            "{label}: still waiting on {} queued intent(s); retrying: {}",
                            self.db.pending_intents().unwrap_or(-1),
                            rows.join(" || ")
                        ));
                    }
                    last_note = Instant::now();
                }
                self.write_status(false)?;
                std::thread::sleep(wait::POLL_INTERVAL);
            }
            let high_water = self.db.enqueue_high_water();
            let quiet_until = Instant::now() + quiet;
            let mut still_quiet = true;
            while Instant::now() < quiet_until {
                std::thread::sleep(wait::POLL_INTERVAL);
                self.write_status(false)?;
                if self.db.enqueue_high_water() != high_water || !self.db.queue_drained() {
                    still_quiet = false;
                    break;
                }
            }
            if still_quiet {
                return Ok(());
            }
        }
    }

    /// Restarts a daemon that ended, which is a violation: each fault that
    /// ends it starts it again. Fails on a question the workload cannot
    /// have caused, and waits for the daemon to be running, so the run
    /// never hangs on a state the workload itself caused.
    fn ensure_daemon_working(&mut self, deadline: Instant) -> Result<(), Failure> {
        if self.daemon_pid().is_none() {
            self.note("daemon-ended: the daemon ended by itself; restarting it");
            self.ended_by_itself += 1;
            self.violations.push(Violation {
                kind: "daemon-ended".to_string(),
                path: String::new(),
                detail: format!(
                    "no fault had ended the daemon in phase {} ({})",
                    self.phase_index, self.phase_name
                ),
            });
            self.start_daemon()?;
        }
        self.refuse_unexpected_decisions()?;
        // While the cloud root is parked the daemon holds the profile
        // (Error, with a root-missing decision open), and while it is
        // unreadable sync blocks (Error, no decision); that is the
        // product working as designed, not a daemon to wait on.
        let expected = if self.cloud_unavailable() {
            "error"
        } else {
            "running"
        };
        let started = Instant::now();
        let mut said_waiting = false;
        loop {
            let run = self.cli.status().map(|status| status.run);
            if run.as_ref().map(|run| run.state.as_str()) == Some(expected) {
                return Ok(());
            }
            let waits_for_room = self
                .cloud_full_hold_until
                .is_some_and(|until| Instant::now() < until)
                && run.as_ref().is_some_and(|run| {
                    run.state == "error" && run.reason.starts_with(UPLOADS_WAIT_REASON)
                });
            let waits_for_route = run.as_ref().is_some_and(|run| self.waits_for_route(run));
            if !waits_for_room
                && !waits_for_route
                && (Instant::now() >= deadline || started.elapsed() > wait::scaled(STARTUP_TIMEOUT))
            {
                return Err(Failure::new(format!(
                    "daemon never returned to {expected} (state {:?})",
                    run.map(|run| run.state)
                )));
            }
            if waits_for_room && !said_waiting {
                self.note(
                    "uploads wait for room in the cloud; the daemon tries them again within 15 minutes",
                );
                said_waiting = true;
            }
            // The wait can last a retry interval. A watcher of the
            // status file must see a run that is alive.
            self.write_status(false)?;
            std::thread::sleep(wait::POLL_INTERVAL);
        }
    }

    /// A `root-missing` question about the cloud root while the driver
    /// has it parked is expected and left open: it withdraws itself when
    /// the root is restored. So is a `conflict` question. Any other open
    /// decision is a finding: the driver does not know the right answer,
    /// and the run must not guess.
    fn refuse_unexpected_decisions(&self) -> Result<(), Failure> {
        let Ok(report) = self.cli.json(&["decisions", "list", "--json"]) else {
            return Ok(());
        };
        let open: Vec<serde_json::Value> = report["decisions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|decision| decision["choice"].is_null())
            .cloned()
            .collect();
        for decision in open {
            let id = decision["id"].as_i64().unwrap_or_default();
            let kind = decision["kind"].as_str().unwrap_or_default().to_string();
            if kind == "root-missing"
                && decision["evidence"]["side"] == "cloud"
                && self.cloud_parked.is_some()
            {
                continue;
            }
            // Keep-both copies are part of what the model checks (both
            // contested payloads survive), so their questions stay open.
            if kind == "conflict" {
                continue;
            }
            let in_the_cloud = match (kind.as_str(), &self.drive) {
                ("folder-names", None) => self.names_in_the_cloud(&decision),
                _ => String::new(),
            };
            return Err(Failure::new(format!(
                "the daemon opened a {kind} decision (#{id}) the driver cannot answer: {}{in_the_cloud}",
                decision["question"].as_str().unwrap_or_default()
            )));
        }
        Ok(())
    }

    /// What the cloud folder holds for the names of a question about names. The load
    /// makes no two names that a disk takes for one, so such a question is wrong, or
    /// Vapor made the second name.
    fn names_in_the_cloud(&self, decision: &serde_json::Value) -> String {
        let folder = Path::new(decision["path"].as_str().unwrap_or_default());
        let below = folder.strip_prefix(&self.home.local).unwrap_or(folder);
        let there = fs::read_dir(self.home.cloud.join(below)).map(|entries| {
            let names = entries.flatten().map(|entry| entry.file_name());
            names
                .map(|name| name.to_string_lossy().into_owned())
                .collect()
        });
        match there {
            Ok(there) => same_names(&decision["evidence"], there),
            Err(error) => format!(" [the cloud folder could not be read: {error}]"),
        }
    }

    fn keep_set_aside_logs(&mut self) {
        if !self.set_aside_logs.keep(&self.home.daemon_log()) {
            self.set_aside_logs.one_can_be_missing = true;
            self.note(
                "every log file set aside is new since the last look: an older part of the \
                 daemon log can be missing",
            );
        }
    }

    fn scan_daemon_log(&mut self) -> (Vec<String>, Vec<String>) {
        let live = self.home.daemon_log();
        // Before the files set aside: a rotation in between then gives a text
        // two times and hides none.
        let text = logs::text_of(&live).ok().flatten();
        self.keep_set_aside_logs();
        let mut texts = self.set_aside_logs.take_unread();
        texts.extend(text);
        let report = logs::scan_texts(
            &texts,
            &EXPECTED_WARNINGS
                .iter()
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>(),
            &[],
        );
        let mut unexpected = Vec::new();
        for line in report.unexpected_warnings {
            if explained_by_a_full_cloud(&line, &self.full_cloud_spans) {
                continue;
            }
            // Strip the timestamp so repeats of one message dedupe.
            let message = line
                .split_once("[WARNING]")
                .map(|(_, rest)| rest)
                .unwrap_or(&line)
                .trim()
                .to_string();
            if self.warnings_seen.insert(message.clone()) && unexpected.len() < 20 {
                unexpected.push(message);
            }
        }
        (report.errors, unexpected)
    }

    // ----- faults -----

    fn record_fault_event(&mut self, kind: &str, detail: String) {
        self.faults.push(FaultRecord {
            kind: kind.to_string(),
            phase: self.phase_name.clone(),
            at_seconds: self.started.elapsed().as_secs_f64(),
            detail,
        });
    }

    /// Fires one per-op fault. Extra operations a fault performs stay
    /// on the phase's own side and path subset: the model's one-writer
    /// rule must hold through a fault too.
    fn inject_per_op(
        &mut self,
        fault: FaultKind,
        side: Side,
        scope: Scope<'_>,
        faults: &mut Vec<String>,
    ) -> Result<(), Failure> {
        match fault {
            FaultKind::Crash | FaultKind::CrashMidTransfer => {
                if fault == FaultKind::CrashMidTransfer {
                    // Wait (briefly) for a transfer to be in flight.
                    let until = Instant::now() + Duration::from_secs(8);
                    while Instant::now() < until {
                        let busy = self.db.scalar_i64(
                            "SELECT COUNT(*) FROM queue_intents WHERE state = 'leased';",
                        );
                        if busy.is_some_and(|count| count > 0) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                let pending_before = self.db.pending_intents().unwrap_or(-1);
                if let Some(daemon) = self.daemon.as_mut() {
                    daemon.kill()?;
                }
                self.crashes += 1;
                self.note(format!(
                    "{}: SIGKILL with {pending_before} queued intent(s)",
                    fault.label()
                ));
                self.start_daemon()?;
                let pending_after = self.db.pending_intents().unwrap_or(-1);
                self.record_fault_event(
                    fault.label(),
                    format!("queued before {pending_before}, after restart {pending_after}"),
                );
                faults.push(fault.label().to_string());
            }
            FaultKind::Freeze => {
                let seconds = 3 + self.rng.below(12);
                if let Some(daemon) = self.daemon.as_mut() {
                    daemon.signal(Signal::Stop)?;
                }
                self.daemon_frozen = true;
                self.note(format!("freeze: SIGSTOP for {seconds}s"));
                let until = Instant::now() + Duration::from_secs(seconds);
                while Instant::now() < until {
                    self.write_status(false)?;
                    std::thread::sleep(Duration::from_millis(250));
                }
                if let Some(daemon) = self.daemon.as_mut() {
                    daemon.signal(Signal::Cont)?;
                }
                self.daemon_frozen = false;
                self.record_fault_event("freeze", format!("{seconds}s"));
                faults.push("freeze".to_string());
            }
            FaultKind::PauseResume => {
                self.cli.pause()?;
                self.note("pause-resume: paused, working on");
                let held = 2 + self.rng.below_usize(6);
                for _ in 0..held {
                    // No nested faults while paused.
                    let saved = std::mem::take(&mut self.cfg.faults.kinds);
                    let result = self.one_op(side, scope, faults);
                    self.cfg.faults.kinds = saved;
                    result?;
                }
                self.cli.resume()?;
                self.record_fault_event("pause-resume", format!("{held} ops while paused"));
                faults.push("pause-resume".to_string());
            }
            FaultKind::ConfigReload => {
                let lowered = self.set_bandwidth_percent(5)?;
                self.note("config-reload: bandwidth ceiling lowered to 5%");
                let saved = std::mem::take(&mut self.cfg.faults.kinds);
                let result = self.one_op(side, scope, faults);
                self.cfg.faults.kinds = saved;
                result?;
                let restored = self.set_bandwidth_percent(25)?;
                self.config_reloads_applied += 1;
                self.record_fault_event(
                    "config-reload",
                    format!(
                        "bandwidthPercent 5 applied after {:.1}s, then 25 after {:.1}s",
                        lowered.as_secs_f64(),
                        restored.as_secs_f64()
                    ),
                );
                faults.push("config-reload".to_string());
            }
            _ => {}
        }
        Ok(())
    }

    /// Sets the bandwidth ceiling and waits until the daemon applied it.
    /// A value that is set back before the daemon looks at the file is no
    /// change for it, and the fault would test nothing.
    fn set_bandwidth_percent(&mut self, percent: u8) -> Result<Duration, Failure> {
        let (since_ms, started) = (unix_ms(), Instant::now());
        self.cli.config_set(
            "resourceLimits",
            &format!(r#"{{"bandwidthPercent": {percent}}}"#),
        )?;
        let log = self.home.daemon_log();
        wait::wait_until(
            CONFIG_APPLIES_WITHIN,
            &format!("the daemon to apply a bandwidth ceiling of {percent}%"),
            || applied_a_change_since(&log, since_ms),
        )?;
        Ok(started.elapsed())
    }

    fn begin_phase_fault(
        &mut self,
        fault: FaultKind,
        faults: &mut Vec<String>,
    ) -> Result<(), Failure> {
        match fault {
            FaultKind::CloudRootVanish => {
                // Next to the root, so the rename stays on one volume
                // when the root is on a disk image.
                let parked = self
                    .home
                    .cloud
                    .parent()
                    .unwrap_or(&self.sandbox.root)
                    .join("parked-cloud");
                if self.home.cloud.exists() && fs::rename(&self.home.cloud, &parked).is_ok() {
                    self.cloud_parked = Some(parked);
                    self.note("cloud-root-vanish: cloud root parked for this phase");
                    faults.push("cloud-root-vanish".to_string());
                }
            }
            FaultKind::CloudRootPermissions if self.cloud_parked.is_none() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = fs::metadata(&self.home.cloud)?.permissions().mode();
                    fs::set_permissions(&self.home.cloud, fs::Permissions::from_mode(0o000))?;
                    self.cloud_locked_mode = Some(mode);
                    self.note("cloud-root-permissions: cloud root unreadable for this phase");
                    self.record_fault_event("cloud-root-permissions", "locked".to_string());
                    faults.push("cloud-root-permissions".to_string());
                }
            }
            FaultKind::ThrottleWalk => {
                if let Some(script) = &self.throttle {
                    let station = *self.rng.pick(Station::WALK);
                    script.set(station)?;
                    self.throttle_station = Some(station);
                    self.note(format!("throttle-walk: inputs set to {}", station.label()));
                    self.record_fault_event("throttle-walk", station.label().to_string());
                    faults.push(format!("throttle-walk:{}", station.label()));
                }
            }
            FaultKind::DiskFull => {
                let Some(filler) = self.filler_path() else {
                    return Ok(());
                };
                let mut file = fs::File::create(&filler)?;
                use std::io::Write;
                let chunk = vec![0xA5u8; 1024 * 1024];
                let mut written = 0u64;
                while file.write_all(&chunk).is_ok() {
                    written += chunk.len() as u64;
                    if written > 4 * 1024 * 1024 * 1024 {
                        break;
                    }
                }
                let _ = file.sync_all();
                drop(file);
                self.note(format!(
                    "disk-full: cloud volume filled with {} MiB",
                    written / (1024 * 1024)
                ));
                self.record_fault_event(
                    "disk-full",
                    format!("{} MiB filler", written / (1024 * 1024)),
                );
                faults.push("disk-full".to_string());
                self.full_cloud_spans.push((unix_ms(), None));
            }
            FaultKind::NetworkCut => {
                let Some(refused_before) = self.proxy.as_ref().map(|proxy| proxy.counts().1) else {
                    return Ok(());
                };
                let hold = Duration::from_secs(
                    SHORTEST_CUT_SECONDS
                        + self
                            .rng
                            .below(LONGEST_CUT_SECONDS - SHORTEST_CUT_SECONDS + 1),
                );
                if let Some(proxy) = &self.proxy {
                    proxy.cut();
                }
                self.cuts.push(Cut {
                    began: Instant::now(),
                    began_ms: unix_ms(),
                    hold,
                    ended_ms: None,
                    refused_before,
                    record: NetworkCutRecord {
                        phase: self.phase_index,
                        seconds: 0.0,
                        refused_tunnels: 0,
                        during: None,
                        minutes_after: Vec::new(),
                        recovered: None,
                    },
                });
                self.note(format!(
                    "network-cut: the route of the daemon to Google Drive is cut for {}s",
                    hold.as_secs()
                ));
                self.record_fault_event("network-cut", format!("cut for {}s", hold.as_secs()));
                faults.push("network-cut".to_string());
            }
            _ => {}
        }
        Ok(())
    }

    fn cut_fires(&mut self, kind: PhaseKind) -> bool {
        let left = self.cfg.duration.saturating_sub(self.started.elapsed());
        let last_judged = self.cuts.last().map(|cut| cut.record.recovered.is_some());
        a_cut_fires(kind, left, last_judged, || self.rng.chance(35))
    }

    /// On Google Drive, names the busiest minute of the daemon and of the
    /// driver in the phase.
    fn note_busiest_minutes(&mut self, minutes: &[RequestMinute]) {
        let (Some(daemon), Some(driver)) = (
            request_minutes::busiest(minutes, |minute| &minute.daemon),
            request_minutes::busiest(minutes, |minute| &minute.driver),
        ) else {
            return;
        };
        let mut daemon_notes = String::new();
        if daemon.daemon_lower_bound {
            daemon_notes.push_str(", a lower bound");
        }
        if daemon.network_cut {
            daemon_notes.push_str(", the route was cut");
        }
        self.note(format!(
            "Google Drive, the busiest minute: the daemon {} quota units and {} rate-limited \
             answers (minute {}{daemon_notes}), the driver {} units and {} rate-limited answers \
             (minute {}; its limit is {} units)",
            daemon.daemon.units,
            daemon.daemon.rate_limited,
            daemon.minute,
            driver.driver.units,
            driver.driver.rate_limited,
            driver.minute,
            request_minutes::DRIVER_UNITS_PER_MINUTE,
        ));
    }

    /// Reads the attempts of the daemon around each cut whose time has
    /// come: those during a cut once it ended, and those of each minute
    /// after it once the tenth has passed. A cut with no attempt that
    /// got no answer never reached the daemon, and a tenth minute with 5 % or more
    /// failed attempts misses SLO-4. Both are violations.
    fn judge_cuts(&mut self) -> Result<Vec<Violation>, Failure> {
        let log = self.home.daemon_log();
        let now = unix_ms();
        let mut violations = Vec::new();
        for cut in &mut self.cuts {
            let Some(ended) = cut.ended_ms else {
                continue;
            };
            if cut.record.during.is_none() {
                let during = crate::drive::daemon_attempts(&log, &[(cut.began_ms, ended)])?[0];
                cut.record.during = Some(during);
                violations.extend(cut_unseen(cut.record.seconds, during));
            }
            let minute = 60_000;
            if cut.record.recovered.is_some() || now < ended + RECOVERY_MINUTES * minute {
                continue;
            }
            let spans: Vec<(u64, u64)> = (0..RECOVERY_MINUTES)
                .map(|index| (ended + index * minute, ended + (index + 1) * minute))
                .collect();
            let minutes = crate::drive::daemon_attempts(&log, &spans)?;
            let last = minutes.last().copied().unwrap_or_default();
            let recovered = last.failed_below(FAILED_ATTEMPTS_BUDGET);
            cut.record.minutes_after = minutes;
            cut.record.recovered = Some(recovered);
            if !recovered {
                violations.push(Violation {
                    kind: "failed-attempts".to_string(),
                    path: String::new(),
                    detail: format!(
                        "in minute {RECOVERY_MINUTES} after the route came back, {} of {} \
                         attempts of the daemon failed ({} with no answer); SLO-4 asks for \
                         less than {:.0} %",
                        last.failed,
                        last.attempts,
                        last.unreachable,
                        FAILED_ATTEMPTS_BUDGET * 100.0
                    ),
                });
            }
        }
        Ok(violations)
    }

    fn end_phase_fault(&mut self, fault: FaultKind) -> Result<(), Failure> {
        match fault {
            FaultKind::CloudRootVanish => {
                if let Some(parked) = self.cloud_parked.take() {
                    if self.home.cloud.exists() {
                        // An adopted root is never re-created on Vapor's
                        // own; anything here is a finding.
                        return Err(Failure::new(format!(
                            "the daemon re-created the parked cloud root at {}",
                            self.home.cloud.display()
                        )));
                    }
                    fs::rename(&parked, &self.home.cloud)?;
                    self.note("cloud-root-vanish: cloud root restored");
                    self.record_fault_event("cloud-root-vanish", "restored".to_string());
                    // The daemon notices on its root-check cadence and
                    // lifts the hold on its own; give it that long.
                    if self.daemon_pid().is_some() {
                        self.wait_started(Duration::from_secs(90))?;
                    }
                }
            }
            FaultKind::CloudRootPermissions => {
                #[cfg(unix)]
                if let Some(mode) = self.cloud_locked_mode.take() {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&self.home.cloud, fs::Permissions::from_mode(mode))?;
                    self.note("cloud-root-permissions: permissions restored");
                    self.record_fault_event("cloud-root-permissions", "restored".to_string());
                    // An unreadable root is retried at the ensure cadence,
                    // never asked about; the daemon recovers on its own.
                    if self.daemon_pid().is_some() {
                        self.wait_started(Duration::from_secs(90))?;
                    }
                }
            }
            FaultKind::ThrottleWalk => {
                if let Some(script) = &self.throttle {
                    script.set(Station::Idle)?;
                    self.throttle_station = Some(Station::Idle);
                }
            }
            FaultKind::DiskFull => {
                if let Some(filler) = self.filler_path().filter(|filler| filler.exists()) {
                    fs::remove_file(&filler)?;
                    self.note("disk-full: filler removed");
                    // One retry interval, the minute the run state
                    // keeps saying so, and a margin for the tick.
                    let hold = vapor_shared::constants::engine::CLOUD_FULL_RETRY_SECONDS + 90;
                    self.cloud_full_hold_until = Some(Instant::now() + Duration::from_secs(hold));
                    // Half of the time the user does not wait: a sync
                    // request tries the waiting uploads at once.
                    if self.rng.chance(50) && self.cli.reconcile().is_ok() {
                        self.note(
                            "disk-full: asked for a sync, so the waiting uploads are tried now",
                        );
                        self.record_fault_event("disk-full", "sync requested".to_string());
                    }
                }
            }
            FaultKind::NetworkCut => {
                let Some(until) = self
                    .cuts
                    .last()
                    .filter(|cut| cut.ended_ms.is_none())
                    .map(|cut| cut.began + cut.hold)
                else {
                    return Ok(());
                };
                while Instant::now() < until {
                    self.write_status(false)?;
                    std::thread::sleep(Duration::from_millis(250));
                }
                let refused = self.proxy.as_ref().map_or(0, |proxy| {
                    proxy.restore();
                    proxy.counts().1
                });
                let Some(cut) = self.cuts.last_mut() else {
                    return Ok(());
                };
                cut.ended_ms = Some(unix_ms());
                cut.record.seconds = cut.began.elapsed().as_secs_f64();
                cut.record.refused_tunnels = refused.saturating_sub(cut.refused_before);
                let (seconds, refused) = (cut.record.seconds, cut.record.refused_tunnels);
                self.note(format!(
                    "network-cut: the route is back after {seconds:.0}s; the proxy refused {refused} tunnel(s)"
                ));
                self.record_fault_event("network-cut", format!("restored after {seconds:.0}s"));
            }
            _ => {}
        }
        Ok(())
    }
}

/// Signs the profile of `home` in to the test account: the sign-in
/// goes to `vapor auth login --token -` on its standard input, and the
/// product keeps it in `secrets`, the store of the sandbox, and in no
/// other place.
pub(crate) fn sign_in(
    cli: &Cli,
    home: &Home,
    secrets: &vapor_e2e::secret_agent::SandboxSecrets,
    document: &str,
) -> Result<(), Failure> {
    vapor_e2e::secret_agent::ensure_in_use(cli)?;
    let mut command = std::process::Command::new(&cli.bin);
    command.args(["auth", "login", "--token", "-"]);
    home.apply_env(&mut command);
    let finished = vapor_e2e::process::run_bounded(
        command,
        Some(format!("{document}\n").as_bytes()),
        vapor_e2e::scenario::SIGN_IN_LIMIT,
        "vapor auth login --token -",
    )?;
    let said = format!("{}{}", finished.stdout, finished.stderr);
    if !finished.status.success() {
        return Err(Failure::new(format!(
            "vapor auth login --token - exited {}: {}",
            finished.status,
            said.trim()
        )));
    }
    if secrets.names().len() != 1 {
        return Err(Failure::new(
            "vapor auth login did not put the sign-in into the store of the sandbox",
        ));
    }
    Ok(())
}

/// Every other file to each side, so both sides write in the same
/// folders.
fn split_by_file(owned: Vec<String>) -> (Vec<String>, Vec<String>) {
    owned
        .into_iter()
        .enumerate()
        .fold((Vec::new(), Vec::new()), |(mut l, mut c), (i, p)| {
            if i % 2 == 0 {
                l.push(p)
            } else {
                c.push(p)
            }
            (l, c)
        })
}

/// Every other top-level folder, with all files under it, to each
/// side; a file at the root counts as a folder of its own. No folder
/// below the root holds files of both sides.
fn split_by_top_folder(owned: Vec<String>) -> (Vec<String>, Vec<String>) {
    let mut groups: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for path in owned {
        let top = path.split('/').next().unwrap_or(&path).to_string();
        groups.entry(top).or_default().push(path);
    }
    let (mut local, mut cloud) = (Vec::new(), Vec::new());
    for (index, (_, files)) in groups.into_iter().enumerate() {
        if index % 2 == 0 {
            local.extend(files);
        } else {
            cloud.extend(files);
        }
    }
    (local, cloud)
}

fn join_relative(root: &Path, relative: &str) -> PathBuf {
    let mut full = root.to_path_buf();
    for segment in relative.split('/') {
        full.push(segment);
    }
    full
}

fn executable_bit(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// Re-runs the oracle on a preserved sandbox from its saved model.
pub fn verify(sandbox: &Path) -> Result<Vec<Violation>, Failure> {
    let model = Model::load(&sandbox.join("model.json"))?;
    let status_text = fs::read_to_string(sandbox.join("soak-status.json"))?;
    let status: Status = serde_json::from_str(&status_text)?;
    if status.provider == vapor_shared::constants::provider::GDRIVE {
        return Err(Failure::new(
            "the cloud side of this run is a folder of the Google Drive test account, which a \
             check of a sandbox cannot read: its report holds the verdict of the last phase",
        ));
    }
    let local = if sandbox.join("local-volume-mnt").join("local").exists() {
        sandbox.join("local-volume-mnt").join("local")
    } else {
        sandbox.join("local")
    };
    let cloud = if sandbox.join("cloud-volume-mnt").join("Vapor").exists() {
        sandbox.join("cloud-volume-mnt").join("Vapor")
    } else {
        sandbox.join("cloud").join("Vapor")
    };
    let _ = FileFacts {
        size: 0,
        executable: false,
        sha256: String::new(),
    };
    model.check(&local, &cloud)
}

/// The warning of a daemon whose uploads found the cloud full.
const NO_ROOM_WARNING: &str = "The cloud has no room; uploads wait";

/// A warning line that the disk-full fault explains: the cloud had no
/// room at a time when the driver held the cloud volume full. The same
/// line at another time is a warning to report.
fn explained_by_a_full_cloud(line: &str, spans: &[(u64, Option<u64>)]) -> bool {
    let Some(at) = line
        .split_whitespace()
        .next()
        .and_then(|stamp| stamp.parse::<u64>().ok())
    else {
        return false;
    };
    line.contains(NO_ROOM_WARNING)
        && spans
            .iter()
            .any(|(from, to)| *from <= at && to.is_none_or(|to| at <= to))
}

/// Whether a phase of `kind` cuts the route of the daemon, with `left`
/// of the run to go. `last_judged` says whether the last cut has its
/// verdict, and is `None` before the first cut. A cut needs room for
/// its longest hold and the minutes that SLO-4 gives it. The first
/// phase of churn with that room cuts, so that a run long enough has a
/// cut. A later phase cuts at `chance`, once the last cut is judged.
fn a_cut_fires(
    kind: PhaseKind,
    left: Duration,
    last_judged: Option<bool>,
    chance: impl FnOnce() -> bool,
) -> bool {
    let room = left >= Duration::from_secs(LONGEST_CUT_SECONDS + (RECOVERY_MINUTES + 1) * 60);
    match last_judged {
        None => {
            room && matches!(
                kind,
                PhaseKind::LocalChurn | PhaseKind::CloudChurn | PhaseKind::BothChurn
            )
        }
        Some(judged) => kind != PhaseKind::Seed && judged && room && chance(),
    }
}

/// A run that has to end `least` full cycles or rounds (`what`) and ended fewer. The
/// phases at the end of a cycle never ran then, so a run with no other violation says
/// little.
fn too_little_work(least: usize, done: usize, what: &str) -> Option<Violation> {
    (done < least).then(|| Violation {
        kind: "too-little-work".to_string(),
        path: String::new(),
        detail: format!(
            "{done} {what} ended in the time of the run, and it has to end \
             {least}: this machine is too slow for the cell, or too much runs next to it"
        ),
    })
}

/// The operations of the phases that were over after half of the run. `None` for a load or a
/// provider for which nobody measured what a slow host holds: another load has few operations by
/// its nature, and a daemon on Google Drive can hold more.
fn operations_by_half(
    run: Duration,
    load: &str,
    on_drive: bool,
    phases: &[PhaseRecord],
) -> Option<u64> {
    if load != "bulk" || on_drive {
        return None;
    }
    let mut left = run.as_secs_f64() / 2.0;
    let over = phases.iter().take_while(|phase| {
        left -= phase.seconds;
        left >= 0.0
    });
    Some(over.map(|phase| phase.ops as u64).sum())
}

/// A run whose plan cuts the route (`planned`) and that judged none of
/// its cuts has no verdict for SLO-4. A later cut that the end of the
/// run left unjudged is only a note: an earlier one gave the verdict.
fn no_cut_judged(planned: bool, cuts: usize, unjudged: usize) -> Option<Violation> {
    (planned && cuts == unjudged).then(|| Violation {
        kind: "network-cut-unjudged".to_string(),
        path: String::new(),
        detail: format!(
            "the plan cuts the route of the daemon, and the run judged no cut ({cuts} cut(s), \
             none with its {RECOVERY_MINUTES} minutes after it): SLO-4 has no verdict"
        ),
    })
}

/// A cut of `seconds` that the daemon met has an attempt with no answer
/// in it. A rate limit or a server error is an answer, so a cut that
/// gave only those never reached the daemon.
fn cut_unseen(seconds: f64, during: Attempts) -> Option<Violation> {
    (during.unreachable == 0).then(|| Violation {
        kind: "network-cut-unseen".to_string(),
        path: String::new(),
        detail: format!(
            "the route of the daemon was cut for {seconds:.0}s and its log has no request \
             with no answer in that time ({} attempts, {} failed with an answer): the cut did \
             not reach the daemon, or the daemon no longer logs a failed request",
            during.attempts, during.failed
        ),
    })
}

/// Whether the daemon log says that a live change of the configuration
/// was applied at `since_ms` (Unix milliseconds) or later. Rotation can
/// set the line aside in the moment after it was written, so the newest
/// file set aside is read too. Each file is read whole: in a storm the
/// daemon writes a megabyte between two looks.
fn applied_a_change_since(log: &Path, since_ms: u64) -> bool {
    [log.to_path_buf(), rotated_path(log, 1)]
        .iter()
        .any(|path| {
            fs::read(path).is_ok_and(|bytes| {
                String::from_utf8_lossy(&bytes).lines().any(|line| {
                    line.contains(CONFIG_APPLIED_LINE)
                        && line
                            .split_whitespace()
                            .next()
                            .and_then(|stamp| stamp.parse::<u64>().ok())
                            .is_some_and(|at| at >= since_ms)
                })
            })
        })
}

/// Every log file that the daemon set aside in this run. The daemon keeps
/// the newest ones only, and a storm at debug level fills one in seconds.
struct SetAsideLogs {
    folder: PathBuf,
    /// Not searched for errors yet, the oldest first.
    unread: std::collections::BTreeSet<PathBuf>,
    /// A look came too late once ([`Self::keep`]).
    one_can_be_missing: bool,
}

impl SetAsideLogs {
    fn new(folder: PathBuf) -> std::io::Result<Self> {
        fs::create_dir_all(&folder)?;
        Ok(Self {
            folder,
            unread: Default::default(),
            one_can_be_missing: false,
        })
    }

    /// Gives each file set aside a second name, which stays when the daemon
    /// removes its own: the time of its first line. `false` when the daemon
    /// can have removed one that no look saw: it holds as many as it keeps,
    /// and an earlier look knows none of them.
    fn keep(&mut self, live: &Path) -> bool {
        let generations = vapor_shared::constants::runtime::LOG_FILE_GENERATIONS;
        let mut found = 0;
        let mut linked_now = Vec::new();
        let mut knows_one = false;
        for generation in 1..=generations {
            let file = rotated_path(live, generation);
            let Some(began) = first_word(&file) else {
                continue;
            };
            found += 1;
            let kept = self.folder.join(format!("vapord-{began}.log"));
            if let Err(error) = fs::hard_link(&file, &kept) {
                knows_one |= error.kind() == std::io::ErrorKind::AlreadyExists
                    && !linked_now.contains(&kept);
                continue;
            }
            if first_word(&kept) == Some(began) {
                self.unread.insert(kept.clone());
                linked_now.push(kept);
            } else {
                // A rotation came in between, and this is the next file. It
                // gets its own name at the next look.
                let _ = fs::remove_file(&kept);
            }
        }
        knows_one || found < generations
    }

    fn take_unread(&mut self) -> Vec<String> {
        let unread = std::mem::take(&mut self.unread);
        unread
            .iter()
            .filter_map(|file| logs::text_of(file).ok().flatten())
            .collect()
    }
}

/// The time at the start of a log file.
fn first_word(file: &Path) -> Option<u64> {
    use std::io::Read;
    let mut start = [0; 13];
    fs::File::open(file).ok()?.read_exact(&mut start).ok()?;
    std::str::from_utf8(&start).ok()?.parse().ok()
}

/// The names `there` that a disk with no capitals takes for a name of the question.
fn same_names(evidence: &serde_json::Value, mut there: Vec<String>) -> String {
    let fold = vapor_shared::paths::fold_name_fully;
    let asked = evidence["names"].as_array().into_iter().flatten();
    let asked: std::collections::BTreeSet<String> = asked
        .flat_map(|one| [&one["name"], &one["nextTo"]])
        .filter_map(|name| Some(fold(name.as_str()?)))
        .collect();
    there.retain(|name| asked.contains(&fold(name)));
    there.sort();
    format!(" [the cloud folder has {there:?} for these names]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_about_names_says_which_ones_the_cloud_folder_has() {
        let evidence = serde_json::json!({ "names": [
            { "name": "gen-107.txt", "newName": "gen-107 (2).txt", "nextTo": "Gen-107.txt" },
        ] });
        let said =
            |there: &[&str]| same_names(&evidence, there.iter().map(|&n| n.into()).collect());
        // Its conflict copy has another name, so no second file is there.
        let one = said(&["other.txt", "gen-107~conflict-mac-1.txt", "Gen-107.txt"]);
        assert!(one.contains("has [\"Gen-107.txt\"] for"), "{one}");
        let both = said(&["gen-107.txt", "Gen-107.txt"]);
        assert!(
            both.contains("has [\"Gen-107.txt\", \"gen-107.txt\"] for"),
            "{both}"
        );
        assert!(said(&[]).contains("has [] for"));
    }

    #[test]
    fn a_log_file_set_aside_stays_and_is_searched_one_time() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let live = dir.path().join("vapord.log");
        let mut logs = SetAsideLogs::new(dir.path().join("kept")).expect("folder");
        let text = |at: u64| format!("{at} [ERROR] (vapord): Something failed.\n");
        let (first, second) = (text(1_798_165_161_235), text(1_798_165_193_000));
        fs::write(rotated_path(&live, 1), &first).expect("log");
        assert!(logs.keep(&live));
        // The next rotation, and one that drops the oldest file.
        fs::write(rotated_path(&live, 2), &first).expect("log");
        fs::write(dir.path().join("new"), &second).expect("log");
        fs::rename(dir.path().join("new"), rotated_path(&live, 1)).expect("log");
        logs.keep(&live);
        fs::remove_file(rotated_path(&live, 2)).expect("dropped");
        logs.keep(&live);
        assert_eq!(logs.take_unread(), [first, second]);
        logs.keep(&live);
        assert_eq!(logs.take_unread(), [""; 0], "searched already");
        let kept = fs::read_dir(dir.path().join("kept")).expect("kept").count();
        assert_eq!(kept, 2);
        for generation in 1..=vapor_shared::constants::runtime::LOG_FILE_GENERATIONS {
            let began = 1_798_165_200_000 + u64::from(generation);
            fs::write(dir.path().join("new"), text(began)).expect("log");
            fs::rename(dir.path().join("new"), rotated_path(&live, generation)).expect("log");
        }
        assert!(!logs.keep(&live), "one more can have come and gone");
    }

    #[test]
    fn a_change_counts_as_applied_only_with_a_line_from_after_it() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let log = dir.path().join("vapord.log");
        assert!(!applied_a_change_since(&log, 0), "no log yet");
        let line =
            |at: u64, text: &str| format!("{at} [INFO] (vapord): {text} keys=resourceLimits\n");
        let filler = line(1_500, "Something else.").repeat(8_000);
        let applied = line(1_000, CONFIG_APPLIED_LINE);
        fs::write(&log, format!("{applied}{}", line(1_200, "Something else."))).expect("log");
        assert!(applied_a_change_since(&log, 1_000));
        assert!(!applied_a_change_since(&log, 1_001), "an older change");
        // The line went aside with its file.
        fs::rename(&log, dir.path().join("vapord.log.1")).expect("rotated");
        fs::write(&log, &filler).expect("log");
        assert!(applied_a_change_since(&log, 1_000));
        fs::write(
            &log,
            format!("{}{filler}", line(2_000, CONFIG_APPLIED_LINE)),
        )
        .expect("log");
        assert!(
            applied_a_change_since(&log, 1_900),
            "before the lines of a storm"
        );
    }

    #[test]
    fn a_full_cloud_explains_its_warning_only_while_the_driver_held_it_full() {
        let line = |at: u64| {
            format!(
                "{at} [WARNING] (vapord): The cloud has no room; uploads wait and are \
                 tried again later. retry_in_seconds=900"
            )
        };
        let spans = [(1_000, Some(2_000)), (5_000, None)];
        assert!(explained_by_a_full_cloud(&line(1_500), &spans));
        assert!(
            explained_by_a_full_cloud(&line(9_000), &spans),
            "the open span"
        );
        assert!(
            !explained_by_a_full_cloud(&line(3_000), &spans),
            "a phase with no fill"
        );
        assert!(
            !explained_by_a_full_cloud(&line(500), &[]),
            "a run with no fill"
        );
        assert!(
            !explained_by_a_full_cloud("1500 [WARNING] (vapord): Sync root is missing", &spans),
            "another warning in the span"
        );
    }

    fn top(path: &str) -> &str {
        path.split('/').next().unwrap_or(path)
    }

    #[test]
    fn a_split_by_top_folder_gives_no_folder_files_of_both_sides() {
        let owned: Vec<String> = [
            "a/one.txt",
            "a/b/two.txt",
            "a/b/c/three.txt",
            "d/four.txt",
            "d/e/five.txt",
            "f.txt",
            "g/six.txt",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let (local, cloud) = split_by_top_folder(owned.clone());
        assert_eq!(local.len() + cloud.len(), owned.len());
        let local_tops: std::collections::BTreeSet<&str> =
            local.iter().map(|path| top(path)).collect();
        let cloud_tops: std::collections::BTreeSet<&str> =
            cloud.iter().map(|path| top(path)).collect();
        assert!(local_tops.is_disjoint(&cloud_tops), "{local:?} {cloud:?}");
        assert!(!local.is_empty() && !cloud.is_empty());
        // So the folders of one side are never folders of the other.
        let local_dirs = directories_of(&local);
        let cloud_dirs = directories_of(&cloud);
        assert!(local_dirs.iter().all(|dir| !cloud_dirs.contains(dir)));

        // The split file by file puts every other file to each side,
        // so the folder `a` holds files of both.
        let (local, cloud) = split_by_file(owned);
        assert_eq!(
            local,
            ["a/one.txt", "a/b/c/three.txt", "d/e/five.txt", "g/six.txt"]
        );
        assert_eq!(cloud, ["a/b/two.txt", "d/four.txt", "f.txt"]);
    }

    #[test]
    fn the_operations_of_the_first_half_are_those_of_its_whole_phases() {
        let phases: Vec<PhaseRecord> = [(100, 10.0), (0, 5.0), (30, 10.0), (7, 5.0)]
            .into_iter()
            .enumerate()
            .map(|(index, (ops, seconds))| {
                serde_json::from_value(serde_json::json!({
                    "index": index, "name": "local-churn", "ops": ops, "seconds": seconds,
                    "converge_seconds": 1.0, "violations": [], "faults": [],
                    "unexpected_warnings": [],
                }))
                .expect("a phase")
            })
            .collect();
        for (seconds, operations) in [(19, 0), (20, 100), (49, 100), (50, 130), (60, 137)] {
            let run = Duration::from_secs(seconds);
            let counted = operations_by_half(run, "bulk", false, &phases);
            assert_eq!(counted, Some(operations), "{seconds} s");
        }
        let run = Duration::from_secs(60);
        assert_eq!(operations_by_half(run, "bulk", true, &phases), None);
        assert_eq!(operations_by_half(run, "large", false, &phases), None);
    }

    #[test]
    fn a_cut_fires_only_with_room_for_itself_and_its_verdict() {
        let room = Duration::from_secs(LONGEST_CUT_SECONDS + (RECOVERY_MINUTES + 1) * 60);
        let short = room - Duration::from_secs(1);
        let never = || panic!("no chance is drawn");
        assert!(a_cut_fires(PhaseKind::LocalChurn, room, None, never));
        assert!(
            !a_cut_fires(PhaseKind::LocalChurn, short, None, never),
            "a first cut with no room for its verdict"
        );
        assert!(!a_cut_fires(PhaseKind::Seed, room, None, never));
        assert!(!a_cut_fires(PhaseKind::Quiet, room, None, never));
        assert!(
            !a_cut_fires(PhaseKind::BothChurn, room, Some(false), never),
            "the last cut waits for its verdict"
        );
        assert!(!a_cut_fires(PhaseKind::BothChurn, short, Some(true), never));
        assert!(a_cut_fires(PhaseKind::Conflicts, room, Some(true), || true));
        assert!(!a_cut_fires(PhaseKind::Conflicts, room, Some(true), || {
            false
        }));
    }

    #[test]
    fn a_run_that_ends_too_few_cycles_is_red() {
        let red = |least, done| too_little_work(least, done, "round(s)");
        assert!(red(0, 0).is_none(), "nobody asked for one");
        assert!(red(1, 1).is_none() && red(1, 3).is_none());
        let red = red(3, 2).expect("too few");
        assert_eq!(red.kind, "too-little-work");
        assert!(red.detail.starts_with("2 round(s) ended"), "{}", red.detail);
    }

    #[test]
    fn a_run_that_plans_a_cut_and_judges_none_has_no_verdict() {
        let violation = no_cut_judged(true, 0, 0).expect("no cut fired");
        assert_eq!(violation.kind, "network-cut-unjudged");
        assert!(
            no_cut_judged(true, 1, 1).is_some(),
            "the one cut is unjudged"
        );
        assert!(
            no_cut_judged(true, 2, 1).is_none(),
            "an earlier cut gave the verdict"
        );
        assert!(no_cut_judged(false, 0, 0).is_none(), "the plan has no cut");
    }

    #[test]
    fn a_cut_that_only_met_answers_did_not_reach_the_daemon() {
        let answers_only = Attempts {
            attempts: 12,
            failed: 4,
            unreachable: 0,
        };
        let violation = cut_unseen(90.0, answers_only).expect("429s are answers");
        assert_eq!(violation.kind, "network-cut-unseen");
        let met = Attempts {
            attempts: 12,
            failed: 4,
            unreachable: 1,
        };
        assert!(cut_unseen(90.0, met).is_none());
        assert!(cut_unseen(90.0, Attempts::default()).is_some());
    }
}
