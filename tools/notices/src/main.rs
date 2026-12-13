//! `vapor-notices --manifest-path <Cargo.toml> [--target <triple>]
//! --package <name>...` writes the licence notices of the crates that
//! the packages link to stdout, or names the crate that has none.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use vapor_notices::{Request, write_notices};

const USAGE: &str = "usage: vapor-notices --manifest-path <Cargo.toml> [--target <triple>] --package <name> [--package <name>...]";

fn main() -> ExitCode {
    let mut manifest = None;
    let mut target = None;
    let mut packages = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next();
        match (arg.as_str(), value) {
            ("--manifest-path", Some(value)) => manifest = Some(PathBuf::from(value)),
            ("--target", Some(value)) => target = Some(value),
            ("--package", Some(value)) => packages.push(value),
            _ => return usage(&format!("cannot read the argument {arg}")),
        }
    }
    let Some(manifest) = manifest else {
        return usage("--manifest-path is missing");
    };
    if packages.is_empty() {
        return usage("--package is missing");
    }

    let request = Request {
        manifest: &manifest,
        target: target.as_deref(),
        packages: &packages,
    };
    match write_notices(&request) {
        Ok(text) => match std::io::stdout().lock().write_all(text.as_bytes()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("[notices] cannot write the notices: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("[notices] {error}");
            ExitCode::FAILURE
        }
    }
}

fn usage(problem: &str) -> ExitCode {
    eprintln!("[notices] {problem}\n{USAGE}");
    ExitCode::from(2)
}
