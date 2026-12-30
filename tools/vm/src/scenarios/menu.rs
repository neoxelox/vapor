//! The menu, which is the small window of the menu bar item: what it says
//! in each state, the one action that the state needs, and what a click on
//! a control does. The scenarios share a guest, and each reads a control
//! by the identifier that the app gives it.

use std::time::Duration;

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;
use vapor_shared::constants::service::DAEMON_LABEL;

use super::app::{finder_to_the_front, main_window_count};
use super::decisions::{wait_question, wait_row};
use super::keychain::{add_drive_profile, restore_keychain};
use super::sign_in::{SAFARI, sign_in_processes, wait_for_the_front};
use super::states::wait_run_state;
use super::window::{
    HOME, WORK, add_two_profiles, profile_state, wait_profile_state, wait_switcher,
};
use crate::scenario::{
    CLOUD_ROOT, Ctx, DIAGNOSTICS_RESTART, GuestKind, LOCAL_ROOT, MAIN_WINDOW, MENU, MENU_NOTICE,
    MENU_PAUSE, MENU_RESUME, MENU_STATE_ACTION, MENU_STATUS, NOTICE_START_AT_LOGIN_OFF,
    OVERVIEW_ACTION, OVERVIEW_STATUS, OVERVIEW_STATUS_DETAIL, PROCESS_TIMEOUT,
    SETTINGS_AUTO_LAUNCH, STATUS_TIMEOUT, Scenario, SettingsPage, Start, as_paragraph,
};
use crate::ui::{self, Node};

/// Why the last click in the menu did not work.
pub const MENU_FAILURE: &str = "id=menu.failure";
/// What waits for the user next to the state.
const MENU_NOTICE_TEXT: &str = "id=menu.notice-text";

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V47",
            name: "menu-folder-not-found",
            proves: "a local folder that is gone shows in the menu as its own state with the name of the folder, and with the question of the daemon under the pointer, and Show the Question opens the window at that question in Review",
            guest: GuestKind::Shared(Start::Profile),
            run: folder_not_found,
        },
        Scenario {
            id: "V48",
            name: "menu-sign-in",
            proves: "a profile with no sign-in comes as a banner that names its provider and shows in the menu as Sign in to Google Drive, and the button of the menu starts the sign-in in the browser, which the menu then says",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: sign_in,
        },
        Scenario {
            id: "V49",
            name: "menu-files-cannot-sync",
            proves: "a file that the daemon cannot read comes as a banner that names it and shows in the menu as 1 file can’t sync, with its name and the reason under the pointer, and never as Syncing, while another file syncs; a second such file changes the notification with no banner",
            guest: GuestKind::Shared(Start::Profile),
            run: files_cannot_sync,
        },
        Scenario {
            id: "V50",
            name: "menu-pause-and-resume",
            proves: "Pause Sync in the menu holds a new file back and becomes Resume Sync, which sends the file to the cloud folder and becomes Pause Sync again",
            guest: GuestKind::Shared(Start::Profile),
            run: pause_and_resume,
        },
        Scenario {
            id: "V51",
            name: "start-at-login-switch",
            proves: "the switch of Start at login in Settings follows the setting, after a click on it and after a change from a terminal",
            guest: GuestKind::Shared(Start::Profile),
            run: start_at_login,
        },
        Scenario {
            id: "V52",
            name: "help-restart",
            proves: "Restart on the page Help replaces the daemon process, and the menu has no such control",
            guest: GuestKind::Shared(Start::Profile),
            run: restart_from_help,
        },
        Scenario {
            id: "V53",
            name: "menu-profile-off",
            proves: "with every profile switched off in vapor.json the menu says that sync is paused, and its Resume switches the profile on",
            guest: GuestKind::Shared(Start::Profile),
            run: profile_off_is_paused,
        },
        Scenario {
            id: "V54",
            name: "menu-start-sync",
            proves: "a daemon that was stopped from a terminal shows in the menu as Sync is off, and Turn On Sync starts it again",
            guest: GuestKind::Shared(Start::Profile),
            run: start_sync,
        },
        Scenario {
            id: "V55",
            name: "menu-state",
            proves: "a click on the state in the menu opens the window at Home in front of the other apps, with no window before and with one that shows Settings behind another app, and there is one window",
            guest: GuestKind::Shared(Start::Profile),
            run: state_opens_home,
        },
        Scenario {
            id: "V56",
            name: "menu-two-profiles",
            proves: "with two profiles the menu shows both and says the state of one: of the one that needs the user when it opens, or of the one of the window; a click on the other one shows that one and leaves the window as it is, a click on the state opens the window on the profile of the menu, and Pause names that profile and holds it alone",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: two_profiles,
        },
        Scenario {
            id: "V57",
            name: "menu-failed-click",
            proves: "a click on Pause Sync that the daemon does not answer shows why in the menu, whole and on the screen, and the button stays on for another try",
            guest: GuestKind::Shared(Start::Profile),
            run: failed_click,
        },
        Scenario {
            id: "V98",
            name: "menu-start-at-login-off",
            proves: "Start at login off ends the daemon, the menu and Home say that sync is off and why, a new start of the app starts no sync, Settings says under the switch what off does, and the one action of the menu turns the setting on and starts sync again",
            guest: GuestKind::Shared(Start::Profile),
            run: start_at_login_off,
        },
        Scenario {
            id: "V99",
            name: "menu-restart-needed",
            proves: "a setting that needs a restart shows in the menu next to Up to date with the reason of the daemon, and a click on it restarts the daemon and ends it",
            guest: GuestKind::Shared(Start::Profile),
            run: restart_needed,
        },
    ]
}

/// Opens the menu and waits for one of its controls. The menu follows the
/// daemon while it is open.
fn wait_item(
    ctx: &Ctx,
    selector: &str,
    what: &str,
    accept: impl Fn(&Node) -> bool,
) -> Result<Node, Failure> {
    ctx.open_menu()?;
    ctx.app()
        .wait(selector, Some(MENU), STATUS_TIMEOUT, what, |node| {
            node.is_on_screen() && accept(node)
        })
}

/// Waits for the state in the menu to be the words of `key`, with
/// `detail` after them if it is not empty, and takes a picture.
pub fn expect_status(ctx: &mut Ctx, key: &str, detail: &str, step: &str) -> Result<Node, Failure> {
    let title = ctx.copy.get(key)?.to_string();
    expect_state(ctx, &title, detail, step)
}

/// The same for a title that names something.
pub fn expect_state(ctx: &mut Ctx, title: &str, detail: &str, step: &str) -> Result<Node, Failure> {
    let node = wait_item(
        ctx,
        MENU_STATUS,
        &format!("the menu to say \"{title}\" and \"{detail}\""),
        |node| match detail {
            "" => node.text().starts_with(title),
            _ => node.text() == as_paragraph(&[title, detail], " "),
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

/// Fails unless the state in the open menu gives `reason`, in the words of
/// the daemon, under the pointer.
pub fn expect_reason(ctx: &Ctx, reason: &str) -> Result<(), Failure> {
    ensure!(!reason.is_empty(), "there is no reason to look for");
    wait_item(
        ctx,
        MENU_STATUS,
        &format!("the state in the menu to explain \"{reason}\""),
        |node| node.help.as_deref() == Some(reason),
    )
    .map(drop)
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

/// Waits until the menu says `text` next to the state, with a button named
/// `title` that a click can reach.
pub fn expect_notice(ctx: &Ctx, title: &str, text: &str) -> Result<(), Failure> {
    expect_item(ctx, MENU_NOTICE, title)?;
    wait_item(
        ctx,
        MENU_NOTICE_TEXT,
        &format!("the menu to say \"{text}\""),
        |node| node.text().contains(text),
    )
    .map(drop)
}

/// Fails when the open menu shows `selector`.
fn expect_no_item(ctx: &Ctx, selector: &str) -> Result<(), Failure> {
    ctx.open_menu()?;
    let shown = ctx
        .app()
        .find(selector, Some(MENU))?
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
    wait_item(ctx, selector, "the control of the menu to be off", |node| {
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
    let folder = LOCAL_ROOT.rsplit('/').next().unwrap_or(LOCAL_ROOT);
    let detail = ctx
        .copy
        .get("headline_folder_missing_format")?
        .replace("%@", folder);
    expect_status(
        ctx,
        "sync_state_folder_not_found_label",
        &detail,
        "folder-not-found",
    )?;
    expect_reason(ctx, &question)?;

    let title = ctx.copy.get("menubar_show_question")?.to_string();
    expect_item(ctx, MENU_STATE_ACTION, &title)?;
    ctx.click_menu_item(MENU_STATE_ACTION)?;
    let asked = wait_question(ctx, DEFAULT_PROFILE_ID, "root-missing")?;
    wait_row(ctx, &asked)?;
    ctx.shot("the-question-in-the-window")
}

fn sign_in(ctx: &mut Ctx) -> Result<(), Failure> {
    let result = sign_in_steps(ctx);
    let _ = ctx.guest.sh("pkill -x Safari");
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
    let detail = ctx.copy.get("sign_in_required_detail")?.to_string();
    ensure!(
        banner.body == detail,
        "the banner must say \"{detail}\", not \"{}\"",
        banner.body
    );
    // The app has the client of Google Drive from its next start on.
    ctx.restart_app()?;
    let state = ctx
        .copy
        .get("headline_sign_in_format")?
        .replace("%@", "Google Drive");
    expect_state(ctx, &state, &detail, "sign-in")?;
    let title = ctx.copy.get("sign_in_with_google")?.to_string();
    expect_item(ctx, MENU_STATE_ACTION, &title)?;
    ctx.app().click(MENU_STATE_ACTION, Some(MENU))?;
    // The browser closes the menu when it comes.
    wait_for_the_front(ctx, SAFARI)?;
    ctx.app().wait_gone(MENU, None)?;
    let running = sign_in_processes(ctx, None)?;
    ensure!(
        running.len() == 1,
        "the button of the menu started {} sign-ins, not one",
        running.len()
    );
    let detail = ctx.copy.get("sign_in_waiting_for_browser")?.to_string();
    expect_state(ctx, &state, &detail, "the-menu-waits-for-the-browser").map(drop)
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
    let detail = ctx
        .copy
        .get("sync_state_files_cannot_sync_detail")?
        .to_string();
    expect_status(
        ctx,
        "sync_state_files_cannot_sync_label_one",
        &detail,
        "one-file-cannot-sync",
    )?;
    expect_reason(ctx, &format!("closed.txt: {reason}"))?;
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
    // The daemon counts the file first, and then the app tells it.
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
    let detail = ctx.copy.get("sync_state_paused_detail")?.to_string();
    expect_status(ctx, "sync_state_paused_label", &detail, "paused")?;
    expect_reason(ctx, &daemon_reason(ctx)?)?;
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

/// Waits until the switch of Start at login on the open page of Settings is
/// on or off.
fn expect_switch(ctx: &Ctx, on: bool) -> Result<(), Failure> {
    ctx.app()
        .wait(
            SETTINGS_AUTO_LAUNCH,
            Some(MAIN_WINDOW),
            STATUS_TIMEOUT,
            &format!("the switch to be {}", if on { "on" } else { "off" }),
            |node| node.is_on() == on,
        )
        .map(drop)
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
    ctx.open_settings(SettingsPage::First)?;
    expect_switch(ctx, true)?;
    ctx.shot("on")?;

    for on in [false, true] {
        ctx.app().click(SETTINGS_AUTO_LAUNCH, Some(MAIN_WINDOW))?;
        expect_setting(ctx, if on { "true" } else { "false" })?;
        expect_switch(ctx, on)?;
    }

    // The setting of a terminal is the same one.
    ctx.vapor_ok("config set autoLaunch false")?;
    expect_switch(ctx, false)?;
    ctx.shot("off")
}

fn start_at_login_off(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.open_settings(SettingsPage::First)?;
    expect_switch(ctx, true)?;
    ctx.app().click(SETTINGS_AUTO_LAUNCH, Some(MAIN_WINDOW))?;
    wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
        !ctx.process_runs("vapord")
    })?;
    ctx.wait_text(
        NOTICE_START_AT_LOGIN_OFF,
        Some(MAIN_WINDOW),
        "start_at_login_off_hint",
        STATUS_TIMEOUT,
    )?;
    ctx.shot("settings")?;
    let detail = ctx
        .copy
        .get("sync_state_stopped_start_at_login_off_detail")?
        .to_string();
    let title = ctx.copy.get("menubar_start_sync")?.to_string();
    expect_status(ctx, "sync_state_stopped_label", &detail, "stopped")?;
    expect_item(ctx, MENU_STATE_ACTION, &title)?;
    ctx.close_menu()?;

    ctx.restart_app()?;
    expect_status(ctx, "sync_state_stopped_label", &detail, "after-a-start")?;
    hold_for(
        Duration::from_secs(5),
        "no daemon runs while the setting is off",
        || !ctx.process_runs("vapord"),
    )?;

    ctx.open_main_window()?;
    for (selector, key) in [
        (OVERVIEW_STATUS, "sync_state_stopped_label"),
        (
            OVERVIEW_STATUS_DETAIL,
            "sync_state_stopped_start_at_login_off_detail",
        ),
        (OVERVIEW_ACTION, "home_turn_on"),
    ] {
        ctx.wait_text(selector, Some(MAIN_WINDOW), key, STATUS_TIMEOUT)?;
    }
    ctx.shot("home")?;

    ctx.click_menu_item(MENU_STATE_ACTION)?;
    expect_setting(ctx, "true")?;
    wait_until(PROCESS_TIMEOUT, "the daemon to run again", || {
        ctx.job_runs(DAEMON_LABEL)
    })?;
    wait_run_state(ctx, "running")?;
    ctx.settings_page(SettingsPage::First)?;
    expect_switch(ctx, true)?;
    wait_until(STATUS_TIMEOUT, "the menu to offer no action", || {
        expect_no_item(ctx, MENU_STATE_ACTION).is_ok()
    })?;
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
    expect_notice(ctx, &title, &lead)?;
    expect_status(ctx, "sync_state_idle_label", "", "restart-needed")?;

    ctx.click_menu_item(MENU_NOTICE)?;
    wait_until(
        PROCESS_TIMEOUT,
        "another process of the daemon to run",
        || daemon_process(ctx).is_some_and(|now| now != before),
    )?;
    wait_run_state(ctx, "running")?;
    // The state is the same before the restart, so the notice says when
    // the app has read the new daemon.
    wait_until(
        STATUS_TIMEOUT,
        "the notice of the restart to go away",
        || expect_no_item(ctx, MENU_NOTICE).is_ok(),
    )?;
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

fn restart_from_help(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    expect_no_item(ctx, MENU_NOTICE)?;
    ctx.close_menu()?;
    ctx.open_settings(SettingsPage::Help)?;
    let title = ctx.copy.get("restart_button")?.to_string();
    // It stands at the end of a page that scrolls.
    ctx.reveal(DIAGNOSTICS_RESTART)?;
    ctx.app().wait(
        DIAGNOSTICS_RESTART,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("Help to offer \"{title}\""),
        |node| node.text() == title && node.is_enabled(),
    )?;
    ctx.shot("help")?;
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

fn profile_off_is_paused(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.vapor_ok(&format!("profiles disable {DEFAULT_PROFILE_ID}"))?;
    wait_run_state(ctx, "unconfigured")?;
    let detail = ctx.copy.get("sync_state_paused_detail")?.to_string();
    expect_status(ctx, "sync_state_paused_label", &detail, "paused")?;
    expect_no_item(ctx, MENU_PAUSE)?;
    ctx.click_menu_item(MENU_RESUME)?;
    wait_run_state(ctx, "running")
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

fn state_opens_home(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    for step in ["with-no-window", "with-settings-behind"] {
        // Another app is in front, as it is when a person works, and the
        // second time it covers the window.
        finder_to_the_front(ctx)?;
        ctx.click_menu_item(MENU_STATUS)?;
        ctx.wait_text(
            OVERVIEW_STATUS,
            Some(MAIN_WINDOW),
            "sync_state_idle_label",
            STATUS_TIMEOUT,
        )?;
        wait_until(
            STATUS_TIMEOUT,
            "the window to be in front of the other apps",
            || in_front(ctx, "Vapor"),
        )?;
        ensure!(
            main_window_count(ctx)? == 1,
            "a click on the state must leave one window"
        );
        ctx.shot(step)?;
        ctx.settings_page(SettingsPage::First)?;
    }
    Ok(())
}

/// The orb of one profile in the menu.
fn menu_profile(id: &str) -> String {
    format!("id=menu.profile.{id}")
}

/// Waits until the menu offers the pause of a profile, or the end of it.
fn expect_pause_of(ctx: &Ctx, selector: &str, key: &str, name: &str) -> Result<(), Failure> {
    let title = ctx.copy.get(key)?.replace("%@", name);
    expect_item(ctx, selector, &title)
}

fn two_profiles(ctx: &mut Ctx) -> Result<(), Failure> {
    add_two_profiles(ctx)?;
    ctx.open_main_window()?;
    wait_switcher(ctx, WORK.1)?;
    ctx.open_menu()?;
    for (id, name) in [WORK, HOME] {
        wait_item(
            ctx,
            &menu_profile(id),
            &format!("the menu to show the profile \"{name}\""),
            |node| node.text().contains(name),
        )?;
    }
    // It opens on the profile of the window. The other one is one click
    // away, and the window stays on its own.
    expect_pause_of(ctx, MENU_PAUSE, "home_pause_format", WORK.1)?;
    ctx.app().click(&menu_profile(HOME.0), Some(MENU))?;
    expect_pause_of(ctx, MENU_PAUSE, "home_pause_format", HOME.1)?;
    wait_switcher(ctx, WORK.1)?;
    ctx.shot("the-other-profile")?;

    ctx.app().click(MENU_PAUSE, Some(MENU))?;
    wait_profile_state(ctx, HOME.0, "paused")?;
    ensure!(
        profile_state(ctx, WORK.0).as_deref() == Some("running"),
        "the pause of one profile in the menu held the other one"
    );
    ctx.open_menu()?;
    expect_status(ctx, "sync_state_idle_label", "", "work-is-not-paused")?;
    ctx.app().click(&menu_profile(HOME.0), Some(MENU))?;
    expect_status(ctx, "sync_state_paused_label", "", "home-is-paused")?;
    expect_pause_of(ctx, MENU_RESUME, "home_resume_format", HOME.1)?;

    // A click on the state opens the window on the profile of the menu.
    ctx.click_menu_item(MENU_STATUS)?;
    wait_switcher(ctx, HOME.1)?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "sync_state_paused_label",
        STATUS_TIMEOUT,
    )?;
    ctx.shot("the-state-in-the-window")?;
    ctx.click_menu_item(MENU_RESUME)?;
    wait_profile_state(ctx, HOME.0, "running")?;

    // A profile that needs the user comes first, whatever the window shows.
    ctx.vapor_ok(&format!("profiles set {} --mode pull-only", WORK.0))?;
    wait_switcher(ctx, HOME.1)?;
    wait_until(
        STATUS_TIMEOUT,
        "the menu to open on the profile that needs the user",
        || {
            ctx.close_menu().is_ok()
                && ctx.open_menu().is_ok()
                && ctx
                    .app()
                    .find(MENU_STATE_ACTION, Some(MENU))
                    .is_ok_and(|node| node.is_some())
        },
    )?;
    expect_status(ctx, "headline_needs_you", "", "work-needs-the-user")?;
    ctx.click_menu_item(MENU_STATE_ACTION)?;
    wait_switcher(ctx, WORK.1)?;
    let asked = wait_question(ctx, WORK.0, "one-way-mode")?;
    wait_row(ctx, &asked)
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
    let reason = wait_item(
        ctx,
        MENU_FAILURE,
        &format!("the menu to say \"{lead}…\""),
        |node| node.text().contains(&lead) && !node.text().ends_with(&lead),
    )?;
    ctx.note(format!("the menu says: {}", reason.text()));
    // The reason came while the menu was open, or before. The menu has
    // room for it in both cases.
    let menu = ctx.app().wait_for(MENU, None)?;
    let (Some([_, top, _, height]), Some([_, y, _, line])) = (menu.frame, reason.frame) else {
        return Err(Failure::new("the menu or its reason has no size"));
    };
    ensure!(
        line > 0 && y >= top && y + line <= top + height,
        "the reason at {y} with a height of {line} is not inside the menu at {top} with {height}"
    );
    expect_item(ctx, MENU_PAUSE, ctx.copy.get("menubar_pause")?)?;
    ctx.shot("pause-failed")?;
    ctx.close_menu()
}
