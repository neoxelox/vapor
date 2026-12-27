//! Sync Now on Home: each click asks the daemon for one scan of
//! everything, and Activity says that the user asked.

use std::time::{Duration, Instant};

use serde_json::Value;

use vapor_e2e::wait::wait_until;
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;
use vapor_shared::constants::reconcile_state;
use vapor_shared::constants::timeline::KIND_RECONCILE;

use crate::scenario::{
    Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, OVERVIEW_SYNC_NOW, READ_TIMEOUT, SIDEBAR_OVERVIEW,
    STATUS_TIMEOUT, Scenario, Start,
};
use crate::scenarios::activity::{as_sentence, open_activity, shown};
use crate::scenarios::window::wait_profile_state;
use crate::ui::Node;

/// What the daemon says of a scan that the user asked for, and the
/// start of what it says when a scan of everything ended.
const REQUESTED: &str = "reconcile requested by the user";
const COMPLETED: &str = "reconcile completed for ";
const QUIET: Duration = Duration::from_secs(5);

pub fn scenarios() -> Vec<Scenario> {
    vec![Scenario {
        id: "V150",
        name: "sync-now",
        proves: "each click on Sync Now on Home asks the daemon for one scan of everything: the timeline gets one request of the user for each click and a scan that ended after it, the button is off until then and on again after it, and Activity lists both requests",
        guest: GuestKind::Shared(Start::Profile),
        run: sync_now,
    }]
}

/// How many requests of the user the timeline has, and how many scans
/// of the sync folder ended after the last one. The oldest event comes
/// first.
fn scans(ctx: &Ctx) -> Option<(usize, usize)> {
    let answer: Value = serde_json::from_str(&ctx.vapor_ok("timeline --json").ok()?).ok()?;
    let mut requested = 0;
    let mut ended = 0;
    for entry in answer["entries"].as_array()? {
        if entry["kind"] != KIND_RECONCILE || entry["profileId"] != DEFAULT_PROFILE_ID {
            continue;
        }
        let message = entry["message"].as_str().unwrap_or_default();
        if message == REQUESTED {
            requested += 1;
            ended = 0;
        } else if message.starts_with(COMPLETED) && message.ends_with(LOCAL_ROOT) {
            ended += 1;
        }
    }
    Some((requested, ended))
}

/// Waits until the timeline has `requested` requests of the user and
/// the scan of the last one ended.
fn wait_scan(ctx: &Ctx, requested: usize, click: &str) -> Result<(), Failure> {
    let mut last = None;
    wait_until(
        STATUS_TIMEOUT,
        &format!("the scan that {click} asked for to end"),
        || {
            last = scans(ctx);
            last.is_some_and(|(asked, ended)| asked >= requested && ended > 0)
        },
    )
    .map_err(|failure| Failure::new(format!("{failure}; the timeline has {last:?}")))?;
    ensure!(
        last.is_some_and(|(asked, _)| asked == requested),
        "after {click} the timeline has {last:?}, expected {requested} request(s) of the user"
    );
    Ok(())
}

/// Waits until no scan has run or waited for [`QUIET`]. A daemon that
/// starts queues a second scan about a second after the first one, and a
/// scan that ends after a click would count as the one of the click.
fn wait_no_scan(ctx: &Ctx) -> Result<(), Failure> {
    let mut quiet_since: Option<Instant> = None;
    let mut last = None;
    wait_until(
        STATUS_TIMEOUT,
        &format!("no scan to run or wait for {} s", QUIET.as_secs()),
        || {
            last = ctx.status().map(|status| status["reconcile"].clone());
            let quiet = last
                .as_ref()
                .is_some_and(|scan| scan["state"] == reconcile_state::IDLE);
            if !quiet {
                quiet_since = None;
                return false;
            }
            quiet_since.get_or_insert_with(Instant::now).elapsed() >= QUIET
        },
    )
    .map_err(|failure| {
        let last = last.unwrap_or_default();
        Failure::new(format!("{failure}; the daemon says {last} of its scans"))
    })
}

fn wait_button(ctx: &Ctx) -> Result<Node, Failure> {
    ctx.app().wait(
        OVERVIEW_SYNC_NOW,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        "Sync Now on Home to be on",
        Node::is_enabled,
    )
}

fn sync_now(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_profile_state(ctx, DEFAULT_PROFILE_ID, "running")?;
    // The scans at the start of the daemon are nobody's click.
    wait_until(STATUS_TIMEOUT, "the scan at the start to end", || {
        scans(ctx).is_some_and(|(_, ended)| ended > 0)
    })?;
    wait_no_scan(ctx)?;
    ensure!(
        scans(ctx).is_some_and(|(requested, _)| requested == 0),
        "the timeline has a request of the user before the first click"
    );

    ctx.open_main_window()?;
    ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
    for (requested, click) in [(1, "the first click"), (2, "the second click")] {
        wait_no_scan(ctx)?;
        wait_button(ctx)?;
        ctx.app().click(OVERVIEW_SYNC_NOW, Some(MAIN_WINDOW))?;
        let pressed = ctx.app().find(OVERVIEW_SYNC_NOW, Some(MAIN_WINDOW))?;
        ensure!(
            pressed.is_some_and(|button| !button.is_enabled()),
            "right after {click} Sync Now must be off, because its work runs"
        );
        wait_scan(ctx, requested, click)?;
    }
    wait_button(ctx)?;
    ctx.shot("after-the-button")?;

    open_activity(ctx)?;
    let row = as_sentence(REQUESTED);
    let mut last = None;
    let listed = wait_until(READ_TIMEOUT, "Activity to list both requests", || {
        last = shown(ctx);
        last.as_ref()
            .is_some_and(|messages| messages.iter().filter(|text| *text == &row).count() == 2)
    });
    ctx.shot("activity")?;
    listed.map_err(|failure| Failure::new(format!("{failure}; it lists {last:?}")))
}
