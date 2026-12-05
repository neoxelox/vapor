//! The time that the supervisor of an install needs to start a daemon
//! again after it crashed. The case installs a real service: a job of
//! the service manager for the daemon and one for its supervisor. So it
//! runs only on a GitHub-hosted runner, which is thrown away after the job,
//! and the tool refuses it anywhere else before it builds or installs
//! anything.

use std::fs;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use vapor_e2e::cli::Cli;
use vapor_e2e::host::{self, Host, Need, Provider};
use vapor_shared::constants;

use crate::Failure;
use crate::perf::Round;
use crate::perf::bench::Bench;

/// What a GitHub runner says about itself: `GITHUB_ACTIONS` is `true`
/// on every runner, and `RUNNER_ENVIRONMENT` is `github-hosted` only on
/// one that GitHub provides and throws away after the job.
const ACTIONS_ENV: &str = "GITHUB_ACTIONS";
const RUNNER_ENV: &str = "RUNNER_ENVIRONMENT";

/// Samples of the case. Each one is a crash that the supervisor
/// answers at once: the crash history is cleared between them.
const SAMPLES: usize = 3;

/// Refuses the case unless the run is a job of a GitHub-hosted runner,
/// from the values of `GITHUB_ACTIONS` and `RUNNER_ENVIRONMENT`.
pub fn refuse_unless_hosted(actions: Option<&str>, runner: Option<&str>) -> Result<(), String> {
    if actions == Some("true") && runner == Some("github-hosted") {
        return Ok(());
    }
    Err(format!(
        "the supervisor case installs a real service with the service manager of the host, \
         which only a GitHub-hosted runner that is thrown away may do \
         ({ACTIONS_ENV}=true and {RUNNER_ENV}=github-hosted); \
         it never runs on a contributor's machine or a self-hosted runner"
    ))
}

/// The same refusal, from the environment of this process.
pub fn refuse_unless_hosted_runner() -> Result<(), String> {
    refuse_unless_hosted(
        std::env::var(ACTIONS_ENV).ok().as_deref(),
        std::env::var(RUNNER_ENV).ok().as_deref(),
    )
}

/// Removes the jobs on drop, also when a step failed, and ends any
/// daemon of this build that the service manager still runs.
struct ServiceGuard {
    cli: Cli,
    vapord_bin: std::path::PathBuf,
}

impl Drop for ServiceGuard {
    fn drop(&mut self) {
        let _ = self.cli.run(&["service", "uninstall"]);
        for plist in [
            host::launch_agent_plist_path(),
            host::supervisor_plist_path(),
        ] {
            let _ = Command::new("launchctl")
                .args(["bootout", &host::launchd_domain_target()])
                .arg(&plist)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = fs::remove_file(&plist);
        }
        // A daemon that the service manager started has pid 1 as its
        // parent; one of this build is ours.
        let Ok(output) = Command::new("pgrep").args(["-x", "vapord"]).output() else {
            return;
        };
        for pid in String::from_utf8_lossy(&output.stdout).split_whitespace() {
            let Ok(process) = Command::new("ps")
                .args(["-p", pid, "-o", "ppid=,comm="])
                .output()
            else {
                continue;
            };
            let process = String::from_utf8_lossy(&process.stdout);
            if let Some((parent, exe)) = process.trim().split_once(char::is_whitespace)
                && parent == "1"
                && exe.trim() == self.vapord_bin.to_string_lossy()
            {
                let _ = Command::new("kill").arg(pid).status();
            }
        }
    }
}

/// The pid of the daemon job, as the service manager reports it.
fn daemon_pid() -> Option<u32> {
    let output = Command::new("launchctl")
        .args([
            "print",
            &format!(
                "{}/{}",
                host::launchd_domain_target(),
                constants::service::DAEMON_LABEL
            ),
        ])
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.trim().strip_prefix("pid = ")?.trim().parse().ok())
}

pub fn supervisor(
    bench: &mut Bench,
    vapord_bin: &std::path::Path,
    round: &mut Round,
) -> Result<(), Failure> {
    refuse_unless_hosted_runner().map_err(Failure::new)?;
    Host::detect(&bench.root, true, Provider::Filesystem)
        .check(Need::Launchd)
        .map_err(Failure::new)?;
    let cli = bench.cli.clone();
    let _guard = ServiceGuard {
        cli: cli.clone(),
        vapord_bin: vapord_bin.to_path_buf(),
    };
    let installed = cli.json(&["service", "install", "--json"])?;
    if installed["result"] != "started" {
        return Err(Failure::new(format!(
            "vapor service install did not start the daemon: {installed}"
        )));
    }
    cli.wait_run_state(constants::run_state::RUNNING, Duration::from_secs(60))?;
    let mut seconds = Vec::new();
    for sample in 0..SAMPLES {
        let killed = daemon_pid().ok_or_else(|| {
            Failure::new(format!(
                "supervisor sample {sample}: no pid of the daemon job"
            ))
        })?;
        let from = Instant::now();
        let status = Command::new("kill")
            .args(["-KILL", &killed.to_string()])
            .status()?;
        if !status.success() {
            return Err(Failure::new(format!("could not end the daemon {killed}")));
        }
        seconds.push(
            bench.until(from, "the supervisor to start the daemon again", || {
                daemon_pid().is_some_and(|pid| pid != killed)
                    && cli.run_state_is(constants::run_state::RUNNING)
            })?,
        );
        // The next crash is a first one again, which the supervisor
        // answers at once.
        cli.ok(&["service", "acknowledge"])?;
        bench.pause(Duration::from_secs(3))?;
    }
    round.median("supervisor-restart", seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_supervisor_case_refuses_a_host_that_is_not_a_hosted_runner() {
        let hosted = Some("github-hosted");
        for (actions, runner) in [
            (None, None),
            (None, hosted),
            (Some(""), hosted),
            (Some("false"), hosted),
            (Some("TRUE"), hosted),
            (Some("true"), None),
            (Some("true"), Some("self-hosted")),
            (Some("true"), Some("")),
        ] {
            let refused = refuse_unless_hosted(actions, runner).expect_err("refused");
            assert!(
                refused.contains("never runs on a contributor's machine or a self-hosted runner"),
                "{actions:?} {runner:?}: {refused}"
            );
        }
        assert!(refuse_unless_hosted(Some("true"), hosted).is_ok());
    }
}
