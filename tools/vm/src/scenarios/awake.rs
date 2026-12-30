//! A long sync keeps the Mac awake, and the end of it lets the Mac sleep.
//!
//! No guest sleeps: the kernel of a virtual Mac is built without it. But
//! the kernel decides about the sleep as on any Mac, and it writes each
//! decision to the log. The scenario reads that log.

use std::time::Duration;

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};

use crate::scenario::{CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, STATUS_TIMEOUT, Scenario};

/// The name of the hold in `pmset -g assertions`.
const HOLD: &str = "Vapor is syncing files";
/// What powerd holds while the screen is on.
const SCREEN_IS_ON: &str = "Prevent sleep while display is on";
/// What the kernel writes when nobody used the Mac for long enough and
/// nothing holds it: it goes to sleep then.
const GOES_TO_SLEEP: &str = "sleep timer expired";

/// More than the scenario needs at 125 kB/s, so that files move until it
/// takes the brake off.
const FILES: u32 = 60;
/// The screen goes off after a minute.
const SCREEN_GOES_OFF: Duration = Duration::from_secs(150);
/// Services of macOS hold the Mac for up to 30 seconds at a time too. With
/// no other hold the decision comes between two of them.
const STAYS_AWAKE: Duration = Duration::from_secs(75);
const LETS_IT_SLEEP: Duration = Duration::from_secs(150);

pub fn scenarios() -> Vec<Scenario> {
    vec![Scenario {
        id: "V195",
        name: "a-long-sync-keeps-the-mac-awake",
        proves: "while files move macOS lists the hold of Vapor and never decides to sleep, also with the screen off; a daemon that is killed leaves no hold, and the next one takes its own; after the last file the hold is gone and macOS decides to sleep",
        guest: GuestKind::Fresh,
        run: a_long_sync_keeps_the_mac_awake,
    }]
}

fn assertions(ctx: &Ctx) -> String {
    ctx.guest.sh_ok("pmset -g assertions").unwrap_or_default()
}

/// Whether the process `pid` keeps the Mac awake for files.
fn holds(ctx: &Ctx, pid: &str) -> bool {
    let owner = format!("pid {pid}(vapord)");
    let list = assertions(ctx);
    list.lines()
        .any(|line| line.contains(&owner) && line.contains(HOLD))
}

fn daemon_pid(ctx: &Ctx) -> Option<String> {
    let pid = ctx.guest.sh_ok("pgrep -x vapord").ok()?;
    Some(pid.trim().to_string()).filter(|pid| !pid.is_empty())
}

/// The daemon that holds the Mac now.
fn wait_for_a_hold(ctx: &Ctx, what: &str) -> Result<String, Failure> {
    let mut holder = None;
    wait_until(STATUS_TIMEOUT, what, || {
        holder = daemon_pid(ctx).filter(|pid| holds(ctx, pid));
        holder.is_some()
    })?;
    Ok(holder.expect("the wait ended with it"))
}

/// The clock of the guest, as its log takes it.
fn now(ctx: &Ctx) -> Result<String, Failure> {
    let now = ctx.guest.sh_ok("date '+%Y-%m-%d %H:%M:%S'")?;
    Ok(now.trim().to_string())
}

/// The decisions of the kernel to sleep since `start`.
fn decisions_to_sleep(ctx: &Ctx, start: &str) -> Result<Vec<String>, Failure> {
    let log = ctx.guest.sh_ok(&format!(
        "log show --start '{start}' --style compact --predicate \
         'process == \"kernel\" AND eventMessage CONTAINS \"{GOES_TO_SLEEP}\"'"
    ))?;
    let decisions = log.lines().filter(|line| line.contains("PMRD"));
    Ok(decisions.map(str::to_string).collect())
}

fn a_long_sync_keeps_the_mac_awake(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.set_profile()?;
    ctx.guest.sh_ok(&format!(
        "for n in $(seq {FILES}); do head -c 1000000 /dev/urandom > ~/{LOCAL_ROOT}/$n.bin; done"
    ))?;
    // The files are a first sync, which takes the limits of the idle boost.
    ctx.vapor_ok("config set idleBoost '{\"bandwidthPercent\": 1}'")?;
    ctx.vapor_ok("config set resourceLimits '{\"bandwidthPercent\": 1}'")?;
    // The guest is gone after this scenario.
    ctx.guest
        .sh_ok("sudo pmset -a sleep 1 displaysleep 1 ttyskeepawake 0")?;
    ctx.restart_daemon_on_neutral_inputs()?;

    let killed = wait_for_a_hold(ctx, "macOS to list the hold of Vapor")?;
    ctx.guest.sh_ok(&format!("kill -9 {killed}"))?;
    wait_until(
        Duration::from_secs(5),
        "the hold to end with the daemon that was killed",
        || !holds(ctx, &killed),
    )?;
    let next = wait_for_a_hold(ctx, "the next daemon to hold the Mac")?;
    ensure!(next != killed, "the daemon {killed} is still there");

    wait_until(SCREEN_GOES_OFF, "the screen to go off", || {
        let list = assertions(ctx);
        list.contains(HOLD) && !list.contains(SCREEN_IS_ON)
    })?;
    let screen_off = now(ctx)?;
    hold_for(STAYS_AWAKE, "Vapor holds the Mac while files move", || {
        assertions(ctx).contains(HOLD)
    })?;
    let says_awake = ctx.status().map(|status| status["keepsAwake"].clone());
    ensure!(
        says_awake == Some(true.into()),
        "vapor status says of the hold: {says_awake:?}"
    );
    let decisions = decisions_to_sleep(ctx, &screen_off)?;
    ensure!(
        decisions.is_empty(),
        "macOS wanted to sleep while files moved: {decisions:?}"
    );

    ctx.vapor_ok("config set resourceLimits '{\"bandwidthPercent\": 80}'")?;
    wait_until(LETS_IT_SLEEP, "the hold to end after the last file", || {
        !assertions(ctx).contains(HOLD)
    })?;
    let last_file = now(ctx)?;
    let arrived = ctx
        .guest
        .sh_ok(&format!("ls ~/{CLOUD_ROOT}/*.bin | wc -l"))?;
    ensure!(
        arrived.trim() == FILES.to_string(),
        "the hold ended with {} of {FILES} files in the cloud folder",
        arrived.trim()
    );
    wait_until(LETS_IT_SLEEP, "macOS to decide to sleep", || {
        decisions_to_sleep(ctx, &last_file).is_ok_and(|decisions| !decisions.is_empty())
    })
}
