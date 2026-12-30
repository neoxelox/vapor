//! The supervisor as a program of its own, `vapors`: what a list of
//! processes shows, what an install does that stops in the middle, two
//! installs at one time, and the way from a published version and back.

use std::time::Duration;

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::service::{
    DAEMON_LABEL, HEALTH_TICK_INTERVAL_SECONDS, SUPERVISOR_LABEL,
};

use super::uninstall::nothing_is_left;
use super::update::{app_version, installed_as, wait_daemon_build};
use crate::guest::guest_results;
use crate::scenario::{APP_PATH, CLI_PATH, Ctx, GuestKind, PROCESS_TIMEOUT, Scenario};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V174",
            name: "supervisor-has-a-name",
            proves: "a list of processes shows the supervisor as `vapors` and no process `vapor`, also after a restart of the Mac, and it starts a killed daemon again, also next to one that a person started by hand and left; while one by hand has the lock of the job, it counts no crash, and it starts the job after that one; `vapors` by hand says what it is, ends with status 2, and changes nothing; the uninstall ends it and leaves nothing, also after a person moved the app to the trash and installed again",
            guest: GuestKind::Fresh,
            run: has_a_name,
        },
        Scenario {
            id: "V175",
            name: "install-stops-in-the-middle",
            proves: "with `vapors` missing the CLI supervises, and with another `vapors` than the one that runs the supervisor ends; each time one supervisor runs in the end, from the programs that are there, and it starts a killed daemon again; ten times two installs of the service at one time both end well, with one start of the daemon and one supervisor; six times an install with another definition of the running daemon ends well, and the daemon that then runs has it",
            guest: GuestKind::Fresh,
            run: stops_in_the_middle,
        },
        Scenario {
            id: "V176",
            name: "supervisor-over-a-published-version",
            proves: "from a published version to this build and back, no moment has two supervisors, each one is the program of its build, a daemon that is killed after each step runs again, and the signature of the app holds",
            guest: GuestKind::Published,
            run: there_and_back,
        },
    ]
}

/// The supervisor sees a replaced program at its next tick, and launchd
/// waits 10 seconds before it starts a job again.
const TAKES_OVER_WITHIN: Duration = Duration::from_secs(HEALTH_TICK_INTERVAL_SECONDS + 45);
/// The crash-loop guard waits longer after each crash.
const STARTS_AGAIN_WITHIN: Duration = Duration::from_secs(2 * HEALTH_TICK_INTERVAL_SECONDS + 60);

const HELPERS: &str = "/Applications/Vapor.app/Contents/Helpers";

/// The process that launchd runs for a job: its number and its name, as a
/// list of processes shows it.
fn job_process(ctx: &Ctx, label: &str) -> Option<(u32, String)> {
    let line = ctx
        .guest
        .sh_ok(&format!(
            "pid=$(launchctl list | awk '$3 == \"{label}\" {{ print $1 }}'); \
             ps -o pid=,ucomm= -p \"$pid\""
        ))
        .ok()?;
    let (pid, name) = line.trim().split_once(' ')?;
    Some((pid.parse().ok()?, name.trim().to_string()))
}

/// How many processes supervise, whatever program they are.
fn supervisors(ctx: &Ctx) -> Result<usize, Failure> {
    let count = ctx
        .guest
        .sh_ok("ps -axo command= | grep -c '[v]apors* service check --loop' || true")?;
    count
        .trim()
        .parse()
        .map_err(|_| Failure::new(format!("no count of processes: {count}")))
}

/// Waits until launchd runs the supervisor as `name`, and checks that it is
/// the only one.
fn supervised_by(ctx: &Ctx, name: &str) -> Result<u32, Failure> {
    let mut found = None;
    wait_until(
        TAKES_OVER_WITHIN,
        &format!("the supervisor to run as `{name}`"),
        || {
            found = job_process(ctx, SUPERVISOR_LABEL);
            found.as_ref().is_some_and(|(_, runs)| runs == name)
        },
    )?;
    let count = supervisors(ctx)?;
    ensure!(count == 1, "{count} supervisors run, expected one");
    Ok(found.map(|(pid, _)| pid).unwrap_or_default())
}

/// Ends the process of a job as a crash does, and gives the next one.
fn ends_and_comes_back(ctx: &Ctx, label: &str, when: &str) -> Result<u32, Failure> {
    let (before, _) = job_process(ctx, label)
        .ok_or_else(|| Failure::new(format!("{when}, {label} does not run")))?;
    ctx.guest.sh_ok(&format!("kill -9 {before}"))?;
    let mut next = before;
    wait_until(
        STARTS_AGAIN_WITHIN,
        &format!("{when}, {label} to run again after a crash"),
        || {
            next = job_process(ctx, label).map_or(before, |(pid, _)| pid);
            next != before
        },
    )?;
    Ok(next)
}

fn starts_a_killed_daemon(ctx: &Ctx, when: &str) -> Result<(), Failure> {
    ends_and_comes_back(ctx, DAEMON_LABEL, when)?;
    // The next kill is not one of a daemon that crashes again and again.
    ctx.vapor_ok("service acknowledge").map(drop)
}

/// A `vapord` that a person started in a terminal and left has launchd as its parent, as the
/// one of the job. The supervisor must not take it for that one.
fn starts_it_next_to_one_by_hand(ctx: &Ctx, when: &str) -> Result<(), Failure> {
    starts_one_by_hand(ctx, "by-hand")?;
    starts_a_killed_daemon(ctx, &format!("{when}, with a daemon started by hand"))?;
    ctx.guest.sh_ok(END_THE_ONE_BY_HAND).map(drop)
}

const END_THE_ONE_BY_HAND: &str = "kill \"$(cat ~/by-hand.pid)\"";

/// Starts a `vapord` with a runtime directory of the home directory, and leaves it.
fn starts_one_by_hand(ctx: &Ctx, directory: &str) -> Result<(), Failure> {
    ctx.guest.sh_ok(&format!(
        "export VAPOR_DIR=\"$HOME/{directory}\"; mkdir -p \"$VAPOR_DIR\"; \
         nohup {APP_PATH}/Contents/MacOS/vapord </dev/null >/dev/null 2>&1 & \
         echo $! > ~/by-hand.pid"
    ))?;
    wait_until(PROCESS_TIMEOUT, "launchd to be its parent", || {
        ctx.guest
            .succeeds("test \"$(ps -o ppid= -p \"$(cat ~/by-hand.pid)\" | tr -d ' ')\" = 1")
    })
}

/// One by hand that serves the runtime directory of the job has its lock. Each daemon of the
/// job would end at once, and after some of these ends the supervisor would start none.
fn waits_for_one_by_hand_with_the_lock(ctx: &Ctx) -> Result<(), Failure> {
    ctx.vapor_ok("service stop")?;
    starts_one_by_hand(ctx, ".vapor")?;
    wait_until(PROCESS_TIMEOUT, "the daemon by hand to answer", || {
        ctx.status().is_some()
    })?;
    ctx.vapor_ok("service start")?;
    hold_for(
        Duration::from_secs(2 * HEALTH_TICK_INTERVAL_SECONDS + 5),
        "the supervisor counts no crash while the daemon by hand works",
        || {
            let status = ctx.vapor_ok("service status --json").unwrap_or_default();
            let status: serde_json::Value = serde_json::from_str(&status).unwrap_or_default();
            status["crashLoop"]["consecutiveCrashes"] == 0 && ctx.status().is_some()
        },
    )?;
    ctx.guest.sh_ok(END_THE_ONE_BY_HAND)?;
    wait_until(
        STARTS_AGAIN_WITHIN,
        "the job to run after the daemon by hand",
        || job_process(ctx, DAEMON_LABEL).is_some(),
    )?;
    ctx.vapor_ok("service acknowledge").map(drop)
}

fn vapor_runs(ctx: &Ctx) -> Result<(), Failure> {
    ctx.set_profile()?;
    ctx.launch_app()?;
    ctx.wait_service_running()
}

fn has_a_name(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    vapor_runs(ctx)?;
    for when in ["after the install", "after a restart of the Mac"] {
        let supervisor = supervised_by(ctx, "vapors")?;
        ensure!(
            !ctx.process_runs("vapor"),
            "{when}, a process has the name of the CLI"
        );
        starts_a_killed_daemon(ctx, when)?;
        starts_it_next_to_one_by_hand(ctx, when)?;

        let by_hand = ctx.guest.sh(&format!("'{HELPERS}/vapors' --now"))?;
        let said = String::from_utf8_lossy(&by_hand.stderr).into_owned();
        ensure!(
            by_hand.status.code() == Some(2) && said.contains("vapor service status"),
            "{when}, `vapors --now` ended with {:?}: {said}",
            by_hand.status.code()
        );
        let after = supervised_by(ctx, "vapors")?;
        ensure!(
            after == supervisor,
            "{when}, the supervisor is another process after `vapors` by hand"
        );
        if when == "after the install" {
            waits_for_one_by_hand_with_the_lock(ctx)?;
            wait_until(
                PROCESS_TIMEOUT,
                "macOS to save the login item of the app",
                || ctx.login_item_saved(),
            )?;
            ctx.restart_guest()?;
            ctx.wait_service_running()?;
        }
    }

    // A person drags the app to the trash with everything running. The
    // programs run on from there, also after an install of the same build. A
    // new process is one of the app that is installed.
    ctx.guest.sh_ok(&format!(
        "mkdir -p ~/.Trash && sudo -n mv '{APP_PATH}' ~/.Trash/"
    ))?;
    ensure!(
        supervisors(ctx)? == 1,
        "with the app in the trash, {} supervisors run",
        supervisors(ctx)?
    );
    ctx.install()?;
    for label in [DAEMON_LABEL, SUPERVISOR_LABEL] {
        let pid = ends_and_comes_back(ctx, label, "with the app installed again")?;
        // At first the process is still the one of launchd that becomes it.
        wait_until(
            PROCESS_TIMEOUT,
            &format!("{label} to run from the installed app"),
            || {
                ctx.guest.succeeds(&format!(
                    "/usr/sbin/lsof -a -p {pid} -d txt -Fn | sed -n 's/^n//p' | head -1 \
                     | grep -q '^{APP_PATH}/'"
                ))
            },
        )?;
    }
    wait_daemon_build(ctx, &ctx.build.version)?;
    supervised_by(ctx, "vapors")?;
    ctx.guest
        .sh_ok(&format!("sudo -n true && '{CLI_PATH}' uninstall --yes"))?;
    nothing_is_left(ctx, "after the uninstall")
}

/// Changes the definition of the running daemon again and again, while its
/// supervisor looks. The environment of the process says which one it has.
const OTHER_DEFINITIONS: &str = r#"
for round in 1 2 3 4 5 6; do
  if [ $((round % 2)) = 1 ]; then
    VAPOR_THROTTLE_INPUTS=static "$1" service install || { echo "round $round failed"; exit 1; }
    wanted=1
  else
    "$1" service install || { echo "round $round failed"; exit 1; }
    wanted=0
  fi
  until pid=$(pgrep -x vapord); do sleep 0.1; done
  has=$(ps eww -p "$pid" -o command= | grep -c VAPOR_THROTTLE_INPUTS=static)
  [ "$has" = "$wanted" ] || { echo "round $round: the daemon has another definition"; exit 1; }
done
"#;

/// Installs the service two times at one moment, and counts the daemons that
/// ran meanwhile.
const TWO_INSTALLS: &str = r#"
for round in 1 2 3 4 5 6 7 8 9 10; do
  "$1" service uninstall || exit 1
  while pgrep -x vapord >/dev/null; do sleep 0.1; done
  rm -f /tmp/looked
  (while [ ! -e /tmp/looked ]; do pgrep -x vapord; done | sort -u >/tmp/daemons) &
  look=$!
  "$1" service install &
  one=$!
  "$1" service install &
  two=$!
  wait $one || { echo "round $round: the first install failed"; exit 1; }
  wait $two || { echo "round $round: the second install failed"; exit 1; }
  sleep 1
  touch /tmp/looked
  wait $look
  daemons=$(wc -l </tmp/daemons | tr -d ' ')
  [ "$daemons" = 1 ] || { echo "round $round: $daemons daemons started"; exit 1; }
done
"#;

fn stops_in_the_middle(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    vapor_runs(ctx)?;
    supervised_by(ctx, "vapors")?;

    // The new CLI is there, and the program of the supervisor is not.
    ctx.guest.sh_ok(&format!(
        "sudo -n mv '{HELPERS}/vapors' /tmp/vapors && sudo -n touch '{HELPERS}/vapor'"
    ))?;
    supervised_by(ctx, "vapor")?;
    starts_a_killed_daemon(ctx, "with no `vapors`")?;

    // It comes, and later another one: the one of before an update ran.
    ctx.guest
        .sh_ok(&format!("sudo -n mv /tmp/vapors '{HELPERS}/vapors'"))?;
    let first = supervised_by(ctx, "vapors")?;
    ctx.guest
        .sh_ok(&format!("sudo -n touch '{HELPERS}/vapors'"))?;
    wait_until(
        TAKES_OVER_WITHIN,
        "the supervisor to end when its program is another one",
        || job_process(ctx, SUPERVISOR_LABEL).is_some_and(|(pid, _)| pid != first),
    )?;
    supervised_by(ctx, "vapors")?;
    starts_a_killed_daemon(ctx, "with another `vapors`")?;

    // Two commands at one time, ten times. With the jobs gone before each
    // time, both have the whole work to do, and only one of them does it.
    for (name, script) in [
        ("other-definitions", OTHER_DEFINITIONS),
        ("two-installs", TWO_INSTALLS),
    ] {
        std::fs::write(ctx.dir().join(format!("{name}.sh")), script)?;
        let at = format!("{}/{}/{name}", guest_results(), ctx.slug);
        ctx.guest.sh_ok(&format!(
            "bash '{at}.sh' '{CLI_PATH}' > '{at}.log' 2>&1 || {{ tail -5 '{at}.log' >&2; exit 1; }}"
        ))?;
    }
    ctx.wait_service_running()?;
    supervised_by(ctx, "vapors")?;
    starts_a_killed_daemon(ctx, "after two installs at one time")
}

/// Counts the supervisors ten times a second until its file is gone, and
/// writes the most that ran at one time.
const COUNTER: &str = "touch /tmp/counts; ( most=0; while [ -e /tmp/counts ]; do \
    now=$(ps -axo command= | grep -c '[v]apors* service check --loop'); \
    [ \"$now\" -gt \"$most\" ] && most=$now; echo $most > /tmp/most; sleep 0.1; done ) \
    >/dev/null 2>&1 &";

fn there_and_back(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install_previous()?;
    let older = app_version(ctx)?;
    let newer = ctx.build.version.clone();
    vapor_runs(ctx)?;
    wait_daemon_build(ctx, &older)?;
    // Whether the published version has the program of its own.
    let has_one = ctx.guest.succeeds(&format!("test -e '{HELPERS}/vapors'"));
    let of_older = if has_one { "vapors" } else { "vapor" };
    supervised_by(ctx, of_older)?;
    starts_a_killed_daemon(ctx, "before the update")?;
    ctx.guest.sh_ok(COUNTER)?;

    for (step, version, name) in [("update", &newer, "vapors"), ("way back", &older, of_older)] {
        if step == "update" {
            ctx.install()?;
        } else {
            ctx.install_previous()?;
        }
        wait_daemon_build(ctx, version)?;
        supervised_by(ctx, name)?;
        installed_as(ctx, step, version)?;
        starts_a_killed_daemon(ctx, &format!("after the {step}"))?;
        let left = ctx.guest.succeeds(&format!("test -e '{HELPERS}/vapors'"));
        ensure!(
            left == (name == "vapors"),
            "after the {step}, `vapors` in the app is there: {left}"
        );
        ctx.guest
            .sh_ok(&format!("codesign --verify --deep --strict '{APP_PATH}'"))?;
    }
    let most = ctx.guest.sh_ok("rm /tmp/counts; sleep 1; cat /tmp/most")?;
    ensure!(
        most.trim() == "1",
        "at one moment {} supervisors ran, expected one at most",
        most.trim()
    );
    Ok(())
}
