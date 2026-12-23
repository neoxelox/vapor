//! `vapor-service-contract`: runs the contract of `ServiceInstaller` or
//! of `AppInstall` against the native one inside a virtual machine. See
//! `vapor_vm::service_contract` and `vapor_vm::app_contract`.
//!
//! ```text
//! vapor-service-contract run --work <directory> --report <file>
//! vapor-service-contract app --installer <file> --report <file>
//! ```
//!
//! Exit codes: 0 every point passed, 1 a point failed or a job was
//! left, 2 the program refused to run or could not start.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use vapor_platform::{app_install, service};
use vapor_vm::app_contract::NativeAppHost;
use vapor_vm::service_contract::{
    NativeHost, PROGRAM, PointResult, Report, check_machine, run_job,
};

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        // The service manager starts the copies of the program this way.
        Some("job") if arguments.len() >= 3 => {
            if let Err(refusal) = check_machine() {
                eprintln!("[contract] {refusal}");
                return ExitCode::from(2);
            }
            let failure = run_job(Path::new(&arguments[1]), &arguments[2]);
            eprintln!("[contract] {failure}");
            ExitCode::from(2)
        }
        Some("run") => match options(&arguments[1..], "--work") {
            Some((work, report)) => run(&work, &report),
            None => usage(),
        },
        Some("app") => match options(&arguments[1..], "--installer") {
            Some((installer, report)) => app(installer, &report),
            None => usage(),
        },
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: {PROGRAM} run --work <directory> --report <file>");
    eprintln!("       {PROGRAM} app --installer <file> --report <file>");
    ExitCode::from(2)
}

/// The value of the option `first`, and the one of `--report`.
fn options(arguments: &[String], first: &str) -> Option<(PathBuf, PathBuf)> {
    let mut given = None;
    let mut report = None;
    let mut rest = arguments.iter();
    while let Some(option) = rest.next() {
        let value = PathBuf::from(rest.next()?);
        match option.as_str() {
            "--report" => report = Some(value),
            name if name == first => given = Some(value),
            _ => return None,
        }
    }
    Some((given?, report?))
}

fn app(installer: PathBuf, report_path: &Path) -> ExitCode {
    // The guard, before the first look at the app.
    let host = match NativeAppHost::new(installer) {
        Ok(host) => host,
        Err(refusal) => {
            eprintln!("[contract] {refusal}");
            return ExitCode::from(2);
        }
    };
    let verdicts = app_install::contract::run(&host);
    report(&verdicts, Vec::new(), report_path)
}

fn run(work: &Path, report_path: &Path) -> ExitCode {
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            eprintln!("[contract] cannot find this program: {error}");
            return ExitCode::from(2);
        }
    };
    // The guard, before anything that reaches the service manager, a
    // read included, and before the work directory is made.
    let host = match NativeHost::new(work.to_path_buf(), program) {
        Ok(host) => host,
        Err(refusal) => {
            eprintln!("[contract] {refusal}");
            return ExitCode::from(2);
        }
    };
    if work.exists() {
        eprintln!(
            "[contract] {} exists; a run starts from a directory of its own",
            work.display()
        );
        return ExitCode::from(2);
    }
    if let Err(error) = fs::create_dir_all(work) {
        eprintln!("[contract] cannot make {}: {error}", work.display());
        return ExitCode::from(2);
    }

    let verdicts = service::contract::run(&host);
    let leftovers = host.leftovers();
    report(&verdicts, leftovers, report_path)
}

/// Prints each verdict, and writes all of them to `report_path`.
fn report(
    verdicts: &[service::contract::Verdict],
    leftovers: Vec<String>,
    report_path: &Path,
) -> ExitCode {
    let points: Vec<PointResult> = verdicts.iter().map(PointResult::from).collect();
    for point in &points {
        println!("[contract] {}", point.line());
    }
    for leftover in &leftovers {
        println!("[contract] left behind: {leftover}");
    }
    let green = points.iter().all(|point| point.passed) && leftovers.is_empty();
    let report = Report { points, leftovers };
    let written = serde_json::to_string_pretty(&report)
        .map_err(|error| error.to_string())
        .and_then(|text| fs::write(report_path, text).map_err(|error| error.to_string()));
    if let Err(error) = written {
        eprintln!(
            "[contract] cannot write the report {}: {error}",
            report_path.display()
        );
        return ExitCode::from(2);
    }
    println!(
        "[contract] {} of {} points passed{}",
        report.points.iter().filter(|point| point.passed).count(),
        report.points.len(),
        if report.leftovers.is_empty() {
            ""
        } else {
            ", and the run left jobs behind"
        }
    );
    if green {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_needs_both_options_and_no_other() {
        let given = |list: &[&str]| -> Vec<String> { list.iter().map(|s| s.to_string()).collect() };
        assert_eq!(
            options(&given(&["--work", "/w", "--report", "/r.json"]), "--work"),
            Some((PathBuf::from("/w"), PathBuf::from("/r.json")))
        );
        assert_eq!(options(&given(&["--work", "/w"]), "--work"), None);
        assert_eq!(options(&given(&["--work"]), "--work"), None);
        assert_eq!(
            options(
                &given(&["--work", "/w", "--report", "/r", "--x", "y"]),
                "--work"
            ),
            None
        );
        // The option of one command is none of the other.
        assert_eq!(
            options(&given(&["--work", "/w", "--report", "/r"]), "--installer"),
            None
        );
    }
}
