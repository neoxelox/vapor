//! The latency half of the Tier 2 gate: what a user waits for,
//! measured through the real `vapor` and `vapord`, and checked against
//! budgets that runs on the same class of host measured.
//!
//! The cases are in [`cases`], the figures in [`spec`], the budgets and
//! the rule that makes them in [`budgets`]. `scripts/perf.sh` runs this
//! after the soak cell. Document:
//! `docs/performance/acceptance-budgets-and-benchmark-harness.md`.

pub mod bench;
pub mod budgets;
pub mod cases;
pub mod spec;
pub mod supervisor;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use vapor_e2e::daemon::DaemonKind;
use vapor_e2e::host::{Host, Need, Provider};
use vapor_e2e::runner::{self, RunPaths};

use crate::Failure;
use crate::perf::bench::{Bench, DrivePlace, HostControls};
use crate::perf::budgets::{BudgetFile, Limit, median, number, percentile};
use crate::perf::spec::{Better, Group, SPECS, Spec, spec};
use crate::report::{Report, write_json};

#[derive(Clone, Debug)]
pub struct Config {
    pub repo_root: PathBuf,
    /// Build and run the release profile, which is what a user has.
    pub release: bool,
    pub skip_build: bool,
    pub keep: bool,
    /// How many times the suite runs. More than one measures budgets
    /// and gates nothing.
    pub rounds: usize,
    /// Only these groups (empty: all).
    pub only: Vec<Group>,
    /// The class of host whose budgets gate the run. With none, the
    /// figures are printed and gate nothing.
    pub budgets: Option<String>,
    /// The reports of the soak cells, one for each round, for the
    /// figures that come from them.
    pub soak_reports: Vec<PathBuf>,
    /// Add the supervisor case, which installs a real service. Only a
    /// GitHub-hosted runner may: the run refuses it anywhere else.
    pub supervisor: bool,
    /// Run the one-change cases with the cloud folder in the Google
    /// Drive test account, and no other group.
    pub drive: Option<DrivePlace>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Figure {
    pub id: String,
    /// The figure that counts: the median of the samples unless the
    /// spec says otherwise.
    pub value: f64,
    pub samples: Vec<f64>,
    /// What each sample is made of, in the order of the samples, where
    /// the case keeps it: for `remote-apply-growth`, the seconds of the
    /// four quarters of each batch. A ratio alone does not say which of
    /// its two sides moved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Vec<f64>>,
}

/// One pass over the suite.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Round {
    pub figures: Vec<Figure>,
    /// A group that stopped, with the reason.
    pub failures: Vec<String>,
    /// What a reader should look at and no budget judges: a sample far
    /// from the median of its case.
    #[serde(default)]
    pub notes: Vec<String>,
    pub seconds: f64,
    /// The load average of the host over 1, 5, and 15 minutes when the
    /// round started and when it ended, where the host gives one. They
    /// say whether a round that measures budgets had the host alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_at_start: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_at_end: Option<[f64; 3]>,
    /// On Google Drive, the requests of the round that Drive refused
    /// for its rate limit or its quota. A rate limit makes a figure of
    /// Drive slower with no slower build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive_rate_limited: Option<RateLimited>,
}

/// Requests that Google Drive refused for its rate limit or its quota.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RateLimited {
    /// Of the daemons under test.
    pub daemon: u64,
    /// Of the harness: the other device and its looks at the folder.
    pub harness: u64,
}

/// A sample this many times worse than the median of its case gets a
/// note. The median is the figure because one slow sample must not
/// fail a build, and one slow sample is still something a user met.
const NOTE_FACTOR: f64 = 3.0;

impl Round {
    pub fn value(&mut self, id: &str, value: f64, samples: Vec<f64>) {
        debug_assert!(spec(id).is_some(), "{id} has no spec");
        self.figures.push(Figure {
            id: id.to_string(),
            value,
            samples,
            parts: Vec::new(),
        });
    }

    /// Keeps what each sample of the figure `id` is made of, next to it.
    pub fn parts(&mut self, id: &str, parts: Vec<Vec<f64>>) -> Result<(), Failure> {
        let figure = self
            .figures
            .iter_mut()
            .find(|figure| figure.id == id)
            .ok_or_else(|| Failure::new(format!("{id}: no figure to keep the parts of")))?;
        figure.parts = parts;
        Ok(())
    }

    /// Records the median of `samples` as the figure `id`, and a note
    /// for each sample that is far worse than it.
    pub fn median(&mut self, id: &str, samples: Vec<f64>) -> Result<(), Failure> {
        let value =
            median(&samples).ok_or_else(|| Failure::new(format!("{id}: no sample was taken")))?;
        if let Some(spec) = spec(id) {
            for sample in &samples {
                let far = match spec.better {
                    Better::Lower => *sample > value * NOTE_FACTOR,
                    Better::Higher => *sample * NOTE_FACTOR < value,
                };
                if far && value > 0.0 {
                    self.notes.push(format!(
                        "{id}: one sample was {} {unit}, where the median is {} {unit}",
                        number(*sample),
                        number(value),
                        unit = spec.unit.label()
                    ));
                }
            }
        }
        self.value(id, value, samples);
        Ok(())
    }

    pub fn figure(&self, id: &str) -> Option<&Figure> {
        self.figures.iter().find(|figure| figure.id == id)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// Every figure with a budget is inside it.
    Pass,
    /// The host has no measured budgets: the figures gate nothing.
    NoBudgets,
    /// Several rounds: a run that measures budgets and gates nothing.
    Measured,
    /// A figure is over its budget and the host controls are in range.
    SlowBuild,
    /// A figure is over its budget and a host control is out of range:
    /// no verdict on the build.
    HostBusy,
    /// A group stopped before its figures were complete.
    Failed,
}

impl Verdict {
    /// 0 for a run that may pass, 1 for a verdict against the build or
    /// a case that failed, 4 for a run that gives no verdict.
    pub fn exit_code(self) -> u8 {
        match self {
            Verdict::Pass | Verdict::NoBudgets | Verdict::Measured => 0,
            Verdict::SlowBuild | Verdict::Failed => 1,
            Verdict::HostBusy => 4,
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct HostInfo {
    pub os: String,
    pub arch: String,
    pub cpus: usize,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PerfReport {
    pub schema_version: u32,
    pub run_id: String,
    pub host: HostInfo,
    pub profile: String,
    /// The class of host whose budgets gated the run, if any.
    pub budgets: Option<String>,
    pub verdict: Verdict,
    /// The figures over their budget, by id.
    pub over_budget: Vec<String>,
    /// The host controls out of their range, by id.
    pub controls_out_of_range: Vec<String>,
    pub rounds: Vec<Round>,
    pub seconds: f64,
}

impl PerfReport {
    /// Each figure with one value for each round that measured it.
    pub fn figures_by_round(&self) -> BTreeMap<String, Vec<f64>> {
        let mut figures: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        for round in &self.rounds {
            for figure in &round.figures {
                figures
                    .entry(figure.id.clone())
                    .or_default()
                    .push(figure.value);
            }
        }
        figures
    }

    /// The same, without the figures of a group that failed in its
    /// round: what a run that measures budgets may hand to a class. A
    /// group that ended with a failure may have left the two folders
    /// apart, and then its figures are no base for a budget.
    pub fn sound_figures_by_round(&self) -> BTreeMap<String, Vec<f64>> {
        let mut figures: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        for round in &self.rounds {
            for figure in &round.figures {
                let failed = spec(&figure.id).is_none_or(|spec| {
                    let stopped = format!("{}:", spec.group.label());
                    round
                        .failures
                        .iter()
                        .any(|failure| failure.starts_with(&stopped))
                });
                if !failed {
                    figures
                        .entry(figure.id.clone())
                        .or_default()
                        .push(figure.value);
                }
            }
        }
        figures
    }
}

/// The CPUs of this host, as the tool counts them.
pub fn host_cpus() -> usize {
    std::thread::available_parallelism().map_or(0, |cpus| cpus.get())
}

/// The load average of the host over 1, 5, and 15 minutes: from
/// `/proc/loadavg` on Linux, from `sysctl -n vm.loadavg` on macOS, and
/// none where neither answers.
pub fn host_load() -> Option<[f64; 3]> {
    let text = fs::read_to_string("/proc/loadavg").ok().or_else(|| {
        std::process::Command::new("sysctl")
            .args(["-n", "vm.loadavg"])
            .env("LC_ALL", "C")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
    })?;
    load_from(&text)
}

/// The first three numbers of `/proc/loadavg` (`0.52 0.58 0.59 1/389
/// 4242`) or of `vm.loadavg` (`{ 8.33 11.98 13.00 }`).
fn load_from(text: &str) -> Option<[f64; 3]> {
    let mut numbers = text
        .split_whitespace()
        .filter(|word| !matches!(*word, "{" | "}"))
        .map(|word| word.parse::<f64>().ok());
    Some([numbers.next()??, numbers.next()??, numbers.next()??])
}

fn load_text(load: Option<[f64; 3]>) -> String {
    load.map_or_else(
        || "unknown".to_string(),
        |[one, five, fifteen]| format!("{one:.2} {five:.2} {fifteen:.2}"),
    )
}

/// Why a gated run on a host of `cpus` CPUs gives no verdict, if it
/// gives none: the class whose budgets it names comes from hosts with
/// another count. A run of several rounds gates nothing, so any host
/// may measure; `perf-adopt` keeps its figures out of a class of
/// another count. A class that the file does not hold is an error.
pub fn other_host(
    file: &BudgetFile,
    budgets: Option<&str>,
    rounds: usize,
    cpus: usize,
) -> Result<Option<String>, Failure> {
    let Some(id) = budgets.filter(|_| rounds <= 1) else {
        return Ok(None);
    };
    let class = file
        .class(id)
        .ok_or_else(|| Failure::new(format!("no host class {id:?} in the budgets file")))?;
    Ok(class.refuses(cpus))
}

/// The host needs the suite cannot do without, each unmet one named:
/// the daemon's native watcher, and Unix signals for the kill.
pub fn host_blockers(cfg: &Config) -> Vec<String> {
    let root = runner::e2e_root(&cfg.repo_root);
    let _ = fs::create_dir_all(&root);
    let host = Host::detect(&root, false, Provider::Filesystem);
    let mut needs = vec![Need::NativeWatcher, Need::Unix];
    if cfg.drive.is_some() {
        needs.push(Need::SecretStore);
    }
    needs
        .into_iter()
        .filter_map(|need| host.check(need).err())
        .collect()
}

/// Runs the suite and returns its report. The report is also written
/// next to the soak report, under the repository's `.vapor/e2e/`.
pub fn run(cfg: &Config) -> Result<PerfReport, Failure> {
    // Before anything is built or installed.
    if cfg.supervisor {
        supervisor::refuse_unless_hosted_runner().map_err(Failure::new)?;
    }
    let file = BudgetFile::load(&cfg.repo_root)?;
    if !cfg.soak_reports.is_empty() && cfg.soak_reports.len() != cfg.rounds.max(1) {
        return Err(Failure::new(format!(
            "{} soak report(s) for {} round(s): give one for each round, or none",
            cfg.soak_reports.len(),
            cfg.rounds.max(1)
        )));
    }
    // A run of several rounds measures budgets, for a class that may
    // not be in the file yet, and gates nothing.
    if cfg.rounds > 1
        && let Some(id) = &cfg.budgets
    {
        println!(
            "[perf] {} rounds measure budgets: the budgets of {id} gate nothing in this run",
            cfg.rounds
        );
    }
    let class = match cfg.budgets.as_ref().filter(|_| cfg.rounds <= 1) {
        Some(id) => Some(file.class(id).ok_or_else(|| {
            Failure::new(format!(
                "no host class {id:?} in the budgets file; it holds: {}",
                if file.host_classes.is_empty() {
                    "none".to_string()
                } else {
                    file.class_ids().join(", ")
                }
            ))
        })?),
        None => None,
    };
    if !cfg.skip_build {
        runner::build_product_profile(&cfg.repo_root, cfg.release)?;
    }
    let paths = runner::product_paths_profile(&cfg.repo_root, DaemonKind::Vapord, cfg.release)?;
    let run_id = runner::new_run_id("perf");
    let run_root = runner::e2e_root(&cfg.repo_root).join(&run_id);
    fs::create_dir_all(&run_root)?;
    runner::refuse_built_in_oauth_client(&paths.cli_bin, &run_root)?;
    println!("[perf] run {run_id}: sandbox {}", run_root.display());

    // The daemon log of each sandbox outlives it here, for the reader
    // of a figure. The logs of an earlier run must not stand in.
    let logs = runner::e2e_root(&cfg.repo_root).join("perf-last-logs");
    let _ = vapor_e2e::sandbox::remove_tree(&logs);

    let started = Instant::now();
    let mut groups: Vec<Group> = if cfg.drive.is_some() {
        vec![Group::DriveChanges]
    } else if cfg.only.is_empty() {
        Group::RUNNABLE.to_vec()
    } else {
        cfg.only.clone()
    };
    if cfg.supervisor {
        groups.push(Group::Supervisor);
    }
    let mut rounds = Vec::new();
    let mut kept = false;
    for index in 1..=cfg.rounds.max(1) {
        let round_root = run_root.join(format!("r{index}"));
        let mut round = Round {
            load_at_start: host_load(),
            ..Round::default()
        };
        let round_started = Instant::now();
        let mut controls = HostControls::default();
        for group in &groups {
            println!("[perf] round {index}: {} starting", group.label());
            let group_started = Instant::now();
            let preserved = run_group(
                *group,
                &paths,
                &round_root,
                &logs.join(format!("r{index}")),
                cfg,
                &mut round,
                &mut controls,
            );
            kept |= preserved;
            println!(
                "[perf] round {index}: {} done in {:.0} s",
                group.label(),
                group_started.elapsed().as_secs_f64()
            );
        }
        host_figures(&controls, &mut round);
        // A report that cannot be read fails the round and keeps the
        // figures that the suite measured.
        if let Some(path) = cfg.soak_reports.get(index - 1)
            && let Err(error) = soak_cell_figures(path, &mut round)
        {
            round.failures.push(format!("soak-cell: {error}"));
        }
        round.seconds = round_started.elapsed().as_secs_f64();
        round.load_at_end = host_load();
        println!(
            "[perf] round {index}: load average of the host {} at the start, {} at the end",
            load_text(round.load_at_start),
            load_text(round.load_at_end)
        );
        rounds.push(round);
    }

    let limits = class.map(|class| file.limits(class)).unwrap_or_default();
    if let [round] = &mut rounds[..] {
        let expected = |spec: &Spec| owed(spec, &groups, !cfg.soak_reports.is_empty());
        for id in missing_figures(round, &limits, expected) {
            round.failures.push(format!(
                "{id}: the run gave no figure, and its host class has a budget for it"
            ));
        }
    }
    let mut report = PerfReport {
        schema_version: 1,
        run_id,
        host: HostInfo {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            cpus: host_cpus(),
        },
        profile: if cfg.release { "release" } else { "debug" }.to_string(),
        budgets: class.map(|class| class.id.clone()),
        verdict: Verdict::Pass,
        over_budget: Vec::new(),
        controls_out_of_range: Vec::new(),
        rounds,
        seconds: started.elapsed().as_secs_f64(),
    };
    judge(&mut report, &limits);
    if report.rounds.len() > 1 {
        print_rounds(&report, &file);
    } else {
        print_figures(&report, &limits);
    }
    print_verdict(&report, &file, &limits);

    for (index, round) in report.rounds.iter().enumerate() {
        for note in &round.notes {
            println!("[perf] NOTE  round {}: {note}", index + 1);
        }
    }
    println!("[perf] daemon logs: {}", logs.display());

    let report_path = run_root.join("perf-report.json");
    write_json(&report_path, &report)?;
    let last = runner::e2e_root(&cfg.repo_root).join("perf-last-report.json");
    fs::copy(&report_path, &last)?;
    println!("[perf] report: {}", last.display());
    if kept {
        println!(
            "[perf] sandbox preserved at {} (remove with ./scripts/clean.sh)",
            run_root.display()
        );
    } else {
        let _ = vapor_e2e::sandbox::remove_tree(&run_root);
    }
    Ok(report)
}

/// Runs one group in a sandbox of its own. A group that fails keeps
/// its sandbox and is named in the round; the other groups still run.
/// Returns whether the sandbox was kept.
fn run_group(
    group: Group,
    paths: &RunPaths,
    round_root: &Path,
    log_dir: &Path,
    cfg: &Config,
    round: &mut Round,
    controls: &mut HostControls,
) -> bool {
    let keep = cfg.keep;
    let outcome = (|| -> Result<(), Failure> {
        if group == Group::Adapter {
            let dir = round_root.join(group.label());
            fs::create_dir_all(&dir)?;
            return cases::adapter(&dir, round);
        }
        let mut bench = match (group, &cfg.drive) {
            (Group::Supervisor, _) => {
                Bench::create_keeping_user_home(paths, round_root, group.label(), log_dir)?
            }
            (Group::DriveChanges, Some(place)) => {
                Bench::create_on_drive(paths, round_root, group.label(), log_dir, place)?
            }
            (Group::DriveChanges, None) => {
                return Err(Failure::new(
                    "the Google Drive cases need a cloud folder in Google Drive",
                ));
            }
            _ => Bench::create(paths, round_root, group.label(), log_dir)?,
        };
        let outcome = match group {
            Group::Changes => cases::changes(&mut bench, round),
            Group::Bulk => cases::bulk(&mut bench, round),
            Group::TenThousand => cases::ten_thousand(&mut bench, round),
            Group::RemoteApply => cases::remote_apply(&mut bench, round),
            Group::DriveChanges => cases::drive_changes(&mut bench, round),
            Group::Supervisor => supervisor::supervisor(&mut bench, &paths.vapord_bin, round),
            Group::Adapter | Group::SoakCell | Group::Host => Ok(()),
        };
        let finished = bench.finish().map(|host| controls.merge(host));
        if let Some(counts) = bench.rate_limited() {
            round.drive_rate_limited = Some(counts);
        }
        // A folder in Google Drive stays with a sandbox that stays.
        let ended = bench.end_drive(keep || outcome.is_err() || finished.is_err());
        outcome.and(finished).and(ended)
    })();
    let failed = outcome.is_err();
    if let Err(error) = outcome {
        println!("[perf] FAIL  {}: {error}", group.label());
        round.failures.push(format!("{}: {error}", group.label()));
    }
    if failed || keep {
        return true;
    }
    let _ = vapor_e2e::sandbox::remove_tree(&round_root.join(group.label()));
    false
}

fn host_figures(controls: &HostControls, round: &mut Round) {
    if let Some(delay) = percentile(&controls.timer_delays_ms, 95.0) {
        // The median, the 99th percentile, and the latest of them, for
        // a reader who asks how the host spread.
        let spread = [50.0, 99.0, 100.0]
            .into_iter()
            .filter_map(|percent| percentile(&controls.timer_delays_ms, percent))
            .collect();
        round.value("host-timer-delay", delay, spread);
    }
    if let Some(flush) = median(&controls.flushes_ms) {
        round.value("host-fsync", flush, controls.flushes_ms.clone());
    }
    if let Some(rate) = median(&controls.disk_write_mib_s) {
        round.value("host-disk-write", rate, controls.disk_write_mib_s.clone());
    }
    if let Some(rate) = median(&controls.file_create_per_s) {
        round.value("host-file-create", rate, controls.file_create_per_s.clone());
    }
}

/// The figures that the soak cell measured, from its report.
fn soak_cell_figures(path: &Path, round: &mut Round) -> Result<(), Failure> {
    let text = fs::read_to_string(path)
        .map_err(|error| Failure::new(format!("cannot read {}: {error}", path.display())))?;
    let report: Report = serde_json::from_str(&text)?;
    // A figure of CPU needs readings with a rate: a summary of base
    // readings alone says 0%, which is no reading.
    if report.status.health.rated_samples == 0 {
        round
            .failures
            .push("soak-cell: the cell has no reading of the daemon's CPU".to_string());
        return Ok(());
    }
    round.value(
        "cell-cpu-p95",
        report.status.health.cpu_p95_percent,
        Vec::new(),
    );
    let quiet = &report.quiet_health;
    if quiet.rated_samples == 0 {
        round.failures.push(
            "soak-cell: the quiet phases of the cell have no reading of the daemon's CPU"
                .to_string(),
        );
        return Ok(());
    }
    quiet_figures(quiet, round);
    Ok(())
}

/// What a daemon with nothing to sync costs.
fn quiet_figures(quiet: &crate::health::HealthSummary, round: &mut Round) {
    round.value("quiet-cpu-avg", quiet.cpu_avg_percent, Vec::new());
    round.value("quiet-cpu-p95", quiet.cpu_p95_percent, Vec::new());
    if let Some(bytes) = quiet.disk_avg_bytes_per_second {
        round.value("quiet-disk-minute", bytes * 60.0 / 1024.0, Vec::new());
    }
    if let Some(bytes) = quiet.disk_max_bytes_per_second {
        round.notes.push(format!(
            "quiet-disk-minute: the largest reading of the quiet phases was {:.1} KiB in a \
             second. It is shown and not judged: a daemon that writes once in a minute has one.",
            bytes / 1024.0
        ));
    }
}

/// The group whose run takes the figure `spec`: the probes of the disk
/// are taken next to the bulk samples.
fn taken_in(spec: &Spec) -> Group {
    match spec.id {
        "host-disk-write" | "host-file-create" => Group::Bulk,
        _ => spec.group,
    }
}

/// Whether a run of `ran` owes the figure `spec`.
fn owed(spec: &Spec, ran: &[Group], soak_cell: bool) -> bool {
    match taken_in(spec) {
        // The other controls are read next to the samples of a daemon.
        Group::Host => ran.iter().any(|group| *group != Group::Adapter),
        Group::SoakCell => soak_cell,
        group => ran.contains(&group),
    }
}

/// The figures that a gated run owes and does not hold: each one has a
/// budget and belongs to a group that ran to its end. A figure that
/// goes missing must not pass as a figure inside its budget.
fn missing_figures(
    round: &Round,
    limits: &BTreeMap<&'static str, Limit>,
    expected: impl Fn(&Spec) -> bool,
) -> Vec<&'static str> {
    limits
        .keys()
        .copied()
        .filter(|id| round.figure(id).is_none())
        .filter(|id| {
            spec(id).is_some_and(|spec| {
                let stopped = format!("{}:", taken_in(spec).label());
                expected(spec)
                    && !round
                        .failures
                        .iter()
                        .any(|failure| failure.starts_with(&stopped))
            })
        })
        .collect()
}

/// Sets the verdict of a report from the limits of its host class.
fn judge(report: &mut PerfReport, limits: &BTreeMap<&'static str, Limit>) {
    let failed = report.rounds.iter().any(|round| !round.failures.is_empty());
    if report.rounds.len() > 1 {
        report.verdict = if failed {
            Verdict::Failed
        } else {
            Verdict::Measured
        };
        return;
    }
    let Some(round) = report.rounds.first() else {
        report.verdict = Verdict::Failed;
        return;
    };
    for figure in &round.figures {
        let (Some(spec), Some(limit)) = (spec(&figure.id), limits.get(figure.id.as_str())) else {
            continue;
        };
        if limit.holds(spec.better, figure.value) {
            continue;
        }
        if spec.is_control() {
            report.controls_out_of_range.push(figure.id.clone());
        } else {
            report.over_budget.push(figure.id.clone());
        }
    }
    report.verdict = if failed {
        Verdict::Failed
    } else if report.budgets.is_none() {
        Verdict::NoBudgets
    } else if report.over_budget.is_empty() {
        Verdict::Pass
    } else if report.controls_out_of_range.is_empty() {
        Verdict::SlowBuild
    } else {
        Verdict::HostBusy
    };
}

fn budget_text(spec: &Spec, limit: &Limit) -> String {
    format!(
        "{} {} {}",
        match spec.better {
            Better::Lower => "at most",
            Better::Higher => "at least",
        },
        number(limit.limit),
        spec.unit.label()
    )
}

/// One line for each figure of a gated or an ungated run: the case,
/// the figure, and the budget.
fn print_figures(report: &PerfReport, limits: &BTreeMap<&'static str, Limit>) {
    let Some(round) = report.rounds.first() else {
        return;
    };
    for spec in SPECS {
        let Some(figure) = round.figure(spec.id) else {
            continue;
        };
        let (state, budget) = match limits.get(spec.id) {
            Some(limit) if limit.holds(spec.better, figure.value) => {
                ("PASS", format!("budget {}", budget_text(spec, limit)))
            }
            Some(limit) if spec.is_control() => {
                ("BUSY", format!("range {}", budget_text(spec, limit)))
            }
            Some(limit) => ("OVER", format!("budget {}", budget_text(spec, limit))),
            None => ("----", "no budget".to_string()),
        };
        println!(
            "[perf] {state}  {:<22} {:>9} {:<8} {:<28} {}",
            spec.id,
            number(figure.value),
            spec.unit.label(),
            budget,
            spec.what
        );
    }
}

/// One line for each figure of a run that measures budgets: what each
/// round gave, and the budget the rule makes of these rounds alone.
fn print_rounds(report: &PerfReport, file: &BudgetFile) {
    let figures = report.figures_by_round();
    for spec in SPECS {
        let Some(values) = figures.get(spec.id) else {
            continue;
        };
        let rounds: Vec<String> = values.iter().map(|value| number(*value)).collect();
        let proposal = file.limit(spec, values).map_or_else(String::new, |limit| {
            format!(
                "budget {}{}",
                budget_text(spec, &limit),
                if limit.at_target {
                    " (the target)"
                } else if limit.noisy {
                    " (noisy)"
                } else {
                    ""
                }
            )
        });
        println!(
            "[perf] ROUNDS {:<22} {:<8} [{}]  {}",
            spec.id,
            spec.unit.label(),
            rounds.join(", "),
            proposal
        );
    }
}

/// For a figure of Google Drive over its budget, the requests of the run
/// that Drive refused for its rate limit: such answers make the figure
/// slower with no slower build.
fn rate_limits_of_a_red_drive_figure(report: &PerfReport) -> Option<String> {
    let red = report
        .over_budget
        .iter()
        .any(|id| spec(id).is_some_and(|spec| spec.group == Group::DriveChanges));
    let counts = report.rounds.first()?.drive_rate_limited?;
    red.then(|| {
        format!(
            "Google Drive refused {} requests of this run for its rate limit: {} of the daemon, \
             {} of the harness",
            counts.daemon + counts.harness,
            counts.daemon,
            counts.harness
        )
    })
}

fn print_verdict(report: &PerfReport, file: &BudgetFile, limits: &BTreeMap<&'static str, Limit>) {
    let named = |ids: &[String]| -> String {
        let round = report.rounds.first();
        ids.iter()
            .map(|id| {
                let value = round
                    .and_then(|round| round.figure(id))
                    .map_or_else(String::new, |figure| number(figure.value));
                match (spec(id), limits.get(id.as_str())) {
                    (Some(spec), Some(limit)) => format!(
                        "{id} {value} {}, {}",
                        spec.unit.label(),
                        budget_text(spec, limit)
                    ),
                    _ => id.clone(),
                }
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let seconds = report.seconds;
    match report.verdict {
        Verdict::Pass => println!(
            "[perf] every figure is inside its budget (host class {}, {seconds:.0} s)",
            report.budgets.as_deref().unwrap_or_default()
        ),
        Verdict::NoBudgets => println!(
            "[perf] no budgets: no host class was named, so the figures above gate nothing ({}; {seconds:.0} s)",
            if file.host_classes.is_empty() {
                "the budgets file holds no class yet".to_string()
            } else {
                format!("--budgets takes: {}", file.class_ids().join(", "))
            }
        ),
        Verdict::Measured => println!(
            "[perf] {} rounds measured and nothing gated ({seconds:.0} s)",
            report.rounds.len()
        ),
        Verdict::SlowBuild => println!(
            "[perf] FAIL  over budget: {}. The host controls are in range, so the build is slower.",
            named(&report.over_budget)
        ),
        Verdict::HostBusy => println!(
            "[perf] FAIL  over budget: {}. The host was busy ({}), so this run is no verdict on the build. Run the gate one more time; a second failure is real.",
            named(&report.over_budget),
            named(&report.controls_out_of_range)
        ),
        Verdict::Failed => println!(
            "[perf] FAIL  {}",
            report
                .rounds
                .iter()
                .flat_map(|round| round.failures.iter().cloned())
                .collect::<Vec<_>>()
                .join("; ")
        ),
    }
    if let Some(line) = rate_limits_of_a_red_drive_figure(report) {
        println!("[perf] {line}");
    }
    if report.verdict == Verdict::Pass || report.verdict == Verdict::SlowBuild {
        let unbudgeted: Vec<&str> = report
            .rounds
            .first()
            .into_iter()
            .flat_map(|round| round.figures.iter())
            .filter(|figure| !limits.contains_key(figure.id.as_str()))
            .map(|figure| figure.id.as_str())
            .collect();
        if !unbudgeted.is_empty() {
            println!(
                "[perf] no budget in this host class, so not gated: {}",
                unbudgeted.join(", ")
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perf::budgets::Rule;

    #[test]
    fn the_load_average_is_read_in_the_words_of_linux_and_of_macos() {
        assert_eq!(
            load_from("0.52 0.58 0.59 1/389 4242\n"),
            Some([0.52, 0.58, 0.59])
        );
        assert_eq!(
            load_from("{ 8.33 11.98 13.00 }\n"),
            Some([8.33, 11.98, 13.0])
        );
        assert_eq!(load_from("{ 8.33 }"), None);
        assert_eq!(load_from("unknown oid 'vm.loadavg'"), None);
    }

    fn report_with(figures: &[(&str, f64)], budgets: Option<&str>) -> PerfReport {
        let mut round = Round::default();
        for (id, value) in figures {
            round.value(id, *value, Vec::new());
        }
        PerfReport {
            schema_version: 1,
            run_id: "perf-test".to_string(),
            host: HostInfo {
                os: "test".to_string(),
                arch: "test".to_string(),
                cpus: 1,
            },
            profile: "release".to_string(),
            budgets: budgets.map(str::to_string),
            verdict: Verdict::Pass,
            over_budget: Vec::new(),
            controls_out_of_range: Vec::new(),
            rounds: vec![round],
            seconds: 0.0,
        }
    }

    fn limits() -> BTreeMap<&'static str, Limit> {
        let rule = Rule {
            margin_percent: 25.0,
            noisy_factor: 1.8,
            floors: BTreeMap::new(),
        };
        [
            ("new-file-up", vec![1.4, 1.6]),
            ("small-files-rate", vec![400.0, 440.0]),
            ("host-timer-delay", vec![2.0, 4.0]),
        ]
        .into_iter()
        .map(|(id, values)| {
            let spec = spec(id).expect("spec");
            (spec.id, rule.limit(spec, &values).expect("limit"))
        })
        .collect()
    }

    fn verdict_of(figures: &[(&str, f64)], budgets: Option<&str>) -> PerfReport {
        let mut report = report_with(figures, budgets);
        judge(&mut report, &limits());
        report
    }

    #[test]
    fn only_a_red_figure_of_google_drive_names_the_rate_limits_of_its_run() {
        let mut report = report_with(&[("drive-edit-up", 9.0), ("new-file-up", 9.0)], None);
        report.rounds[0].drive_rate_limited = Some(RateLimited {
            daemon: 4,
            harness: 1,
        });
        report.over_budget = vec!["new-file-up".to_string()];
        assert_eq!(rate_limits_of_a_red_drive_figure(&report), None);

        report.over_budget.push("drive-edit-up".to_string());
        let line = rate_limits_of_a_red_drive_figure(&report).expect("a line");
        assert!(
            line.contains("refused 5 requests") && line.contains("4 of the daemon"),
            "{line}"
        );
    }

    #[test]
    fn figures_inside_their_budgets_pass() {
        let report = verdict_of(
            &[
                ("new-file-up", 1.9),
                ("small-files-rate", 320.0),
                ("host-timer-delay", 3.0),
            ],
            Some("a-host"),
        );
        assert_eq!(report.verdict, Verdict::Pass);
        assert_eq!(report.verdict.exit_code(), 0);
    }

    #[test]
    fn a_slow_figure_on_a_calm_host_is_a_slow_build() {
        let report = verdict_of(
            &[("new-file-up", 2.9), ("host-timer-delay", 3.0)],
            Some("a-host"),
        );
        assert_eq!(report.verdict, Verdict::SlowBuild);
        assert_eq!(report.over_budget, vec!["new-file-up".to_string()]);
        assert_eq!(report.verdict.exit_code(), 1);
    }

    #[test]
    fn a_rate_under_its_budget_is_over_budget() {
        let report = verdict_of(&[("small-files-rate", 250.0)], Some("a-host"));
        assert_eq!(report.verdict, Verdict::SlowBuild);
    }

    #[test]
    fn a_slow_figure_on_a_busy_host_is_no_verdict() {
        let report = verdict_of(
            &[("new-file-up", 2.9), ("host-timer-delay", 40.0)],
            Some("a-host"),
        );
        assert_eq!(report.verdict, Verdict::HostBusy);
        assert_eq!(
            report.controls_out_of_range,
            vec!["host-timer-delay".to_string()]
        );
        assert_eq!(report.verdict.exit_code(), 4);
    }

    #[test]
    fn a_busy_host_alone_fails_nothing() {
        let report = verdict_of(
            &[("new-file-up", 1.5), ("host-timer-delay", 40.0)],
            Some("a-host"),
        );
        assert_eq!(report.verdict, Verdict::Pass);
    }

    #[test]
    fn a_host_with_no_class_gates_nothing() {
        let mut report = report_with(&[("new-file-up", 99.0)], None);
        judge(&mut report, &BTreeMap::new());
        assert_eq!(report.verdict, Verdict::NoBudgets);
        assert_eq!(report.verdict.exit_code(), 0);
    }

    #[test]
    fn a_group_that_stopped_fails_the_run_with_or_without_budgets() {
        for budgets in [None, Some("a-host")] {
            let mut report = report_with(&[("new-file-up", 1.5)], budgets);
            report.rounds[0]
                .failures
                .push("bulk: a burst of 1 500 files: not within 180 s".to_string());
            judge(&mut report, &limits());
            assert_eq!(report.verdict, Verdict::Failed);
            assert_eq!(report.verdict.exit_code(), 1);
        }
    }

    #[test]
    fn a_sample_far_from_the_median_gets_a_note_and_fails_nothing() {
        let mut round = Round::default();
        round
            .median("large-file-down", vec![289.0, 264.0, 1.7])
            .expect("median");
        round
            .median("new-file-up", vec![1.3, 1.3, 1.4, 9.0, 1.3])
            .expect("median");
        round
            .median("edit-up", vec![1.3, 1.4, 1.5])
            .expect("median");
        assert_eq!(
            round.figure("large-file-down").expect("figure").value,
            264.0
        );
        assert_eq!(round.notes.len(), 2, "{:?}", round.notes);
        assert!(round.notes[0].starts_with("large-file-down: one sample was 1.70 MiB/s"));
        assert!(round.notes[1].starts_with("new-file-up: one sample was 9.00 s"));
        assert!(round.failures.is_empty());
    }

    #[test]
    fn a_run_owes_only_the_figures_of_what_it_ran() {
        let owes = |id: &str, ran: &[Group], soak: bool| owed(spec(id).expect("spec"), ran, soak);
        assert!(!owes("host-fsync", &[Group::Adapter], false));
        assert!(owes("host-fsync", &[Group::Adapter, Group::Changes], false));
        assert!(
            !owes("host-disk-write", &[Group::Changes], false),
            "the disk probes go with bulk"
        );
        assert!(owes("host-file-create", &[Group::Bulk], false));
        assert!(!owes("cell-cpu-p95", &[Group::Changes], false));
        assert!(owes("burst-last", &[Group::Bulk], false));
        assert!(!owes("burst-last", &[Group::Changes], true));
        assert!(!owes("supervisor-restart", &[Group::Changes], false));
        assert!(owes(
            "supervisor-restart",
            &[Group::Changes, Group::Supervisor],
            false
        ));
    }

    /// A second in which the daemon wrote, in a quiet phase of 125 readings, is
    /// what it costs in a minute. A write in each second is 60 times that.
    #[test]
    fn the_disk_of_the_quiet_phases_is_judged_by_the_minute() {
        let figure = |writes: usize| {
            let mut monitor = crate::health::HealthMonitor::new();
            for second in 0..125 {
                let bytes = if second < writes { 49_152.0 } else { 0.0 };
                monitor.samples.push(crate::health::HealthSample {
                    disk_bytes_per_second: Some(bytes),
                    rated_seconds: 1.0,
                    ..crate::health::HealthSample::default()
                });
            }
            let mut round = Round::default();
            quiet_figures(&monitor.summary(), &mut round);
            (
                round.figure("quiet-disk-minute").expect("figure").value,
                round.notes.join(" "),
            )
        };
        let (once, shown) = figure(1);
        assert!((once - 48.0 * 60.0 / 125.0).abs() < 0.01, "{once}");
        assert!(shown.contains("48.0 KiB in a second"), "{shown}");
        let (always, _) = figure(125);
        assert!((always - 2_880.0).abs() < 0.01, "{always}");
    }

    #[test]
    fn a_soak_report_with_no_rated_reading_fails_the_round() {
        let dir = tempfile::TempDir::new().expect("dir");
        let health = |rated: usize| crate::health::HealthSummary {
            samples: 3,
            rated_samples: rated,
            ..crate::health::HealthSummary::default()
        };
        let report = |cell: usize, quiet: usize| {
            serde_json::json!({
                "status": {
                    "schema_version": 1, "run_id": "soak-test", "state": "finished",
                    "message": "", "seed": 11, "mode": "two-way", "load": "mixed",
                    "faults": [], "throttle": "walk", "sandbox": "", "daemon": "vapor-run",
                    "daemon_pid": null, "started_at_unix": 0, "updated_at_unix": 0,
                    "elapsed_seconds": 0.0, "planned_seconds": 0.0, "phase_index": 0,
                    "phase_name": "", "phases_done": 0, "ops_done": 0, "files_live": 0,
                    "crashes": 0, "faults_injected": 0, "violations_total": 0,
                    "last_verdict": null, "health_latest": null, "health": health(cell),
                },
                "phases": [], "faults": [], "violations": [],
                "quiet_health": health(quiet),
                "slo": {
                    "rss_p95_within_budget": true, "rss_budget_bytes": 1,
                    "cpu_avg_within_budget": true, "cpu_budget_percent": 5.0,
                    "crashes_recovered_without_loss": true, "every_phase_converged": true,
                },
                "daemon_errors": [],
            })
        };
        for (cell, quiet, failed) in [(0, 5, true), (5, 0, true), (5, 5, false)] {
            let path = dir.path().join("soak.json");
            std::fs::write(&path, report(cell, quiet).to_string()).expect("write");
            let mut round = Round::default();
            soak_cell_figures(&path, &mut round).expect("a readable report");
            assert_eq!(
                !round.failures.is_empty(),
                failed,
                "cell {cell}, quiet {quiet}: {:?}",
                round.failures
            );
            assert_eq!(round.figure("cell-cpu-p95").is_some(), cell > 0);
        }
    }

    #[test]
    fn a_budgeted_figure_that_is_missing_is_named() {
        let mut round = Round::default();
        round.value("new-file-up", 1.5, Vec::new());
        let ran = |spec: &Spec| spec.group == Group::Changes || spec.group == Group::Bulk;
        assert_eq!(
            missing_figures(&round, &limits(), ran),
            vec!["small-files-rate"],
            "the bulk group ran and gave no rate; the host group did not run"
        );
        // A group that stopped is named by its own failure.
        round
            .failures
            .push("bulk: a burst of 1 500 files: not within 180 s".to_string());
        assert!(missing_figures(&round, &limits(), ran).is_empty());
    }

    #[test]
    fn a_failed_bulk_group_excuses_the_probes_of_the_disk() {
        let mut round = Round::default();
        round
            .failures
            .push("bulk: a burst of 1 500 files: not within 180 s".to_string());
        let mut limits = limits();
        let probe = limits["host-timer-delay"].clone();
        limits.insert("host-disk-write", probe);
        let owes = |spec: &Spec| owed(spec, &[Group::Bulk], false);
        assert_eq!(
            missing_figures(&round, &limits, owes),
            vec!["host-timer-delay"],
            "the failure of bulk names the probe of the disk; the timer is read in every group"
        );
    }

    #[test]
    fn a_class_gets_no_figure_of_a_group_that_failed() {
        let mut report = report_with(&[("new-file-up", 1.5), ("small-files-rate", 400.0)], None);
        let mut second = report.rounds[0].clone();
        second.failures.push("bulk: the trees differ".to_string());
        report.rounds.push(second);
        let sound = report.sound_figures_by_round();
        assert_eq!(sound["new-file-up"], vec![1.5, 1.5]);
        assert_eq!(
            sound["small-files-rate"],
            vec![400.0],
            "the rate of the round where its group failed is left out"
        );
    }

    #[test]
    fn several_rounds_measure_and_gate_nothing() {
        let mut report = report_with(&[("new-file-up", 99.0)], Some("a-host"));
        report.rounds.push(report.rounds[0].clone());
        judge(&mut report, &limits());
        assert_eq!(report.verdict, Verdict::Measured);
        assert_eq!(
            report.figures_by_round()["new-file-up"],
            vec![99.0, 99.0],
            "one value for each round"
        );
    }

    #[test]
    fn a_gated_run_on_a_host_of_another_class_gives_no_verdict() {
        let file = BudgetFile {
            schema_version: 1,
            rule: Rule {
                margin_percent: 25.0,
                noisy_factor: 1.8,
                floors: BTreeMap::new(),
            },
            targets: BTreeMap::new(),
            host_classes: vec![crate::perf::budgets::HostClass {
                id: "a-host".to_string(),
                host: "a host of three CPUs".to_string(),
                cpus: 3,
                runs: Vec::new(),
                figures: BTreeMap::new(),
            }],
        };
        let reason = other_host(&file, Some("a-host"), 1, 5)
            .expect("the class is in the file")
            .expect("a host of 5 CPUs is not of the class");
        assert!(
            reason.contains("5 CPUs") && reason.contains("hosts of 3"),
            "{reason}"
        );
        assert_eq!(
            other_host(&file, Some("a-host"), 1, 3).expect("class"),
            None
        );
        assert_eq!(
            other_host(&file, Some("a-host"), 3, 5).expect("class"),
            None,
            "a run that measures gates nothing, on any host"
        );
        assert_eq!(other_host(&file, None, 1, 5).expect("no class"), None);
        assert!(other_host(&file, Some("no-host"), 1, 3).is_err());
    }
}
