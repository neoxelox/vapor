//! The setup of a profile in the app: the window that the first start
//! opens by itself, each of its steps, what it writes and when, and the
//! same window for a profile that is added later. Nothing exists on
//! the Mac before Start.

use std::fs;
use std::time::Duration;

use serde_json::Value;
use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::env;
use vapor_shared::constants::folders;
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;
use vapor_shared::constants::service::{DAEMON_LABEL, SUPERVISOR_LABEL};

use super::keychain::{FAKE_CLIENT_ID, FAKE_CLIENT_SECRET};
use super::menu::{expect_item, expect_status};
use super::sign_in::{GOOGLE, SAFARI, google, wait_for_the_front};
use super::window::{wait_profile_state, wait_switcher};
use crate::scenario::{
    APP_BUNDLE_ID, CLI_PATH, CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, MENU_QUIT,
    MENU_STATE_ACTION, PROCESS_TIMEOUT, READ_TIMEOUT, SETUP_CANCEL, SETUP_WINDOW, STATUS_TIMEOUT,
    Scenario, Start,
};
use crate::ui::{self, Node};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V116",
            name: "setup-opens-at-first-start",
            proves: "the first start of an install with no profile opens the setup window in front and at the size that it keeps when the list of providers comes, the menu says Welcome to Vapor and offers Set Up Vapor…, nothing is registered or written before Start, and after a Cancel the next start opens no window and the menu opens the setup",
            guest: GuestKind::Fresh,
            run: opens_at_first_start,
        },
        Scenario {
            id: "V117",
            name: "setup-filesystem",
            proves: "the setup of a filesystem profile with the suggested folders writes nothing until Start, and Start makes the two folders, registers both jobs and the login item, has a switch for the speed of the first sync, on at first, whose answer is no setting, opens the main window, and syncs a file",
            guest: GuestKind::Fresh,
            run: filesystem,
        },
        Scenario {
            id: "V118",
            name: "setup-google",
            proves: "the setup of a Google Drive profile signs in through the browser and comes back to the window, the cloud step says that Google Drive cannot be reached and keeps /Vapor, and Start writes the profile",
            guest: GuestKind::Fresh,
            run: google_drive,
        },
        Scenario {
            id: "V119",
            name: "setup-goes-on-at-the-folders",
            proves: "after a sign-in and a quit at the folder step, Set Up Vapor… opens at that step with Google Drive and the sign-in kept",
            guest: GuestKind::Fresh,
            run: goes_on_at_the_folders,
        },
        Scenario {
            id: "V120",
            name: "setup-sign-in-refused",
            proves: "a sign-in that the user refuses in the browser says so on the sign-in step and offers no Continue, and after a second sign-in that the user accepts Continue goes on to the local folder",
            guest: GuestKind::Fresh,
            run: sign_in_refused,
        },
        Scenario {
            id: "V121",
            name: "setup-local-folder-panel",
            proves: "Choose… on the local step opens the folder panel of macOS, Cancel there keeps the path, and a folder chosen in the panel is the path, which the step says exists",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: local_folder_panel,
        },
        Scenario {
            id: "V122",
            name: "setup-folder-problems",
            proves: "a typed path to a file shows its problem on the local step, and a local folder inside the cloud folder shows the problem of the pair on the cloud step, each with Continue off, and on the way back the local step keeps the answer of its own check with Continue on",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: folder_problems,
        },
        Scenario {
            id: "V158",
            name: "setup-mirror-needs-its-folder",
            proves: "a local folder that does not exist shows as a problem on the cloud step once push-only is chosen under Advanced, with Continue off; the local step then says that the folder does not exist, and a folder that exists turns Continue on; no folder is made and the cloud folder keeps its file; once the user makes the missing folder, Try Again on the cloud step turns Continue on",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: mirror_needs_its_folder,
        },
        Scenario {
            id: "V124",
            name: "setup-one-way-cancel",
            proves: "pull-only under Advanced asks its warning after Start, Enable Pull Only after its Cancel shows the warning again, and Cancel there then Use Two-Way gives a profile that syncs two-way",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: one_way_cancel,
        },
        Scenario {
            id: "V125",
            name: "setup-one-way-enable",
            proves: "pull-only under Advanced asks its warning after Start, and Enable there gives a profile that runs pull-only",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: one_way_enable,
        },
        Scenario {
            id: "V126",
            name: "add-profile",
            proves: "Add Profile… in the switcher asks a name, says that a local folder of another profile also syncs with it, and adds a profile that runs next to the first with no restart of the daemon",
            guest: GuestKind::Shared(Start::Profile),
            run: add_profile,
        },
        Scenario {
            id: "V127",
            name: "add-profile-cancel",
            proves: "Cancel of Add Profile… at the cloud step leaves no profile and no folder",
            guest: GuestKind::Shared(Start::Profile),
            run: add_profile_cancel,
        },
    ]
}

const TITLE: &str = "id=setup.title";
const MESSAGE: &str = "id=setup.message";
const GO_ON: &str = "id=setup.continue";
const BACK: &str = "id=setup.back";
const NAME: &str = "id=setup.name";
const SIGN_IN: &str = "id=setup.sign-in";
const SIGN_IN_STATE: &str = "id=setup.sign-in-state";
pub(super) const LOCAL_PATH: &str = "id=setup.local-path";
const CHOOSE_LOCAL: &str = "id=setup.choose-local";
pub(super) const LOCAL_RESULT: &str = "id=setup.local-result";
const CHECK_CLOUD_AGAIN: &str = "id=setup.check-cloud-again";
pub(super) const CLOUD_PATH: &str = "id=setup.cloud-path";
pub(super) const CLOUD_RESULT: &str = "id=setup.cloud-result";
pub(super) const ADVANCED: &str = "id=setup.advanced";
const SUMMARY_MODE: &str = "id=setup.summary-mode";
const START_AT_LOGIN: &str = "id=setup.start-at-login";
const FAST_FIRST_SYNC: &str = "id=setup.fast-first-sync";
const SETUP_LANGUAGE: &str = "id=setup.language";
const USE_TWO_WAY: &str = "id=setup.use-two-way";
/// The two buttons of the warning of a one-way mode. Their text is the
/// description of the button, not its title.
const ONE_WAY_ENABLE: &str = "id=setup.one-way-enable";
const ONE_WAY_ENABLE_AGAIN: &str = "id=setup.one-way-enable-again";
const ONE_WAY_CANCEL: &str = "id=setup.one-way-cancel";
pub(super) const FOLDERS_MESSAGE: &str = "id=folders.message";
const SWITCHER: &str = "id=sidebar.profile-switcher";
const ADD_PROFILE: &str = "id=sidebar.add-profile";
/// A sheet on the setup window: the folder panel of macOS, or the
/// warning of a one-way mode.
const SHEET: &str = "role=AXSheet";
/// The button of the folder panel that chooses. Its title is the text
/// of macOS, not of Vapor.
const PANEL_OPEN: &str = "title=Open";

const FILESYSTEM: &str = "filesystem";
const GDRIVE: &str = "gdrive";
const PULL_ONLY: &str = "pull-only";
const PUSH_ONLY: &str = "push-only";
const TWO_WAY: &str = "two-way";

/// How long Start takes at most: `vapor init` registers the jobs and
/// waits for the daemon.
const START_TIMEOUT: Duration = Duration::from_secs(90);

// -- The steps ---------------------------------------------------------

/// The text of `key` in the English catalog with `values` in its
/// places, in order.
pub(super) fn text(ctx: &Ctx, key: &str, values: &[&str]) -> Result<String, Failure> {
    let mut text = ctx.copy.get(key)?.to_string();
    for value in values {
        let place = ["%@", "%lld"]
            .iter()
            .filter_map(|mark| text.find(mark).map(|at| (at, mark.len())))
            .min();
        let Some((at, length)) = place else {
            return Err(Failure::new(format!(
                "`{key}` has no place for a value: {text}"
            )));
        };
        text.replace_range(at..at + length, value);
    }
    Ok(text)
}

/// Waits until a control of the setup window shows exactly `expected`.
pub(super) fn wait_shows(ctx: &Ctx, selector: &str, expected: &str) -> Result<Node, Failure> {
    ctx.app().wait(
        selector,
        Some(SETUP_WINDOW),
        READ_TIMEOUT,
        &format!("`{selector}` to show \"{expected}\""),
        |node| node.text() == expected,
    )
}

/// Waits until the window shows the step with the title of `key`, whole on
/// the screen.
pub(super) fn wait_step(ctx: &Ctx, key: &str, values: &[&str]) -> Result<(), Failure> {
    wait_shows(ctx, TITLE, &text(ctx, key, values)?)?;
    ctx.stands_on_the_screen(SETUP_WINDOW)
}

/// The same for a text about Google Drive.
pub(super) fn wait_step_of_drive(ctx: &Ctx, key: &str) -> Result<(), Failure> {
    let copy = ctx.copy.of_drive();
    wait_shows(ctx, TITLE, copy.get(key)?)?;
    ctx.stands_on_the_screen(SETUP_WINDOW)
}

pub(super) fn go_on(ctx: &Ctx) -> Result<(), Failure> {
    ctx.app().click(GO_ON, Some(SETUP_WINDOW)).map(drop)
}

/// Fails unless Continue is there with `enabled`.
pub(super) fn expect_go_on(ctx: &Ctx, enabled: bool) -> Result<(), Failure> {
    let node = ctx.app().wait_for(GO_ON, Some(SETUP_WINDOW))?;
    ensure!(
        node.is_enabled() == enabled,
        "Continue is {}",
        if enabled { "off" } else { "on" }
    );
    Ok(())
}

/// Waits for the setup window, which the app opened.
pub(super) fn wait_window(ctx: &Ctx) -> Result<Node, Failure> {
    ctx.app().wait(
        SETUP_WINDOW,
        None,
        PROCESS_TIMEOUT,
        "the setup window to open",
        Node::is_on_screen,
    )
}

/// Opens the setup from the menu, as on an install with no profile.
pub(super) fn open_from_the_menu(ctx: &Ctx) -> Result<(), Failure> {
    ctx.click_menu_item(MENU_STATE_ACTION)?;
    wait_window(ctx).map(drop)
}

fn provider_card(provider: &str) -> String {
    format!("id=setup.provider.{provider}")
}

/// Chooses a provider and goes on. The title of the step depends on what
/// the setup is for.
fn choose_provider(ctx: &Ctx, provider: &str) -> Result<(), Failure> {
    let card = provider_card(provider);
    ctx.app().wait_for(&card, Some(SETUP_WINDOW))?;
    ctx.app().click(&card, Some(SETUP_WINDOW))?;
    go_on(ctx)
}

/// Shows the modes in the place of the folder, chooses one, and goes back
/// to the folder.
fn choose_mode(ctx: &mut Ctx, mode: &str, step: &str) -> Result<(), Failure> {
    ctx.app().click(ADVANCED, Some(SETUP_WINDOW))?;
    let choice = format!("id=setup.mode.{mode}");
    ctx.app().wait_for(&choice, Some(SETUP_WINDOW))?;
    ctx.app().click(&choice, Some(SETUP_WINDOW))?;
    ctx.shot(step)?;
    ctx.app().click(ADVANCED, Some(SETUP_WINDOW))?;
    ctx.app().wait_gone(&choice, Some(SETUP_WINDOW))
}

/// Before the sign-in the step has one thing to do, and no Continue.
fn expect_no_go_on(ctx: &Ctx) -> Result<(), Failure> {
    ensure!(
        ctx.app().lacks(GO_ON, Some(SETUP_WINDOW)),
        "the sign-in step offers Continue before the sign-in"
    );
    Ok(())
}

/// The home folder of the user of the guest.
pub(super) fn home(ctx: &Ctx) -> Result<String, Failure> {
    ctx.guest.sh_ok("printf %s \"$HOME\"")
}

/// Types a path into a field of the setup, and waits for the result
/// line under it to say `result`.
pub(super) fn set_folder(
    ctx: &Ctx,
    field: &str,
    path: &str,
    result_field: &str,
    result: &str,
) -> Result<(), Failure> {
    ctx.app().set_text(field, Some(SETUP_WINDOW), path)?;
    wait_shows(ctx, result_field, result).map(drop)
}

/// The line under a folder that Start makes, and under one that is there.
/// The field next to it has the path.
pub(super) fn is_new(ctx: &Ctx) -> Result<String, Failure> {
    text(ctx, "setup_folder_new", &[])
}

pub(super) fn exists(ctx: &Ctx) -> Result<String, Failure> {
    text(ctx, "setup_folder_exists", &[])
}

/// Nothing of Vapor is registered or written: no job, no login item,
/// no `vapor.json`, and no folder of the suggestion.
fn nothing_set_up(ctx: &Ctx) -> Result<(), Failure> {
    for label in [DAEMON_LABEL, SUPERVISOR_LABEL] {
        ensure!(
            !ctx.guest
                .succeeds(&format!("test -e ~/Library/LaunchAgents/{label}.plist"))
                && !ctx.job_loaded(label),
            "the job {label} is there before Start"
        );
    }
    for path in ["~/.vapor/vapor.json", "~/Vapor", "~/cloud/Vapor"] {
        ensure!(
            !ctx.guest.succeeds(&format!("test -e {path}")),
            "{path} is there before Start"
        );
    }
    ensure!(
        !ctx.login_item_registered(),
        "the login item is there before Start"
    );
    Ok(())
}

/// Presses Start, or Add Profile, and waits until the setup window
/// went and the main window shows.
pub(super) fn start(ctx: &Ctx) -> Result<(), Failure> {
    go_on(ctx)?;
    wait_until(
        START_TIMEOUT,
        "the setup window to close after Start",
        || ctx.app().lacks(SETUP_WINDOW, None),
    )?;
    ctx.app()
        .wait(
            MAIN_WINDOW,
            None,
            PROCESS_TIMEOUT,
            "the main window to open after Start",
            Node::is_on_screen,
        )
        .map(drop)
}

/// The profiles that `vapor profiles list --json` names.
pub(super) fn profiles(ctx: &Ctx) -> Result<Vec<Value>, Failure> {
    let list: Value = serde_json::from_str(&ctx.vapor_ok("profiles list --json")?)?;
    Ok(list["profiles"].as_array().cloned().unwrap_or_default())
}

/// A file made on one side reaches the other one.
pub(super) fn syncs(ctx: &Ctx, from: &str, to: &str, file: &str) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!("printf 'setup\\n' > \"{from}/{file}\""))?;
    wait_until(STATUS_TIMEOUT, &format!("{file} to reach {to}"), || {
        ctx.guest.succeeds(&format!("test -f \"{to}/{file}\""))
    })
}

/// Makes the stand-in for Google answer in the guest, and gives the app
/// that starts next a client of Google Drive.
pub(super) fn stand_in_for_google(ctx: &Ctx) -> Result<(), Failure> {
    fs::write(ctx.dir().join("google.py"), GOOGLE)?;
    ctx.guest.sh_ok(&format!(
        "launchctl setenv {} {FAKE_CLIENT_ID} && launchctl setenv {} {FAKE_CLIENT_SECRET}",
        env::VAPOR_GDRIVE_CLIENT_ID,
        env::VAPOR_GDRIVE_CLIENT_SECRET
    ))?;
    google(ctx, "start")
}

/// Presses Sign In, waits for the browser, and lets the person answer.
fn sign_in(ctx: &mut Ctx, answer: &str) -> Result<(), Failure> {
    ctx.app().click(SIGN_IN, Some(SETUP_WINDOW))?;
    wait_for_the_front(ctx, SAFARI)?;
    wait_shows(
        ctx,
        SIGN_IN_STATE,
        &text(ctx, "sign_in_waiting_for_browser", &[])?,
    )?;
    ctx.shot("the-browser-asks")?;
    google(ctx, answer)
}

/// The Google Drive steps up to a sign-in that is stored, with the
/// window back in front of the browser.
fn signed_in_to_google(ctx: &mut Ctx) -> Result<(), Failure> {
    choose_provider(ctx, GDRIVE)?;
    accept_in_the_browser(ctx)
}

/// The sign-in step, up to the sign-in that the browser gives.
pub(super) fn accept_in_the_browser(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_step(ctx, "headline_sign_in_format", &["Google Drive"])?;
    expect_no_go_on(ctx)?;
    sign_in(ctx, "accept")?;
    wait_for_the_front(ctx, APP_BUNDLE_ID)?;
    // The stand-in has no Drive to read the address of the account from.
    wait_shows(
        ctx,
        SIGN_IN_STATE,
        &text(ctx, "profiles_settings_signed_in_unnamed", &[])?,
    )?;
    expect_go_on(ctx, true)?;
    ctx.shot("signed-in")
}

// -- The scenarios -----------------------------------------------------

fn opens_at_first_start(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.launch_app()?;
    let first = wait_window(ctx)?.frame;
    ctx.app()
        .wait_for(&provider_card(FILESYSTEM), Some(SETUP_WINDOW))?;
    // A window that grows moves Cancel away under the pointer.
    std::thread::sleep(Duration::from_millis(500));
    let last = wait_window(ctx)?.frame;
    ensure!(
        first == last,
        "the setup window opened with the frame {first:?} and has {last:?} with its providers"
    );
    wait_for_the_front(ctx, APP_BUNDLE_ID)?;
    wait_step(ctx, "setup_welcome_title", &[])?;
    expect_go_on(ctx, false)?;
    ctx.shot("first-start")?;
    nothing_set_up(ctx)?;

    expect_status(ctx, "headline_welcome", "", "menu")?;
    expect_item(ctx, MENU_STATE_ACTION, ctx.copy.get("setup_open")?)?;
    ctx.close_menu()?;
    ctx.shot_menu_bar_item("mark-not-set-up")?;

    ctx.app().click(SETUP_CANCEL, Some(SETUP_WINDOW))?;
    ctx.app().wait_gone(SETUP_WINDOW, None)?;
    nothing_set_up(ctx)?;

    ctx.click_menu_item(MENU_QUIT)?;
    wait_until(PROCESS_TIMEOUT, "the app to end", || {
        !ctx.process_runs("Vapor")
    })?;
    ctx.launch_app()?;
    hold_for(
        Duration::from_secs(5),
        "the second start opens no window",
        || ctx.app().lacks(SETUP_WINDOW, None) && ctx.main_window_absent(),
    )?;
    open_from_the_menu(ctx)?;
    wait_step(ctx, "setup_welcome_title", &[])?;
    ctx.shot("set-up-from-the-menu")?;
    nothing_set_up(ctx)
}

fn filesystem(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.launch_app()?;
    wait_window(ctx)?;
    let home = home(ctx)?;
    let (local, cloud) = (format!("{home}/Vapor"), format!("{home}/cloud/Vapor"));

    choose_provider(ctx, FILESYSTEM)?;
    wait_step(ctx, "setup_local_title", &[])?;
    wait_shows(ctx, LOCAL_PATH, &local)?;
    wait_shows(ctx, LOCAL_RESULT, &is_new(ctx)?)?;
    ctx.shot("local-folder")?;
    go_on(ctx)?;

    wait_step(ctx, "setup_cloud_title", &[])?;
    wait_shows(ctx, MESSAGE, ctx.copy.get("setup_cloud_message")?)?;
    wait_shows(ctx, CLOUD_PATH, &cloud)?;
    wait_shows(ctx, CLOUD_RESULT, &is_new(ctx)?)?;
    ctx.shot("cloud-folder")?;
    go_on(ctx)?;

    wait_step(ctx, "setup_start_title", &[])?;
    let switch = ctx.app().wait_for(START_AT_LOGIN, Some(SETUP_WINDOW))?;
    ensure!(switch.is_on(), "Start Vapor at login is off at first");
    let fast = ctx.app().wait_for(FAST_FIRST_SYNC, Some(SETUP_WINDOW))?;
    ensure!(
        fast.is_on(),
        "Full speed for the first sync is off at first"
    );
    ctx.app().wait_for(SETUP_LANGUAGE, Some(SETUP_WINDOW))?;
    ctx.shot("start")?;
    ctx.app().click(FAST_FIRST_SYNC, Some(SETUP_WINDOW))?;
    ctx.app().wait(
        FAST_FIRST_SYNC,
        Some(SETUP_WINDOW),
        READ_TIMEOUT,
        "the switch of the first sync to be off",
        |node| !node.is_on(),
    )?;
    nothing_set_up(ctx)?;

    start(ctx)?;
    ctx.wait_service_running()?;
    wait_until(PROCESS_TIMEOUT, "macOS to record the login item", || {
        ctx.login_item_registered()
    })?;
    // The daemon makes the roots at its first contact with them, the
    // cloud root on a worker after its start.
    for folder in [&local, &cloud] {
        wait_until(PROCESS_TIMEOUT, &format!("Start to make {folder}"), || {
            ctx.guest.succeeds(&format!("test -d \"{folder}\""))
        })?;
    }
    let written = ctx.guest.sh_ok("cat ~/.vapor/vapor.json")?;
    ctx.note(format!("vapor.json after Start: {}", written.trim()));
    ensure!(
        !written.to_lowercase().contains("firstsync"),
        "the answer about the first sync is no setting: {written}"
    );
    syncs(ctx, &local, &cloud, "hello.txt")?;
    ctx.shot("main-window-after-start")
}

fn google_drive(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    stand_in_for_google(ctx)?;
    ctx.launch_app()?;
    wait_window(ctx)?;
    signed_in_to_google(ctx)?;
    go_on(ctx)?;

    wait_step(ctx, "setup_local_title", &[])?;
    go_on(ctx)?;

    wait_step_of_drive(ctx, "setup_cloud_title")?;
    wait_shows(ctx, CLOUD_PATH, "/Vapor")?;
    // The guest reaches the two hosts of the sign-in only.
    ctx.app().wait(
        FOLDERS_MESSAGE,
        Some(SETUP_WINDOW),
        READ_TIMEOUT * 4,
        "the folder list to say that Google Drive cannot be reached",
        |node| {
            text(ctx, "folders_no_route_format", &["Google Drive", ""])
                .is_ok_and(|start| node.text().starts_with(&start))
        },
    )?;
    expect_go_on(ctx, true)?;
    ctx.shot("cloud-folder-with-no-route")?;
    go_on(ctx)?;

    wait_step(ctx, "setup_start_title", &[])?;
    ctx.shot("start")?;
    start(ctx)?;
    let written = profiles(ctx)?;
    ensure!(
        written.len() == 1
            && written[0]["provider"] == GDRIVE
            && written[0]["cloudRoot"] == "/Vapor",
        "Start wrote these profiles: {written:?}"
    );
    ctx.shot("main-window-after-start")
}

fn goes_on_at_the_folders(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    stand_in_for_google(ctx)?;
    ctx.launch_app()?;
    wait_window(ctx)?;
    signed_in_to_google(ctx)?;
    go_on(ctx)?;
    wait_step(ctx, "setup_local_title", &[])?;

    ctx.click_menu_item(MENU_QUIT)?;
    wait_until(PROCESS_TIMEOUT, "the app to end", || {
        !ctx.process_runs("Vapor")
    })?;
    ctx.launch_app()?;
    open_from_the_menu(ctx)?;
    wait_step(ctx, "setup_local_title", &[])?;
    ctx.shot("set-up-goes-on-at-the-folders")?;

    ctx.app().click(BACK, Some(SETUP_WINDOW))?;
    wait_step(ctx, "headline_sign_in_format", &["Google Drive"])?;
    wait_shows(
        ctx,
        SIGN_IN_STATE,
        &text(ctx, "profiles_settings_signed_in_unnamed", &[])?,
    )?;
    ctx.shot("the-sign-in-is-kept")
}

fn sign_in_refused(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    stand_in_for_google(ctx)?;
    ctx.launch_app()?;
    wait_window(ctx)?;
    choose_provider(ctx, GDRIVE)?;
    wait_step(ctx, "headline_sign_in_format", &["Google Drive"])?;

    sign_in(ctx, "deny")?;
    wait_shows(
        ctx,
        SIGN_IN_STATE,
        &text(ctx, "setup_sign_in_refused", &[])?,
    )?;
    expect_no_go_on(ctx)?;
    ctx.guest.sh_ok(&format!("open -a '{}'", "Vapor"))?;
    wait_for_the_front(ctx, APP_BUNDLE_ID)?;
    ctx.shot("refused")?;

    sign_in(ctx, "accept")?;
    wait_shows(
        ctx,
        SIGN_IN_STATE,
        &text(ctx, "profiles_settings_signed_in_unnamed", &[])?,
    )?;
    expect_go_on(ctx, true)?;
    ctx.shot("accepted")?;
    go_on(ctx)?;
    wait_step(ctx, "setup_local_title", &[])
}

fn local_folder_panel(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = home(ctx)?;
    let chosen = format!("{home}/VaporTest/chosen");
    ctx.guest.sh_ok(&format!("mkdir -p \"{chosen}\""))?;
    open_from_the_menu(ctx)?;
    choose_provider(ctx, FILESYSTEM)?;
    wait_step(ctx, "setup_local_title", &[])?;
    let suggested = format!("{home}/Vapor");
    wait_shows(ctx, LOCAL_PATH, &suggested)?;

    ctx.app().click(CHOOSE_LOCAL, Some(SETUP_WINDOW))?;
    ctx.app().wait_for(SHEET, Some(SETUP_WINDOW))?;
    ctx.shot("folder-panel")?;
    ui::press_escape(ctx.guest)?;
    ctx.app().wait_gone(SHEET, Some(SETUP_WINDOW))?;
    hold_for(Duration::from_secs(2), "Cancel keeps the path", || {
        ctx.app()
            .find(LOCAL_PATH, Some(SETUP_WINDOW))
            .is_ok_and(|node| node.is_some_and(|node| node.text() == suggested))
    })?;

    // Go to the folder by its path, and choose it.
    ctx.app().click(CHOOSE_LOCAL, Some(SETUP_WINDOW))?;
    ctx.app().wait_for(SHEET, Some(SETUP_WINDOW))?;
    ui::press_key(ctx.guest, "g", &["--command", "--shift"])?;
    ui::write_text(ctx.guest, "~/VaporTest/chosen")?;
    ui::press_return(ctx.guest)?;
    ctx.shot("folder-panel-at-the-folder")?;
    ctx.app().click(PANEL_OPEN, Some(SHEET))?;
    ctx.app().wait_gone(SHEET, Some(SETUP_WINDOW))?;
    wait_shows(ctx, LOCAL_PATH, &chosen)?;
    wait_shows(ctx, LOCAL_RESULT, &exists(ctx)?)?;
    ctx.shot("folder-chosen")?;
    ctx.app().click(SETUP_CANCEL, Some(SETUP_WINDOW)).map(drop)
}

/// What the app says about the first problem that `vapor profiles check`
/// gives for `folder` with these folders of a new filesystem profile in
/// `mode`. The app words a problem by its code.
fn problem(
    ctx: &Ctx,
    local: &str,
    cloud: Option<&str>,
    mode: &str,
    folder: &str,
) -> Result<String, Failure> {
    let mut request = serde_json::json!({
        "provider": FILESYSTEM, "local": local, "mode": mode,
    });
    if let Some(cloud) = cloud {
        request["cloud"] = cloud.into();
    }
    let output = ctx.guest.sh(&format!(
        "printf '%s' '{request}' | '{CLI_PATH}' profiles check --stdin --json"
    ))?;
    let answer: Value = serde_json::from_slice(&output.stdout)?;
    let code = answer["problems"]
        .as_array()
        .and_then(|problems| {
            problems
                .iter()
                .find(|problem| problem["folder"] == folder)?["code"]
                .as_str()
        })
        .ok_or_else(|| {
            Failure::new(format!(
                "the CLI finds no problem of the {folder} folder: {answer}"
            ))
        })?;
    let key = match code {
        folders::PROBLEM_MISSING => "setup_folder_source_missing",
        folders::PROBLEM_UNUSABLE => "setup_folder_unusable",
        folders::PROBLEM_OVERLAP => "setup_folder_overlap",
        folders::PROBLEM_SHARED => "setup_folder_taken",
        folders::REFUSAL_REFUSED => "setup_folder_refused",
        _ => {
            return Err(Failure::new(format!(
                "the app has no words for the problem `{code}`"
            )));
        }
    };
    text(ctx, key, &[])
}

fn folder_problems(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = home(ctx)?;
    let file = format!("{home}/VaporTest/a-file");
    ctx.guest
        .sh_ok(&format!("mkdir -p ~/VaporTest && touch \"{file}\""))?;
    open_from_the_menu(ctx)?;
    choose_provider(ctx, FILESYSTEM)?;
    wait_step(ctx, "setup_local_title", &[])?;

    let not_a_folder = problem(ctx, &file, None, TWO_WAY, "local")?;
    set_folder(ctx, LOCAL_PATH, &file, LOCAL_RESULT, &not_a_folder)?;
    expect_go_on(ctx, false)?;
    ctx.shot("a-file")?;

    // The local folder inside the cloud folder: only the two together
    // are a problem. The cloud step says it, and the local step keeps
    // the answer of its own check, so the way back stays open.
    let (sync, inside) = (
        format!("{home}/VaporTest/sync"),
        format!("{home}/VaporTest/sync/inside"),
    );
    set_folder(ctx, LOCAL_PATH, &inside, LOCAL_RESULT, &is_new(ctx)?)?;
    go_on(ctx)?;
    wait_step(ctx, "setup_cloud_title", &[])?;
    let overlap = problem(ctx, &inside, Some(&sync), TWO_WAY, "cloud")?;
    set_folder(ctx, CLOUD_PATH, &sync, CLOUD_RESULT, &overlap)?;
    expect_go_on(ctx, false)?;
    ctx.shot("overlap-on-the-cloud-step")?;

    ctx.app().click(BACK, Some(SETUP_WINDOW))?;
    wait_step(ctx, "setup_local_title", &[])?;
    wait_shows(ctx, LOCAL_RESULT, &is_new(ctx)?)?;
    expect_go_on(ctx, true)?;
    ctx.shot("the-local-step-on-the-way-back")?;
    ctx.app().click(SETUP_CANCEL, Some(SETUP_WINDOW)).map(drop)
}

fn mirror_needs_its_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = home(ctx)?;
    let (mistyped, local, cloud) = (
        format!("{home}/VaporTest/Photo"),
        format!("{home}/VaporTest/Photos"),
        format!("{home}/VaporTest/backup"),
    );
    ctx.guest.sh_ok(&format!(
        "mkdir -p \"{local}\" \"{cloud}\" && printf 'kept\\n' > \"{cloud}/kept.txt\""
    ))?;
    open_from_the_menu(ctx)?;
    choose_provider(ctx, FILESYSTEM)?;
    wait_step(ctx, "setup_local_title", &[])?;
    set_folder(ctx, LOCAL_PATH, &mistyped, LOCAL_RESULT, &is_new(ctx)?)?;
    go_on(ctx)?;
    wait_step(ctx, "setup_cloud_title", &[])?;
    let exists = exists(ctx)?;
    set_folder(ctx, CLOUD_PATH, &cloud, CLOUD_RESULT, &exists)?;
    expect_go_on(ctx, true)?;

    // Only the mode says that the local folder has to exist.
    choose_mode(ctx, PUSH_ONLY, "push-only-under-advanced")?;
    let missing = problem(ctx, &mistyped, Some(&cloud), PUSH_ONLY, "local")?;
    wait_shows(ctx, CLOUD_RESULT, &missing)?;
    expect_go_on(ctx, false)?;
    ctx.shot("push-only-with-no-local-folder")?;

    ctx.app().click(BACK, Some(SETUP_WINDOW))?;
    wait_step(ctx, "setup_local_title", &[])?;
    let not_made = text(ctx, "setup_folder_source_missing", &[])?;
    wait_shows(ctx, LOCAL_RESULT, &not_made)?;
    ctx.shot("the-local-step-of-push-only")?;

    set_folder(ctx, LOCAL_PATH, &local, LOCAL_RESULT, &exists)?;
    go_on(ctx)?;
    wait_step(ctx, "setup_cloud_title", &[])?;
    wait_shows(ctx, CLOUD_RESULT, &exists)?;
    expect_go_on(ctx, true)?;
    ctx.shot("push-only-with-its-folder")?;
    ensure!(
        ctx.guest.succeeds(&format!(
            "test ! -e \"{mistyped}\" && test -f \"{cloud}/kept.txt\""
        )),
        "the setup made a folder or changed the cloud folder"
    );

    // The user makes the folder that is missing, as the problem says,
    // and the same step looks again.
    ctx.app().click(BACK, Some(SETUP_WINDOW))?;
    wait_step(ctx, "setup_local_title", &[])?;
    set_folder(ctx, LOCAL_PATH, &mistyped, LOCAL_RESULT, &not_made)?;
    go_on(ctx)?;
    wait_step(ctx, "setup_cloud_title", &[])?;
    wait_shows(ctx, CLOUD_RESULT, &missing)?;
    ctx.guest.sh_ok(&format!("mkdir \"{mistyped}\""))?;
    ctx.app().click(CHECK_CLOUD_AGAIN, Some(SETUP_WINDOW))?;
    wait_shows(ctx, CLOUD_RESULT, &exists)?;
    expect_go_on(ctx, true)?;
    ctx.app().click(SETUP_CANCEL, Some(SETUP_WINDOW)).map(drop)
}

/// The steps of a filesystem profile between the folders of the shared
/// guest, with pull-only under Advanced, up to the warning after Start.
fn pull_only_up_to_the_warning(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = home(ctx)?;
    let (local, cloud) = (
        format!("{home}/{LOCAL_ROOT}"),
        format!("{home}/{CLOUD_ROOT}"),
    );
    ctx.guest.sh_ok(&format!(
        "mkdir -p \"{local}\" \"{cloud}\" && printf 'cloud\\n' > \"{cloud}/from-the-cloud.txt\""
    ))?;
    open_from_the_menu(ctx)?;
    choose_provider(ctx, FILESYSTEM)?;
    wait_step(ctx, "setup_local_title", &[])?;
    set_folder(ctx, LOCAL_PATH, &local, LOCAL_RESULT, &exists(ctx)?)?;
    go_on(ctx)?;
    wait_step(ctx, "setup_cloud_title", &[])?;
    set_folder(ctx, CLOUD_PATH, &cloud, CLOUD_RESULT, &exists(ctx)?)?;

    choose_mode(ctx, PULL_ONLY, "advanced")?;
    go_on(ctx)?;
    wait_step(ctx, "setup_start_title", &[])?;
    wait_shows(ctx, SUMMARY_MODE, ctx.copy.get("setup_start_pull_only")?)?;
    ctx.shot("start-with-pull-only")?;

    go_on(ctx)?;
    let replace = ctx.copy.get("mirror_replace")?;
    ctx.app().wait(
        ONE_WAY_ENABLE,
        Some(SHEET),
        START_TIMEOUT,
        &format!("the warning of pull-only after Start, with \"{replace}\""),
        |node| node.is_on_screen() && node.text() == replace,
    )?;
    for key in ["mirror_pull_title", "mirror_pull_detail"] {
        ctx.app().wait_says(ctx.copy.get(key)?, Some(SHEET))?;
    }
    ctx.shot("the-warning")
}

fn one_way_cancel(ctx: &mut Ctx) -> Result<(), Failure> {
    pull_only_up_to_the_warning(ctx)?;
    let cancel = ctx.app().wait_for(ONE_WAY_CANCEL, Some(SHEET))?;
    ensure!(
        cancel.text() == ctx.copy.get("cancel")?,
        "the warning has \"{}\" in place of Cancel",
        cancel.text()
    );
    ctx.app().click(ONE_WAY_CANCEL, Some(SHEET))?;
    ctx.app().wait_gone(SHEET, Some(SETUP_WINDOW))?;
    wait_step(ctx, "setup_one_way_waits_title", &[])?;
    wait_shows(ctx, MESSAGE, ctx.copy.get("setup_one_way_waits_detail")?)?;
    ctx.shot("after-cancel")?;

    // "Enable Pull Only" shows the warning again, and its Cancel keeps
    // the profile waiting.
    let mode = ctx.copy.get("mode_title_pull_only")?;
    let again = text(ctx, "mirror_enable_format", &[mode])?;
    wait_shows(ctx, ONE_WAY_ENABLE_AGAIN, &again)?;
    ctx.app().click(ONE_WAY_ENABLE_AGAIN, Some(SETUP_WINDOW))?;
    ctx.app().wait_for(ONE_WAY_CANCEL, Some(SHEET))?;
    ctx.shot("the-warning-again")?;
    ctx.app().click(ONE_WAY_CANCEL, Some(SHEET))?;
    ctx.app().wait_gone(SHEET, Some(SETUP_WINDOW))?;

    ctx.app().click(USE_TWO_WAY, Some(SETUP_WINDOW))?;
    wait_until(PROCESS_TIMEOUT, "the setup window to close", || {
        ctx.app().lacks(SETUP_WINDOW, None)
    })?;
    ctx.app().wait_for(MAIN_WINDOW, None)?;
    wait_profile_state(ctx, DEFAULT_PROFILE_ID, "running")?;
    let written = profiles(ctx)?;
    ensure!(
        written.len() == 1 && written[0]["syncMode"] == "two-way",
        "Use Two-Way left these profiles: {written:?}"
    );
    let home = home(ctx)?;
    let (local, cloud) = (
        format!("{home}/{LOCAL_ROOT}"),
        format!("{home}/{CLOUD_ROOT}"),
    );
    syncs(ctx, &local, &cloud, "from-this-mac.txt")?;
    wait_until(
        STATUS_TIMEOUT,
        "the file of the cloud folder to reach this Mac",
        || {
            ctx.guest
                .succeeds(&format!("test -f \"{local}/from-the-cloud.txt\""))
        },
    )?;
    ctx.shot("two-way")
}

fn one_way_enable(ctx: &mut Ctx) -> Result<(), Failure> {
    pull_only_up_to_the_warning(ctx)?;
    ctx.app().click(ONE_WAY_ENABLE, Some(SHEET))?;
    wait_until(PROCESS_TIMEOUT, "the setup window to close", || {
        ctx.app().lacks(SETUP_WINDOW, None)
    })?;
    ctx.app().wait_for(MAIN_WINDOW, None)?;
    wait_profile_state(ctx, DEFAULT_PROFILE_ID, "running")?;
    let written = profiles(ctx)?;
    ensure!(
        written.len() == 1 && written[0]["syncMode"] == PULL_ONLY,
        "Enable left these profiles: {written:?}"
    );
    wait_until(
        STATUS_TIMEOUT,
        "the file of the cloud folder to reach this Mac",
        || {
            ctx.guest
                .succeeds(&format!("test -f ~/{LOCAL_ROOT}/from-the-cloud.txt"))
        },
    )?;
    ctx.shot("pull-only")
}

/// Opens Add Profile… from the switcher of the main window.
pub(super) fn open_add_profile(ctx: &Ctx) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.app().click(SWITCHER, Some(MAIN_WINDOW))?;
    ctx.app().wait_for(ADD_PROFILE, Some(MAIN_WINDOW))?;
    ctx.app().click(ADD_PROFILE, Some(MAIN_WINDOW))?;
    wait_window(ctx).map(drop)
}

/// Opens Add Profile…, and names the new profile.
fn add_profile_named(ctx: &mut Ctx, name: &str) -> Result<(), Failure> {
    open_add_profile(ctx)?;
    wait_step(ctx, "setup_name_title", &[])?;
    wait_shows(
        ctx,
        NAME,
        &text(ctx, "setup_name_suggestion_format", &["2"])?,
    )?;
    ctx.shot("name")?;
    ctx.app().set_text(NAME, Some(SETUP_WINDOW), name)?;
    go_on(ctx)?;
    wait_step(ctx, "setup_provider_title", &[])?;
    choose_provider(ctx, FILESYSTEM)?;
    wait_step(ctx, "setup_local_title", &[])
}

fn add_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_profile_state(ctx, DEFAULT_PROFILE_ID, "running")?;
    let daemon = ctx.guest.sh_ok("pgrep -x vapord")?;
    let home = home(ctx)?;
    let first = profiles(ctx)?;
    // A profile with no name shows its id.
    let first_name = first[0]["name"]
        .as_str()
        .or(first[0]["id"].as_str())
        .unwrap_or_default()
        .to_string();
    add_profile_named(ctx, "Photos")?;

    let shared = format!("{home}/{LOCAL_ROOT}");
    set_folder(
        ctx,
        LOCAL_PATH,
        &shared,
        LOCAL_RESULT,
        &text(ctx, "setup_folder_shared_format", &[&first_name])?,
    )?;
    ctx.shot("also-syncs-with")?;
    go_on(ctx)?;
    wait_step(ctx, "setup_cloud_title", &[])?;
    let cloud = format!("{home}/VaporTest/photos-cloud");
    set_folder(ctx, CLOUD_PATH, &cloud, CLOUD_RESULT, &is_new(ctx)?)?;
    go_on(ctx)?;
    wait_step(ctx, "setup_start_title", &[])?;
    wait_shows(ctx, GO_ON, ctx.copy.get("setup_add")?)?;
    ctx.shot("add")?;
    start(ctx)?;

    let written = profiles(ctx)?;
    let added = written
        .iter()
        .find(|profile| profile["name"] == "Photos")
        .and_then(|profile| profile["id"].as_str())
        .ok_or_else(|| Failure::new(format!("Add Profile wrote no profile Photos: {written:?}")))?
        .to_string();
    wait_profile_state(ctx, &added, "running")?;
    wait_profile_state(ctx, DEFAULT_PROFILE_ID, "running")?;
    wait_switcher(ctx, "Photos")?;
    ensure!(
        ctx.guest.sh_ok("pgrep -x vapord")? == daemon,
        "the daemon started again for the new profile"
    );
    syncs(ctx, &shared, &cloud, "photo.txt")?;
    ctx.shot("two-profiles")
}

fn add_profile_cancel(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = home(ctx)?;
    add_profile_named(ctx, "Photos")?;
    let local = format!("{home}/VaporTest/photos-local");
    set_folder(ctx, LOCAL_PATH, &local, LOCAL_RESULT, &is_new(ctx)?)?;
    go_on(ctx)?;
    wait_step(ctx, "setup_cloud_title", &[])?;
    ctx.app().click(SETUP_CANCEL, Some(SETUP_WINDOW))?;
    ctx.app().wait_gone(SETUP_WINDOW, None)?;
    let written = profiles(ctx)?;
    ensure!(
        written.len() == 1 && written[0]["id"] == DEFAULT_PROFILE_ID,
        "Cancel left these profiles: {written:?}"
    );
    ensure!(
        !ctx.guest.succeeds(&format!("test -e \"{local}\"")),
        "Cancel left the folder {local}"
    );
    ctx.shot("after-cancel")
}
