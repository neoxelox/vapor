//! Runs the scenario list: builds the product binaries, provisions one
//! sandbox per scenario, applies the `needs` filter, runs the body and
//! the epilogue, and writes the report. A failed scenario keeps its
//! sandbox and prints diagnostics; a green run removes everything
//! unless asked to keep it.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::daemon::DaemonKind;
use crate::drive::DriveRun;
use crate::host::{Host, Need, Provider};
use crate::report::{HostSummary, RunReport, ScenarioResult, Summary, Verdict, console_line};
use crate::sandbox::{self, Sandbox};
pub use crate::scenario::RunPaths;
use crate::secrets::SecretGuard;

use crate::scenario::{Ctx, Expect, Scenario};
use crate::{Failure, scenarios};

#[derive(Clone, Debug)]
pub struct RunOptions {
    pub repo_root: PathBuf,
    /// Only these scenario ids (empty = all).
    pub only: Vec<String>,
    pub keep: bool,
    pub skip_build: bool,
    pub full: bool,
    pub provider: Provider,
    pub daemon_kind: DaemonKind,
    /// Where to write the JSON report (default: inside the run root).
    pub json_path: Option<PathBuf>,
    /// Scenarios run at once. Each has its own sandbox, runtime
    /// directory, and socket, so they are independent; what they share
    /// is the host's CPU and disk, which the deadline scale accounts
    /// for.
    pub jobs: usize,
    /// See [`RunPaths::seed`].
    pub seed: u64,
}

/// The seed of the whole suite.
pub const DEFAULT_SEED: u64 = 1;

/// The whole suite draws the same steps each time, so no pull request meets steps that
/// nobody ran before. A run that names its scenarios draws other ones: each round finds
/// more.
pub fn default_seed_for(only: &[String]) -> u64 {
    if only.is_empty() {
        return DEFAULT_SEED;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(DEFAULT_SEED, |now| u64::from(now.subsec_nanos()))
}

/// One scenario per core. A scenario is mostly a daemon waiting on its
/// own timers, so the host stays far from saturated: twelve at once
/// on twelve cores used a third of the CPU and moved no scenario's
/// clock. A virtual Mac takes more, because no person works on it. A
/// GitHub-hosted one has three cores, and one scenario for each made the
/// suite last 22 minutes.
pub fn default_jobs() -> usize {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    if vapor_virtual_mac::refusal().is_none() {
        cores * JOBS_PER_CORE_OF_A_VIRTUAL_MAC
    } else {
        cores
    }
}

/// A guest with four cores ran the suite at three for each core with a
/// quarter of its CPU.
const JOBS_PER_CORE_OF_A_VIRTUAL_MAC: usize = 6;

/// How many Google Drive scenarios run at a time. Every one of them
/// talks to one account, which other runs and other people use at the
/// same moment, and Google limits the requests of an account as a
/// whole. Three keeps a run to a few requests a second and still ends
/// the suite in about the time of its two longest scenarios.
pub const DRIVE_JOBS: usize = 3;

/// The number of scenarios at a time when the run did not say.
pub fn default_jobs_for(provider: Provider) -> usize {
    match provider {
        Provider::Filesystem => default_jobs(),
        Provider::Gdrive => DRIVE_JOBS.min(default_jobs()),
    }
}

/// Deadlines grow by half per extra sandbox sharing the host.
pub fn deadline_scale_percent(jobs: usize) -> u32 {
    let extra = u32::try_from(jobs.saturating_sub(1)).unwrap_or(u32::MAX);
    100u32.saturating_add(extra.saturating_mul(50)).min(400)
}

pub fn e2e_root(repo_root: &Path) -> PathBuf {
    repo_root.join(".vapor").join("e2e")
}

/// Short run id: keeps every sandbox path under the Unix socket-address
/// budget so scenarios can assert canonical socket placement.
pub fn new_run_id(prefix: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!(
        "{prefix}-{:06}-{}",
        now % 1_000_000,
        std::process::id() % 100_000
    )
}

/// Builds `vapor` and `vapord` in debug mode.
pub fn build_product(repo_root: &Path) -> Result<(), Failure> {
    build_product_profile(repo_root, false)
}

/// Builds `vapor` and `vapord`; `release` selects the optimized
/// profile the shipped binaries use (the soak's SLO cells need it,
/// since a debug daemon burns CPU no user would see).
pub fn build_product_profile(repo_root: &Path, release: bool) -> Result<(), Failure> {
    println!(
        "[e2e] building vapor + vapord (cargo build{} -p vapor-cli -p vapor-daemon)",
        if release { " --release" } else { "" }
    );
    let mut command = Command::new("cargo");
    command.args(["build", "--quiet", "-p", "vapor-cli", "-p", "vapor-daemon"]);
    if release {
        command.arg("--release");
    }
    // The binaries under test never carry a built-in Google Drive
    // client (see `refuse_built_in_oauth_client`).
    for name in GDRIVE_CLIENT_ENV {
        command.env_remove(name);
    }
    command.env_remove(crate::drive::SIGN_IN_VARIABLE);
    let status = command
        .arg("--manifest-path")
        .arg(repo_root.join("Cargo.toml"))
        .status()
        .map_err(|error| Failure::new(format!("cannot run cargo: {error}")))?;
    if !status.success() {
        return Err(Failure::new("cargo build of vapor + vapord failed"));
    }
    Ok(())
}

const GDRIVE_CLIENT_ENV: [&str; 2] = [
    vapor_shared::constants::env::VAPOR_GDRIVE_CLIENT_ID,
    vapor_shared::constants::env::VAPOR_GDRIVE_CLIENT_SECRET,
];

/// Refuses a `vapor` binary that was built with a Google Drive OAuth
/// client. A sandbox has a secret scope of its own, so it cannot read
/// the sign-in of the real install; this is the second barrier, and it
/// keeps a test binary from ever starting a real sign-in. The harness
/// builds without a client; this catches `--skip-build` over binaries
/// built some other way. With the runtime override removed, an `ok`
/// doctor row can only mean a built-in client.
pub fn refuse_built_in_oauth_client(cli_bin: &Path, scratch: &Path) -> Result<(), Failure> {
    let mut command = Command::new(cli_bin);
    command
        .args(["doctor", "--json"])
        .env(vapor_shared::constants::env::VAPOR_DIR, scratch);
    crate::sandbox::pin_home(&mut command, scratch);
    for name in GDRIVE_CLIENT_ENV {
        command.env_remove(name);
    }
    command.env_remove(crate::drive::SIGN_IN_VARIABLE);
    command.env(
        vapor_shared::constants::env::VAPOR_SECRETS_COMMAND,
        crate::secret_agent::NO_STORE,
    );
    let limit = std::time::Duration::from_secs(90);
    let output = crate::process::run_bounded(command, None, limit, "vapor doctor")?;
    let report: serde_json::Value = serde_json::from_str(&output.stdout)
        .map_err(|error| Failure::new(format!("vapor doctor --json is not JSON: {error}")))?;
    let built_in = report["checks"].as_array().is_some_and(|checks| {
        checks.iter().any(|check| {
            check["name"] == vapor_shared::constants::doctor::CHECK_GDRIVE_OAUTH_CLIENT
                && check["status"] == "ok"
        })
    });
    if built_in {
        return Err(Failure::new(format!(
            "{} carries a built-in Google Drive OAuth client; e2e binaries must not. \
             Rebuild without {} in the build environment (./scripts/e2e.sh without --skip-build does)",
            cli_bin.display(),
            vapor_shared::constants::env::VAPOR_GDRIVE_CLIENT_ID
        )));
    }
    Ok(())
}

pub fn product_paths(repo_root: &Path, daemon_kind: DaemonKind) -> Result<RunPaths, Failure> {
    product_paths_profile(repo_root, daemon_kind, false)
}

pub fn product_paths_profile(
    repo_root: &Path,
    daemon_kind: DaemonKind,
    release: bool,
) -> Result<RunPaths, Failure> {
    // The same directory cargo just built into, so a run with
    // `CARGO_TARGET_DIR` set (a Linux container over a macOS checkout)
    // finds its own binaries and not the host's.
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root.join("target"));
    let debug = target.join(if release { "release" } else { "debug" });
    let exe = |name: &str| {
        if cfg!(windows) {
            debug.join(format!("{name}.exe"))
        } else {
            debug.join(name)
        }
    };
    let cli_bin = exe("vapor");
    let vapord_bin = exe("vapord");
    if !cli_bin.is_file() {
        return Err(Failure::new(format!(
            "vapor binary missing at {} (run without --skip-build, or build that profile)",
            cli_bin.display()
        )));
    }
    if !vapord_bin.is_file() {
        return Err(Failure::new(format!(
            "vapord binary missing at {} (doctor's sibling probe and the daemon scenarios need it)",
            vapord_bin.display()
        )));
    }
    Ok(RunPaths {
        repo_root: repo_root.to_path_buf(),
        cli_bin,
        vapord_bin,
        daemon_kind,
        seed: DEFAULT_SEED,
    })
}

/// The scenarios with the ids or the names of `only`, or all of them.
pub fn select(all: &[Scenario], only: &[String]) -> Result<Vec<Scenario>, Failure> {
    if only.is_empty() {
        return Ok(all.to_vec());
    }
    let mut selected = Vec::new();
    for wanted in only {
        let wanted_upper = wanted.to_ascii_uppercase();
        match all.iter().find(|scenario| {
            scenario.id.eq_ignore_ascii_case(&wanted_upper) || scenario.name == wanted
        }) {
            Some(scenario) => selected.push(*scenario),
            None => {
                return Err(Failure::new(format!(
                    "unknown scenario {wanted:?}; run `vapor-e2e list`"
                )));
            }
        }
    }
    Ok(selected)
}

/// Ends a run with `--full` on a machine that cannot take it, before the
/// first scenario. As a skip, a CI runner that is no longer known as a
/// virtual Mac would lose its scenarios and stay green.
fn check_full(host: &Host) -> Result<(), Failure> {
    match &host.launchd_blocker {
        Some(reason) if host.full && !host.launchd => {
            Err(Failure::new(format!("--full refused: {reason}")))
        }
        _ => Ok(()),
    }
}

/// Runs the suite and returns the report. The process exit code is the
/// caller's decision (`report.is_green()`).
pub fn run(options: &RunOptions) -> Result<RunReport, Failure> {
    let run_id = new_run_id("run");
    let run_root = e2e_root(&options.repo_root).join(&run_id);
    fs::create_dir_all(&run_root)?;
    println!("[e2e] sandbox: {}", run_root.display());
    println!("[e2e] seed: {}", options.seed);

    if !options.skip_build {
        build_product(&options.repo_root)?;
    }
    let paths = RunPaths {
        seed: options.seed,
        ..product_paths(&options.repo_root, options.daemon_kind)?
    };
    if options.provider == Provider::Filesystem {
        refuse_built_in_oauth_client(&paths.cli_bin, &run_root)?;
    }
    let host = Host::detect(&run_root, options.full, options.provider);
    check_full(&host)?;
    // After the build, so a build that fails makes no folder in the
    // account.
    let drive = match options.provider {
        Provider::Filesystem => None,
        Provider::Gdrive => {
            stop_on_a_signal();
            match DriveRun::start(&options.repo_root, &run_root, &run_id) {
                Ok(drive) => Some(drive),
                Err(error) => {
                    // A folder that is still in the account keeps its record.
                    if !run_root.join(crate::drive::RECORD_FILE).exists() {
                        let _ = sandbox::remove_tree(&run_root);
                    }
                    return Err(error);
                }
            }
        }
    };

    let scenarios = select(&scenarios::all(), &options.only)?;
    let mut report = RunReport {
        schema_version: 1,
        run_id: run_id.clone(),
        provider: options.provider.label().to_string(),
        daemon: match options.daemon_kind {
            DaemonKind::CliRun => "vapor-run".to_string(),
            DaemonKind::Vapord => "vapord".to_string(),
        },
        full: options.full,
        host: HostSummary {
            os: host.os.to_string(),
            arch: host.arch.to_string(),
            native_watcher: host.native_watcher,
            case_insensitive_fs: host.case_insensitive_fs,
        },
        sandbox_root: run_root.display().to_string(),
        scenarios: Vec::new(),
        run_findings: Vec::new(),
        summary: Summary::default(),
    };

    // One scenario alone shares the host with nobody, so its deadlines
    // stay as they are.
    let jobs = options.jobs.clamp(1, scenarios.len().max(1));
    crate::wait::set_deadline_scale_percent(deadline_scale_percent(jobs));
    if jobs > 1 {
        println!(
            "[e2e] {jobs} scenarios at a time; deadlines scaled to {}%",
            crate::wait::deadline_scale_percent()
        );
    }
    let started = Instant::now();
    let last_durations =
        RunReport::durations_from(&e2e_root(&options.repo_root).join("last-result.json"));
    let results = run_all(
        &scenarios,
        jobs,
        &last_durations,
        &Run {
            host: &host,
            paths: &paths,
            root: &run_root,
            keep: options.keep,
            drive: drive.as_ref(),
        },
    );
    if jobs > 1 {
        let unknown = unknown_long_ones(&scenarios, &results);
        if !unknown.is_empty() {
            println!(
                "[e2e] these took long and are not in the list of the longest ones (LONGEST in tools/e2e/src/runner.rs), so a run with no record starts them late: {}",
                unknown.join(", ")
            );
        }
    }
    let mut keep_root = options.keep || results.iter().any(|result| result.sandbox.is_some());
    report.scenarios = results;
    if crate::wait::stop_requested() {
        // Its skips are no pass: a gate that runs this must stop.
        report
            .run_findings
            .push("the run was stopped before its end".to_string());
    }
    if let Some(drive) = &drive {
        // The folder of the run ends in the account whatever the
        // verdict. Then everything the run leaves on this machine is
        // searched for the sign-in.
        report.recompute_summary(started.elapsed().as_secs_f64());
        if let Err(error) = drive.finish(report.is_green() && !keep_root) {
            report.run_findings.push(error.message);
            // The record of the folder is in the run directory, and
            // the next run removes the folder by it.
            keep_root = true;
        }
        for place in [
            run_root.clone(),
            vapor_shared::runtime_paths::vapor_directory(),
        ] {
            report
                .run_findings
                .extend(remove_leaks(&place, &place, &drive.guard));
        }
    }
    report.recompute_summary(started.elapsed().as_secs_f64());

    let json_path = options
        .json_path
        .clone()
        .unwrap_or_else(|| run_root.join("e2e-result.json"));
    // When the run root is about to be removed, the report must live
    // outside it.
    let json_path = if !keep_root && json_path.starts_with(&run_root) {
        e2e_root(&options.repo_root).join("last-result.json")
    } else {
        json_path
    };
    report.write(&json_path)?;
    if let Some(drive) = &drive {
        let leaks = remove_leaks(&json_path, &json_path, &drive.guard);
        if !leaks.is_empty() {
            report.run_findings.extend(leaks);
            println!(
                "[e2e] the report held a secret and was removed: {}",
                json_path.display()
            );
        }
    }
    for finding in &report.run_findings {
        println!("[e2e]   run: {finding}");
    }

    let summary = &report.summary;
    println!(
        "[e2e] {}: {} passed, {} failed, {} skipped, {} known gaps, {} unexpected passes ({:.1}s)",
        if report.is_green() { "OK" } else { "RED" },
        summary.passed,
        summary.failed,
        summary.skipped,
        summary.known_gaps,
        summary.unexpected_passes,
        summary.seconds
    );
    println!("[e2e] report: {}", json_path.display());
    if keep_root {
        println!(
            "[e2e] sandbox preserved at {} (remove with ./scripts/clean.sh)",
            run_root.display()
        );
    } else {
        sandbox::remove_tree(&run_root)?;
    }
    Ok(report)
}

/// The scenarios that take 45 seconds or more, the longest first. A run
/// with no record of an earlier one, as on a CI runner, starts with them,
/// so that none of them starts last and keeps the run open alone. The first
/// five need Google Drive.
const LONGEST: [&str; 37] = [
    "S303", "S308", "S281", "S148", "S149", "S376", "S377", "S350", "S276", "S298", "S275", "S283",
    "S271", "S225", "S272", "S244", "S218", "S354", "S95", "S250", "S290", "S268", "S280", "S270",
    "S249", "S252", "S305", "S123", "S98", "S224", "S192", "S274", "S122", "S234", "S321", "S150",
    "S245",
];

/// How many seconds make a scenario one of [`LONGEST`].
const LONG: f64 = 45.0;

/// The scenarios that took long and that [`LONGEST`] does not know, with a third
/// more than its number, because a busy runner is slower. A run with no record
/// starts them late. The launchd round-trip needs no place in the list.
fn unknown_long_ones(scenarios: &[Scenario], results: &[ScenarioResult]) -> Vec<&'static str> {
    let took_long = |id: &str| {
        let mut results = results.iter();
        // One that failed can have waited until its deadline.
        results.any(|result| {
            result.id == id && result.verdict == Verdict::Pass && result.seconds >= LONG * 4.0 / 3.0
        })
    };
    let mut ids = Vec::new();
    for scenario in scenarios {
        if !LONGEST.contains(&scenario.id)
            && !scenario.needs.contains(&Need::Launchd)
            && took_long(scenario.id)
        {
            ids.push(scenario.id);
        }
    }
    ids
}

/// The scenarios in the order that they start, each with its place in the
/// catalog. The launchd round-trip is the first one: real crash-loop
/// backoff and the tick of the supervisor make it long. Then the ones
/// that the last run has no time for, and then the longest first, by the
/// time of the last run.
fn start_order(
    scenarios: &[Scenario],
    last_durations: &BTreeMap<String, f64>,
) -> VecDeque<(usize, Scenario)> {
    let rank = |scenario: &Scenario| {
        if scenario.needs.contains(&Need::Launchd) {
            return (3, 0.0);
        }
        if let Some(seconds) = last_durations.get(scenario.id) {
            return (0, *seconds);
        }
        match LONGEST.iter().rev().position(|id| *id == scenario.id) {
            Some(place) => (2, place as f64),
            None => (1, 0.0),
        }
    };
    let mut ordered: Vec<(usize, Scenario)> = scenarios.iter().copied().enumerate().collect();
    // A stable sort: the order of the catalog breaks a tie.
    ordered.sort_by(|(_, a), (_, b)| {
        let (a, b) = (rank(a), rank(b));
        b.0.cmp(&a.0).then(b.1.total_cmp(&a.1))
    });
    ordered.into()
}

/// Runs every scenario, `jobs` at a time, and returns the results in
/// catalog order.
fn run_all(
    scenarios: &[Scenario],
    jobs: usize,
    last_durations: &BTreeMap<String, f64>,
    run: &Run,
) -> Vec<ScenarioResult> {
    let queue = Mutex::new(start_order(scenarios, last_durations));
    let results: Mutex<Vec<(usize, ScenarioResult)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                loop {
                    let next = queue.lock().expect("queue").pop_front();
                    let Some((index, scenario)) = next else {
                        break;
                    };
                    let result = run_one(&scenario, run);
                    results.lock().expect("results").push((index, result));
                }
            });
        }
    });
    let mut results = results.into_inner().expect("results");
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

/// Failures, notes, and diagnostics of one scenario run.
type Outcome = (Vec<Failure>, Vec<String>, Option<String>);

/// What every scenario of one run shares.
struct Run<'a> {
    host: &'a Host,
    paths: &'a RunPaths,
    /// The directory of the run; each scenario gets a sandbox in it.
    root: &'a Path,
    keep: bool,
    /// The Google Drive side, in a run with that provider.
    drive: Option<&'a Arc<DriveRun>>,
}

fn run_one(scenario: &Scenario, run: &Run) -> ScenarioResult {
    let Run {
        host,
        paths,
        root: run_root,
        keep,
        drive,
    } = *run;
    let mut result = ScenarioResult {
        id: scenario.id.to_string(),
        name: scenario.name.to_string(),
        proves: scenario.proves.to_string(),
        verdict: Verdict::Skip,
        reasons: Vec::new(),
        seconds: 0.0,
        sandbox: None,
        notes: Vec::new(),
    };
    let skip_reason = scenario
        .needs
        .iter()
        .find_map(|need| {
            let reason = host.check(*need).err()?;
            // Every scenario with this need has another place to run.
            Some(if need.runs_in_a_guest() && host.os == "macos" {
                format!(
                    "{reason}. It runs in a guest: ./scripts/vm.sh --e2e --only {}",
                    scenario.id
                )
            } else {
                reason
            })
        })
        .or_else(|| crate::wait::stop_requested().then(|| "the run was stopped".to_string()));
    if let Some(reason) = skip_reason {
        result.reasons.push(reason);
        // A skip is never silent: the line names the scenario and
        // the need that the host or the run does not meet.
        println!("{}", console_line(&result));
        return result;
    }

    // In a run that hangs, the scenario with this line and no verdict is
    // the one to look at.
    println!("[e2e] START {}: {}", scenario.id, scenario.name);
    let started = Instant::now();
    let scenario_root = run_root.join(scenario.id);
    let mut hung = false;
    let outcome = (|| -> Result<Outcome, Failure> {
        let sandbox = Sandbox::create(&scenario_root)?;
        let sandbox = if scenario.needs.contains(&Need::Full) {
            sandbox.keeping_user_home()
        } else {
            sandbox
        };
        let mut ctx = Ctx::new(host.clone(), paths.clone(), sandbox)?;
        if let Some(drive) = drive {
            ctx = ctx.with_drive(drive.clone());
        }
        // A scenario that panics fails as one that returns an error
        // does: its daemons stop, and its sandbox is searched.
        let body =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (scenario.run)(&mut ctx)))
                .unwrap_or_else(|panic| {
                    let text = panic
                        .downcast_ref::<&str>()
                        .map(|text| (*text).to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_default();
                    Err(Failure::new(format!("the scenario panicked: {text}")))
                });
        // A command that hung comes first: it is why the rest failed, and the
        // verdict of the scenario quotes the first failure.
        let mut failures = crate::cli::hangs_under(&scenario_root);
        hung = !failures.is_empty();
        if let Err(error) = body
            && !failures.contains(&error)
        {
            failures.push(error);
        }
        failures.extend(ctx.epilogue());
        let diagnostics = if failures.is_empty() {
            None
        } else {
            Some(ctx.diagnostics())
        };
        if let Some(seed) = ctx.seed_that_was_read()
            && !failures.is_empty()
        {
            let again = format!("--only {} --seed {seed} repeats its steps", scenario.id);
            failures.push(Failure::new(again));
        }
        let notes = ctx.notes.clone();
        ctx.release();
        Ok((failures, notes, diagnostics))
    })();
    let outcome = match drive {
        None => outcome,
        Some(drive) => without_secrets(outcome, &scenario_root, &drive.guard),
    };
    result.seconds = started.elapsed().as_secs_f64();

    let (failures, notes, diagnostics) = match outcome {
        Ok(triple) => triple,
        Err(error) => (vec![error], Vec::new(), None),
    };
    result.notes = notes;

    let failed = !failures.is_empty();
    result.verdict = match (scenario.expect, failed) {
        (Expect::Pass, false) => Verdict::Pass,
        (Expect::Pass, true) => Verdict::Fail,
        // A command that hung is not the gap.
        (Expect::KnownGap(_), true) if hung => Verdict::Fail,
        (Expect::KnownGap(_), true) => Verdict::KnownGap,
        (Expect::KnownGap(_), false) => Verdict::UnexpectedPass,
    };
    result.reasons = failures.iter().map(|f| f.message.clone()).collect();
    if let Expect::KnownGap(task) = scenario.expect {
        match result.verdict {
            Verdict::KnownGap => result.notes.push(format!("known gap tracked as {task}")),
            Verdict::UnexpectedPass => result.reasons.push(format!(
                "known-gap scenario passed; remove the marker ({task})"
            )),
            _ => {}
        }
    }

    // A known gap is a failure someone will want to look at too.
    let preserve = keep || result.verdict.is_red() || matches!(result.verdict, Verdict::KnownGap);
    if preserve {
        result.sandbox = Some(scenario_root.display().to_string());
    } else {
        let _ = sandbox::remove_tree(&scenario_root);
    }
    // One lock for the whole block, so parallel scenarios never
    // interleave their lines.
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if result.verdict.is_red() || matches!(result.verdict, Verdict::KnownGap) {
        for reason in &result.reasons {
            let _ = writeln!(out, "[e2e]   {}: {reason}", scenario.id);
        }
    }
    if result.verdict.is_red()
        && let Some(diagnostics) = diagnostics
    {
        let _ = writeln!(out, "[e2e] ---- diagnostics {} ----", scenario.id);
        for line in diagnostics.lines() {
            let _ = writeln!(out, "[e2e]   {line}");
        }
        let _ = writeln!(out, "[e2e] ---------------------");
    }
    let _ = writeln!(out, "{}", console_line(&result));
    result
}

/// What a Google Drive scenario leaves, with no secret in it: every
/// file of its sandbox is searched, a file that holds one is removed,
/// and the texts the harness prints lose theirs. Each finding fails
/// the scenario and names the place and the kind of secret, never the
/// secret.
fn without_secrets(
    outcome: Result<Outcome, Failure>,
    scenario_root: &Path,
    guard: &SecretGuard,
) -> Result<Outcome, Failure> {
    let (mut failures, mut notes, mut diagnostics) = match outcome {
        Ok(triple) => triple,
        Err(error) => (vec![error], Vec::new(), None),
    };
    let mut printed = std::collections::BTreeSet::new();
    let mut scrub = |text: &mut String| {
        let (clean, kinds) = guard.scrub(text);
        *text = clean;
        printed.extend(kinds);
    };
    failures
        .iter_mut()
        .for_each(|failure| scrub(&mut failure.message));
    notes.iter_mut().for_each(&mut scrub);
    if let Some(diagnostics) = diagnostics.as_mut() {
        scrub(diagnostics);
    }
    failures.extend(printed.into_iter().map(|what| {
        Failure::new(format!(
            "what the scenario was about to print held {what}; it was taken out of the text"
        ))
    }));
    failures.extend(
        remove_leaks(scenario_root, scenario_root, guard)
            .into_iter()
            .map(Failure::new),
    );
    Ok((failures, notes, diagnostics))
}

/// Searches `place` for secrets and removes each file that holds one,
/// so no secret stays in what a run leaves. Returns one line for each
/// finding, with the path relative to `base`.
pub fn remove_leaks(place: &Path, base: &Path, guard: &SecretGuard) -> Vec<String> {
    guard
        .scan_tree(place)
        .into_iter()
        .map(|leak| {
            let removed = fs::remove_file(&leak.path).is_ok() || !leak.path.exists();
            let shown = leak.path.strip_prefix(base).unwrap_or(&leak.path);
            let shown = if shown.as_os_str().is_empty() {
                leak.path.as_path()
            } else {
                shown
            };
            format!(
                "{} held {}; the file {}",
                shown.display(),
                leak.what,
                if removed {
                    "was removed"
                } else {
                    "could not be removed: remove it by hand"
                }
            )
        })
        .collect()
}

/// A Google Drive run made a folder in an account, and it has to move
/// it to the trash also when a person stops the run or closes its
/// terminal. So the first SIGINT, SIGTERM, or SIGHUP only asks every wait
/// to end; the scenarios stop their daemons and the run cleans up. A
/// second signal ends the process at once. A SIGHUP that `nohup` turned
/// off stays off.
pub fn stop_on_a_signal() {
    #[cfg(unix)]
    {
        extern "C" fn on_signal(signal: libc::c_int) {
            crate::wait::request_stop();
            // SAFETY: `signal` is async-signal-safe, and the number is
            // the one this handler was called for.
            unsafe {
                libc::signal(signal, libc::SIG_DFL);
            }
        }
        let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // SAFETY: the handler stores one atomic flag and restores the
        // default action, both of which a signal handler may do.
        unsafe {
            libc::signal(libc::SIGINT, handler);
            libc::signal(libc::SIGTERM, handler);
            if libc::signal(libc::SIGHUP, handler) == libc::SIG_IGN {
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
            }
        }
    }
}

/// Finds the repository root from the running executable
/// (`<root>/target/<profile>/vapor-e2e`) or the working directory.
pub fn discover_repo_root() -> Result<PathBuf, Failure> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        candidates.extend(exe.ancestors().map(Path::to_path_buf));
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.extend(cwd.ancestors().map(Path::to_path_buf));
    }
    for candidate in candidates {
        let manifest = candidate.join("Cargo.toml");
        if manifest.is_file()
            && fs::read_to_string(&manifest).is_ok_and(|text| text.contains("[workspace]"))
            && candidate.join("scripts").join("e2e.sh").is_file()
        {
            return Ok(candidate);
        }
    }
    Err(Failure::new(
        "cannot find the repository root; pass --repo-root",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_scenarios_start_first() {
        let all = scenarios::all();
        let ids = |last: &BTreeMap<String, f64>| -> Vec<&str> {
            start_order(&all, last)
                .iter()
                .map(|(_, scenario)| scenario.id)
                .collect()
        };
        // With no record: the round-trip, the known long ones, and the
        // rest in the order of the catalog.
        let order = ids(&BTreeMap::new());
        assert_eq!(order.len(), all.len());
        assert_eq!(order[0], "R01");
        assert_eq!(order[1..=LONGEST.len()], LONGEST, "an id of no scenario?");
        assert_eq!(order[LONGEST.len() + 1..][..2], ["S01", "S02"]);
        // With one, the time of the last run counts, and a scenario that
        // it does not know goes before.
        let mut last: BTreeMap<String, f64> = all.iter().map(|s| (s.id.to_string(), 1.0)).collect();
        last.insert("S03".to_string(), 9.0);
        last.remove("S05");
        assert_eq!(ids(&last)[..4], ["R01", "S05", "S03", "S01"]);
    }

    #[test]
    fn a_long_scenario_that_is_not_in_the_list_is_named() {
        let all = scenarios::all();
        let took = |id: &str, seconds: f64| ScenarioResult {
            id: id.to_string(),
            name: String::new(),
            proves: String::new(),
            verdict: Verdict::Pass,
            reasons: Vec::new(),
            seconds,
            sandbox: None,
            notes: Vec::new(),
        };
        let results = [
            took("R01", 70.0),
            took("S01", 61.0),
            took("S02", 50.0),
            ScenarioResult {
                verdict: Verdict::Fail,
                ..took("S03", 120.0)
            },
            took(LONGEST[5], 200.0),
        ];
        assert_eq!(unknown_long_ones(&all, &results), ["S01"]);
    }

    #[test]
    fn a_run_with_full_ends_on_a_machine_that_cannot_take_it() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let host = |full: bool, blocker: Option<&str>| Host {
            full,
            launchd: blocker.is_none(),
            launchd_blocker: blocker.map(str::to_string),
            ..Host::detect(directory.path(), false, Provider::Filesystem)
        };
        let failure = check_full(&host(true, Some("this Mac is not a virtual Mac")))
            .expect_err("the run ends");
        assert_eq!(
            failure.message,
            "--full refused: this Mac is not a virtual Mac"
        );
        assert!(check_full(&host(true, None)).is_ok());
        // Without `--full` the round-trip is a skip by name.
        assert!(check_full(&host(false, Some("run with --full to include it"))).is_ok());
    }
}
