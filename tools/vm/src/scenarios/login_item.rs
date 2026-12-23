//! The login item of the app when a person switches Vapor off in System
//! Settings. macOS does not start the app at login then, and tells it
//! nothing. The app asks at each read of the daemon, and says so with
//! the way back.

use vapor_e2e::wait::wait_until;
use vapor_e2e::{Failure, ensure};

use crate::scenario::{
    CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, MENU_BAR_ITEM, MENU_NOTICE,
    OVERVIEW_AUTO_LAUNCH, PROCESS_TIMEOUT, READ_TIMEOUT, STATUS_TIMEOUT, Scenario,
};
use crate::scenarios::app::CLOSE_BUTTON;
use crate::ui::Ui;

const HINT: &str = "id=notice.login-item-approval";
const OPEN_LOGIN_ITEMS: &str = "id=notice.open-login-item-settings";

/// System Settings, its page of the login items, and the switch of Vapor
/// on it. These names are the ones of macOS. The identifier is not one
/// literal, because a test looks for each such literal in the app.
const SYSTEM_SETTINGS: &str = "com.apple.systempreferences";
const LOGIN_ITEMS: &str = "x-apple.systempreferences:com.apple.LoginItems-Settings.extension";
const ANOTHER_PAGE: &str = "x-apple.systempreferences:com.apple.Displays-Settings.extension";
const VAPOR_SWITCH: &str = concat!("id=", "background-switch-Vapor");

pub fn scenarios() -> Vec<Scenario> {
    vec![Scenario {
        id: "V151",
        name: "login-item-switched-off",
        proves: "when a person switches Vapor off in Login Items of System Settings, the Overview and the menu say that macOS keeps Vapor from starting at login, the button opens that page of System Settings, and the hint goes once Vapor is on again, all with no new start of the app; with no window open, where macOS ends the app at the switch, the daemon still syncs and the next start says the same",
        // macOS keeps the switch for the app, and no other scenario may
        // find it off.
        guest: GuestKind::Fresh,
        run: login_item_switched_off,
    }]
}

fn system_settings<'a>(ctx: &'a Ctx) -> Ui<'a> {
    Ui::new(ctx.guest, SYSTEM_SETTINGS)
}

/// Waits until the open page shows the switch of Vapor in this state.
fn wait_switch(ctx: &Ctx, on: bool) -> Result<(), Failure> {
    system_settings(ctx)
        .wait(
            VAPOR_SWITCH,
            None,
            STATUS_TIMEOUT,
            &format!(
                "System Settings to show Vapor switched {}",
                if on { "on" } else { "off" }
            ),
            |node| node.is_on_screen() && node.is_on() == on,
        )
        .map(drop)
}

fn turn_switch(ctx: &Ctx, on: bool) -> Result<(), Failure> {
    wait_switch(ctx, !on)?;
    system_settings(ctx).click(VAPOR_SWITCH, None)?;
    wait_switch(ctx, on)
}

/// A new file of the local folder reaches the cloud folder.
fn syncs(ctx: &Ctx, name: &str) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!("echo {name} > ~/{LOCAL_ROOT}/{name}"))?;
    wait_until(
        STATUS_TIMEOUT,
        &format!("`{name}` to reach the cloud folder"),
        || {
            ctx.guest
                .succeeds(&format!("test -e ~/{CLOUD_ROOT}/{name}"))
        },
    )
}

fn open_login_items(ctx: &Ctx) -> Result<(), Failure> {
    ctx.guest.sh_ok(&format!("open '{LOGIN_ITEMS}'")).map(drop)
}

fn expect_menu_notice(ctx: &mut Ctx, step: &str) -> Result<(), Failure> {
    ctx.open_menu()?;
    ctx.wait_text(
        MENU_NOTICE,
        Some(MENU_BAR_ITEM),
        "menubar_login_item_blocked_detail",
        STATUS_TIMEOUT,
    )?;
    ctx.shot(step)?;
    ctx.close_menu()
}

fn login_item_switched_off(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.set_profile()?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    wait_until(
        PROCESS_TIMEOUT,
        "macOS to save the login item of the app",
        || ctx.login_item_saved(),
    )?;

    // With a window open, the app goes on.
    ctx.open_main_window()?;
    ctx.app()
        .wait_for(OVERVIEW_AUTO_LAUNCH, Some(MAIN_WINDOW))?;
    ensure!(
        ctx.app().lacks(HINT, None),
        "the hint shows, and the login item is on"
    );
    open_login_items(ctx)?;
    turn_switch(ctx, false)?;
    ctx.wait_text(
        HINT,
        Some(MAIN_WINDOW),
        "login_item_requires_approval_detail",
        STATUS_TIMEOUT,
    )?;
    expect_menu_notice(ctx, "the-menu-says-so")?;
    ctx.open_main_window()?;
    ctx.shot("the-overview-says-so")?;

    // The page is still open from the switch, and the button opens it.
    // macOS can open System Settings on the page it showed last, so that
    // is another one.
    ctx.guest.sh_ok(&format!("open '{ANOTHER_PAGE}'"))?;
    system_settings(ctx).wait_gone(VAPOR_SWITCH, None)?;
    ctx.guest.sh_ok("pkill -x 'System Settings'; true")?;
    wait_until(PROCESS_TIMEOUT, "System Settings to end", || {
        !ctx.process_runs("System Settings")
    })?;
    ctx.app().click(OPEN_LOGIN_ITEMS, Some(MAIN_WINDOW))?;
    wait_switch(ctx, false)?;
    ctx.shot("the-button-opens-the-page")?;
    turn_switch(ctx, true)?;
    wait_until(
        STATUS_TIMEOUT,
        "the hint to go once Vapor is switched on",
        || ctx.app().lacks(HINT, None),
    )?;

    // In the menu bar alone, macOS ends the app at the switch. What it
    // does is its own; sync and the next start are Vapor's.
    ctx.app().press(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    ctx.app().wait_gone(MAIN_WINDOW, None)?;
    open_login_items(ctx)?;
    turn_switch(ctx, false)?;
    let ended = wait_until(READ_TIMEOUT, "macOS to end the app", || {
        !ctx.process_runs("Vapor")
    });
    ctx.shot("switched-off-with-no-window")?;
    syncs(ctx, "without-the-app.txt")?;
    if ended.is_ok() {
        ctx.note("with no window open, macOS ended the app at the switch");
        ctx.launch_app()?;
    } else {
        ctx.note("with no window open, the app still ran after the switch");
        ctx.restart_app()?;
    }
    expect_menu_notice(ctx, "the-next-start-says-so")
}
