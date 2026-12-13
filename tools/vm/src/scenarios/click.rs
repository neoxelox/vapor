//! The click of the harness itself: it reaches the control that a
//! scenario names, or it fails. The scenario puts a window of Finder
//! over a control of the app, and a real notification of macOS over a
//! control of that window.

use std::time::Duration;

use vapor_e2e::wait::{wait_for, wait_until};
use vapor_e2e::{Failure, ensure};

use crate::scenario::{
    Ctx, DIAGNOSTICS_VERSION, GuestKind, MAIN_WINDOW, SIDEBAR_DIAGNOSTICS, Scenario, Start,
};
use crate::scenarios::app::CLOSE_BUTTON;
use crate::scenarios::finder::FINDER;
use crate::ui::{self, APPEAR_TIMEOUT, Notification, Ui};

/// The folder whose Finder window covers the control, and that window.
const COVER: &str = "~/VaporTest/Cover";
const COVER_TITLE: &str = "Cover";
const COVER_WINDOW: &str = "title=Cover";
/// The background job that macOS tells the user about. The name of its
/// program is in the notification. macOS tells it one time for each
/// name, and each run of the suite has a guest that never had this one.
const JOB: &str = "vapor-vm-cover";
/// How long macOS gets to show the notification of a new background
/// job. It took 11 to 21 seconds.
const NOTIFICATION_TIMEOUT: Duration = Duration::from_secs(60);

pub fn scenarios() -> Vec<Scenario> {
    vec![Scenario {
        id: "V101",
        name: "click-on-a-covered-control",
        proves: "the harness clicks a control only where macOS has that control: a control under a notification of macOS gets its click after the notification is closed, and a click on a control under a window of another app fails and names that app",
        guest: GuestKind::Shared(Start::Unconfigured),
        run: covered_control,
    }]
}

fn covered_control(ctx: &mut Ctx) -> Result<(), Failure> {
    let result = click_covered_controls(ctx);
    if result.is_err() {
        // The cleanup closes the windows that show the failure.
        let _ = ctx.shot_with_notifications("at-the-failure");
    }
    let closed = close_the_cover(ctx);
    // A click on the notification opens System Settings.
    let cleaned = ctx.guest.sh_ok(&format!(
        "launchctl bootout gui/$(id -u)/{JOB}; rm -rf ~/Library/LaunchAgents/{JOB}.plist {COVER}; \
         pkill -x 'System Settings'; true"
    ));
    result.and(closed).and(cleaned.map(drop))
}

/// Closes the window of the folder when a step failed with it open: it
/// stands over the window of the app, so a later scenario of the shared
/// guest could not click there. A press has no point, so nothing covers
/// it.
fn close_the_cover(ctx: &Ctx) -> Result<(), Failure> {
    if cover_is_open(ctx) != Some(true) {
        return Ok(());
    }
    finder(ctx).press(CLOSE_BUTTON, Some(COVER_WINDOW))?;
    wait_until(APPEAR_TIMEOUT, "Finder to close the folder", || {
        cover_is_open(ctx) == Some(false)
    })
}

fn click_covered_controls(ctx: &mut Ctx) -> Result<(), Failure> {
    // macOS takes its time with the notification, so the job comes
    // first.
    register_job(ctx)?;
    under_another_app(ctx)?;
    under_a_notification(ctx)
}

fn finder<'b>(ctx: &'b Ctx) -> Ui<'b> {
    Ui::new(ctx.guest, FINDER)
}

/// Whether the window of the folder is on the screen. The menus of
/// Finder name a folder that was open too, so the title of a control
/// does not say it.
fn cover_is_open(ctx: &Ctx) -> Option<bool> {
    let all = ui::windows(ctx.guest).ok()?;
    Some(
        all.iter()
            .any(|window| window.owner == "Finder" && window.title == COVER_TITLE),
    )
}

fn register_job(ctx: &Ctx) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!(
            "mkdir -p {COVER} ~/Library/LaunchAgents && cp /bin/sleep {COVER}/{JOB} && \
             cat > ~/Library/LaunchAgents/{JOB}.plist <<END
<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<plist version=\"1.0\"><dict>
<key>Label</key><string>{JOB}</string>
<key>ProgramArguments</key><array><string>$(echo {COVER})/{JOB}</string><string>1</string></array>
</dict></plist>
END
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/{JOB}.plist"
        ))
        .map(drop)
}

fn under_another_app(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.open_main_window()?;
    let corner = ctx.app().wait_for(MAIN_WINDOW, None)?.corner()?;
    ctx.guest.sh_ok(&format!("open {COVER}"))?;
    wait_until(APPEAR_TIMEOUT, "Finder to show the folder", || {
        cover_is_open(ctx) == Some(true)
    })?;
    finder(ctx).move_window(COVER_WINDOW, corner)?;

    let clicked = ctx.app().click(SIDEBAR_DIAGNOSTICS, Some(MAIN_WINDOW));
    ctx.shot_with_notifications("a-window-over-the-control")?;
    let Err(refused) = clicked else {
        return Err(Failure::new(
            "the driver clicked a control that a Finder window covers",
        ));
    };
    ensure!(
        refused.message.contains(" of Finder there"),
        "the click on a covered control must name what covers it: {refused}"
    );
    ensure!(
        ctx.app().lacks(DIAGNOSTICS_VERSION, Some(MAIN_WINDOW)),
        "the click that failed reached the sidebar of the app"
    );
    ctx.note(format!("under a Finder window: {refused}"));
    Ok(())
}

fn under_a_notification(ctx: &mut Ctx) -> Result<(), Failure> {
    let notification = wait_for_the_notification(ctx)?;
    let corner = finder(ctx).wait_for(COVER_WINDOW, None)?.corner()?;
    let button = finder(ctx)
        .wait_for(CLOSE_BUTTON, Some(COVER_WINDOW))?
        .middle()?;
    let [x, y, width, height] = notification.frame;
    finder(ctx).move_window(
        COVER_WINDOW,
        [
            x + width / 2 - (button[0] - corner[0]),
            y + height / 2 - (button[1] - corner[1]),
        ],
    )?;
    ctx.shot_with_notifications("a-notification-over-the-control")?;

    let clicked = finder(ctx).click(CLOSE_BUTTON, Some(COVER_WINDOW))?;
    ensure!(
        clicked.closed_notifications.contains(&notification.title),
        "no notification covered the control: the driver closed {:?}",
        clicked.closed_notifications
    );
    wait_until(APPEAR_TIMEOUT, "the click to close the window", || {
        cover_is_open(ctx) == Some(false)
    })?;
    ensure!(
        !ctx.process_runs("System Settings"),
        "the click reached the notification, which opened System Settings"
    );
    ctx.shot_with_notifications("after-the-click")
}

/// Waits until the notification of the job is on the screen and stands
/// still: it slides in from the edge.
fn wait_for_the_notification(ctx: &Ctx) -> Result<Notification, Failure> {
    let mut last = None;
    wait_for(
        NOTIFICATION_TIMEOUT,
        "macOS to show the notification for a new background job",
        || {
            let shown = ui::notifications(ctx.guest)
                .ok()?
                .into_iter()
                .find(|notification| notification.body.contains(JOB))?;
            // A notification that has no area yet has a frame of zeros.
            let [_, _, width, height] = shown.frame;
            let still = last.as_ref() == Some(&shown) && width > 0 && height > 0;
            last = Some(shown.clone());
            still.then_some(shown)
        },
    )
}
