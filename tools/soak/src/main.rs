//! `vapor-soak`: the Tier S command. `scripts/soak.sh` wraps it.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand, ValueEnum};
use vapor_e2e::daemon::DaemonKind;
use vapor_e2e::diskimage::ImageFs;
use vapor_e2e::runner;
use vapor_soak::driver::{Config, Driver, PERSON, RoundPlan, ThrottleMode};
use vapor_soak::faults::{FaultKind, FaultPlan};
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
enum ProviderArg {
    /// The cloud root is a folder on this disk.
    Filesystem,
    /// The cloud root is a folder of the Google Drive test account.
    Gdrive,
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
        /// Load shape: mixed, steady, trickle, coding, bulk, large, or
        /// person (short stories of a person on two devices).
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
        /// How many runs share this host. Each wait for a daemon gets longer
        /// with it, as in the e2e suite.
        #[arg(long, default_value_t = 1)]
        side_by_side: usize,
        /// Red when fewer full cycles of churn phases ended in the time, or
        /// fewer rounds of one person.
        #[arg(long, default_value_t = 0)]
        least_cycles: usize,
        /// Where the cloud root is. `gdrive` uses the dedicated test
        /// account; `./scripts/soak.sh` gives the run its sign-in.
        #[arg(long, value_enum, default_value_t = ProviderArg::Filesystem)]
        provider: ProviderArg,
        /// What the name of the run folder in the test account starts
        /// with (`--provider gdrive`).
        #[arg(long, default_value = vapor_soak::drive::DEFAULT_PREFIX)]
        drive_prefix: String,
        /// `--load person`: stop after this many rounds.
        #[arg(long)]
        rounds: Option<u64>,
        /// `--load person`: this round of the seed alone.
        #[arg(long, conflicts_with_all = ["rounds", "people"])]
        round: Option<u64>,
        /// `--load person`: so many people side by side, each with a
        /// sandbox and a daemon of their own.
        #[arg(long, default_value_t = 1)]
        people: u64,
        /// `--load person`: the person has no other device.
        #[arg(long)]
        one_device: bool,
        /// The part of the rounds of one of these people, as `3/8`.
        #[arg(long, hide = true)]
        share: Option<String>,
        /// Where the report of this one person goes.
        #[arg(long, hide = true)]
        report_of_a_person: Option<PathBuf>,
    },
    /// The secret store of a sandbox calls this
    /// (`VAPOR_SECRETS_COMMAND`). It carries one request to the store,
    /// which lives in the driver process. Not for a person.
    #[command(hide = true)]
    Secrets {
        socket: PathBuf,
        verb: String,
        name: Option<String>,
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
        /// Where the cloud folder is. `gdrive` runs the one-change cases
        /// with the cloud folder in the dedicated test account, and no
        /// other group; `./scripts/perf.sh` gives the run its sign-in.
        #[arg(long, value_enum, default_value_t = ProviderArg::Filesystem)]
        provider: ProviderArg,
        /// What the name of the run folder in the test account starts
        /// with (`--provider gdrive`).
        #[arg(long, default_value = vapor_soak::drive::DEFAULT_PREFIX)]
        drive_prefix: String,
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

/// What a run against Google Drive cannot do, each with its reason.
/// `all` faults means every fault that Google Drive takes.
fn refuse_on_drive(
    load: &LoadShape,
    faults: &mut FaultPlan,
    all_faults: bool,
    cloud_image: bool,
) -> Result<(), Vec<String>> {
    use vapor_soak::drive::{refused_fault, refused_load};
    let mut reasons = Vec::new();
    if let Some(reason) = refused_load(&load.name) {
        reasons.push(format!(
            "load {} is refused on Google Drive: {reason}",
            load.name
        ));
    }
    if cloud_image {
        reasons.push(
            "--cloud-image-mb puts the cloud root on a disk; on Google Drive it has none"
                .to_string(),
        );
    }
    reasons.extend(refuse_faults(
        faults,
        all_faults,
        "Google Drive",
        refused_fault,
    ));
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(reasons)
    }
}

/// Leaves out of `all` the faults that the cloud side refuses, and says
/// which. Returns the reason of each refused fault that the command
/// names.
fn refuse_faults(
    faults: &mut FaultPlan,
    all_faults: bool,
    side: &str,
    refused: fn(FaultKind) -> Option<&'static str>,
) -> Vec<String> {
    if all_faults {
        for kind in FaultKind::ALL {
            if let Some(reason) = refused(*kind) {
                println!(
                    "[soak] all faults on {side} leave out {}: {reason}",
                    kind.label()
                );
            }
        }
        faults.kinds.retain(|kind| refused(*kind).is_none());
    }
    faults
        .kinds
        .iter()
        .filter_map(|kind| {
            refused(*kind)
                .map(|reason| format!("fault {} is refused on {side}: {reason}", kind.label()))
        })
        .collect()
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

/// The host cannot run the cell: a skip and no failure of the run.
const EXIT_HOST_CANNOT_RUN: u8 = 3;

/// The code that says more of two people: a host that cannot run the cell counts
/// only when nobody found something.
fn worse(one: u8, other: u8) -> u8 {
    match (one, other) {
        (EXIT_HOST_CANNOT_RUN, other @ (1 | 2)) | (other @ (1 | 2), EXIT_HOST_CANNOT_RUN) => other,
        _ => one.max(other),
    }
}

/// Runs this command one time for each person, side by side, and shows what each
/// one says. Red when one of them is.
fn run_people(repo_root: &std::path::Path, people: u64, release: bool, built: bool) -> ExitCode {
    use std::io::BufRead;
    use std::process::{Command, Stdio};
    if !built && let Err(error) = runner::build_product_profile(repo_root, release) {
        eprintln!("[soak] {error}");
        return ExitCode::from(2);
    }
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(at) = args.iter().position(|arg| arg == "--people") {
        args.drain(at..at + 2);
    }
    args.retain(|arg| !arg.starts_with("--people=") && arg != "--skip-build");
    let root = runner::e2e_root(repo_root);
    // Two runs side by side must not read each other's reports.
    let run = std::process::id();
    let report_of = |person: u64| root.join(format!("person-{run}-{person}.json"));
    let mut worst = 0;
    std::thread::scope(|scope| {
        let children: Vec<_> = (1..=people)
            .map(|person| {
                let (args, report) = (args.clone(), report_of(person));
                scope.spawn(move || -> std::io::Result<u8> {
                    let mut child = Command::new(std::env::current_exe()?)
                        .args(args)
                        .args(["--skip-build", "--share", &format!("{person}/{people}")])
                        .arg("--report-of-a-person")
                        .arg(report)
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .spawn()?;
                    vapor_soak::reaper::pass_signals_to(child.id());
                    let said = child.stdout.take().into_iter();
                    for line in said.flat_map(|said| std::io::BufReader::new(said).lines()) {
                        println!("{person:>2} {}", line?);
                    }
                    let status = child.wait()?;
                    vapor_soak::reaper::no_signals_to(child.id());
                    Ok(status
                        .code()
                        .and_then(|code| code.try_into().ok())
                        .unwrap_or(1))
                })
            })
            .collect();
        for (person, child) in (1..).zip(children) {
            let code = match child.join().expect("a person") {
                Ok(code) => code,
                Err(error) => {
                    eprintln!("[soak] person {person} did not run: {error}");
                    2
                }
            };
            worst = worse(worst, code);
        }
    });
    let mut rounds = Vec::new();
    for person in 1..=people {
        let report = std::fs::read_to_string(report_of(person)).unwrap_or_default();
        let _ = std::fs::remove_file(report_of(person));
        match serde_json::from_str::<vapor_soak::report::Report>(&report) {
            Ok(report) => rounds.extend(report.rounds),
            Err(error) => {
                eprintln!("[soak] person {person} left no report: {error}");
                worst = worse(worst, 1);
            }
        }
    }
    rounds.sort_by_key(|round| round.round);
    println!("[soak] {}", vapor_soak::driver::summary_of_rounds(&rounds));
    if let Some(too_many) = vapor_soak::driver::too_many_beside(&rounds) {
        println!("[soak] {too_many}");
        worst = worse(worst, 1);
    }
    ExitCode::from(worst)
}

fn main() -> ExitCode {
    let args = Args::parse();
    // Needs no repository: the product runs it from anywhere.
    if let Cmd::Secrets { socket, verb, name } = &args.command {
        return match vapor_e2e::secret_agent::carry_request(
            socket,
            verb,
            name.as_deref(),
            &mut std::io::stdin(),
            &mut std::io::stdout(),
        ) {
            Ok(code) => ExitCode::from(code),
            Err(error) => {
                eprintln!("[soak] {error}");
                ExitCode::from(vapor_e2e::secret_agent::EXIT_FAILED)
            }
        };
    }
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
            side_by_side,
            least_cycles,
            provider,
            drive_prefix,
            rounds,
            round,
            people,
            one_device,
            share,
            report_of_a_person,
        } => {
            vapor_e2e::wait::set_deadline_scale_percent(runner::deadline_scale_percent(
                side_by_side,
            ));
            let for_a_person = rounds.is_some() || round.is_some() || people != 1 || one_device;
            if for_a_person && load != PERSON {
                eprintln!(
                    "[soak] --rounds, --round, --people, and --one-device are for --load {PERSON}"
                );
                return ExitCode::from(2);
            }
            if load == PERSON && (!matches!(mode, ModeArg::TwoWay) || faults != "none") {
                eprintln!("[soak] --load {PERSON} takes no fault and runs in two-way mode");
                return ExitCode::from(2);
            }
            if people > vapor_soak::reaper::SLOTS as u64 {
                eprintln!("[soak] at most {} people", vapor_soak::reaper::SLOTS);
                return ExitCode::from(2);
            }
            if people > 1 && share.is_none() {
                return run_people(&repo_root, people, release, skip_build);
            }
            let share = share.as_deref().and_then(|share| share.split_once('/'));
            let share =
                share.and_then(|(person, of)| Some((person.parse().ok()?, of.parse().ok()?)));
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
            let all_faults = faults.trim() == "all";
            let mut faults = match FaultPlan::parse(&faults) {
                Ok(plan) => plan,
                Err(error) => {
                    eprintln!("[soak] {error}");
                    return ExitCode::from(2);
                }
            };
            let drive_prefix = match provider {
                ProviderArg::Filesystem => {
                    let reasons = refuse_faults(
                        &mut faults,
                        all_faults,
                        "a disk",
                        vapor_soak::faults::refused_on_disk,
                    );
                    if !reasons.is_empty() {
                        for reason in reasons {
                            eprintln!("[soak] {reason}");
                        }
                        return ExitCode::from(2);
                    }
                    None
                }
                ProviderArg::Gdrive => {
                    if let Err(reasons) =
                        refuse_on_drive(&load, &mut faults, all_faults, cloud_image_mb.is_some())
                    {
                        for reason in reasons {
                            eprintln!("[soak] {reason}");
                        }
                        return ExitCode::from(2);
                    }
                    Some(drive_prefix)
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
                least_cycles,
                drive_prefix,
                rounds: RoundPlan {
                    share: share.unwrap_or((1, 1)),
                    only: round,
                    most: rounds,
                    one_device,
                },
                report_of_a_person,
            };
            let blockers = Driver::host_blockers(&cfg);
            if !blockers.is_empty() {
                for reason in &blockers {
                    eprintln!("[soak] skipped on {}: {reason}", std::env::consts::OS);
                }
                // Distinct from a failed run (1) and a bad invocation
                // (2): the wrapper script turns it into a named skip.
                return ExitCode::from(EXIT_HOST_CANNOT_RUN);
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
                Err(error) => {
                    eprintln!("[soak] {error}");
                    ExitCode::from(1)
                }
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
            provider,
            drive_prefix,
        } => {
            let drive = match provider {
                ProviderArg::Filesystem => None,
                ProviderArg::Gdrive => {
                    if only.is_some() || supervisor || !soak_report.is_empty() {
                        eprintln!(
                            "[perf] --provider gdrive runs the Google Drive cases alone: it takes no --only, --supervisor, or --soak-report"
                        );
                        return ExitCode::from(2);
                    }
                    Some(perf::bench::DrivePlace {
                        repo_root: repo_root.clone(),
                        prefix: drive_prefix,
                    })
                }
            };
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
                drive,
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
                return ExitCode::from(EXIT_HOST_CANNOT_RUN);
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
        Cmd::Secrets { .. } => unreachable!("answered before the repository is found"),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(load: &str, faults: &str, cloud_image: bool) -> Result<Vec<FaultKind>, usize> {
        let load = LoadShape::named(load).unwrap();
        let mut plan = FaultPlan::parse(faults).unwrap();
        refuse_on_drive(&load, &mut plan, faults == "all", cloud_image)
            .map(|()| plan.kinds)
            .map_err(|reasons| reasons.len())
    }

    #[test]
    fn google_drive_takes_only_the_faults_and_loads_that_it_can_hold() {
        let kept = refused("steady", "all", false).unwrap();
        assert_eq!(
            kept.iter().map(|kind| kind.label()).collect::<Vec<_>>(),
            FaultKind::ALL
                .iter()
                .filter(|kind| vapor_soak::drive::refused_fault(**kind).is_none())
                .map(|kind| kind.label())
                .collect::<Vec<_>>(),
            "all leaves out the refused faults and keeps the rest"
        );
        assert!(!kept.contains(&FaultKind::DiskFull));
        assert!(kept.contains(&FaultKind::Crash));
        assert_eq!(refused("steady", "crash,freeze", false).unwrap().len(), 2);
        assert_eq!(
            refused("steady", "crash,disk-full,cloud-root-vanish", false),
            Err(2),
            "a refused fault that the command names stops the run"
        );
        assert_eq!(refused("bulk", "none", false), Err(1));
        assert_eq!(refused("large", "none", true), Err(2));
        assert!(kept.contains(&FaultKind::NetworkCut));
    }

    #[test]
    fn a_cloud_folder_on_a_disk_takes_every_fault_but_the_cut_of_the_network() {
        let mut all = FaultPlan::parse("all").unwrap();
        let refused = |plan: &mut FaultPlan, all| {
            refuse_faults(plan, all, "a disk", vapor_soak::faults::refused_on_disk)
        };
        assert!(refused(&mut all, true).is_empty());
        assert_eq!(all.kinds.len(), FaultKind::ALL.len() - 1);
        assert!(!all.has(FaultKind::NetworkCut));
        let mut named = FaultPlan::parse("crash,network-cut").unwrap();
        assert_eq!(refused(&mut named, false).len(), 1);
    }
}
