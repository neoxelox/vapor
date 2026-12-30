//! The surfaces of the installed app: the menu bar item, the main
//! window, Settings, and Quit. These scenarios share a guest; each
//! starts from a state the harness sets, so their order does not
//! matter.

use std::time::{Duration, Instant};

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;
use vapor_shared::constants::service::{DAEMON_LABEL, HEALTH_TICK_INTERVAL_SECONDS};

use crate::scenario::{
    APP_MENU_SETTINGS, CLOUD_ROOT, Ctx, DIAGNOSTICS_VERSION, GuestKind, LOCAL_ROOT, LONG_PRESS,
    MAIN_WINDOW, MENU, MENU_OPEN, MENU_PAUSE, MENU_QUIT, MENU_STATUS, OVERVIEW_STATUS,
    PROCESS_TIMEOUT, SETTINGS_AUTO_LAUNCH, SETTINGS_USE_GITIGNORE, SETUP_WINDOW, SIDEBAR_OVERVIEW,
    STATUS_TIMEOUT, Scenario, SettingsPage, Start,
};
use crate::scenarios::decisions::{resize_and_save, window_size};
use crate::scenarios::menu::in_front;
use crate::scenarios::setup::open_add_profile;
use crate::scenarios::sign_in::wait_for_the_app_in_front;
use crate::scenarios::states::wait_run_state;
use crate::ui::{self, APPEAR_TIMEOUT, Node};

/// The close button of a window, a control of macOS.
pub const CLOSE_BUTTON: &str = "subrole=AXCloseButton";
/// The name that the app gives the `gdrive` provider. It is a constant
/// of the app (`VaporConstants.Provider.displayName`), which no catalog
/// holds.
const GDRIVE_DISPLAY_NAME: &str = "Google Drive";
/// What the app logs between its request for the front and its window.
const WINDOW_OPENS: &str = "Main window opens; Vapor shows in the Dock";

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V10",
            name: "menu",
            proves: "a press of the pointer on the menu bar item opens its small window, which stays after the release and has the state and every action, and a click on the item, Escape, and another app in front each close it",
            guest: GuestKind::Shared(Start::Profile),
            run: menu,
        },
        Scenario {
            id: "V11",
            name: "main-window",
            proves: "Open Vapor shows the main window, a second Open Vapor focuses the same window, closing it leaves the menu bar item and the daemon, and after a new start of the app it has the size that the user gave it",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: main_window,
        },
        Scenario {
            id: "V58",
            name: "second-start",
            proves: "a first start of Vapor shows no window, and a start from Finder while it runs shows the main window in front of the other apps, also after the window was closed and with only the setup open",
            guest: GuestKind::Shared(Start::Profile),
            run: second_start,
        },
        Scenario {
            id: "V100",
            name: "open-vapor-comes-to-the-front",
            proves: "Open Vapor shows the main window in front of the other apps, also when another app takes the front before the window is there",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: comes_to_the_front,
        },
        Scenario {
            id: "V12",
            name: "settings",
            proves: "a setting changed in Settings reaches vapor.json, and the Settings item of the app menu shows Settings in the main window",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: settings,
        },
        Scenario {
            id: "V13",
            name: "quit",
            proves: "Quit Vapor stops the daemon and ends the app, and nothing starts them again",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: quit,
        },
        Scenario {
            id: "V180",
            name: "quit-with-no-answer-of-macos",
            proves: "while the service of macOS that tells of changed files gives no answer, Quit Vapor ends the daemon within its limit, and nothing is left behind; the next daemon uploads a file that comes right after its first scan",
            guest: GuestKind::Shared(Start::Profile),
            run: quit_with_no_answer,
        },
        Scenario {
            id: "V30",
            name: "provider-after-the-move",
            proves: "after the installed CLI moves a Google Drive profile from the top level of vapor.json into the profiles list, the app that starts with no daemon to ask names the provider from the file: Google Drive, not the default",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: provider_after_the_move,
        },
        Scenario {
            id: "V71",
            name: "menu-on-a-slow-mac",
            proves: "the steps of the harness reach the app also when every click is a press of 900 ms, as on a Mac that stands still in the middle of a click: the menu opens, its item acts, a control of the window acts, and the menu closes",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: menu_on_a_slow_mac,
        },
    ]
}

fn menu(ctx: &mut Ctx) -> Result<(), Failure> {
    // A daemon that runs a profile can do everything that the menu
    // offers.
    wait_run_state(ctx, "running")?;
    let pressed = ctx.click_menu_open()?;
    ctx.note(format!("the menu opened under {}", pressed.press_text()));
    // The app that just started says Checking until the daemon answers
    // it too.
    let idle = ctx.copy.get("sync_state_idle_label")?;
    let status = ctx.app().wait(
        MENU_STATUS,
        Some(MENU),
        STATUS_TIMEOUT,
        &format!("the menu to say \"{idle}\""),
        |node| node.is_on_screen() && node.text().starts_with(idle),
    )?;
    for (selector, key) in [
        (MENU_PAUSE, "menubar_pause"),
        (MENU_OPEN, "menubar_open_vapor"),
        (MENU_QUIT, "menubar_quit_vapor"),
    ] {
        let node = ctx.app().wait_for(selector, Some(MENU))?;
        ensure!(
            node.is_on_screen() && node.is_enabled() && node.text() == ctx.copy.get(key)?,
            "the control `{}` of the menu must be on the screen, enabled, and named `{}`",
            node.text(),
            ctx.copy.get(key)?
        );
    }
    ensure!(
        status.is_enabled(),
        "the status line `{}` is dimmed, and it is the one to read",
        status.text()
    );
    ctx.note(format!("the menu says: {}", status.text()));
    ctx.shot("menu")?;
    ctx.close_menu()?;

    ctx.open_menu()?;
    ui::press_escape(ctx.guest)?;
    wait_until(APPEAR_TIMEOUT, "Escape to close the menu", || {
        ctx.app().lacks(MENU_OPEN, None)
    })?;

    // Vapor is in front, so that Finder comes there with no click.
    ctx.open_main_window()?;
    ctx.open_menu()?;
    finder_to_the_front(ctx)?;
    wait_until(APPEAR_TIMEOUT, "another app to close the menu", || {
        ctx.app().lacks(MENU_OPEN, None)
    })
}

pub fn main_window_count(ctx: &Ctx) -> Result<usize, Failure> {
    let identifier = MAIN_WINDOW.trim_start_matches("id=");
    Ok(ctx
        .app()
        .tree()?
        .iter()
        .filter(|node| node.role == "AXWindow" && node.id.as_deref() == Some(identifier))
        .count())
}

fn main_window(ctx: &mut Ctx) -> Result<(), Failure> {
    ensure!(
        ctx.main_window_absent(),
        "the app must start with no main window"
    );
    ctx.open_main_window()?;
    let app = ctx.app();
    app.wait_for(OVERVIEW_STATUS, Some(MAIN_WINDOW))?;
    ctx.shot("overview")?;

    // A second Open Vapor must not make a second window.
    ctx.open_main_window()?;
    ensure!(
        main_window_count(ctx)? == 1,
        "Open Vapor made a second main window"
    );

    ctx.settings_page(SettingsPage::Help)?;
    let version = ctx.app().wait_for(DIAGNOSTICS_VERSION, Some(MAIN_WINDOW))?;
    ensure!(
        version.text().contains(&ctx.build.version),
        "Help shows `{}`, the build is {}",
        version.text(),
        ctx.build.version
    );
    ctx.shot("help")?;
    ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
    ctx.app().wait_for(OVERVIEW_STATUS, Some(MAIN_WINDOW))?;

    // Closing the window is a UI action only.
    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    ctx.app().wait_gone(MAIN_WINDOW, None)?;
    // A stop of the daemon goes through the CLI and takes a moment,
    // so one look right after the click would miss it.
    hold_for(
        Duration::from_secs(8),
        "the app and the daemon keep running after the window closes",
        || ctx.process_runs("Vapor") && ctx.job_runs(DAEMON_LABEL),
    )?;
    ctx.wait_menu_bar_item()?;
    ctx.shot("window-closed")?;

    ctx.open_main_window()?;
    let first = window_size(ctx)?;
    // It has to fit on a screen of 1024 by 768, or macOS makes it smaller.
    let other = [first[0] + 80, first[1] + 20];
    resize_and_save(ctx, other)?;
    ctx.restart_app()?;
    ctx.open_main_window()?;
    let kept = wait_until(APPEAR_TIMEOUT, "the window to have its last size", || {
        window_size(ctx).is_ok_and(|size| size == other)
    });
    // The guest is shared: the next scenario gets the first size.
    ctx.app().resize_window(MAIN_WINDOW, first)?;
    kept
}

fn second_start(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.restart_app()?;
    hold_for(
        Duration::from_secs(5),
        "a first start shows no window",
        || ctx.no_window_open(),
    )?;
    for step in ["second-start", "after-a-close"] {
        finder_to_the_front(ctx)?;
        ctx.launch_app()?;
        ctx.app().wait_for(MAIN_WINDOW, None)?;
        wait_until(
            STATUS_TIMEOUT,
            "Vapor to be in front of the other apps",
            || in_front(ctx, "Vapor"),
        )?;
        ensure!(
            main_window_count(ctx)? == 1,
            "the start of a Vapor that runs must show one main window"
        );
        ctx.shot(step)?;
        ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
        ctx.app().wait_gone(MAIN_WINDOW, None)?;
    }

    // With the setup open and no main window, the setup comes to the
    // front: it is what the user was at.
    open_add_profile(ctx)?;
    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    ctx.app().wait_gone(MAIN_WINDOW, None)?;
    finder_to_the_front(ctx)?;
    ctx.launch_app()?;
    wait_until(
        STATUS_TIMEOUT,
        "Vapor to be in front of the other apps",
        || in_front(ctx, "Vapor"),
    )?;
    ensure!(
        ctx.app().exists(SETUP_WINDOW, None) && ctx.main_window_absent(),
        "the start of a Vapor with its setup open must show the setup alone"
    );
    ctx.shot("with-the-setup-open")
}

/// The time between the request for the front and the window is some
/// milliseconds, so the scenario stops the app in it. The stop comes
/// from outside the app and can be late. The list of windows shows a
/// late stop before anything about the app is checked, so the scenario
/// makes the state again. It checks the app one time only: a second
/// check would hide an app that comes to the front now and then.
fn comes_to_the_front(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut in_time = false;
    for attempt in 1..=3 {
        finder_to_the_front(ctx)?;
        ctx.open_menu()?;
        ctx.app()
            .click_and_stop_at(MENU_OPEN, Some(MENU), WINDOW_OPENS)?;
        let taken = take_the_front(ctx);
        // Also after a failure: a stopped app does not end, and the
        // next scenario starts it again.
        ctx.guest.sh_ok("pkill -CONT -x Vapor")?;
        in_time = taken?;
        if in_time {
            break;
        }
        ctx.note(format!("stop {attempt} came after the window"));
        ctx.app().wait_for(MAIN_WINDOW, None)?;
        ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
        ctx.app().wait_gone(MAIN_WINDOW, None)?;
    }
    ensure!(
        in_time,
        "each of 3 stops came after the window, so Open Vapor was not checked"
    );
    wait_for_the_app_in_front(ctx)?;
    ctx.shot("in-front")
}

/// Puts Finder in front of the app, which asked for the front and is
/// stopped. Whether the app had no window yet. A window that shows
/// already stays in front, so that the next try can close it.
fn take_the_front(ctx: &Ctx) -> Result<bool, Failure> {
    wait_until(PROCESS_TIMEOUT, "macOS to put Vapor in front", || {
        in_front(ctx, "Vapor")
    })?;
    let shows = ui::windows(ctx.guest)?
        .iter()
        .any(|window| window.layer == 0 && window.owner == "Vapor");
    if !shows {
        finder_to_the_front(ctx)?;
    }
    Ok(!shows)
}

pub fn finder_to_the_front(ctx: &Ctx) -> Result<(), Failure> {
    ctx.guest.sh_ok("open -a Finder ~")?;
    wait_until(PROCESS_TIMEOUT, "Finder to be in front", || {
        in_front(ctx, "Finder")
    })
}

fn settings(ctx: &mut Ctx) -> Result<(), Failure> {
    // The app menu is on the screen only while the app has a window.
    ctx.open_main_window()?;
    ctx.app().press(APP_MENU_SETTINGS, None)?;
    ctx.wait_page("nav_settings")?;
    ctx.app()
        .wait_for(SETTINGS_AUTO_LAUNCH, Some(MAIN_WINDOW))?;
    ctx.shot("settings")?;
    ctx.settings_page(SettingsPage::Ignored)?;
    let toggle = ctx.app().wait_for(SETTINGS_USE_GITIGNORE, None)?;

    let key = "useGitignore";
    let before = ctx.vapor_ok(&format!("config get {key}"))?;
    ensure!(
        toggle.is_on() == (before.trim() == "true"),
        "the toggle shows {} and vapor.json says {}",
        toggle.is_on(),
        before.trim()
    );
    ctx.app().click(SETTINGS_USE_GITIGNORE, None)?;
    let expected = if toggle.is_on() { "false" } else { "true" };
    wait_until(
        PROCESS_TIMEOUT,
        "the changed setting to reach vapor.json",
        || {
            ctx.vapor_ok(&format!("config get {key}"))
                .is_ok_and(|value| value.trim() == expected)
        },
    )?;
    ctx.app().wait(
        SETTINGS_USE_GITIGNORE,
        None,
        PROCESS_TIMEOUT,
        "the toggle to show the new value",
        |node: &Node| node.is_on() != toggle.is_on(),
    )?;
    ctx.shot("settings-changed")
}

fn quit(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.wait_service_running()?;
    ctx.open_menu()?;
    ctx.shot("before-quit")?;
    ctx.click_menu_item(MENU_QUIT)?;

    wait_until(PROCESS_TIMEOUT, "the app to end", || {
        !ctx.process_runs("Vapor")
    })?;
    wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
        !ctx.process_runs("vapord")
    })?;
    ensure!(
        ctx.status().is_none(),
        "`vapor status` still gets an answer after Quit Vapor"
    );
    // The supervisor restarts a daemon that crashed, never one the
    // user stopped. It looks once in each health interval, so the hold
    // is longer than one interval.
    hold_for(
        Duration::from_secs(HEALTH_TICK_INTERVAL_SECONDS + 10),
        "neither the app nor the daemon starts again after Quit Vapor",
        || !ctx.process_runs("Vapor") && !ctx.process_runs("vapord"),
    )?;
    ctx.shot("after-quit")
}

fn quit_with_no_answer(ctx: &mut Ctx) -> Result<(), Failure> {
    const LOG: &str = "~/.vapor/logs/vapord.log";
    ctx.wait_service_running()?;
    wait_file_in_the_cloud(ctx, "before.txt")?;
    let lines = ctx.guest.sh_ok(&format!("wc -l < {LOG}"))?;
    let lines = lines.trim();

    ctx.open_menu()?;
    let service = ctx.guest.sh_ok("pgrep -x fseventsd")?;
    let service = service.trim();
    ctx.guest.sh_ok(&format!("sudo kill -STOP {service}"))?;
    let clicked = Instant::now();
    let ended = ctx.click_menu_item(MENU_QUIT).and_then(|_| {
        wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
            !ctx.process_runs("vapord")
        })
    });
    let took = clicked.elapsed().as_secs_f64();
    // The whole guest needs this service, also after a failure.
    ctx.guest.sh_ok(&format!("sudo kill -CONT {service}"))?;
    ended?;
    ctx.note(format!("the daemon ended {took:.1} s after the click"));
    let ends = ctx.guest.sh_ok(&format!(
        "tail -n +$(({lines} + 1)) {LOG} | grep -E 'did not end within|loop cleanly' || true"
    ))?;
    // A daemon that is killed writes neither line.
    ensure!(
        ends.contains("loop cleanly"),
        "the daemon did not end by itself: {ends}"
    );
    ensure!(
        !ends.contains("did not end within"),
        "the daemon left something behind: {ends}"
    );
    wait_until(PROCESS_TIMEOUT, "the app to end", || {
        !ctx.process_runs("Vapor")
    })?;

    ctx.launch_app()?;
    ctx.wait_service_running()?;
    // No scan comes after this one, so the watch alone finds the second file.
    wait_file_in_the_cloud(ctx, "after-the-scan.txt")?;
    wait_file_in_the_cloud(ctx, "by-the-watch.txt")
}

fn wait_file_in_the_cloud(ctx: &Ctx, name: &str) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!("echo {name} > ~/{LOCAL_ROOT}/{name}"))?;
    wait_until(
        STATUS_TIMEOUT,
        &format!("{name} to reach the cloud folder"),
        || {
            ctx.guest.succeeds(&format!(
                "cmp -s ~/{LOCAL_ROOT}/{name} ~/{CLOUD_ROOT}/{name}"
            ))
        },
    )
}

fn provider_after_the_move(ctx: &mut Ctx) -> Result<(), Failure> {
    // The first profile of an install is the top level of vapor.json.
    // A name needs an entry of the list, so the rename moves it there,
    // and the top-level `provider` leaves the file in the same write.
    ctx.vapor_ok(&format!(
        "profiles add --provider gdrive --local \"$HOME/{LOCAL_ROOT}\" --cloud /VaporTest"
    ))?;
    ctx.vapor_ok(&format!("profiles rename {DEFAULT_PROFILE_ID} Work"))?;
    let written: serde_json::Value =
        serde_json::from_str(&ctx.guest.sh_ok("cat ~/.vapor/vapor.json")?)?;
    ensure!(
        written.get("provider").is_none() && written["profiles"][0]["provider"] == "gdrive",
        "the move did not leave the provider in the entry alone: {written}"
    );

    // A daemon that answers names the provider of its profile itself.
    // With none, the app has only the file to read. Uninstalling the
    // service stops the daemon and turns start at login off, so the
    // app that starts again starts no daemon.
    ctx.guest.sh_ok("pkill -x Vapor; true")?;
    wait_until(PROCESS_TIMEOUT, "the app to end", || {
        !ctx.process_runs("Vapor")
    })?;
    ctx.vapor_ok("service uninstall")?;
    wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
        !ctx.process_runs("vapord")
    })?;
    ctx.launch_app()?;
    ctx.open_main_window()?;
    let shown = ctx.app().wait(
        &format!("id=overview.profile-cloud-folder.{DEFAULT_PROFILE_ID}"),
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("Home to name \"{GDRIVE_DISPLAY_NAME}\" for the cloud folder"),
        |node| node.text().contains(GDRIVE_DISPLAY_NAME),
    );
    ctx.shot("provider-after-the-move")?;
    let shown = shown?;
    ensure!(
        !ctx.process_runs("vapord"),
        "a daemon ran, so the label may come from it and not from the file"
    );
    ctx.note(format!("Home shows: {}", shown.text()));
    Ok(())
}

fn menu_on_a_slow_mac(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.click_hold = Some(LONG_PRESS);
    let clicked = ctx.click_menu_item(MENU_OPEN)?;
    ensure!(
        clicked
            .press_ms
            .is_some_and(|length| u128::from(length) >= LONG_PRESS.as_millis()),
        "the click on the menu item was not a slow one: {}",
        clicked.press_text()
    );
    ctx.app().wait_for(MAIN_WINDOW, None)?;
    ctx.settings_page(SettingsPage::Help)?;
    ctx.app().wait_for(DIAGNOSTICS_VERSION, Some(MAIN_WINDOW))?;
    ctx.open_menu()?;
    ctx.shot("menu-after-slow-clicks")?;
    ctx.close_menu()
}
