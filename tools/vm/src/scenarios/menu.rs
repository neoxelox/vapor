//! The menu of the menu bar item: what it says in each state, the one
//! action that the state needs, and what a click on an item does. The
//! scenarios share one guest, and each reads an item by the identifier
//! that the app gives it.

use std::time::Duration;

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;
use vapor_shared::constants::service::DAEMON_LABEL;

use super::app::{CLOSE_BUTTON, finder_to_the_front};
use super::decisions::{wait_question, wait_row};
use super::keychain::{add_drive_profile, restore_keychain};
use super::states::wait_run_state;
use super::window::wait_switcher;
use crate::scenario::{
    CLOUD_ROOT, Ctx, DIAGNOSTICS_RESTART, GuestKind, LOCAL_ROOT, MAIN_WINDOW, MENU_BAR_ITEM,
    MENU_NOTICE, MENU_PAUSE, MENU_RESUME, MENU_SETTINGS, MENU_START_AT_LOGIN, MENU_STATE_ACTION,
    MENU_STATUS, MENU_SYNC_NOW, NOTICE_SIGN_IN_BUTTON, NOTICE_START_AT_LOGIN_OFF, OVERVIEW_STATUS,
    PROCESS_TIMEOUT, SETTINGS_AUTO_LAUNCH, SIDEBAR_DIAGNOSTICS, STATUS_TIMEOUT, Scenario,
    SettingsTab, Start,
};
use crate::ui::{self, Node};

/// What a menu item has while its setting is on.
const CHECKMARK: &str = "mark=✓";

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V47",
            name: "menu-folder-not-found",
            proves: "a local folder that is gone shows in the menu as its own state, with the start of the daemon's question under it, and Show the Question opens the window at that question in the Decisions pane",
            guest: GuestKind::Shared(Start::Profile),
            run: folder_not_found,
        },
        Scenario {
            id: "V48",
            name: "menu-sign-in",
            proves: "a profile with no sign-in comes as a banner that names its provider and shows Needs you in the menu, and the item that names the provider opens the window at the Sign In button",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: sign_in,
        },
        Scenario {
            id: "V49",
            name: "menu-files-cannot-sync",
            proves: "a file that the daemon cannot read comes as a banner that names it and shows in the menu as 1 file cannot sync, with its name and the reason, and never as Syncing, while another file syncs; a second such file changes the notification with no banner",
            guest: GuestKind::Shared(Start::Profile),
            run: files_cannot_sync,
        },
        Scenario {
            id: "V50",
            name: "menu-pause-and-resume",
            proves: "Pause Sync holds a new file back and becomes Resume Sync, which sends the file to the cloud folder and becomes Pause Sync again",
            guest: GuestKind::Shared(Start::Profile),
            run: pause_and_resume,
        },
        Scenario {
            id: "V51",
            name: "menu-start-at-login",
            proves: "the checkmark of Start Vapor at Login follows the setting, after a click on the item and after a change from a terminal",
            guest: GuestKind::Shared(Start::Profile),
            run: start_at_login,
        },
        Scenario {
            id: "V52",
            name: "diagnostics-restart",
            proves: "Restart Sync on the Diagnostics page replaces the daemon process, and the menu has no such item",
            guest: GuestKind::Shared(Start::Profile),
            run: restart_from_diagnostics,
        },
        Scenario {
            id: "V53",
            name: "menu-turned-off",
            proves: "with every profile switched off the menu says Turned off and the reason of the daemon, and offers no pause and no scan",
            guest: GuestKind::Shared(Start::Profile),
            run: turned_off,
        },
        Scenario {
            id: "V54",
            name: "menu-start-sync",
            proves: "a daemon that was stopped from a terminal shows in the menu as Stopped, and Start Sync starts it again",
            guest: GuestKind::Shared(Start::Profile),
            run: start_sync,
        },
        Scenario {
            id: "V55",
            name: "menu-settings",
            proves: "Settings in the menu opens the Settings window in front of the other apps, with no main window and no second one after another click",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: settings,
        },
        Scenario {
            id: "V56",
            name: "menu-two-profiles",
            proves: "with two profiles in different states the menu names the profile that is worse off, and a click on it opens the window at that state and on that profile. With both in the same state it names none",
            guest: GuestKind::Shared(Start::Profile),
            run: two_profiles,
        },
        Scenario {
            id: "V57",
            name: "menu-failed-click",
            proves: "a click on Pause Sync that the daemon does not answer shows why under that item of the menu, in a row that has room for it, and the item stays on for another try",
            guest: GuestKind::Shared(Start::Profile),
            run: failed_click,
        },
        Scenario {
            id: "V98",
            name: "menu-start-at-login-off",
            proves: "Start Vapor at login off ends the daemon, the menu says Stopped and why, a new start of the app starts no sync, the Overview and Settings say under the switch what off does, and the one action of the menu turns the setting on and starts sync again",
            guest: GuestKind::Shared(Start::Profile),
            run: start_at_login_off,
        },
        Scenario {
            id: "V99",
            name: "menu-restart-needed",
            proves: "a setting that needs a restart shows in the menu under Idle with the reason of the daemon, and a click on it restarts the daemon and ends it",
            guest: GuestKind::Shared(Start::Profile),
            run: restart_needed,
        },
    ]
}

/// Opens the menu and waits for one of its items. The menu follows the
/// daemon while it is open.
fn wait_item(
    ctx: &Ctx,
    selector: &str,
    what: &str,
    accept: impl Fn(&Node) -> bool,
) -> Result<Node, Failure> {
    ctx.open_menu()?;
    ctx.app().wait(
        selector,
        Some(MENU_BAR_ITEM),
        STATUS_TIMEOUT,
        what,
        |node| node.is_on_screen() && accept(node),
    )
}

/// The height of a row of the menu, in screen points.
fn height(node: &Node) -> i64 {
    node.frame.map_or(0, |frame| frame[3])
}

/// Whether the second line of a menu item gives `reason`: all of it, or
/// its start when it is too long for a menu.
fn gives_reason(item: &str, reason: &str) -> bool {
    let shown = item.split_once(", ").map_or("", |(_, second)| second);
    let start = shown.strip_suffix('…').unwrap_or(shown);
    if start.len() < shown.len() || shown.ends_with(['.', '?', '!']) {
        !start.is_empty() && reason.starts_with(start)
    } else {
        shown == reason
    }
}

/// Waits for the first item of the menu to say the state of `key` and
/// then `reason`, if it is not empty, and takes a picture of the menu.
pub fn expect_status(ctx: &mut Ctx, key: &str, reason: &str, step: &str) -> Result<Node, Failure> {
    let label = ctx.copy.get(key)?.to_string();
    let node = wait_item(
        ctx,
        MENU_STATUS,
        &format!("the menu to say \"{label}\" and \"{reason}\""),
        |node| {
            node.text().starts_with(&label)
                && (reason.is_empty() || gives_reason(node.text(), reason))
        },
    )?;
    ensure!(
        node.is_enabled(),
        "the state in the menu is dimmed, and it is the one to read"
    );
    ctx.note(format!("the menu says: {}", node.text()));
    ctx.shot(step)?;
    Ok(node)
}

/// Fails unless the open menu shows `selector` with the text of `key`,
/// and a click can reach it.
pub fn expect_item(ctx: &Ctx, selector: &str, title: &str) -> Result<(), Failure> {
    wait_item(
        ctx,
        selector,
        &format!("the menu to offer \"{title}\""),
        |node| node.text() == title && node.is_enabled(),
    )
    .map(drop)
}

/// Fails when the open menu shows `selector`. An item that is hidden is
/// not in the list that accessibility gives.
pub fn expect_no_item(ctx: &Ctx, selector: &str) -> Result<(), Failure> {
    ctx.open_menu()?;
    let shown = ctx
        .app()
        .find(selector, Some(MENU_BAR_ITEM))?
        .filter(Node::is_on_screen);
    match shown {
        Some(node) => Err(Failure::new(format!(
            "the menu must not show `{selector}`, which reads \"{}\"",
            node.text()
        ))),
        None => Ok(()),
    }
}

fn expect_disabled(ctx: &Ctx, selector: &str) -> Result<(), Failure> {
    wait_item(ctx, selector, "the item of the menu to be off", |node| {
        !node.is_enabled()
    })
    .map(drop)
}

/// The reason that the daemon gives for what it does.
pub fn daemon_reason(ctx: &Ctx) -> Result<String, Failure> {
    ctx.status()
        .and_then(|status| status["run"]["reason"].as_str().map(str::to_string))
        .filter(|reason| !reason.is_empty())
        .ok_or_else(|| Failure::new("the daemon gives no reason for its state".to_string()))
}

/// The text of the first question that waits for the user.
pub fn open_question(ctx: &Ctx) -> Option<String> {
    let list = ctx.vapor_ok("decisions list --json").ok()?;
    let list: serde_json::Value = serde_json::from_str(&list).ok()?;
    list["decisions"][0]["question"]
        .as_str()
        .map(str::to_string)
}

fn folder_not_found(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.guest
        .sh_ok(&format!("mv ~/{LOCAL_ROOT} ~/VaporTest/elsewhere"))?;
    let mut question = String::new();
    wait_until(
        STATUS_TIMEOUT,
        "the daemon to ask what to do about the folder",
        || {
            question = open_question(ctx).unwrap_or_default();
            !question.is_empty()
        },
    )?;
    let status = expect_status(
        ctx,
        "sync_state_folder_not_found_label",
        &question,
        "folder-not-found",
    )?;
    ensure!(
        !status.text().ends_with(&question),
        "the menu shows the whole question, which has {} characters",
        question.chars().count()
    );

    let title = ctx.copy.get("menubar_show_question")?.to_string();
    expect_item(ctx, MENU_STATE_ACTION, &title)?;
    ctx.click_menu_item(MENU_STATE_ACTION)?;
    let asked = wait_question(ctx, DEFAULT_PROFILE_ID, "root-missing")?;
    wait_row(ctx, &asked)?;
    ctx.shot("the-question-in-the-window")
}

fn sign_in(ctx: &mut Ctx) -> Result<(), Failure> {
    let result = sign_in_steps(ctx);
    let restored = restore_keychain(ctx);
    result.and(restored)
}

fn sign_in_steps(ctx: &mut Ctx) -> Result<(), Failure> {
    add_drive_profile(ctx)?;
    ctx.vapor_ok("service restart")?;
    wait_until(
        Duration::from_secs(120),
        "the daemon to ask for a sign-in",
        || {
            ctx.status()
                .is_some_and(|status| status["profiles"][0]["signInRequired"] == true)
        },
    )?;
    let banner = ctx.copy.get("notification_sign_in_title_format")?;
    let banner = ctx.wait_banner(&banner.replace("%@", "Google Drive"))?;
    ctx.shot_with_notifications("the-sign-in-banner")?;
    let detail = ctx.copy.get("sign_in_required_detail")?;
    ensure!(
        banner.body == detail,
        "the banner must say \"{detail}\", not \"{}\"",
        banner.body
    );
    expect_status(ctx, "sync_state_needs_you_label", "", "sign-in")?;
    let title = ctx
        .copy
        .get("menubar_sign_in_format")?
        .replace("%@", "Google Drive");
    expect_item(ctx, MENU_STATE_ACTION, &title)?;
    ctx.click_menu_item(MENU_STATE_ACTION)?;
    ctx.app().wait(
        NOTICE_SIGN_IN_BUTTON,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        "the window to offer Sign In",
        |node| node.is_on_screen() && node.is_enabled(),
    )?;
    ctx.shot("the-sign-in-in-the-window")
}

fn files_cannot_sync(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.guest.sh_ok(&format!(
        "cd ~/{LOCAL_ROOT} && echo closed > closed.txt && chmod 000 closed.txt && echo open > open.txt"
    ))?;
    let mut reason = String::new();
    wait_until(
        STATUS_TIMEOUT,
        "the daemon to name the file that cannot sync",
        || {
            let Some(status) = ctx.status() else {
                return false;
            };
            let blocked = &status["blockedFiles"][0];
            reason = blocked["reason"].as_str().unwrap_or_default().to_string();
            status["blocked"] == 1
                && blocked["path"]
                    .as_str()
                    .is_some_and(|path| path.ends_with("/closed.txt"))
        },
    )?;
    let banner = ctx.wait_banner(ctx.copy.get("notification_blocked_title_one")?)?;
    ctx.shot_with_notifications("the-banner-of-the-file")?;
    let body = ctx
        .copy
        .get("notification_blocked_one_named_body_format")?
        .replace("%@", "closed.txt");
    ensure!(
        banner.body == body,
        "the banner must say \"{body}\", not \"{}\"",
        banner.body
    );
    expect_status(
        ctx,
        "sync_state_files_cannot_sync_label_one",
        &format!("closed.txt: {reason}"),
        "one-file-cannot-sync",
    )?;
    ensure!(
        ctx.guest
            .succeeds(&format!("test -e ~/{CLOUD_ROOT}/open.txt")),
        "the other file must sync while one cannot"
    );
    expect_no_item(ctx, MENU_STATE_ACTION)?;
    ctx.close_menu()?;

    // A second file inside the ten minutes changes the entry in
    // Notification Center, and shows no banner.
    let before = ctx.notified("blocked-files")?.len();
    ctx.guest.sh_ok(&format!(
        "cd ~/{LOCAL_ROOT} && echo shut > shut.txt && chmod 000 shut.txt"
    ))?;
    let title = ctx
        .copy
        .get("notification_blocked_title_format")?
        .replace("%lld", "2");
    let shows_banner = || {
        ui::notifications(ctx.guest)
            .is_ok_and(|shown| shown.iter().any(|notification| notification.title == title))
    };
    // The daemon counts the file first, and the app tells it at its next
    // read, within one tick.
    let mut banner = false;
    wait_until(
        STATUS_TIMEOUT,
        "the daemon to count the second file",
        || {
            banner |= shows_banner();
            ctx.status().is_some_and(|status| status["blocked"] == 2)
        },
    )?;
    wait_until(STATUS_TIMEOUT, "the app to tell the second file", || {
        banner |= shows_banner();
        ctx.notified("blocked-files")
            .is_ok_and(|told| told.len() > before)
    })?;
    // A banner stays on the screen for about five seconds.
    hold_for(
        Duration::from_secs(8),
        "no banner for the second file",
        || !shows_banner(),
    )?;
    ensure!(!banner, "the second file must show no banner \"{title}\"");
    let told = ctx.notified("blocked-files")?;
    ensure!(
        told[before..]
            .iter()
            .all(|line| line.contains("banner=false")),
        "the app must tell the second file with no banner: {}",
        told[before..].join(" | ")
    );
    Ok(())
}

fn pause_and_resume(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    expect_no_item(ctx, MENU_RESUME)?;
    ctx.click_menu_item(MENU_PAUSE)?;
    wait_run_state(ctx, "paused")?;
    let reason = daemon_reason(ctx)?;
    expect_status(ctx, "sync_state_paused_label", &reason, "paused")?;
    expect_no_item(ctx, MENU_PAUSE)?;

    ctx.guest
        .sh_ok(&format!("echo later > ~/{LOCAL_ROOT}/later.txt"))?;
    let in_the_cloud = format!("test -e ~/{CLOUD_ROOT}/later.txt");
    hold_for(
        Duration::from_secs(10),
        "a new file stays on this device under the pause",
        || !ctx.guest.succeeds(&in_the_cloud),
    )?;

    ctx.click_menu_item(MENU_RESUME)?;
    wait_run_state(ctx, "running")?;
    wait_until(
        STATUS_TIMEOUT,
        "the file to reach the cloud folder after the pause",
        || ctx.guest.succeeds(&in_the_cloud),
    )?;
    let title = ctx.copy.get("menubar_pause")?.to_string();
    expect_item(ctx, MENU_PAUSE, &title)?;
    expect_no_item(ctx, MENU_RESUME)?;
    ctx.shot("resumed")?;
    ctx.close_menu()
}

/// Waits for the checkmark of Start Vapor at Login to be there or not.
fn expect_checkmark(ctx: &Ctx, shown: bool) -> Result<(), Failure> {
    ctx.open_menu()?;
    wait_until(
        STATUS_TIMEOUT,
        if shown {
            "the item of the menu to have a checkmark"
        } else {
            "the item of the menu to have no checkmark"
        },
        || {
            if shown {
                ctx.app().exists(CHECKMARK, Some(MENU_START_AT_LOGIN))
            } else {
                ctx.app().lacks(CHECKMARK, Some(MENU_START_AT_LOGIN))
            }
        },
    )
}

fn expect_setting(ctx: &Ctx, value: &str) -> Result<(), Failure> {
    wait_until(
        PROCESS_TIMEOUT,
        &format!("vapor.json to say that start at login is {value}"),
        || {
            ctx.vapor_ok("config get autoLaunch")
                .is_ok_and(|text| text.trim() == value)
        },
    )
}

fn start_at_login(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    let title = ctx.copy.get("menubar_start_at_login")?.to_string();
    expect_item(ctx, MENU_START_AT_LOGIN, &title)?;
    expect_checkmark(ctx, true)?;
    ctx.shot("on")?;

    ctx.click_menu_item(MENU_START_AT_LOGIN)?;
    expect_setting(ctx, "false")?;
    expect_checkmark(ctx, false)?;
    ctx.shot("off")?;

    ctx.click_menu_item(MENU_START_AT_LOGIN)?;
    expect_setting(ctx, "true")?;
    expect_checkmark(ctx, true)?;

    // The setting of a terminal is the same one.
    ctx.close_menu()?;
    ctx.vapor_ok("config set autoLaunch false")?;
    expect_checkmark(ctx, false)?;
    ctx.close_menu()
}

fn start_at_login_off(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.click_menu_item(MENU_START_AT_LOGIN)?;
    wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
        !ctx.process_runs("vapord")
    })?;
    let reason = ctx
        .copy
        .get("sync_state_stopped_start_at_login_off_detail")?
        .to_string();
    let title = ctx.copy.get("menubar_turn_on_start_at_login")?.to_string();
    expect_status(ctx, "sync_state_stopped_label", &reason, "stopped")?;
    expect_item(ctx, MENU_STATE_ACTION, &title)?;
    ctx.close_menu()?;

    ctx.restart_app()?;
    expect_status(ctx, "sync_state_stopped_label", &reason, "after-a-start")?;
    hold_for(
        Duration::from_secs(5),
        "no daemon runs while the setting is off",
        || !ctx.process_runs("vapord"),
    )?;

    ctx.open_main_window()?;
    ctx.wait_text(
        NOTICE_START_AT_LOGIN_OFF,
        Some(MAIN_WINDOW),
        "start_at_login_off_hint",
        STATUS_TIMEOUT,
    )?;
    ctx.shot("overview")?;
    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    ctx.app().wait_gone(MAIN_WINDOW, None)?;

    ctx.click_menu_item(MENU_SETTINGS)?;
    ctx.settings_tab(SettingsTab::General)?;
    ctx.wait_text(
        NOTICE_START_AT_LOGIN_OFF,
        None,
        "start_at_login_off_hint",
        STATUS_TIMEOUT,
    )?;
    ctx.shot("settings")?;

    ctx.click_menu_item(MENU_STATE_ACTION)?;
    expect_setting(ctx, "true")?;
    wait_until(PROCESS_TIMEOUT, "the daemon to run again", || {
        ctx.job_runs(DAEMON_LABEL)
    })?;
    wait_run_state(ctx, "running")?;
    expect_checkmark(ctx, true)?;
    expect_no_item(ctx, MENU_STATE_ACTION)?;
    ctx.close_menu()
}

fn restart_needed(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    expect_no_item(ctx, MENU_NOTICE)?;
    ctx.close_menu()?;
    let before = daemon_process(ctx)
        .ok_or_else(|| Failure::new("no daemon runs before the restart".to_string()))?;
    // The daemon reads the name of the device at its start only.
    ctx.vapor_ok("config set deviceId vm-other-device")?;
    let title = ctx.copy.get("settings_restart_daemon")?.to_string();
    let lead = ctx
        .copy
        .get("settings_restart_required_format")?
        .replace("%@", "deviceId");
    let node = wait_item(
        ctx,
        MENU_NOTICE,
        &format!("the menu to offer \"{title}\" and to say \"{lead}\""),
        |node| node.text().starts_with(&title) && node.text().contains(&lead) && node.is_enabled(),
    )?;
    ctx.note(format!("the menu says: {}", node.text()));
    expect_status(ctx, "sync_state_idle_label", "", "restart-needed")?;

    ctx.click_menu_item(MENU_NOTICE)?;
    wait_until(
        PROCESS_TIMEOUT,
        "another process of the daemon to run",
        || daemon_process(ctx).is_some_and(|now| now != before),
    )?;
    wait_run_state(ctx, "running")?;
    // The state is Idle before the restart too, so the item says when
    // the app has read the new daemon.
    wait_until(STATUS_TIMEOUT, "the item of the restart to go away", || {
        expect_no_item(ctx, MENU_NOTICE).is_ok()
    })?;
    expect_status(ctx, "sync_state_idle_label", "", "restarted")?;
    ctx.close_menu()
}

/// The process id of the daemon.
pub fn daemon_process(ctx: &Ctx) -> Option<String> {
    ctx.guest
        .sh_ok("pgrep -x vapord")
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|pid| !pid.is_empty())
}

fn restart_from_diagnostics(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    let title = ctx.copy.get("settings_restart_daemon")?.to_string();
    ctx.open_menu()?;
    ensure!(
        ctx.app()
            .lacks(&format!("title~={title}"), Some(MENU_BAR_ITEM)),
        "the menu still offers \"{title}\""
    );
    ctx.open_main_window()?;
    ctx.app().click(SIDEBAR_DIAGNOSTICS, Some(MAIN_WINDOW))?;
    ctx.app().wait(
        DIAGNOSTICS_RESTART,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("Diagnostics to offer \"{title}\""),
        |node| node.text() == title && node.is_enabled(),
    )?;
    ctx.shot("diagnostics")?;

    // The lifecycle is the last section of a pane that scrolls.
    super::diagnostics::reveal(ctx, DIAGNOSTICS_RESTART)?;
    let before = daemon_process(ctx)
        .ok_or_else(|| Failure::new("no daemon runs before the restart".to_string()))?;
    ctx.app().click(DIAGNOSTICS_RESTART, Some(MAIN_WINDOW))?;
    wait_until(
        PROCESS_TIMEOUT,
        "another process of the daemon to run",
        || daemon_process(ctx).is_some_and(|now| now != before),
    )?;
    wait_run_state(ctx, "running")
}

fn turned_off(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.vapor_ok(&format!("profiles disable {DEFAULT_PROFILE_ID}"))?;
    wait_run_state(ctx, "unconfigured")?;
    let reason = daemon_reason(ctx)?;
    expect_status(ctx, "sync_state_turned_off_label", &reason, "turned-off")?;
    for selector in [MENU_PAUSE, MENU_SYNC_NOW] {
        expect_disabled(ctx, selector)?;
    }
    expect_no_item(ctx, MENU_RESUME)?;
    expect_no_item(ctx, MENU_STATE_ACTION)?;
    ctx.close_menu()
}

fn start_sync(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.vapor_ok("service stop")?;
    wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
        !ctx.process_runs("vapord")
    })?;
    let reason = ctx.copy.get("sync_state_stopped_detail")?.to_string();
    expect_status(ctx, "sync_state_stopped_label", &reason, "stopped")?;
    expect_disabled(ctx, MENU_PAUSE)?;
    let title = ctx.copy.get("menubar_start_sync")?.to_string();
    expect_item(ctx, MENU_STATE_ACTION, &title)?;
    ctx.click_menu_item(MENU_STATE_ACTION)?;
    wait_until(PROCESS_TIMEOUT, "the daemon to run again", || {
        ctx.job_runs(DAEMON_LABEL)
    })?;
    wait_run_state(ctx, "running")
}

/// Whether `app` is the app in front.
pub fn in_front(ctx: &Ctx, app: &str) -> bool {
    ctx.guest
        .sh_ok("lsappinfo info -only name \"$(lsappinfo front)\"")
        .is_ok_and(|text| text.contains(&format!("\"{app}\"")))
}

fn settings(ctx: &mut Ctx) -> Result<(), Failure> {
    let title = ctx.copy.get("menubar_settings")?.to_string();
    expect_item(ctx, MENU_SETTINGS, &title)?;
    ctx.close_menu()?;
    for step in ["settings", "settings-again"] {
        // Another app is in front, as it is when a person works, and
        // the second time it covers the window.
        finder_to_the_front(ctx)?;
        ctx.click_menu_item(MENU_SETTINGS)?;
        ctx.settings_tab(SettingsTab::General)?;
        ctx.app().wait(
            SETTINGS_AUTO_LAUNCH,
            None,
            PROCESS_TIMEOUT,
            "the Settings window to show",
            Node::is_on_screen,
        )?;
        wait_until(
            STATUS_TIMEOUT,
            "Settings to be in front of the other apps",
            || in_front(ctx, "Vapor"),
        )?;
        ctx.shot(step)?;
    }
    let windows = ctx
        .app()
        .tree()?
        .iter()
        .filter(|node| node.role == "AXWindow")
        .count();
    ensure!(
        windows == 1 && ctx.main_window_absent(),
        "two clicks on Settings must leave one window, there are {windows}"
    );
    Ok(())
}

fn two_profiles(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.guest
        .sh_ok("mkdir -p ~/VaporTest/work-local ~/VaporTest/work-cloud")?;
    ctx.vapor_ok(
        "profiles add --id work --name Work --provider filesystem \
         --local \"$HOME/VaporTest/work-local\" --cloud \"$HOME/VaporTest/work-cloud\"",
    )?;
    wait_until(PROCESS_TIMEOUT, "the daemon to run both profiles", || {
        ctx.status().is_some_and(|status| {
            status["profiles"].as_array().is_some_and(|profiles| {
                profiles.len() == 2
                    && profiles
                        .iter()
                        .all(|profile| profile["run"]["state"] == "running")
            })
        })
    })?;
    ctx.vapor_ok("pause --profile work")?;
    let label = format!("{} · Work", ctx.copy.get("sync_state_paused_label")?);
    let node = wait_item(
        ctx,
        MENU_STATUS,
        &format!("the menu to say \"{label}\""),
        |node| node.text().starts_with(&label),
    )?;
    ctx.note(format!(
        "with one profile paused the menu says: {}",
        node.text()
    ));
    ctx.shot("one-of-two-paused")?;

    // A click on the state opens the window that explains it.
    ctx.click_menu_item(MENU_STATUS)?;
    ctx.app().wait(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("the window to open and to say \"{label}\""),
        |node| node.is_on_screen() && node.text() == label,
    )?;
    wait_switcher(ctx, "Work")?;
    ctx.shot("the-state-in-the-window")?;

    ctx.vapor_ok("pause")?;
    let label = ctx.copy.get("sync_state_paused_label")?.to_string();
    let node = wait_item(
        ctx,
        MENU_STATUS,
        "the menu to name no profile when both are paused",
        |node| node.text().starts_with(&label) && !node.text().contains(" · "),
    )?;
    ctx.note(format!("with both paused the menu says: {}", node.text()));
    ctx.shot("both-paused")?;

    // The menu resumes every profile.
    ctx.click_menu_item(MENU_RESUME)?;
    wait_run_state(ctx, "running")?;
    wait_until(PROCESS_TIMEOUT, "both profiles to run again", || {
        ctx.status().is_some_and(|status| {
            status["profiles"].as_array().is_some_and(|profiles| {
                profiles
                    .iter()
                    .all(|profile| profile["run"]["state"] == "running")
            })
        })
    })
}

fn failed_click(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    let title = ctx.copy.get("menubar_pause")?.to_string();
    expect_item(ctx, MENU_PAUSE, &title)?;
    // A daemon that is stopped in its tracks keeps its socket and
    // answers nothing.
    ctx.guest.sh_ok("pkill -STOP -x vapord")?;
    let outcome = failed_click_steps(ctx);
    let resumed = ctx.guest.sh_ok("pkill -CONT -x vapord");
    outcome.and(resumed.map(drop))
}

fn failed_click_steps(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.click_menu_item(MENU_PAUSE)?;
    let lead = ctx
        .copy
        .get("action_failed_pause_format")?
        .replace("%@", "");
    let node = wait_item(
        ctx,
        MENU_PAUSE,
        &format!("the menu to say \"{lead}…\" under Pause Sync"),
        |node| node.text().contains(&lead) && !node.text().ends_with(&lead),
    )?;
    ctx.note(format!("the item says: {}", node.text()));
    ensure!(
        node.is_enabled(),
        "the reason is dimmed with its item, and it is the text to read"
    );
    // The second line came while the menu was open, or before. The row
    // has room for it in both cases, and its title is not cut off.
    let one_line = height(&ctx.app().wait_for(MENU_SYNC_NOW, Some(MENU_BAR_ITEM))?);
    let row = wait_item(
        ctx,
        MENU_PAUSE,
        &format!("the row of Pause Sync to be higher than one line ({one_line} points)"),
        |node| height(node) > one_line,
    )?;
    ctx.note(format!("its row is {} points high", height(&row)));
    ctx.shot("pause-failed")?;
    ctx.close_menu()
}
