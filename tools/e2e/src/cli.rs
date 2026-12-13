//! Runs the `vapor` CLI bound to one sandbox home and parses its
//! `--json` output with the same types the CLI serializes, so a shape
//! change fails loudly here instead of being grepped around.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;
use vapor_ipc::StatusResponse;

use crate::Failure;
use crate::sandbox::Home;
use crate::wait;

/// How long a command may take that gets its values on standard input.
/// The product ends a look into a cloud after one minute on its own.
const GIVEN_LIMIT: Duration = Duration::from_secs(90);

#[derive(Clone, Debug)]
pub struct CliOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CliOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    pub fn combined(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

#[derive(Clone, Debug)]
pub struct Cli {
    pub bin: PathBuf,
    pub home: Home,
}

impl Cli {
    pub fn new(bin: &Path, home: &Home) -> Self {
        Self {
            bin: bin.to_path_buf(),
            home: home.clone(),
        }
    }

    /// Runs `vapor <args>` and captures everything. Never fails on a
    /// non-zero exit; callers decide what an exit code means.
    pub fn run(&self, args: &[&str]) -> Result<CliOutput, Failure> {
        let mut command = Command::new(&self.bin);
        command.args(args);
        self.home.apply_env(&mut command);
        let output = command.output().map_err(|error| {
            Failure::new(format!("could not run vapor {}: {error}", args.join(" ")))
        })?;
        Ok(CliOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// Runs `vapor <args>` with `values` as one JSON object on its
    /// standard input, as `--stdin` reads them.
    pub fn given(&self, args: &[&str], values: &Value) -> Result<CliOutput, Failure> {
        let mut command = Command::new(&self.bin);
        command.args(args);
        self.home.apply_env(&mut command);
        let finished = crate::process::run_bounded(
            command,
            Some(values.to_string().as_bytes()),
            GIVEN_LIMIT,
            &format!("vapor {}", args.join(" ")),
        )?;
        Ok(CliOutput {
            code: finished.status.code(),
            stdout: finished.stdout,
            stderr: finished.stderr,
        })
    }

    /// [`Cli::given`] for a command that answers with JSON.
    pub fn json_given(&self, args: &[&str], values: &Value) -> Result<Value, Failure> {
        let output = self.given(args, values)?;
        crate::ensure!(
            output.success(),
            "vapor {} exited {:?} for {values}: {}",
            args.join(" "),
            output.code,
            output.combined().trim()
        );
        serde_json::from_str(&output.stdout).map_err(|error| {
            Failure::new(format!(
                "vapor {} did not print JSON ({error}): {}",
                args.join(" "),
                output.stdout.trim()
            ))
        })
    }

    /// Runs `vapor <args>` and returns stdout; a non-zero exit is a
    /// failure that quotes both streams.
    pub fn ok(&self, args: &[&str]) -> Result<String, Failure> {
        let output = self.run(args)?;
        if !output.success() {
            return Err(Failure::new(format!(
                "vapor {} exited {:?}: {}",
                args.join(" "),
                output.code,
                output.combined().trim()
            )));
        }
        Ok(output.stdout)
    }

    /// Runs a `--json` command and parses stdout.
    pub fn json(&self, args: &[&str]) -> Result<Value, Failure> {
        let stdout = self.ok(args)?;
        serde_json::from_str(&stdout).map_err(|error| {
            Failure::new(format!(
                "vapor {} did not print JSON ({error}): {}",
                args.join(" "),
                stdout.trim()
            ))
        })
    }

    pub fn config_set(&self, key: &str, value: &str) -> Result<String, Failure> {
        self.ok(&["config", "set", key, value])
    }

    pub fn config_get(&self, key: &str) -> Result<String, Failure> {
        Ok(self.ok(&["config", "get", key])?.trim().to_string())
    }

    /// `vapor status --json` typed, or `None` when the daemon does not
    /// answer (not started, gone, wedged).
    pub fn status(&self) -> Option<StatusResponse> {
        let output = self.run(&["status", "--json"]).ok()?;
        if !output.success() {
            return None;
        }
        serde_json::from_str(&output.stdout).ok()
    }

    pub fn run_state(&self) -> Option<String> {
        self.status().map(|status| status.run.state)
    }

    pub fn run_state_is(&self, expected: &str) -> bool {
        self.run_state().as_deref() == Some(expected)
    }

    /// Waits for the daemon behind this home to answer with the given
    /// run state.
    pub fn wait_run_state(&self, expected: &str, timeout: Duration) -> Result<(), Failure> {
        wait::wait_until(
            timeout,
            &format!(
                "daemon for home '{}' to report run_state={expected}",
                self.home.label
            ),
            || self.run_state_is(expected),
        )
    }

    pub fn reconcile(&self) -> Result<(), Failure> {
        self.ok(&["reconcile"]).map(|_| ())
    }

    pub fn pause(&self) -> Result<(), Failure> {
        self.ok(&["pause"]).map(|_| ())
    }

    pub fn resume(&self) -> Result<(), Failure> {
        self.ok(&["resume"]).map(|_| ())
    }
}
