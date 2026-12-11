//! `vapor-inspecting-proxy`: a proxy that inspects TLS, for the real
//! check of the HTTP transport in a Tier VM guest. See
//! `vapor_vm::inspecting_proxy`.
//!
//! ```text
//! vapor-inspecting-proxy --listen 127.0.0.1:3128 \
//!     --certificate <leaf.der> --key <leaf.key.der> --record <file>
//! ```
//!
//! Exit codes: 2 the program refused to run or could not start. It
//! serves until it is stopped.

use std::fs::OpenOptions;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use vapor_vm::inspecting_proxy::{PROGRAM, Proxy, check_machine};

struct Options {
    listen: String,
    certificate: PathBuf,
    key: PathBuf,
    record: PathBuf,
}

fn main() -> ExitCode {
    if let Err(refusal) = check_machine() {
        eprintln!("[proxy] {refusal}");
        return ExitCode::from(2);
    }
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let Some(options) = options(&arguments) else {
        eprintln!(
            "usage: {PROGRAM} --listen <address:port> --certificate <der> --key <der> --record <file>"
        );
        return ExitCode::from(2);
    };
    match start(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("[proxy] {failure}");
            ExitCode::from(2)
        }
    }
}

fn start(options: &Options) -> Result<(), String> {
    let read = |path: &PathBuf| {
        std::fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))
    };
    let record = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&options.record)
        .map_err(|error| format!("cannot open {}: {error}", options.record.display()))?;
    let proxy = Proxy::new(read(&options.certificate)?, read(&options.key)?, record)?;
    let listener = TcpListener::bind(&options.listen)
        .map_err(|error| format!("cannot listen on {}: {error}", options.listen))?;
    eprintln!("[proxy] listening on {}", options.listen);
    Arc::new(proxy).serve(listener);
    Ok(())
}

fn options(arguments: &[String]) -> Option<Options> {
    let (mut listen, mut certificate, mut key, mut record) = (None, None, None, None);
    let mut rest = arguments.iter();
    while let Some(option) = rest.next() {
        let value = rest.next()?.clone();
        match option.as_str() {
            "--listen" => listen = Some(value),
            "--certificate" => certificate = Some(PathBuf::from(value)),
            "--key" => key = Some(PathBuf::from(value)),
            "--record" => record = Some(PathBuf::from(value)),
            _ => return None,
        }
    }
    Some(Options {
        listen: listen?,
        certificate: certificate?,
        key: key?,
        record: record?,
    })
}
