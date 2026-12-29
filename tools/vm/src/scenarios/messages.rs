//! The daemon tells the app that something changed, and the app reads
//! then. Its 30-second timer stays for a change that nobody tells.
//!
//! The app logs each command that it starts at the level `debug`, with
//! the time. So a scenario knows how long after a change the app read
//! it, whatever the driver needs to find it on the screen.

use std::time::{Duration, Instant};

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID as DEFAULT;
use vapor_shared::constants::service::{HEALTH_TICK_INTERVAL_SECONDS, SUPERVISOR_LABEL};

use super::activity::{fresh_timeline, wait_file_within};
use crate::scenario::{
    APP_PATH, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, MENU_BAR_ITEM, OVERVIEW_STATUS,
    PROCESS_TIMEOUT, READ_TIMEOUT, SIDEBAR_ACTIVITY, SIDEBAR_OVERVIEW, STATUS_TIMEOUT, Scenario,
    Start,
};

const CLOSE_BUTTON: &str = "subrole=AXCloseButton";
const SIDEBAR_ANALYTICS: &str = "id=sidebar.analytics";
const TIMELINE: &str = "timeline --json";
const STATS: &str = "stats ";
const STATUS: &str = "status --json";
const SERVICE: &str = "service status --json";

/// A user sees a change inside this time in an open window.
const AT_ONCE_MS: u64 = 2_000;

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V177",
            name: "a-synced-file-shows-at-once",
            proves: "a file that synced is on Home, in Activity, in Analytics, and in the menu within 2 seconds, whichever of them is open, and not at the next read of the 30-second timer",
            guest: GuestKind::Shared(Start::Profile),
            run: a_synced_file_shows_at_once,
        },
        Scenario {
            id: "V178",
            name: "the-menu-bar-item-with-no-window",
            proves: "with no window open and another app in front, a pause and a resume from a terminal are on the menu bar item within 2 seconds, and files that sync start no read of the timeline or of the numbers",
            guest: GuestKind::Shared(Start::Profile),
            run: the_menu_bar_item_with_no_window,
        },
        Scenario {
            id: "V179",
            name: "a-killed-daemon-shows-by-the-timer",
            proves: "a daemon that is killed says nothing, and with nobody to start it again the app shows within one tick of its timer that it is gone; the message of the next daemon brings the state back at once",
            guest: GuestKind::Shared(Start::Profile),
            run: a_killed_daemon_shows_by_the_timer,
        },
    ]
}

/// Starts the app again, with its commands in its log.
fn restart_app_with_its_commands(ctx: &Ctx) -> Result<(), Failure> {
    ctx.guest.sh_ok("pkill -x Vapor; true")?;
    wait_until(PROCESS_TIMEOUT, "the app to end", || {
        !ctx.process_runs("Vapor")
    })?;
    ctx.guest
        .sh_ok(&format!("open --env VAPOR_LOG_LEVEL=debug '{APP_PATH}'"))?;
    ctx.wait_menu_bar_item()
}

/// When the app started each command whose arguments begin with
/// `command`, in the milliseconds of the guest, from `since` on.
fn commands(ctx: &Ctx, command: &str, since: u64) -> Result<Vec<u64>, Failure> {
    let begin = format!("arguments={command}");
    Ok(ctx
        .app_log()?
        .lines()
        .filter(|line| line.contains("Running vapor CLI command") && line.contains(&begin))
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .filter(|at| *at >= since)
        .collect())
}

fn now(ctx: &Ctx) -> Result<u64, Failure> {
    let now = ctx
        .guest
        .sh_ok("perl -MTime::HiRes=time -e 'printf \"%d\", time * 1000'")?;
    now.trim()
        .parse()
        .map_err(|error| Failure::new(format!("`{now}` is no time: {error}")))
}

/// Fails when the app started `command` later than a user waits.
fn read_at_once(ctx: &mut Ctx, command: &str, since: u64, what: &str) -> Result<(), Failure> {
    let mut first = None;
    wait_until(
        READ_TIMEOUT,
        &format!("the app to read after {what}"),
        || {
            first = commands(ctx, command, since)
                .ok()
                .and_then(|times| times.first().copied());
            first.is_some()
        },
    )?;
    let after = first.unwrap_or(u64::MAX).saturating_sub(since);
    ensure!(after <= AT_ONCE_MS, "the app read {after} ms after {what}");
    ctx.note(format!("{what}: the app read {after} ms after it"));
    Ok(())
}

fn a_synced_file_shows_at_once(ctx: &mut Ctx) -> Result<(), Failure> {
    fresh_timeline(ctx)?;
    restart_app_with_its_commands(ctx)?;
    ctx.open_main_window()?;

    // Where the user looks, what the app reads for it, and whether it shows
    // the name of the file. Activity comes first, while its file is alone:
    // several files are one row with their count. Analytics gives a number
    // and no name.
    let window = Some(MAIN_WINDOW);
    let places = [
        ("activity", Some(SIDEBAR_ACTIVITY), TIMELINE, true),
        ("home", Some(SIDEBAR_OVERVIEW), TIMELINE, true),
        ("analytics", Some(SIDEBAR_ANALYTICS), STATS, false),
        ("menu", None, TIMELINE, true),
    ];
    for (place, item, command, names_it) in places {
        match item {
            Some(item) => drop(ctx.app().click(item, window)?),
            // The menu alone, with no window that shows a file too.
            None => {
                ctx.app().click(CLOSE_BUTTON, window)?;
                ctx.app().wait_gone(MAIN_WINDOW, None)?;
                ctx.open_menu()?;
            }
        }
        // The read for the place that came on the screen is over.
        hold_for(Duration::from_secs(2), "the app stays", || {
            ctx.process_runs("Vapor")
        })?;
        let name = format!("{place}-file.txt");
        ctx.guest
            .sh_ok(&format!("echo {place} > ~/{LOCAL_ROOT}/{name}"))?;
        let row = wait_file_within(ctx, STATUS_TIMEOUT, DEFAULT, &name, "added")?;
        let synced_at = row["timestampMs"].as_u64().unwrap_or(0);
        read_at_once(ctx, command, synced_at, &format!("the file on {place}"))?;
        if names_it {
            // The menu says the name and what happened in one text.
            wait_until(READ_TIMEOUT, &format!("{name} on {place}"), || {
                ctx.app().tree().is_ok_and(|nodes| {
                    nodes
                        .iter()
                        .any(|node| node.is_on_screen() && node.text().starts_with(&name))
                })
            })?;
        }
        ctx.shot(place)?;
    }
    ctx.close_menu()
}

fn the_menu_bar_item_with_no_window(ctx: &mut Ctx) -> Result<(), Failure> {
    fresh_timeline(ctx)?;
    restart_app_with_its_commands(ctx)?;
    ctx.guest.sh_ok("open -a TextEdit")?;
    ensure!(ctx.no_window_open(), "a window of Vapor is open");

    // Long enough for macOS to hold back an app that nobody looks at.
    let quiet = Duration::from_secs(40);
    hold_for(quiet, "no window of Vapor", || ctx.no_window_open())?;
    let from = now(ctx)?;
    for (command, label) in [
        ("pause", "sync_state_paused_label"),
        ("resume", "sync_state_idle_label"),
    ] {
        // From before the command: the app can read before it ended.
        let asked_at = now(ctx)?;
        ctx.vapor_ok(command)?;
        read_at_once(ctx, STATUS, asked_at, &format!("`vapor {command}`"))?;
        let said = ctx.copy.get(label)?.to_string();
        ctx.app().wait(
            MENU_BAR_ITEM,
            None,
            READ_TIMEOUT,
            &format!("the menu bar item to say \"{said}\""),
            |node| {
                node.title
                    .as_deref()
                    .is_some_and(|title| title.contains(&said))
            },
        )?;
        ctx.shot(command)?;
    }

    for number in 0..5 {
        let name = format!("unseen-{number}.txt");
        ctx.guest
            .sh_ok(&format!("echo {number} > ~/{LOCAL_ROOT}/{name}"))?;
        wait_file_within(ctx, STATUS_TIMEOUT, DEFAULT, &name, "added")?;
    }
    for command in [TIMELINE, STATS] {
        let count = commands(ctx, command, from)?.len();
        ensure!(count == 0, "the app started `{command}` {count} time(s)");
    }
    ctx.guest.sh_ok("pkill -x TextEdit; true").map(drop)
}

fn a_killed_daemon_shows_by_the_timer(ctx: &mut Ctx) -> Result<(), Failure> {
    fresh_timeline(ctx)?;
    restart_app_with_its_commands(ctx)?;
    ctx.open_main_window()?;
    ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
    let rest = ctx.copy.get("sync_state_idle_label")?.to_string();
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "sync_state_idle_label",
        READ_TIMEOUT,
    )?;

    // The supervisor starts a daemon again within a second.
    let killed_at = now(ctx)?;
    ctx.guest.sh_ok(&format!(
        "launchctl kill SIGSTOP gui/$(id -u)/{SUPERVISOR_LABEL} && pkill -9 -x vapord"
    ))?;
    let killed = Instant::now();
    let result = wait_until(STATUS_TIMEOUT, "Home to say another state", || {
        ctx.app()
            .find(OVERVIEW_STATUS, Some(MAIN_WINDOW))
            .ok()
            .flatten()
            .is_some_and(|node| !node.text().contains(&rest))
    });
    let shown_after = killed.elapsed().as_secs_f64();
    let first_read = commands(ctx, SERVICE, killed_at)
        .map(|reads| reads.first().map(|at| at.saturating_sub(killed_at)));
    let shot = ctx.shot("killed");
    let resumed_at = now(ctx)?;
    ctx.guest.sh_ok(&format!(
        "launchctl kill SIGCONT gui/$(id -u)/{SUPERVISOR_LABEL}"
    ))?;
    result?;
    shot?;
    let first = first_read?.ok_or("Home changed with no read of the service")?;
    ensure!(
        first <= HEALTH_TICK_INTERVAL_SECONDS * 1_000 + AT_ONCE_MS,
        "the first read came {first} ms after the end of the daemon"
    );
    ctx.note(format!(
        "the end of the daemon was on Home after {shown_after:.1} s; the first read came after {:.1} s",
        first as f64 / 1_000.0
    ));

    wait_until(
        PROCESS_TIMEOUT,
        "the supervisor to start the daemon",
        || ctx.process_runs("vapord"),
    )?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "sync_state_idle_label",
        READ_TIMEOUT,
    )?;
    // The timer read right before, so its next read is most of a tick away.
    let back = now(ctx)?.saturating_sub(resumed_at);
    ensure!(
        back < HEALTH_TICK_INTERVAL_SECONDS * 1_000 / 2,
        "the next daemon was on Home after {back} ms, so the timer can have shown it"
    );
    ctx.note(format!("the next daemon was on Home after {back} ms"));
    ctx.shot("back")?;
    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW)).map(drop)
}
