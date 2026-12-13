//! The menu bar item: what it says of the state to assistive tools, and
//! pictures of its mark in each of the four kinds of state. The app
//! takes the text and the mark from the same state. How the mark looks
//! is for the reader of the pictures.

use vapor_e2e::Failure;
use vapor_e2e::wait::wait_until;

use super::states::{STEADY_FILE_MEGABYTES, make_work, wait_converged, wait_run_state, with_pace};
use crate::scenario::{
    Ctx, GuestKind, MENU_BAR_ITEM, PROCESS_TIMEOUT, STATUS_TIMEOUT, Scenario, Start,
};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V93",
            name: "icon-all-in-sync",
            proves: "with a profile and nothing to do the menu bar item says Vapor, Idle to assistive tools",
            guest: GuestKind::Shared(Start::Profile),
            run: all_in_sync,
        },
        Scenario {
            id: "V94",
            name: "icon-sync-in-progress",
            proves: "while files go to the cloud folder the menu bar item says Vapor, Syncing, and Vapor, Idle again when they are there",
            guest: GuestKind::Shared(Start::Profile),
            run: sync_in_progress,
        },
        Scenario {
            id: "V95",
            name: "icon-sync-does-not-run",
            proves: "after a pause the menu bar item says Vapor, Paused, and after the resume it says Vapor, Idle again",
            guest: GuestKind::Shared(Start::Profile),
            run: sync_does_not_run,
        },
        Scenario {
            id: "V96",
            name: "icon-needs-you",
            proves: "a one-way mode that the user did not confirm makes the menu bar item say Vapor, Needs you, and with the mode set back it says Vapor, Idle again",
            guest: GuestKind::Shared(Start::Profile),
            run: needs_you,
        },
    ]
}

/// Waits for the menu bar item to say the app and the state of `key`,
/// and takes two pictures with the menu closed: the screen, and the
/// menu bar around the item.
fn expect_item(ctx: &mut Ctx, key: &str, step: &str) -> Result<(), Failure> {
    let said = ctx
        .copy
        .get("menubar_item_title_format")?
        .replacen("%@", ctx.copy.get("app_title")?, 1)
        .replacen("%@", ctx.copy.get(key)?, 1);
    ctx.close_menu()?;
    ctx.app().wait(
        MENU_BAR_ITEM,
        None,
        STATUS_TIMEOUT,
        &format!("the menu bar item to say \"{said}\""),
        |node| node.title.as_deref() == Some(said.as_str()),
    )?;
    ctx.note(format!("the menu bar item says: {said}"));
    ctx.shot(step)?;
    ctx.shot_menu_bar_item(&format!("{step}-menu-bar"))
}

fn all_in_sync(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    expect_item(ctx, "sync_state_idle_label", "all-in-sync")
}

fn sync_in_progress(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    // On neutral inputs the daemon works at one pace on every host, so
    // the state is Syncing and never Throttled.
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_run_state(ctx, "running")?;
    make_work(ctx, STEADY_FILE_MEGABYTES)?;
    expect_item(ctx, "sync_state_syncing_label", "sync-in-progress")
        .map_err(|failure| with_pace(ctx, failure))?;

    wait_converged(ctx)?;
    expect_item(ctx, "sync_state_idle_label", "all-in-sync-again")
}

fn sync_does_not_run(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.vapor_ok("pause")?;
    wait_run_state(ctx, "paused")?;
    expect_item(ctx, "sync_state_paused_label", "sync-does-not-run")?;

    ctx.vapor_ok("resume")?;
    wait_run_state(ctx, "running")?;
    expect_item(ctx, "sync_state_idle_label", "after-the-resume")
}

fn needs_you(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    // The daemon holds a one-way profile until the user confirms the
    // mode, and it takes the new mode with no restart.
    ctx.vapor_ok("config set syncMode pull-only")?;
    wait_until(
        PROCESS_TIMEOUT,
        "the daemon to count one open question",
        || {
            ctx.status()
                .is_some_and(|status| status["decisions"].as_u64() == Some(1))
        },
    )?;
    expect_item(ctx, "sync_state_needs_you_label", "needs-you")?;

    ctx.vapor_ok("config set syncMode two-way")?;
    wait_run_state(ctx, "running")?;
    expect_item(ctx, "sync_state_idle_label", "after-the-mode-is-back")
}
