//! The notifications of macOS that tell the user what waits for them:
//! the question of macOS about them, a banner for a thing that starts to
//! wait, one banner for several things, and a click on a banner, which
//! opens the window where the thing waits. Each text is the one of the
//! English catalog.

use std::time::Duration;

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};

use super::decisions::{DEFAULT, ONE_WAY_MODE, make_conflicts, wait_question, wait_row};
use super::menu::expect_status;
use super::window::{HOME, WORK, add_two_profiles, folders};
use crate::scenario::{
    Ctx, GuestKind, MAIN_WINDOW, OVERVIEW_STATUS, PROCESS_TIMEOUT, READ_TIMEOUT, STATUS_TIMEOUT,
    Scenario, Start,
};
use crate::ui;

/// Longer than the time between two reads of the app, so a read after
/// the answer falls inside it.
const QUIET: Duration = Duration::from_secs(35);

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V103",
            name: "notifications-allow",
            proves: "the first start of the app with a profile asks whether Vapor may notify; after Allow the question that waits comes as a banner, and a new start of the app asks nothing and tells that question no second time, with a banner or without",
            guest: GuestKind::Fresh,
            run: allow,
        },
        Scenario {
            id: "V104",
            name: "notification-click",
            proves: "a conflict comes as one banner that names the file, and a click on the banner opens the window at the question in the Decisions pane",
            guest: GuestKind::Shared(Start::Profile),
            run: click,
        },
        Scenario {
            id: "V105",
            name: "notification-several",
            proves: "what came while the app did not run comes at its next start as one banner for all of it, and a click on the banner opens the window at the Overview",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: several,
        },
        Scenario {
            id: "V106",
            name: "notifications-refused",
            proves: "after Don't Allow the app posts nothing for a question that waits, and the menu still says Needs you",
            guest: GuestKind::Fresh,
            run: refused,
        },
    ]
}

/// Installs Vapor in a fresh guest with a profile that waits for an
/// answer, starts the app, and waits for the question of macOS.
fn first_start_with_a_question(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.set_profile()?;
    // A one-way mode waits for the user's confirmation.
    ctx.vapor_ok("config set syncMode pull-only")?;
    ctx.launch_app()?;
    wait_question(ctx, DEFAULT, ONE_WAY_MODE)?;
    ctx.wait_notifications_question()?;
    ctx.shot_with_notifications("the-question-of-macos")
}

/// No banner and no question about notifications shows for `QUIET`.
fn expect_no_banner(ctx: &Ctx, title: &str, after: &str) -> Result<(), Failure> {
    hold_for(QUIET, &format!("no banner of Vapor {after}"), || {
        ui::notifications(ctx.guest).is_ok_and(|shown| {
            !shown.iter().any(|notification| {
                notification.title == title || notification.title == ui::NOTIFICATIONS_QUESTION
            })
        })
    })
}

fn allow(ctx: &mut Ctx) -> Result<(), Failure> {
    first_start_with_a_question(ctx)?;
    ctx.answer_notifications_question("Allow")?;
    let title = ctx.copy.get("notification_question_title")?.to_string();
    let banner = ctx.wait_banner(&title)?;
    let body = ctx.copy.get("notification_question_body")?;
    ensure!(
        banner.body == body,
        "the banner must say \"{body}\", not \"{}\"",
        banner.body
    );
    ctx.shot_with_notifications("the-banner-after-allow")?;
    // The banner leaves the screen after a few seconds, so a banner after
    // the new start is a second one.
    wait_until(READ_TIMEOUT, "the banner to leave the screen", || {
        ui::notifications(ctx.guest)
            .is_ok_and(|shown| !shown.iter().any(|notification| notification.title == title))
    })?;

    // macOS keeps the answer, and the app remembers what it told.
    ctx.restart_app()?;
    expect_no_banner(ctx, &title, "after a new start of the app")?;
    // A second notice within ten minutes changes the entry with no
    // banner, so the log of the app counts the notices.
    let told = ctx.notified("question")?;
    ensure!(
        told.len() == 1,
        "the app must tell the question one time over both starts, not {}: {}",
        told.len(),
        told.join(" | ")
    );
    Ok(())
}

fn click(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILE: &str = "report.txt";
    let question = make_conflicts(ctx, &[FILE])?.remove(0);
    let title = ctx.copy.get("notification_conflict_title")?.to_string();
    let banner = ctx.wait_banner(&title)?;
    // A banner stays for a few seconds: the picture and the click come
    // first.
    ctx.shot_with_notifications("the-conflict-banner")?;
    ctx.click_banner(&title)?;
    let body = ctx
        .copy
        .get("notification_conflict_body_format")?
        .replace("%@", FILE);
    ensure!(
        banner.body == body,
        "the banner must say \"{body}\", not \"{}\"",
        banner.body
    );
    wait_row(ctx, &question)?;
    ctx.shot("the-question-after-the-click")
}

fn several(ctx: &mut Ctx) -> Result<(), Failure> {
    // The app ends, and the daemon goes on.
    ctx.guest.sh_ok("pkill -x Vapor; true")?;
    wait_until(PROCESS_TIMEOUT, "the app to end", || {
        !ctx.process_runs("Vapor")
    })?;
    add_two_profiles(ctx)?;
    let [work_folder, _] = folders(WORK.0);
    ctx.guest.sh_ok(&format!(
        "cd ~/{work_folder} && echo closed > closed.txt && chmod 000 closed.txt"
    ))?;
    ctx.vapor_ok(&format!("profiles set {} --mode pull-only", HOME.0))?;
    wait_until(
        STATUS_TIMEOUT,
        "the daemon to count a file that cannot sync and a question",
        || {
            ctx.status().is_some_and(|status| {
                status["decisions"].as_u64() == Some(1)
                    && status["profiles"].as_array().is_some_and(|profiles| {
                        profiles
                            .iter()
                            .any(|profile| profile["id"] == WORK.0 && profile["blocked"] == 1)
                    })
            })
        },
    )?;

    ctx.launch_app()?;
    let title = ctx.copy.get("notification_several_title")?.to_string();
    let banner = ctx.wait_banner(&title)?;
    ctx.shot_with_notifications("the-banner-for-several")?;
    ctx.click_banner(&title)?;
    let parts = format!(
        "{} and {}",
        ctx.copy.get("notification_part_questions_one")?,
        ctx.copy.get("notification_part_blocked_one")?
    );
    let body = ctx
        .copy
        .get("notification_several_body_format")?
        .replace("%@", &parts);
    ensure!(
        banner.body == body,
        "the banner must say \"{body}\", not \"{}\"",
        banner.body
    );
    ctx.app().wait(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        "the window to open at the Overview",
        |node| node.is_on_screen(),
    )?;
    ctx.shot("the-overview-after-the-click")
}

fn refused(ctx: &mut Ctx) -> Result<(), Failure> {
    first_start_with_a_question(ctx)?;
    ctx.answer_notifications_question("Don’t Allow")?;
    let title = ctx.copy.get("notification_question_title")?.to_string();
    expect_no_banner(ctx, &title, "after Don't Allow")?;
    // macOS shows nothing that the app posts now, so the log says whether
    // the app posted.
    let told = ctx.notified("question")?;
    ensure!(
        told.is_empty(),
        "the app must post nothing after Don't Allow: {}",
        told.join(" | ")
    );
    // The menu says what the banner would have said.
    expect_status(
        ctx,
        "sync_state_needs_you_label",
        "",
        "needs-you-with-no-banner",
    )?;
    ctx.close_menu()
}
