//! `vapor-soak`: the Tier S command. `scripts/soak.sh` wraps it.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use vapor_e2e::daemon::DaemonKind;
use vapor_e2e::diskimage::ImageFs;
use vapor_e2e::runner;
use vapor_soak::driver::{Config, Driver, ThrottleMode};
use vapor_soak::faults::FaultPlan;
use vapor_soak::model::SyncMode;
use vapor_soak::perf;
use vapor_soak::perf::budgets::{BudgetFile, Run};
use vapor_soak::perf::spec::Group;
use vapor_soak::workload::LoadShape;

#[derive(Parser, Debug)]
#[command(
    name = "vapor-soak",
    about = "Vapor long-run workload and model-checked oracle"
)]
struct Args {
    /// Repository root (default: discovered from the executable path).
    #[arg(long, global = true)]
    repo_root: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ModeArg {
    TwoWay,
    PullOnly,
    PushOnly,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ThrottleArg {
    /// Neutral inputs for the whole run.
    Static,
    /// The driver walks the daemon through every throttle state.
    Walk,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum DaemonArg {
    VaporRun,
    Vapord,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ImageFsArg {
    Apfs,
    ApfsCaseSensitive,
    Exfat,
}

impl From<ImageFsArg> for ImageFs {
    fn from(arg: ImageFsArg) -> Self {
        match arg {
            ImageFsArg::Apfs => ImageFs::Apfs,
            ImageFsArg::ApfsCaseSensitive => ImageFs::ApfsCaseSensitive,
            ImageFsArg::Exfat => ImageFs::ExFat,
        }
    }
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Run a soak.
    Run {
        /// Planned length, e.g. `30m`, `2h`, `90s`.
        #[arg(long, default_value = "30m")]
        duration: String,
        /// Workload seed; the same seed replays the same operations.
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, value_enum, default_value_t = ModeArg::TwoWay)]
        mode: ModeArg,
        /// Load shape: mixed, steady, trickle, coding, bulk, large.
        #[arg(long, default_value = "mixed")]
        load: String,
        /// Faults: none, crash, all, or a comma-separated list
        /// (crash, crash-mid-transfer, freeze, pause-resume,
        /// cloud-root-vanish, cloud-root-permissions, throttle-walk, config-reload, disk-full).
        #[arg(long, default_value = "none")]
        faults: String,
        #[arg(long, value_enum, default_value_t = ThrottleArg::Static)]
        throttle: ThrottleArg,
        #[arg(long, value_enum, default_value_t = DaemonArg::VaporRun)]
        daemon: DaemonArg,
        /// Put the cloud root on a throwaway disk image of this size
        /// (macOS; needed for disk-full and case-sensitive cells).
        #[arg(long)]
        cloud_image_mb: Option<u32>,
        #[arg(long, value_enum, default_value_t = ImageFsArg::Apfs)]
        cloud_image_fs: ImageFsArg,
        /// Put the local root on a throwaway disk image of this size
        /// (macOS; a local volume that keeps capitals apart).
        #[arg(long)]
        local_image_mb: Option<u32>,
        #[arg(long, value_enum, default_value_t = ImageFsArg::Apfs)]
        local_image_fs: ImageFsArg,
        #[arg(long)]
        skip_build: bool,
        /// Build and run the release profile (what users get; the CPU
        /// budget only means something against it).
        #[arg(long)]
        release: bool,
        /// Preserve the sandbox after a clean run.
        #[arg(long)]
        keep: bool,
        /// Record violations and keep going instead of freezing.
        #[arg(long)]
        continue_on_violation: bool,
        /// Longest a phase may take to converge, e.g. `20m`.
        #[arg(long, default_value = "20m")]
        converge_deadline: String,
    },
    /// Measure what a user waits for, and check each figure against
    /// the budgets of this class of host.
    Perf {
        /// The class of host whose budgets gate the run. Without it
        /// the figures are printed and gate nothing.
        #[arg(long)]
        budgets: Option<String>,
        /// Run the suite this many times, print each figure of each
        /// round, and gate nothing: the run that measures budgets.
        #[arg(long, default_value_t = 1)]
        rounds: usize,
        /// Only these groups, comma-separated: changes, bulk,
        /// ten-thousand, remote-apply, adapter.
        #[arg(long)]
        only: Option<String>,
        /// The report of a soak cell, for the figures it measured.
        /// Give it one time for each round.
        #[arg(long)]
        soak_report: Vec<PathBuf>,
        #[arg(long)]
        skip_build: bool,
        /// Build and run the release profile, which is what a user has.
        #[arg(long)]
        release: bool,
        /// Preserve the sandboxes after a clean run.
        #[arg(long)]
        keep: bool,
        /// Add the supervisor case, which installs a real service. It
        /// runs only on a GitHub-hosted runner (`GITHUB_ACTIONS=true` and
        /// `RUNNER_ENVIRONMENT=github-hosted`) and is refused anywhere
        /// else before anything is built.
        #[arg(long)]
        supervisor: bool,
    },
    /// Print the budgets of a class of host as a Markdown table, or
    /// the classes the budgets file holds.
    PerfBudgets { host_class: Option<String> },
    /// Check that this host belongs to a class of host before a gate
    /// spends time on it: exit 0 when it does, 4 when it has another
    /// count of CPUs, so a gate here would give no verdict.
    PerfHost { host_class: String },
    /// Add the figures of a run that measured budgets to a class of
    /// host in the budgets file.
    PerfAdopt {
        /// The `perf-report.json` of the run.
        report: PathBuf,
        #[arg(long)]
        host_class: String,
        /// What the host is, in words; used when the class is new.
        #[arg(long, default_value = "")]
        host: String,
        /// A short name for the run, unique in its class.
        #[arg(long)]
        run: String,
        /// The link of the run.
        #[arg(long)]
        url: String,
        #[arg(long)]
        date: String,
        #[arg(long)]
        commit: String,
        /// Figures of the run to leave out, comma-separated: the ones
        /// that the run measured in a way the suite no longer does.
        #[arg(long)]
        except: Option<String>,
        /// What a reader must know about the run.
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Remove what every run of a class of host measured for some
    /// figures, when their case changed or a build moved them on
    /// purpose.
    PerfForget {
        #[arg(long)]
        host_class: String,
        /// The figures, comma-separated.
        #[arg(long)]
        figures: String,
        /// Why, in one sentence; it goes into the note of each run.
        #[arg(long)]
        why: String,
    },
    /// Re-run the oracle on a preserved sandbox.
    Verify { sandbox: PathBuf },
    /// Print a run's status file in one line.
    Status { status_file: PathBuf },
}

fn parse_duration(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    let (number, unit) = text.split_at(
        text.trim_end_matches(|c: char| c.is_ascii_alphabetic())
            .len(),
    );
    let value: f64 = number
        .parse()
        .map_err(|_| format!("bad duration {text:?}; use 90s, 30m, 2h"))?;
    let seconds = match unit {
        "s" | "" => value,
        "m" => value * 60.0,
        "h" => value * 3600.0,
        _ => return Err(format!("bad duration unit in {text:?}; use s, m, h")),
    };
    Ok(Duration::from_secs_f64(seconds))
}

fn main() -> ExitCode {
    let args = Args::parse();
    vapor_soak::reaper::install();
    let repo_root = match args
        .repo_root
        .clone()
        .map(Ok)
        .unwrap_or_else(runner::discover_repo_root)
    {
        Ok(root) => root,
        Err(error) => {
            eprintln!("[soak] {error}");
            return ExitCode::from(2);
        }
    };
    match args.command {
        Cmd::Run {
            duration,
            seed,
            mode,
            load,
            faults,
            throttle,
            daemon,
            cloud_image_mb,
            cloud_image_fs,
            local_image_mb,
            local_image_fs,
            skip_build,
            release,
            keep,
            continue_on_violation,
            converge_deadline,
        } => {
            let duration = match parse_duration(&duration) {
                Ok(d) => d,
                Err(error) => {
                    eprintln!("[soak] {error}");
                    return ExitCode::from(2);
                }
            };
            let converge_deadline = match parse_duration(&converge_deadline) {
                Ok(d) => d,
                Err(error) => {
                    eprintln!("[soak] {error}");
                    return ExitCode::from(2);
                }
            };
            let Some(load) = LoadShape::named(&load) else {
                eprintln!(
                    "[soak] unknown load {load:?}; one of {}",
                    LoadShape::known_names().join(", ")
                );
                return ExitCode::from(2);
            };
            let faults = match FaultPlan::parse(&faults) {
                Ok(plan) => plan,
                Err(error) => {
                    eprintln!("[soak] {error}");
                    return ExitCode::from(2);
                }
            };
            let cfg = Config {
                repo_root,
                seed,
                duration,
                mode: match mode {
                    ModeArg::TwoWay => SyncMode::TwoWay,
                    ModeArg::PullOnly => SyncMode::PullOnly,
                    ModeArg::PushOnly => SyncMode::PushOnly,
                },
                load,
                faults,
                throttle: match throttle {
                    ThrottleArg::Static => ThrottleMode::Static,
                    ThrottleArg::Walk => ThrottleMode::Walk,
                },
                daemon_kind: match daemon {
                    DaemonArg::VaporRun => DaemonKind::CliRun,
                    DaemonArg::Vapord => DaemonKind::Vapord,
                },
                skip_build,
                release,
                keep,
                continue_on_violation,
                status_interval: Duration::from_secs(5),
                cloud_image_mb,
                cloud_image_fs: cloud_image_fs.into(),
                local_image_mb,
                local_image_fs: local_image_fs.into(),
                converge_deadline,
            };
            let blockers = Driver::host_blockers(&cfg);
            if !blockers.is_empty() {
                for reason in &blockers {
                    eprintln!("[soak] skipped on {}: {reason}", std::env::consts::OS);
                }
                // Distinct from a failed run (1) and a bad invocation
                // (2): the wrapper script turns it into a named skip.
                return ExitCode::from(3);
            }
            let mut driver = match Driver::provision(cfg) {
                Ok(driver) => driver,
                Err(error) => {
                    eprintln!("[soak] provisioning failed: {error}");
                    return ExitCode::from(2);
                }
            };
            match driver.run() {
                Ok(report) if report.violations.is_empty() => ExitCode::SUCCESS,
                Ok(_) => ExitCode::from(1),
                Err(_) => ExitCode::from(1),
            }
        }
        Cmd::Perf {
            budgets,
            rounds,
            only,
            soak_report,
            skip_build,
            release,
            keep,
            supervisor,
        } => {
            let mut groups = Vec::new();
            for name in only.iter().flat_map(|names| names.split(',')) {
                let Some(group) = Group::named(name.trim()) else {
                    eprintln!(
                        "[perf] unknown group {name:?}; one of {}",
                        Group::RUNNABLE
                            .iter()
                            .map(|group| group.label())
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                    return ExitCode::from(2);
                };
                // A group runs one time in a round, so a name given twice
                // counts once.
                if !groups.contains(&group) {
                    groups.push(group);
                }
            }
            let cfg = perf::Config {
                repo_root,
                release,
                skip_build,
                keep,
                rounds,
                only: groups,
                budgets,
                soak_reports: soak_report,
                supervisor,
            };
            // A refused supervisor case is a bad invocation, never a skip
            // of a host that lacks something.
            if cfg.supervisor
                && let Err(reason) = perf::supervisor::refuse_unless_hosted_runner()
            {
                eprintln!("[perf] {reason}");
                return ExitCode::from(2);
            }
            // A host of another class gives no verdict: it stops before
            // anything is built or measured.
            match BudgetFile::load(&cfg.repo_root).and_then(|file| {
                perf::other_host(&file, cfg.budgets.as_deref(), cfg.rounds, perf::host_cpus())
            }) {
                Ok(None) => {}
                Ok(Some(reason)) => {
                    println!("[perf] no verdict: {reason}. Run the gate on a host of that class.");
                    return ExitCode::from(4);
                }
                Err(error) => {
                    eprintln!("[perf] {error}");
                    return ExitCode::from(2);
                }
            }
            let blockers = perf::host_blockers(&cfg);
            if !blockers.is_empty() {
                for reason in &blockers {
                    eprintln!("[perf] skipped on {}: {reason}", std::env::consts::OS);
                }
                return ExitCode::from(3);
            }
            match perf::run(&cfg) {
                Ok(report) => ExitCode::from(report.verdict.exit_code()),
                Err(error) => {
                    eprintln!("[perf] {error}");
                    ExitCode::from(2)
                }
            }
        }
        Cmd::PerfBudgets { host_class } => {
            let file = match BudgetFile::load(&repo_root) {
                Ok(file) => file,
                Err(error) => {
                    eprintln!("[perf] {error}");
                    return ExitCode::from(2);
                }
            };
            match host_class {
                None => {
                    for class in &file.host_classes {
                        println!("{}: {} ({} run(s))", class.id, class.host, class.runs.len());
                    }
                    ExitCode::SUCCESS
                }
                Some(id) => match file.class(&id) {
                    Some(class) => {
                        print!("{}", file.markdown(class));
                        ExitCode::SUCCESS
                    }
                    None => {
                        eprintln!("[perf] no host class {id:?} in the budgets file");
                        ExitCode::from(2)
                    }
                },
            }
        }
        Cmd::PerfHost { host_class } => {
            let cpus = perf::host_cpus();
            match BudgetFile::load(&repo_root)
                .and_then(|file| perf::other_host(&file, Some(&host_class), 1, cpus))
            {
                Ok(None) => {
                    println!("[perf] this host has {cpus} CPUs, as the hosts of {host_class}");
                    ExitCode::SUCCESS
                }
                Ok(Some(reason)) => {
                    println!("[perf] no verdict: {reason}. Run the gate on a host of that class.");
                    ExitCode::from(4)
                }
                Err(error) => {
                    eprintln!("[perf] {error}");
                    ExitCode::from(2)
                }
            }
        }
        Cmd::PerfAdopt {
            report,
            host_class,
            host,
            run,
            url,
            date,
            commit,
            except,
            note,
        } => {
            let adopted = (|| -> Result<usize, vapor_soak::Failure> {
                let text = std::fs::read_to_string(&report)?;
                let report: perf::PerfReport = serde_json::from_str(&text)?;
                let mut file = BudgetFile::load(&repo_root)?;
                let mut figures = report.sound_figures_by_round();
                for id in except.iter().flat_map(|ids| ids.split(',')) {
                    if figures.remove(id.trim()).is_none() {
                        return Err(vapor_soak::Failure::new(format!(
                            "--except names {id:?}, and the run holds no such figure"
                        )));
                    }
                }
                if figures.is_empty() {
                    return Err(vapor_soak::Failure::new(
                        "this run holds no figure of a group that ended clean",
                    ));
                }
                file.adopt(
                    &host_class,
                    &host,
                    report.host.cpus,
                    Run {
                        id: run,
                        url,
                        date,
                        commit,
                        rounds: u32::try_from(report.rounds.len()).unwrap_or(u32::MAX),
                        note,
                    },
                    &figures,
                )?;
                file.save(&repo_root)?;
                Ok(figures.len())
            })();
            match adopted {
                Ok(count) => {
                    println!("[perf] {count} figure(s) added to the host class {host_class}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("[perf] {error}");
                    ExitCode::from(2)
                }
            }
        }
        Cmd::PerfForget {
            host_class,
            figures,
            why,
        } => {
            let ids: Vec<&str> = figures.split(',').map(str::trim).collect();
            let forgotten = BudgetFile::load(&repo_root).and_then(|mut file| {
                let removed = file.forget(&host_class, &ids, &why)?;
                file.save(&repo_root)?;
                Ok(removed)
            });
            match forgotten {
                Ok(removed) => {
                    println!("[perf] {removed} round(s) left the host class {host_class}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("[perf] {error}");
                    ExitCode::from(2)
                }
            }
        }
        Cmd::Verify { sandbox } => match vapor_soak::driver::verify(&sandbox) {
            Ok(violations) if violations.is_empty() => {
                println!("[soak] clean: both trees hold what the model expects");
                ExitCode::SUCCESS
            }
            Ok(violations) => {
                for violation in &violations {
                    println!(
                        "[soak] {} {}: {}",
                        violation.kind, violation.path, violation.detail
                    );
                }
                ExitCode::from(1)
            }
            Err(error) => {
                eprintln!("[soak] {error}");
                ExitCode::from(2)
            }
        },
        Cmd::Status { status_file } => {
            match std::fs::read_to_string(&status_file)
                .ok()
                .and_then(|text| serde_json::from_str::<vapor_soak::report::Status>(&text).ok())
            {
                Some(status) => {
                    println!(
                        "{:?} phase {} {} | {} cycles, {} ops, {} files, {} faults, {} storms ({} hit), {} violations | {:.0}/{:.0}s | rss {} MiB cpu {:.1}% | {}",
                        status.state,
                        status.phase_index,
                        status.phase_name,
                        status.cycles_done,
                        status.ops_done,
                        status.files_live,
                        status.faults_injected,
                        status.storms.storms,
                        status.storms.hit,
                        status.violations_total,
                        status.elapsed_seconds,
                        status.planned_seconds,
                        status
                            .health_latest
                            .as_ref()
                            .map(|h| h.rss_bytes / (1024 * 1024))
                            .unwrap_or(0),
                        status.health.cpu_avg_percent,
                        status.message
                    );
                    ExitCode::SUCCESS
                }
                None => {
                    eprintln!("[soak] cannot read {}", status_file.display());
                    ExitCode::from(2)
                }
            }
        }
    }
}
