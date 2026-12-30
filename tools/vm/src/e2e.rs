//! Scenarios of Tier E2E inside a guest.
//!
//! A scenario that attaches a disk image changes the machine that it
//! runs on, so on the Mac of a contributor the e2e harness skips it.
//! Here the same harness runs in a guest that is deleted after it, with
//! the binaries that the host built. The round trip of the service (`R01`)
//! runs here too: it installs a real job.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

use vapor_e2e::host::Need;
use vapor_e2e::report::{RunReport, Verdict};
use vapor_e2e::scenario::Scenario;
use vapor_e2e::{Failure, ensure};

use crate::guest::{Guest, Session, guest_results, guest_stage};
use crate::places::Place;
use crate::runner::{self, Paths};

/// The harness and the binaries that it runs. `scripts/vm.sh` builds
/// them and the stage has them for the guests.
pub const BINARIES: [&str; 4] = ["vapor-e2e", "vapor", "vapors", "vapord"];

/// The folder of the stage, next to the binaries, with the states that the
/// published versions left.
pub const RECORDED: &str = "published";

/// The names of the evidence in the directory of a run.
const REPORT: &str = "e2e-report.json";
const OUTPUT: &str = "e2e-output.txt";
const SANDBOXES: &str = "e2e-sandboxes.tgz";

/// How long a run in a guest gets: a time for its start and one for each
/// scenario. The longest scenario takes about 100 s, and several run at
/// a time, so only a harness that hangs reaches the limit.
const START_LIMIT: Duration = Duration::from_secs(120);
const SCENARIO_LIMIT: Duration = Duration::from_secs(240);

pub struct E2eOptions {
    pub repo_root: PathBuf,
    /// Scenario ids or names of Tier E2E; empty means each one that no Mac
    /// of a contributor runs.
    pub only: Vec<String>,
    /// How long the guest waits for its place behind a guest that no
    /// run owns.
    pub wait: Duration,
}

/// The scenarios of a run: the named ones, or each one that no Mac of a
/// contributor runs: a disk or a share is mounted, or a real job is
/// installed. They are chosen by their need, so a new scenario with that
/// need is one of them.
fn select(all: &[Scenario], only: &[String]) -> Result<Vec<Scenario>, Failure> {
    if only.is_empty() {
        return Ok(all
            .iter()
            .filter(|scenario| {
                scenario
                    .needs
                    .iter()
                    .any(|need| need.runs_in_a_guest() || *need == Need::Full)
            })
            .copied()
            .collect());
    }
    vapor_e2e::runner::select(all, only)
}

/// The arguments of the e2e harness for `selected`. A scenario that
/// installs a real job needs `--full`, which a guest takes.
fn arguments(selected: &[Scenario]) -> String {
    let ids: Vec<&str> = selected.iter().map(|scenario| scenario.id).collect();
    let is_full = selected
        .iter()
        .any(|scenario| scenario.needs.contains(&Need::Full));
    format!(
        "--only {}{}",
        ids.join(","),
        if is_full { " --full" } else { "" }
    )
}

/// Runs the scenarios in a fresh guest and brings their report back.
/// Returns whether each of them passed.
pub fn run(options: &E2eOptions) -> Result<bool, Failure> {
    let selected = select(&vapor_e2e::scenarios::all(), &options.only)?;
    let ids: Vec<&str> = selected.iter().map(|scenario| scenario.id).collect();
    let paths = Paths::new(&options.repo_root)?;
    runner::check_host()?;
    runner::check_image()?;
    // Not in the stage: it can hold a copy of an earlier build.
    for name in BINARIES {
        let binary = paths.target_debug().join(name);
        ensure!(
            binary.is_file(),
            "{} does not exist; ./scripts/vm.sh --e2e builds it without --skip-build",
            binary.display()
        );
    }
    runner::stage_driver(&paths)?;
    runner::stage_e2e(&paths)?;

    let places = runner::tart_places(&paths, options.wait)?;
    let claim = places.ask(Place::Fresh)?;
    runner::remove_ended_guests(&paths, &places)?;
    let id = runner::run_id();
    let dir = paths.vm_root.join(format!("run-{id}"));
    fs::create_dir_all(&dir)?;
    println!(
        "[vm] run {id}: {} scenario(s) of Tier E2E in one guest, evidence in {}",
        ids.len(),
        dir.display()
    );
    let name = paths.guest_name(&format!("run-{id}-e2e"));
    runner::ensure_prepared(&claim, &paths)?;
    let guest = runner::start_guest(&claim, &name, &paths, &dir, Session::Run)?;
    let limit = START_LIMIT + SCENARIO_LIMIT * u32::try_from(ids.len()).unwrap_or(u32::MAX);
    let outcome = in_guest(&guest, &guest_results(), &dir, &arguments(&selected), limit);
    if let Err(failure) = places.locked(|| guest.destroy()) {
        println!("[vm] {failure}");
    }
    let no_guest_left =
        runner::guest_left(&places, &paths.guest_name(&format!("run-{id}-")), &dir).is_none();

    let (status, report) = outcome?;
    for result in &report.scenarios {
        let reasons = if result.reasons.is_empty() {
            String::new()
        } else {
            format!(": {}", result.reasons.join("; "))
        };
        println!(
            "[vm] {} {} {} ({:.0}s){reasons}",
            result.verdict.label(),
            result.id,
            result.name,
            result.seconds
        );
    }
    let problems = problems(status, &report, &ids);
    for problem in &problems {
        println!("[vm]   {problem}");
    }
    let green = problems.is_empty() && no_guest_left;
    println!(
        "[vm] {}: {} of {} scenario(s) of Tier E2E passed in the guest, in {:.0}s; report: {}",
        if green { "OK" } else { "RED" },
        report.summary.passed,
        ids.len(),
        report.summary.seconds,
        dir.join(REPORT).display()
    );
    Ok(green)
}

/// Why a run in a guest is not green. A scenario that was skipped there
/// is a problem too: it has no other machine to run on.
fn problems(status: ExitStatus, report: &RunReport, wanted: &[&str]) -> Vec<String> {
    let mut problems = report.run_findings.clone();
    for id in wanted {
        let result = report.scenarios.iter().find(|result| result.id == *id);
        match result.map(|result| result.verdict) {
            Some(Verdict::Pass | Verdict::KnownGap) => {}
            Some(verdict) => problems.push(format!("{id} is a {}", verdict.label().trim())),
            None => problems.push(format!("{id} has no result")),
        }
    }
    if problems.is_empty() && !status.success() {
        problems.push(format!("the harness in the guest ended with {status}"));
    }
    problems
}

/// Runs the e2e harness in `guest` with `arguments`, and gives its exit
/// status and its report. The binaries and the sandboxes are on the disk
/// of the guest: a scenario needs the file watcher of a local disk,
/// which a directory of the host has not. The report, the output, and
/// the sandboxes of the scenarios that failed come back to
/// `evidence_on_host`, which the guest knows as `evidence`.
fn in_guest(
    guest: &Guest,
    evidence: &str,
    evidence_on_host: &Path,
    arguments: &str,
    limit: Duration,
) -> Result<(ExitStatus, RunReport), Failure> {
    let stage = guest_stage();
    let root = "$HOME/vapor-e2e";
    let binaries = BINARIES
        .map(|name| format!("'{stage}/e2e/{name}'"))
        .join(" ");
    let recorded = vapor_e2e::scenarios::updates::RECORDED;
    guest.sh_ok(&format!(
        "mkdir -p \"{root}/target/debug\" \"{root}/{recorded}\" && \
         cp {binaries} \"{root}/target/debug/\" && \
         cp -R '{stage}/e2e/{RECORDED}/.' \"{root}/{recorded}/\""
    ))?;
    let output = guest.sh_within(
        &format!(
            "cd \"{root}\" && ./target/debug/vapor-e2e --repo-root \"{root}\" run {arguments} \
             --skip-build --json '{evidence}/{REPORT}' > '{evidence}/{OUTPUT}' 2>&1"
        ),
        limit,
    );
    if !output.as_ref().is_ok_and(|output| output.status.success()) {
        // Best effort: the failure to report is the one above.
        let _ = guest.sh(&format!(
            "cd \"{root}/.vapor\" && tar -czf '{evidence}/{SANDBOXES}' --exclude '*.dmg' e2e"
        ));
    }
    let status = output?.status;
    let text = fs::read_to_string(evidence_on_host.join(REPORT)).map_err(|error| {
        Failure::new(format!(
            "the e2e harness in the guest ended with {status} and wrote no report ({error}); see {}",
            evidence_on_host.join(OUTPUT).display()
        ))
    })?;
    Ok((status, serde_json::from_str(&text)?))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::process::ExitStatusExt;

    use vapor_e2e::report::{HostSummary, ScenarioResult, Summary};

    use super::*;

    fn ids(scenarios: &[Scenario]) -> Vec<&str> {
        scenarios.iter().map(|scenario| scenario.id).collect()
    }

    #[test]
    fn with_no_name_each_scenario_runs_that_no_mac_of_a_person_runs_and_no_other() {
        let all = vapor_e2e::scenarios::all();
        let selected = select(&all, &[]).expect("a selection");
        assert!(!selected.is_empty());
        for scenario in &all {
            assert_eq!(
                ids(&selected).contains(&scenario.id),
                scenario.needs.iter().any(|need| {
                    [Need::DiskImage, Need::Disk, Need::Share, Need::Full].contains(need)
                }),
                "{}",
                scenario.id
            );
        }
        // A named one runs whatever it needs.
        let named = select(&all, &["S01".to_string()]).expect("a selection");
        assert_eq!(ids(&named), ["S01"]);
        assert!(select(&all, &["S0".to_string()]).is_err());
    }

    #[test]
    fn only_the_round_trip_of_the_service_asks_for_a_full_run() {
        let all = vapor_e2e::scenarios::all();
        let named = |ids: &[&str]| {
            let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
            arguments(&select(&all, &ids).expect("a selection"))
        };
        assert_eq!(named(&["S01"]), "--only S01");
        assert!(named(&["S01", "R01"]).ends_with(" --full"));
        assert!(!named(&["S01", "S137"]).contains("--full"));
        let whole = arguments(&select(&all, &[]).expect("a selection"));
        assert!(whole.contains("R01") && whole.ends_with(" --full"));
    }

    fn report(results: &[(&str, Verdict)]) -> RunReport {
        RunReport {
            schema_version: 1,
            run_id: "run".to_string(),
            provider: "filesystem".to_string(),
            daemon: "vapor-run".to_string(),
            full: false,
            host: HostSummary {
                os: "macos".to_string(),
                arch: "aarch64".to_string(),
                native_watcher: true,
                case_insensitive_fs: true,
            },
            sandbox_root: String::new(),
            scenarios: results
                .iter()
                .map(|(id, verdict)| ScenarioResult {
                    id: (*id).to_string(),
                    name: String::new(),
                    proves: String::new(),
                    verdict: *verdict,
                    reasons: Vec::new(),
                    seconds: 1.0,
                    sandbox: None,
                    notes: Vec::new(),
                })
                .collect(),
            run_findings: Vec::new(),
            summary: Summary::default(),
        }
    }

    #[test]
    fn a_run_is_green_only_when_each_scenario_ran_and_passed() {
        let ended = |code: i32| ExitStatus::from_raw(code << 8);
        let passed = report(&[("S95", Verdict::Pass), ("S96", Verdict::Pass)]);
        assert!(problems(ended(0), &passed, &["S95", "S96"]).is_empty());

        // The harness calls a run with a skip green.
        let skipped = report(&[("S95", Verdict::Pass), ("S96", Verdict::Skip)]);
        assert_eq!(
            problems(ended(0), &skipped, &["S95", "S96"]),
            ["S96 is a SKIP"]
        );
        let failed = report(&[("S95", Verdict::Fail)]);
        assert_eq!(
            problems(ended(1), &failed, &["S95", "S96"]),
            ["S95 is a FAIL", "S96 has no result"]
        );
        assert_eq!(problems(ended(1), &passed, &["S95"]).len(), 1);
    }
}
