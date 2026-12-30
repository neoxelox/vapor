//! `vapors`: the supervisor of Vapor, a program of its own so that a list
//! of processes shows what it is. The service manager starts the CLI, which
//! becomes this program (`vapor_cli::commands::supervisor`).

#![forbid(unsafe_code)]

use std::process::ExitCode;

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn main() -> ExitCode {
    use vapor_cli::commands::daemon_binary;
    use vapor_cli::commands::supervisor::{self, Start};
    use vapor_shared::constants::runtime::SUPERVISOR_BINARY_NAME;

    match supervisor::read_arguments(std::env::args_os().skip(1)) {
        Start::Loop(options) => {
            let cli = daemon_binary::cli_path();
            let programs = cli.as_deref().map(supervisor::Programs::of);
            match supervisor::run(programs, options) {
                Ok(code) => code,
                Err(error) => {
                    eprintln!("{SUPERVISOR_BINARY_NAME}: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Start::Version => {
            println!(
                "{}",
                vapor_cli::commands::version::of(SUPERVISOR_BINARY_NAME)
            );
            ExitCode::SUCCESS
        }
        Start::Refused(line) => {
            eprintln!("{SUPERVISOR_BINARY_NAME}: {line}");
            ExitCode::from(2)
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() -> ExitCode {
    eprintln!("vapors needs a native service manager; Windows lands with that surface");
    ExitCode::FAILURE
}
