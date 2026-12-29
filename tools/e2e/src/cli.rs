//! Runs the `vapor` CLI bound to one sandbox home and parses its
//! `--json` output with the same types the CLI serializes, so a shape
//! change fails loudly here instead of being grepped around.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;
use vapor_ipc::StatusResponse;

use crate::Failure;
use crate::process::{daemon_of, stacks_of};
use crate::sandbox::Home;
use crate::wait;

/// How long a plain command may take, before the factor of a run with several
/// scenarios at one time. Each one of the suite ends within seconds.
const PLAIN_LIMIT: Duration = Duration::from_secs(90);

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
    /// non-zero exit; callers decide what an exit code means. A command that
    /// does not end is a failure of the scenario, which names it.
    pub fn run(&self, args: &[&str]) -> Result<CliOutput, Failure> {
        self.run_within(args, wait::scaled(PLAIN_LIMIT))
    }

    fn run_within(&self, args: &[&str], limit: Duration) -> Result<CliOutput, Failure> {
        let mut command = Command::new(&self.bin);
        command.args(args);
        self.home.apply_env(&mut command);
        let what = format!("vapor {}", args.join(" "));
        let look = |pid| self.look_at_a_hang(&what, pid);
        let finished = crate::process::run_with_a_look(command, None, limit, &what, &look)?;
        Ok(CliOutput {
            code: finished.status.code(),
            stdout: finished.stdout,
            stderr: finished.stderr,
        })
    }

    /// Writes down what the command and the daemon of its home do now, next to
    /// the logs of the daemon and into the output of the run: a machine that
    /// is taken away keeps no file. Gives where it is.
    fn look_at_a_hang(&self, what: &str, pid: u32) -> String {
        let mut seen = format!("== {what} (process {pid})\n{}", stacks_of(pid));
        match daemon_of(&self.home.dir) {
            Some(daemon) => seen.push_str(&format!(
                "\n== the daemon (process {daemon})\n{}",
                stacks_of(daemon)
            )),
            None => seen.push_str("\n== no daemon was started for this home\n"),
        }
        println!("[e2e] HANG in {}\n{seen}", self.home.dir.display());
        let file = self.home.logs_dir().join(format!("hang-{pid}.txt"));
        let written = std::fs::create_dir_all(self.home.logs_dir())
            .and_then(|()| std::fs::write(&file, seen));
        match written {
            Ok(()) => format!("; what it waited for: {}", file.display()),
            Err(error) => format!("; what it waited for is in the output only: {error}"),
        }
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

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::process::{InTurn, note_daemon};

    #[test]
    fn a_command_that_never_returns_names_itself_and_what_it_and_the_daemon_wait_for() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let at = |name: &str| temp.path().join(name);
        let home = Home {
            label: "primary".to_string(),
            dir: at("home"),
            local: at("local"),
            cloud: at("cloud"),
            user_home: Some(at("user")),
            extra_env: BTreeMap::new(),
            removed_env: Vec::new(),
        };
        let mut daemon =
            (Command::new("sleep").arg("60").spawn_in_turn()).expect("a stand-in for the daemon");
        note_daemon(&home.dir, daemon.id());

        let error = Cli::new(Path::new("/bin/sh"), &home)
            .run_within(&["-c", "exec sleep 60"], Duration::from_millis(300))
            .expect_err("the command never returns");
        let running = daemon.try_wait().expect("a look").is_none();
        let _ = daemon.kill();
        let _ = daemon.wait();

        let said = &error.message;
        assert!(
            said.contains("vapor -c exec sleep 60 did not end within"),
            "{said}"
        );
        assert!(running, "the look ends the command and not the daemon");
        let file = std::fs::read_dir(home.logs_dir())
            .expect("the logs")
            .map(|entry| entry.expect("an entry").path())
            .find(|path| said.contains(&*path.to_string_lossy()))
            .expect("the failure names the file");
        let seen = std::fs::read_to_string(file).expect("the look");
        let (command, of_the_daemon) = seen
            .split_once(&format!("== the daemon (process {})", daemon.id()))
            .expect("a part for each");
        // Without the line that names the command.
        let command = command.split_once('\n').expect("more than one line").1;
        for part in [command, of_the_daemon] {
            assert!(part.contains("sleep"), "the look says nothing: {seen}");
        }
    }
}
