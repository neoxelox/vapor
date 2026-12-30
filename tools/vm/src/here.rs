//! A Mac that is its own guest.
//!
//! A GitHub-hosted macOS runner is a virtual Mac that is thrown away
//! after its job, and it cannot hold another one. With `--here` the
//! harness installs and drives the build on the machine that it runs on.
//! [`Here`] takes the calls that go to `tart` elsewhere: a command in the
//! guest is a command of this machine, and a clone is an entry of a list.
//! So the scenarios and the runner are the ones of a guest.
//!
//! It starts on a GitHub-hosted virtual Mac only ([`Here::new`]): it
//! replaces the installed app, its jobs, and its settings, which no run may
//! do on a Mac that a person uses.

use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus, Output};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use vapor_e2e::Failure;

use crate::guest::GUEST_SHARES;
use crate::host::{self, Clock, Host, Printed, Running, ThisMac};
use crate::places::Place;
use crate::runner::prepared_name;
use crate::tart::Vm;

/// The variables of the harness that a command of a guest gets too. The
/// rest stays out: a `VAPOR_*` variable of the job would reach the
/// installed CLI, and a guest has none.
const KEPT_VARIABLES: [&str; 5] = ["HOME", "USER", "LOGNAME", "SHELL", "TMPDIR"];

#[derive(Clone, Debug)]
pub struct Here {
    vms: Arc<Mutex<Vec<Vm>>>,
}

impl Here {
    /// This machine as a guest, or why it can be none.
    pub fn new() -> Result<Self, Failure> {
        let runner = std::env::var(RUNNER_VARIABLE).ok();
        match refusal(vapor_virtual_mac::refusal(), runner.as_deref()) {
            None => Ok(Self::with_prepared_guests()),
            Some(reason) => Err(Failure::new(format!(
                "`--here` replaces the installed Vapor of the Mac that it runs on, with its jobs and its settings, so it runs on a GitHub-hosted runner only, and {reason}. Elsewhere the scenarios run in a guest: `./scripts/vm.sh`"
            ))),
        }
    }

    /// Nothing is to prepare on a machine that is up.
    fn with_prepared_guests() -> Self {
        let vms = Place::ALL.map(|place| vm(&prepared_name(place), "suspended"));
        Self {
            vms: Arc::new(Mutex::new(vms.to_vec())),
        }
    }

    fn list(&self) -> MutexGuard<'_, Vec<Vm>> {
        self.vms.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, name: &str, state: &str) {
        for vm in self.list().iter_mut().filter(|vm| vm.name == name) {
            vm.state = state.to_string();
        }
    }

    fn state_of(&self, name: &str) -> Option<String> {
        self.list()
            .iter()
            .find(|vm| vm.name == name)
            .map(|vm| vm.state.clone())
    }

    /// The answer of `tart` to a call that changes only the list.
    fn change(&self, arguments: &[&str]) -> Result<(), String> {
        match arguments {
            ["clone", _, name] => self.list().push(vm(name, "suspended")),
            ["stop", name, ..] => self.set(name, "stopped"),
            ["delete", name] => self.list().retain(|vm| vm.name != *name),
            _ => {
                return Err(format!(
                    "a Mac that is its own guest cannot do `tart {}`",
                    arguments.join(" ")
                ));
            }
        }
        Ok(())
    }
}

/// GitHub says with it what a runner is. It can only add a refusal: a
/// virtual Mac can be the one of a person too.
const RUNNER_VARIABLE: &str = "RUNNER_ENVIRONMENT";

fn refusal(no_virtual_mac: Option<String>, runner: Option<&str>) -> Option<String> {
    no_virtual_mac.or_else(|| {
        (runner != Some("github-hosted"))
            .then(|| format!("`{RUNNER_VARIABLE}` does not say `github-hosted`"))
    })
}

/// What the report names in place of the image of a guest.
pub fn machine() -> String {
    let version = Command::new("sw_vers").arg("-productVersion").output();
    let version = version.map_or_else(
        |_| "unknown".to_string(),
        |output| String::from_utf8_lossy(&output.stdout).trim().to_string(),
    );
    format!("this machine (--here), macOS {version}")
}

fn vm(name: &str, state: &str) -> Vm {
    Vm {
        name: name.to_string(),
        source: "local".to_string(),
        state: state.to_string(),
    }
}

/// The command that a `tart exec` runs in its guest.
fn command_of<'a>(arguments: &'a [&'a str]) -> Option<&'a [&'a str]> {
    match arguments {
        ["exec", "-i", _, command @ ..] | ["exec", _, command @ ..] => Some(command),
        _ => None,
    }
}

/// The name and the host directory of each share of a `tart run`.
fn shares(arguments: &[String]) -> Vec<(&str, &str)> {
    arguments
        .windows(2)
        .filter(|pair| pair[0] == "--dir")
        .filter_map(|pair| pair[1].split_once(':'))
        .map(|(name, path)| (name, path.strip_suffix(":ro").unwrap_or(path)))
        .collect()
}

impl Clock for Here {
    fn now(&self) -> Instant {
        ThisMac.now()
    }

    fn sleep(&self, time: Duration) {
        ThisMac.sleep(time);
    }
}

impl Host for Here {
    fn tart(
        &self,
        arguments: &[&str],
        _printed: Printed,
        limit: Duration,
    ) -> io::Result<Option<Output>> {
        self.tart_with_input(arguments, "", limit)
    }

    fn tart_with_input(
        &self,
        arguments: &[&str],
        input: &str,
        limit: Duration,
    ) -> io::Result<Option<Output>> {
        if let Some([program, rest @ ..]) = command_of(arguments) {
            let mut command = Command::new(program);
            command.args(rest).env_clear();
            for name in KEPT_VARIABLES {
                if let Some(value) = std::env::var_os(name) {
                    command.env(name, value);
                }
            }
            return host::output_with_input(&mut command, Some(input), Printed::Kept, limit, self);
        }
        self.change(arguments).map_err(io::Error::other)?;
        Ok(Some(Output {
            status: ExitStatus::default(),
            stdout: Vec::new(),
            stderr: Vec::new(),
        }))
    }

    /// Puts each shared directory where a guest has it.
    fn tart_run(
        &self,
        arguments: &[String],
        _log: &Path,
        _detached: bool,
    ) -> io::Result<Box<dyn Running>> {
        let name = arguments.get(1).cloned().unwrap_or_default();
        for (share, directory) in shares(arguments) {
            let linked = Command::new("sudo")
                .args(["/bin/sh", "-c", r#"mkdir -p "$0" && ln -sfn "$1" "$0/$2""#])
                .args([GUEST_SHARES, directory, share])
                .status()?;
            if !linked.success() {
                return Err(io::Error::other(format!(
                    "cannot put `{directory}` at `{GUEST_SHARES}/{share}`: {linked}"
                )));
            }
        }
        self.set(&name, "running");
        Ok(Box::new(Up {
            here: self.clone(),
            name,
        }))
    }

    fn vms(&self) -> Result<Vec<Vm>, String> {
        Ok(self.list().clone())
    }

    fn system(&self, _name: &str) -> Option<String> {
        Some("darwin".to_string())
    }

    fn has_image(&self, _repository: &str, _digest: &str) -> bool {
        true
    }

    fn refused_disk(&self, _time: Duration) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn is_the_guest(&self) -> bool {
        true
    }
}

/// The `tart run` of this machine: it ends when the guest is stopped.
struct Up {
    here: Here,
    name: String,
}

impl Running for Up {
    fn ended(&mut self) -> Option<ExitStatus> {
        (self.here.state_of(&self.name).as_deref() != Some("running")).then(ExitStatus::default)
    }

    fn kill(&mut self) {
        self.here.set(&self.name, "stopped");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::tart::{Store, Tart};

    const GUEST: &str = "vapor-vm-00000001-run-1-1-shared";
    const LIMIT: Duration = Duration::from_secs(30);

    #[test]
    fn only_a_virtual_mac_of_github_is_a_guest() {
        let hosted = Some("github-hosted");
        assert_eq!(refusal(None, hosted), None);
        // A virtual Mac in which a person works.
        for runner in [None, Some(""), Some("self-hosted")] {
            assert!(refusal(None, runner).is_some(), "{runner:?}");
        }
        // The variable makes no guest of the Mac of a person.
        let physical = Some("this Mac is no virtual one".to_string());
        assert_eq!(refusal(physical.clone(), hosted), physical);

        // The call itself asks the kernel of this machine.
        let outcome = Here::new().map(drop).map_err(|failure| failure.message);
        if let Some(reason) = vapor_virtual_mac::refusal() {
            assert!(outcome.is_err_and(|failure| failure.contains(&reason)));
        }
    }

    #[test]
    fn a_command_in_the_guest_runs_on_this_machine_with_few_variables() {
        let tart = Tart::on(Arc::new(Here::with_prepared_guests()));
        let sh = |script| {
            let output = tart
                .exec(GUEST, &["/bin/sh", "-c", script], LIMIT)
                .expect("the command ends");
            (
                output.status.success(),
                String::from_utf8_lossy(&output.stdout).trim().to_string(),
            )
        };
        assert_eq!(sh("echo ran"), (true, "ran".to_string()));
        assert!(!sh("exit 3").0);
        // Cargo gives this variable to each test, so it is there to lose.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        assert_eq!(sh("echo ${CARGO_MANIFEST_DIR:-none}").1, "none");
        assert_eq!(
            sh("echo ${HOME:-none}").1 == "none",
            std::env::var_os("HOME").is_none()
        );

        let output = tart
            .exec_with_input(GUEST, &["/bin/cat"], "typed", LIMIT)
            .expect("the command ends");
        assert_eq!(output.stdout, b"typed");
    }

    #[test]
    fn a_guest_is_up_from_its_clone_to_its_stop() {
        let here = Here::with_prepared_guests();
        let tart = Tart::on(Arc::new(here.clone()));
        let prepared = prepared_name(Place::Shared);
        tart.clone_vm(&prepared, GUEST).expect("the clone");
        assert_eq!(here.state_of(GUEST).as_deref(), Some("suspended"));

        // With no share, so that the test writes nothing outside.
        let mut up = here
            .tart_run(
                &["run".to_string(), GUEST.to_string()],
                Path::new("log"),
                false,
            )
            .expect("it starts");
        assert!(up.ended().is_none());
        tart.stop(GUEST).expect("it stops");
        assert!(up.ended().is_some_and(|status| status.success()));
        tart.delete(GUEST).expect("it goes");
        let left: Vec<String> = tart
            .list()
            .expect("a look")
            .into_iter()
            .map(|vm| vm.name)
            .collect();
        assert_eq!(left, Place::ALL.map(prepared_name));

        // It has no disk of its own and no saved state.
        let failure = tart.suspend(GUEST).expect_err("nothing to save");
        assert!(failure.message.contains("`tart suspend"), "{failure}");
    }

    #[test]
    fn the_shares_of_a_run_are_read_from_its_arguments() {
        let run = "run guest --no-graphics --dir stage:/a b/stage:ro --dir results:/a b/run-1";
        let arguments: Vec<String> = run
            .replace("/a b/", "/a_b/")
            .split(' ')
            .map(|part| part.replace("/a_b/", "/a b/"))
            .collect();
        assert_eq!(
            shares(&arguments),
            [("stage", "/a b/stage"), ("results", "/a b/run-1")]
        );
    }
}
