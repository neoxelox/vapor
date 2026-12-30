//! Settings, a place in the main window: its first page, the limits, the
//! trash, and the page of a profile, where a user renames, changes, and
//! removes it. A scenario reads each change where it lands: `vapor.json`,
//! or the answers of the installed CLI.

use std::time::Duration;

use serde_json::Value;

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::config::{
    DEFAULT_KEEP_AWAKE, KEY_IDLE_BOOST, KEY_KEEP_AWAKE, KEY_PROFILES, KEY_RESOURCE_LIMITS,
    KEY_TRASH,
};
use vapor_shared::constants::profile::{DEFAULT_PROFILE_ID, DEFAULT_PROFILE_NAME};
use vapor_shared::constants::{auth, decision, env, idle_boost, resource_limits, sync_mode, trash};

use super::app::{CLOSE_BUTTON, finder_to_the_front};
use super::keychain::{FAKE_CLIENT_ID, FAKE_CLIENT_SECRET};
use super::setup::open_add_profile;
use crate::scenario::{
    CLOUD_ROOT, Ctx, DIAGNOSTICS_STATUS_DETAIL, GuestKind, LOCAL_ROOT, MAIN_WINDOW, PAGE_TITLE,
    PROCESS_TIMEOUT, PROFILE_NAME, READ_TIMEOUT, SETTINGS_AUTO_LAUNCH, SETTINGS_USE_GITIGNORE,
    SETUP_CANCEL, SETUP_WINDOW, STATUS_TIMEOUT, Scenario, SettingsPage, Start, as_paragraph,
};
use crate::scenarios::places::wait_theme;
use crate::scenarios::window::{profile_state, wait_profile_state};
use crate::ui::{self, Node};

const LANGUAGE: &str = "id=settings.language";
const APPEARANCE: &str = "id=settings.appearance";
const PROFILE_ORB: &str = "id=settings.profile-orb";
const IDLE_BOOST: &str = "id=settings.idle-boost";
const KEEP_AWAKE: &str = "id=settings.keep-awake";
const KEEP_AWAKE_DETAIL: &str = "id=settings.keep-awake.detail";
const TRANSFERS: &str = "id=settings.limit.concurrent-transfers";
const TRASH_ENABLED: &str = "id=settings.trash.enabled";
const RETENTION: &str = "id=settings.trash.retention-days";
const RETENTION_STEPPER: &str = "id=settings.trash.retention-days.stepper";
const USE_SYSTEM_TRASH: &str = "id=settings.trash.use-system";
const TRASH_OFF: &str = "id=settings.trash.off";
const PROFILE_ENABLED: &str = "id=settings.profile.enabled";
const PROFILE_DISABLED: &str = "id=settings.profile.disabled";
const MODE: &str = "id=settings.profile.mode";
const MODE_WAITS: &str = "id=settings.profile.mode-waits";
const USE_TWO_WAY: &str = "id=settings.profile.use-two-way";
const MIRROR_OVERWRITTEN: &str = "id=settings.profile.mirror-overwritten";
const MIRROR_REMOVED: &str = "id=settings.profile.mirror-removed";
pub(super) const ACCOUNT: &str = "id=settings.profile.account";
const SIGN_IN: &str = "id=settings.profile.sign-in";
const LOCAL_FOLDER: &str = "id=settings.profile.local-folder";
const CHANGE_LOCAL: &str = "id=settings.profile.local-folder.change";
const CLOUD_FOLDER: &str = "id=settings.profile.cloud-folder";
const CHANGE_CLOUD: &str = "id=settings.profile.cloud-folder.change";
pub(super) const ADD_PROFILE: &str = "id=settings.profiles.add";
const REMOVE_PROFILE: &str = "id=settings.profile.remove";
const REMOVED: &str = "id=settings.profile.removed";
/// What Settings asks, which macOS puts over the window.
pub(super) const QUESTION: &str = "role=AXSheet";
pub(super) const CONFIRM: &str = "id=settings.profile.confirm";
const ENABLE_MODE: &str = "id=settings.profile.enable-mode";
pub(super) const CANCEL: &str = "id=settings.profile.cancel";
/// The folder panel of macOS, a sheet on the window too.
const FOLDER_PANEL: &str = "role=AXSheet";
/// The button of the folder panel that chooses. Its title is the text
/// of macOS, not of Vapor.
const PANEL_OPEN: &str = "title=Open";

/// The profile of a guest that starts with one, and the name that shows
/// for it: the user gave it none.
pub(super) const DEFAULT: &str = DEFAULT_PROFILE_ID;
pub(super) const DEFAULT_NAME: &str = DEFAULT_PROFILE_NAME;
/// The second profile, which a scenario adds with the CLI.
const WORK: (&str, &str) = ("work", "Work");
const WORK_LOCAL: &str = "VaporTest/work";
const WORK_CLOUD: &str = "VaporTest/work-cloud";

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V130",
            name: "settings-pages",
            proves: "the first page of Settings lists the profile with its name, start at login, the language, and the appearance, and each other page and the page of the profile opens from it with its own controls and leads back",
            guest: GuestKind::Shared(Start::Profile),
            run: settings_pages,
        },
        Scenario {
            id: "V131",
            name: "general-limits",
            proves: "a move of a limit, a choice of transfers, and the idle switch in Performance each write their one field of resourceLimits or idleBoost in vapor.json; Automatic removes the field of transfers",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: general_limits,
        },
        Scenario {
            id: "V196",
            name: "awake-switch",
            proves: "Performance says when Vapor keeps the Mac awake; the switch is on with no keepAwake in vapor.json, shows and writes that it is off and changes no other key, and shows what a command wrote",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: awake_switch,
        },
        Scenario {
            id: "V132",
            name: "trash-settings",
            proves: "each control of the page Trash in Settings writes its field of trash in vapor.json; with the trash off the page says what that means and takes the other two controls away",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: trash_settings,
        },
        Scenario {
            id: "V133",
            name: "profile-rename",
            proves: "the first profile, which has no name, shows as Main and takes a name with an accented letter from the Name field, and vapor.json and `profiles list` have the letters as they were typed",
            guest: GuestKind::Shared(Start::Profile),
            run: profile_rename,
        },
        Scenario {
            id: "V166",
            name: "profile-orb",
            proves: "the page of a profile offers every orb, a click takes one and closes the choice, Escape closes it with no change, and the app shows the orb after its next start too",
            guest: GuestKind::Shared(Start::Profile),
            run: profile_orb,
        },
        Scenario {
            id: "V167",
            name: "appearance",
            proves: "Dark in Settings gives the open window and the setup the dark theme on a light macOS, also after the next start of the app, and Auto follows macOS again",
            guest: GuestKind::Shared(Start::Profile),
            run: appearance,
        },
        Scenario {
            id: "V134",
            name: "profile-enabled",
            proves: "the switch of a profile disables it in vapor.json, its page says what that means, and the status has no row for it; on again, the profile runs",
            guest: GuestKind::Shared(Start::Profile),
            run: profile_enabled,
        },
        Scenario {
            id: "V135",
            name: "profile-mode-cancel",
            proves: "a one-way mode asks in a sheet that says which folder is replaced and that its other files are deleted; Cancel keeps the profile waiting and its page says so; Use Two-Way ends the question and the profile runs",
            guest: GuestKind::Shared(Start::Profile),
            run: profile_mode_cancel,
        },
        Scenario {
            id: "V136",
            name: "profile-mode-enable",
            proves: "a one-way mode that the user enables answers the question of the daemon, the profile runs in that mode, and its page counts what the mirror removed",
            guest: GuestKind::Shared(Start::Profile),
            run: profile_mode_enable,
        },
        Scenario {
            id: "V137",
            name: "cloud-folder-change",
            proves: "Change… of the cloud folder takes a folder from the folder panel and says first what the daemon does with a folder that exists; Cancel writes nothing; Change writes the path, and the daemon asks about the folder in Review",
            guest: GuestKind::Shared(Start::Profile),
            run: cloud_folder_change,
        },
        Scenario {
            id: "V138",
            name: "local-folder-change",
            proves: "Change… of the folder on this Mac says first what the daemon does with another folder; Change writes the path, the daemon asks about the folder in Review, and the old folder keeps its files",
            guest: GuestKind::Shared(Start::Profile),
            run: local_folder_change,
        },
        Scenario {
            id: "V139",
            name: "profile-remove",
            proves: "Remove Profile asks first and Cancel keeps the profile; Remove takes it out of vapor.json and of the list, keeps the files of both folders, and names the trash folders that still hold files of the profile",
            guest: GuestKind::Shared(Start::Profile),
            run: profile_remove,
        },
        Scenario {
            id: "V140",
            name: "profile-removal-waits",
            proves: "a removal that cannot delete the sync state stays in the list of profiles with its name and what it waits for; once nothing is in its way, Try Again ends it, and Settings still names the profile and both folders whose files stay",
            guest: GuestKind::Shared(Start::Profile),
            run: profile_removal_waits,
        },
        Scenario {
            id: "V141",
            name: "profile-account",
            proves: "a profile whose cloud folder is on a disk shows no account; a Google Drive profile with no sign-in says so and offers Sign In; Add Profile… opens the setup, and its Cancel leaves the entry and the sign-in state of that profile as they were, with Settings in front again",
            // The app gets a client of Google Drive when it starts, and
            // no shared guest keeps it.
            guest: GuestKind::Fresh,
            run: profile_account,
        },
        Scenario {
            id: "V156",
            name: "main-window-closes-next-to-the-setup",
            proves: "with the main window and the setup open, a close of the main window leaves the setup in front of a window of Finder and Vapor in the Dock; the close of the setup, the last window, takes Vapor out of the Dock; the same again with the setup opened a second time",
            guest: GuestKind::Shared(Start::Profile),
            run: main_window_closes_next_to_the_setup,
        },
    ]
}

// -- What the scenarios read ------------------------------------------

/// One group of `vapor.json`, or `null` when the file has none.
fn group(ctx: &Ctx, key: &str) -> Result<Value, Failure> {
    let file: Value = serde_json::from_str(&ctx.guest.sh_ok("cat ~/.vapor/vapor.json")?)?;
    Ok(file[key].clone())
}

/// Waits until a group of `vapor.json` is what `expected` takes.
fn wait_group(
    ctx: &Ctx,
    key: &str,
    what: &str,
    expected: impl Fn(&Value) -> bool,
) -> Result<(), Failure> {
    wait_until(PROCESS_TIMEOUT, what, || {
        group(ctx, key).is_ok_and(|value| expected(&value))
    })
}

/// The row of a profile in `vapor profiles list --json`.
fn listed(ctx: &Ctx, id: &str) -> Result<Option<Value>, Failure> {
    let list: Value = serde_json::from_str(&ctx.vapor_ok("profiles list --json")?)?;
    Ok(list["profiles"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == id))
        .cloned())
}

/// The open question of the daemon about a one-way mode of a profile.
fn mode_question(ctx: &Ctx, id: &str) -> Result<Option<Value>, Failure> {
    let list: Value = serde_json::from_str(&ctx.vapor_ok("decisions list --json")?)?;
    Ok(list["decisions"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["profileId"] == id && row["kind"] == "one-way-mode")
        })
        .cloned())
}

fn status_has_row(ctx: &Ctx, id: &str) -> bool {
    ctx.status().is_some_and(|status| {
        status["profiles"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == id))
    })
}

// -- The window -------------------------------------------------------

/// The window of Vapor with `title` is the first window of an app on the
/// screen, and stays it. The caller opened a window of another app before
/// it, which would show a fault.
fn window_is_in_front(ctx: &Ctx, title: &str) -> Result<(), Failure> {
    let is_first = || {
        // One call of the driver that fails says nothing about a window.
        ui::windows(ctx.guest)
            .or_else(|_| ui::windows(ctx.guest))
            .unwrap_or_default()
            .into_iter()
            // Layer 0 has the windows of apps, the one in front first.
            .find(|window| window.layer == 0)
            .is_some_and(|window| window.owner == "Vapor" && window.title == title)
    };
    wait_until(
        PROCESS_TIMEOUT,
        &format!("the window \"{title}\" to be in front"),
        is_first,
    )?;
    hold_for(
        Duration::from_secs(3),
        &format!("no other window comes over \"{title}\""),
        is_first,
    )
}

/// The main window is in front, and shows the page with `title`.
pub(super) fn main_window_shows(ctx: &Ctx, title: &str) -> Result<(), Failure> {
    window_is_in_front(ctx, ctx.copy.get("app_title")?)?;
    ctx.app()
        .wait(
            PAGE_TITLE,
            Some(MAIN_WINDOW),
            READ_TIMEOUT,
            &format!("the main window to show the page \"{title}\""),
            |node| node.is_on_screen() && node.text() == title,
        )
        .map(drop)
}

/// Whether the app is in the Dock, as macOS has it.
fn is_in_the_dock(ctx: &Ctx) -> Result<bool, Failure> {
    let said = ctx.guest.sh_ok(
        "lsappinfo info -only ApplicationType \"$(lsappinfo find bundleid=sh.arn.vapor)\"",
    )?;
    let kind = said
        .split_once("type=\"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(kind, _)| kind);
    match kind {
        Some("Foreground") => Ok(true),
        Some("UIElement") => Ok(false),
        _ => Err(Failure::new(format!(
            "macOS does not say how it shows Vapor: {said}"
        ))),
    }
}

/// The close of the main window next to the setup, two times: the setup
/// opens again for the second one.
fn main_window_closes_next_to_the_setup(ctx: &mut Ctx) -> Result<(), Failure> {
    let setup = ctx.copy.get("setup_add_window_title")?.to_string();
    for step in ["first", "again"] {
        finder_to_the_front(ctx)?;
        open_add_profile(ctx)?;
        ensure!(is_in_the_dock(ctx)?, "{step}: Vapor is not in the Dock");
        ctx.app().press(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
        ctx.app().wait_gone(MAIN_WINDOW, None)?;
        window_is_in_front(ctx, &setup)?;
        ensure!(
            is_in_the_dock(ctx)?,
            "{step}: Vapor left the Dock with the setup open"
        );
        ctx.shot(step)?;
        ctx.app().press(CLOSE_BUTTON, Some(SETUP_WINDOW))?;
        wait_until(
            PROCESS_TIMEOUT,
            "the last window that closes to take Vapor out of the Dock",
            || is_in_the_dock(ctx).is_ok_and(|is_in| !is_in),
        )?;
    }
    Ok(())
}

pub(super) fn profile_row(id: &str) -> String {
    format!("id=settings.profiles.row.{id}")
}

/// Opens the page of a profile and waits until it has its name.
fn select_profile(ctx: &Ctx, (id, name): (&str, &str)) -> Result<(), Failure> {
    ctx.profile_page(id)?;
    ctx.app()
        .wait(
            PROFILE_NAME,
            None,
            READ_TIMEOUT,
            &format!("the page to show the profile \"{name}\""),
            |node| node.text() == name,
        )
        .map(drop)
}

/// Adds the second profile with the CLI and waits until it runs and
/// Settings, which is open at its first page, lists it.
fn add_work(ctx: &Ctx) -> Result<(), Failure> {
    let (id, name) = WORK;
    ctx.vapor_ok(&format!(
        "profiles add --id {id} --name {name} --provider filesystem \
         --local \"$HOME/{WORK_LOCAL}\" --cloud \"$HOME/{WORK_CLOUD}\""
    ))?;
    wait_profile_state(ctx, id, "running")?;
    ctx.app()
        .wait(
            &profile_row(id),
            None,
            STATUS_TIMEOUT,
            &format!("Settings to list the profile `{id}`"),
            Node::is_on_screen,
        )
        .map(drop)
}

/// Clicks the arrow up of a stepper.
fn step_up(ctx: &Ctx, stepper: &str) -> Result<(), Failure> {
    ctx.app()
        .click("subrole=AXIncrementArrow", Some(stepper))
        .map(drop)
}

/// Opens a menu of choices and chooses the item with `title`.
pub fn choose(ctx: &Ctx, picker: &str, title: &str) -> Result<(), Failure> {
    let item = format!("title={title}");
    ctx.app().open_menu(picker)?;
    ctx.app().wait(
        &item,
        Some(picker),
        READ_TIMEOUT,
        &format!("the menu of `{picker}` to list \"{title}\""),
        Node::is_on_screen,
    )?;
    ctx.app().click(&item, Some(picker))?;
    ctx.app().wait(
        picker,
        None,
        READ_TIMEOUT,
        &format!("`{picker}` to show \"{title}\""),
        |node| node.text() == title,
    )?;
    Ok(())
}

/// Waits for the question of the page, by its title.
fn wait_question(ctx: &Ctx, title: &str) -> Result<(), Failure> {
    wait_until(READ_TIMEOUT, &format!("the question \"{title}\""), || {
        ctx.app().says(title, Some(QUESTION))
    })
}

/// Waits for a button with `title`.
fn wait_button(ctx: &Ctx, button: &str, inside: Option<&str>, title: &str) -> Result<(), Failure> {
    ctx.app()
        .wait(
            button,
            inside,
            READ_TIMEOUT,
            &format!("`{button}` to be named \"{title}\""),
            |node| node.text() == title,
        )
        .map(drop)
}

fn answer(ctx: &Ctx, button: &str) -> Result<(), Failure> {
    ctx.app().click(button, Some(QUESTION))?;
    ctx.app().wait_gone(QUESTION, None)
}

/// A text of the catalog with its `%@` filled in order.
fn format(ctx: &Ctx, key: &str, values: &[&str]) -> Result<String, Failure> {
    let mut text = ctx.copy.get(key)?.to_string();
    for value in values {
        text = text.replacen("%@", value, 1);
    }
    Ok(text)
}

/// The home folder of the user of the guest.
fn home(ctx: &Ctx) -> Result<String, Failure> {
    ctx.guest.sh_ok("printf %s \"$HOME\"")
}

/// Whether the daemon asks about a folder of a profile in Review.
fn root_question(ctx: &Ctx, id: &str) -> Result<bool, Failure> {
    let list: Value = serde_json::from_str(&ctx.vapor_ok("decisions list --json")?)?;
    Ok(list["decisions"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|row| row["profileId"] == id && row["kind"] == decision::KIND_ROOT_REPLACED)
    }))
}

/// Opens the folder panel of macOS with `button`, goes to `path`, and
/// chooses it. The question about the change is a sheet too, and comes as
/// the panel goes, so the caller waits for the question.
fn choose_in_panel(ctx: &mut Ctx, button: &str, path: &str) -> Result<(), Failure> {
    // The button waits for what the CLI says of the providers.
    ctx.app().wait(
        button,
        None,
        READ_TIMEOUT,
        &format!("`{button}` to be enabled"),
        Node::is_enabled,
    )?;
    ctx.app().click(button, None)?;
    ctx.app().wait_for(FOLDER_PANEL, None)?;
    ui::press_key(ctx.guest, "g", &["--command", "--shift"])?;
    ui::write_text(ctx.guest, path)?;
    ui::press_return(ctx.guest)?;
    ctx.shot("folder-panel-at-the-folder")?;
    ctx.app().click(PANEL_OPEN, Some(FOLDER_PANEL)).map(drop)
}

/// Waits for the question about a folder change, with its title and its
/// words.
fn wait_folder_question(ctx: &Ctx, title: &str, words: &str) -> Result<(), Failure> {
    wait_question(ctx, title)?;
    ensure!(
        ctx.app().exists(&format!("value={words}"), Some(QUESTION)),
        "the question does not say \"{words}\""
    );
    Ok(())
}

/// The row of a profile in `vapor profiles list --json` has `value` in
/// `field`.
pub(super) fn wait_listed(ctx: &Ctx, id: &str, field: &str, value: &str) -> Result<(), Failure> {
    wait_until(
        PROCESS_TIMEOUT,
        &format!("`profiles list` to give {id} the {field} \"{value}\""),
        || {
            listed(ctx, id)
                .ok()
                .flatten()
                .is_some_and(|row| row[field] == value)
        },
    )
}

// -- The scenarios ----------------------------------------------------

fn settings_pages(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.open_settings(SettingsPage::First)?;
    ctx.app().wait_for(SETTINGS_AUTO_LAUNCH, None)?;
    ctx.app().wait_for(LANGUAGE, None)?;
    ctx.app().wait_for(APPEARANCE, None)?;
    ctx.app().wait(
        &profile_row(DEFAULT),
        None,
        READ_TIMEOUT,
        &format!("Settings to list the profile \"{DEFAULT_NAME}\""),
        |node| node.text().contains(DEFAULT_NAME),
    )?;
    ctx.shot("first-page")?;
    select_profile(ctx, (DEFAULT, DEFAULT_NAME))?;
    ctx.shot("profile")?;

    // Each page starts from the first one, so the way back is a part of
    // each step.
    for (page, control, step) in [
        (SettingsPage::Performance, IDLE_BOOST, "performance"),
        (SettingsPage::Ignored, SETTINGS_USE_GITIGNORE, "ignored"),
        (SettingsPage::Trash, TRASH_ENABLED, "trash"),
        (SettingsPage::Help, DIAGNOSTICS_STATUS_DETAIL, "help"),
    ] {
        ctx.settings_page(page)?;
        ctx.app().wait_for(control, Some(MAIN_WINDOW))?;
        ctx.shot(step)?;
    }
    ctx.settings_page(SettingsPage::First)
}

/// What a slider says, as the whole percent that it shows.
fn percent(node: &Node) -> Option<u64> {
    let text = node.text().trim_end_matches('%').trim();
    text.parse::<f64>().ok().map(|value| value.round() as u64)
}

fn general_limits(ctx: &mut Ctx) -> Result<(), Failure> {
    let cpu = resource_limits::KEY_CPU_PERCENT;
    let field = format!("id=settings.limit.{cpu}");
    ctx.open_settings(SettingsPage::Performance)?;
    let shown = ctx.app().wait_for(&field, None)?;
    let default = u64::from(resource_limits::DEFAULT_CPU_PERCENT);
    ensure!(
        percent(&shown) == Some(default),
        "the processor limit shows `{}`, the default is {default}",
        shown.text()
    );

    // A click goes to the middle of the slider, and the slider with it.
    ctx.app().click(&field, None)?;
    let moved = ctx.app().wait(
        &field,
        None,
        READ_TIMEOUT,
        "the slider to move to the click",
        |node| percent(node).is_some_and(|value| value > default),
    )?;
    let stepped = percent(&moved).unwrap_or_default();
    wait_group(
        ctx,
        KEY_RESOURCE_LIMITS,
        "the move to write the processor limit alone, as the slider shows it",
        |limits| *limits == serde_json::json!({ cpu: stepped }),
    )?;

    let transfers = resource_limits::KEY_CONCURRENT_TRANSFERS;
    choose(ctx, TRANSFERS, "4")?;
    wait_group(
        ctx,
        KEY_RESOURCE_LIMITS,
        "the choice to write the transfers at once",
        |limits| limits[transfers] == 4,
    )?;
    let automatic = ctx
        .copy
        .get("settings_limit_transfers_automatic")?
        .to_string();
    choose(ctx, TRANSFERS, &automatic)?;
    wait_group(
        ctx,
        KEY_RESOURCE_LIMITS,
        "Automatic to remove the field of transfers",
        |limits| limits.get(transfers).is_none() && limits[cpu] == stepped,
    )?;

    let toggle = ctx.app().wait_for(IDLE_BOOST, None)?;
    ensure!(
        toggle.is_on() == idle_boost::DEFAULT_ENABLED,
        "the idle switch shows {} with no idleBoost in vapor.json",
        toggle.is_on()
    );
    ctx.app().click(IDLE_BOOST, None)?;
    wait_group(
        ctx,
        KEY_IDLE_BOOST,
        "the idle switch to write idleBoost.enabled",
        |group| {
            *group == serde_json::json!({ idle_boost::KEY_ENABLED: !idle_boost::DEFAULT_ENABLED })
        },
    )?;
    ctx.shot("limits-changed")
}

fn awake_switch(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.open_settings(SettingsPage::Performance)?;
    let toggle = ctx.app().wait_for(KEEP_AWAKE, None)?;
    ensure!(
        toggle.is_on() == DEFAULT_KEEP_AWAKE && group(ctx, KEY_KEEP_AWAKE)?.is_null(),
        "the switch shows {} with no keepAwake in vapor.json",
        toggle.is_on()
    );
    let line = ctx.app().wait_for(KEEP_AWAKE_DETAIL, None)?;
    let expected = ctx.copy.get("settings_keep_awake_detail")?;
    ensure!(line.text() == expected, "the line says `{}`", line.text());
    ctx.shot("on")?;

    let file = |ctx: &Ctx| -> Result<Value, Failure> {
        let text = ctx.guest.sh_ok("cat ~/.vapor/vapor.json")?;
        Ok(serde_json::from_str(&text)?)
    };
    let mut expected = file(ctx)?;
    expected[KEY_KEEP_AWAKE] = Value::Bool(false);
    ctx.app().click(KEEP_AWAKE, None)?;
    wait_until(
        PROCESS_TIMEOUT,
        "the switch to write keepAwake and no other key",
        || file(ctx).is_ok_and(|written| written == expected),
    )?;
    ctx.app().wait(
        KEEP_AWAKE,
        None,
        READ_TIMEOUT,
        "the switch to show that it is off",
        |node: &Node| !node.is_on(),
    )?;
    ctx.shot("off")?;
    ctx.vapor_ok("config set keepAwake true")?;
    ctx.settings_page(SettingsPage::First)?;
    ctx.settings_page(SettingsPage::Performance)?;
    ctx.app().wait(
        KEEP_AWAKE,
        None,
        READ_TIMEOUT,
        "the switch to show what the command wrote",
        Node::is_on,
    )?;
    Ok(())
}

fn trash_settings(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.open_settings(SettingsPage::Trash)?;
    let days = ctx.app().wait_for(RETENTION, None)?;
    let default = trash::DEFAULT_RETENTION_DAYS.to_string();
    ensure!(
        days.text() == default,
        "the retention shows `{}`, the default is {default}",
        days.text()
    );
    ensure!(
        ctx.app().lacks(TRASH_OFF, None),
        "the page says that the trash is off, and it is on"
    );
    ctx.shot("defaults")?;

    step_up(ctx, RETENTION_STEPPER)?;
    let stepped = trash::DEFAULT_RETENTION_DAYS + 1;
    wait_group(ctx, KEY_TRASH, "the step to write the retention", |group| {
        *group == serde_json::json!({ trash::KEY_RETENTION_DAYS: stepped })
    })?;
    ctx.app().click(USE_SYSTEM_TRASH, None)?;
    wait_group(ctx, KEY_TRASH, "the switch to write useSystem", |group| {
        group[trash::KEY_USE_SYSTEM] == !trash::DEFAULT_USE_SYSTEM
    })?;

    ctx.app().click(TRASH_ENABLED, None)?;
    wait_group(
        ctx,
        KEY_TRASH,
        "the switch to turn the trash off",
        |group| group[trash::KEY_ENABLED] == !trash::DEFAULT_ENABLED,
    )?;
    ctx.wait_text(TRASH_OFF, None, "trash_settings_off_caption", READ_TIMEOUT)?;
    ctx.app().wait_gone(RETENTION, None)?;
    ctx.app().wait_gone(USE_SYSTEM_TRASH, None)?;
    ctx.shot("trash-off")
}

fn profile_rename(ctx: &mut Ctx) -> Result<(), Failure> {
    const NAME: &str = "M\u{fa}sica de Ana";
    wait_profile_state(ctx, DEFAULT, "running")?;
    select_profile(ctx, (DEFAULT, DEFAULT_NAME))?;
    ctx.app().set_text(PROFILE_NAME, None, NAME)?;
    ui::press_return(ctx.guest)?;
    wait_listed(ctx, DEFAULT, "name", NAME)?;
    let profiles = group(ctx, KEY_PROFILES)?;
    ensure!(
        profiles
            .as_array()
            .is_some_and(|rows| rows.len() == 1 && rows[0]["name"] == NAME),
        "vapor.json has these profiles: {profiles}"
    );
    ctx.shot("renamed")
}

fn profile_enabled(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.profile_page(DEFAULT)?;
    let toggle = ctx.app().wait_for(PROFILE_ENABLED, None)?;
    ensure!(toggle.is_on(), "the switch is off for a profile that runs");
    ensure!(
        ctx.app().lacks(PROFILE_DISABLED, None),
        "the page says that a profile that runs is disabled"
    );

    ctx.app().click(PROFILE_ENABLED, None)?;
    wait_until(PROCESS_TIMEOUT, "vapor.json to disable the profile", || {
        listed(ctx, DEFAULT)
            .ok()
            .flatten()
            .is_some_and(|row| row["enabled"] == false)
    })?;
    ctx.wait_text(
        PROFILE_DISABLED,
        None,
        "profiles_settings_disabled_caption",
        READ_TIMEOUT,
    )?;
    wait_until(STATUS_TIMEOUT, "the status to drop the profile", || {
        ctx.status().is_some() && !status_has_row(ctx, DEFAULT)
    })?;
    ctx.shot("disabled")?;

    ctx.app().click(PROFILE_ENABLED, None)?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.app().wait_gone(PROFILE_DISABLED, None)?;
    ctx.shot("enabled-again")
}

fn profile_orb(ctx: &mut Ctx) -> Result<(), Failure> {
    const NAME: &str = "rose";
    let choice = format!("id=settings.orb.{NAME}");
    let rose = ctx.copy.get(&format!("orb_{NAME}"))?.to_string();
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.profile_page(DEFAULT)?;
    let first = ctx.app().wait_for(PROFILE_ORB, None)?.text().to_string();
    ensure!(
        first != rose,
        "the profile has the orb Rose before the choice"
    );

    ctx.app().click(PROFILE_ORB, None)?;
    ctx.app().wait_for(&choice, None)?;
    ctx.shot("the-orbs")?;
    ui::press_escape(ctx.guest)?;
    ctx.app().wait_gone(&choice, None)?;
    wait_orb(ctx, &first)?;

    ctx.app().click(PROFILE_ORB, None)?;
    ctx.app().click(&choice, None)?;
    ctx.app().wait_gone(&choice, None)?;
    wait_orb(ctx, &rose)?;
    ctx.shot("rose")?;

    ctx.restart_app()?;
    ctx.profile_page(DEFAULT)?;
    wait_orb(ctx, &rose)
}

fn wait_orb(ctx: &Ctx, name: &str) -> Result<(), Failure> {
    ctx.app()
        .wait(
            PROFILE_ORB,
            None,
            READ_TIMEOUT,
            &format!("the page to show the orb \"{name}\""),
            |node| node.text() == name,
        )
        .map(drop)
}

fn appearance(ctx: &mut Ctx) -> Result<(), Failure> {
    let result = dark_on_a_light_mac(ctx);
    // The guest is shared: the next scenario gets the theme that it had.
    result.and(ui::set_dark(ctx.guest, false))
}

fn dark_on_a_light_mac(ctx: &mut Ctx) -> Result<(), Failure> {
    let dark = ctx.copy.get("appearance_dark")?.to_string();
    let auto = ctx.copy.get("appearance_auto")?.to_string();
    wait_profile_state(ctx, DEFAULT, "running")?;
    wait_theme(ctx, false)?;
    ctx.open_settings(SettingsPage::First)?;
    choose(ctx, APPEARANCE, &dark)?;
    wait_theme(ctx, true)?;
    ctx.shot("dark")?;
    ctx.restart_app()?;
    wait_theme(ctx, true)?;

    ctx.open_settings(SettingsPage::First)?;
    choose(ctx, APPEARANCE, &auto)?;
    wait_theme(ctx, false)?;
    ui::set_dark(ctx.guest, true)?;
    wait_theme(ctx, true)?;
    ctx.shot("auto-on-a-dark-mac")
}

fn profile_mode_cancel(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_profile_state(ctx, DEFAULT, "running")?;
    // The mirror has something to copy, so its question is the plain one.
    ctx.guest
        .sh_ok(&format!("echo mine > ~/{LOCAL_ROOT}/mine.txt"))?;
    wait_until(STATUS_TIMEOUT, "the file to reach the cloud folder", || {
        ctx.guest
            .succeeds(&format!("test -f ~/{CLOUD_ROOT}/mine.txt"))
    })?;
    ctx.profile_page(DEFAULT)?;
    let pull_only = ctx
        .copy
        .get("profiles_settings_mode_pull_only")?
        .to_string();
    choose(ctx, MODE, &pull_only)?;
    wait_question(ctx, ctx.copy.get("mirror_pull_title")?)?;
    ensure!(
        mode_question(ctx, DEFAULT)?.is_some(),
        "the app asks, and the daemon has no question"
    );
    ctx.app()
        .wait_says(ctx.copy.get("mirror_pull_detail")?, Some(QUESTION))?;
    let replace = ctx.copy.get("mirror_replace")?.to_string();
    wait_button(ctx, CONFIRM, Some(QUESTION), &replace)?;
    ctx.shot("the-question")?;

    answer(ctx, CANCEL)?;
    let waits = ctx.copy.get("profiles_settings_mode_waits")?.to_string();
    ctx.app().wait(
        MODE_WAITS,
        None,
        READ_TIMEOUT,
        &format!("the page to say \"{waits}\""),
        |node| node.text() == waits,
    )?;
    ensure!(
        mode_question(ctx, DEFAULT)?.is_some(),
        "Cancel answered the question of the daemon"
    );
    let title = ctx.copy.get("mode_title_pull_only")?.to_string();
    let enable = format(
        ctx,
        "profiles_settings_enable_mode_format",
        &[title.as_str()],
    )?;
    wait_button(ctx, ENABLE_MODE, None, &enable)?;
    ctx.shot("waits")?;

    ctx.app().click(USE_TWO_WAY, None)?;
    wait_until(PROCESS_TIMEOUT, "the profile to be two-way again", || {
        listed(ctx, DEFAULT)
            .ok()
            .flatten()
            .is_some_and(|row| row["syncMode"] == sync_mode::TWO_WAY)
            && mode_question(ctx, DEFAULT).is_ok_and(|question| question.is_none())
    })?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.app().wait_gone(MODE_WAITS, None)?;
    ctx.shot("two-way")
}

fn profile_mode_enable(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILE: &str = "cloud-only.txt";
    wait_profile_state(ctx, DEFAULT, "running")?;
    // The yes counts for a folder with a file in it.
    ctx.guest
        .sh_ok(&format!("echo mine > ~/{LOCAL_ROOT}/mine.txt"))?;
    wait_until(STATUS_TIMEOUT, "the file to reach the cloud folder", || {
        ctx.guest
            .succeeds(&format!("test -f ~/{CLOUD_ROOT}/mine.txt"))
    })?;
    ctx.profile_page(DEFAULT)?;
    let push_only = ctx
        .copy
        .get("profiles_settings_mode_push_only")?
        .to_string();
    choose(ctx, MODE, &push_only)?;
    wait_question(ctx, ctx.copy.get("mirror_push_title")?)?;
    answer(ctx, CONFIRM)?;
    wait_until(PROCESS_TIMEOUT, "the daemon to take the answer", || {
        mode_question(ctx, DEFAULT).is_ok_and(|question| question.is_none())
    })?;
    ensure!(
        listed(ctx, DEFAULT)?.is_some_and(|row| row["syncMode"] == sync_mode::PUSH_ONLY),
        "the profile is not push-only after the confirmation"
    );
    wait_profile_state(ctx, DEFAULT, "running")?;
    let count = |key: &str, count: &str| -> Result<String, Failure> {
        Ok(ctx.copy.get(key)?.replace("%lld", count))
    };
    let removed = "profiles_settings_mirror_removed_format";
    for (counter, key) in [
        (
            MIRROR_OVERWRITTEN,
            "profiles_settings_mirror_overwritten_format",
        ),
        (MIRROR_REMOVED, removed),
    ] {
        let nothing = count(key, "0")?;
        ctx.app().wait(
            counter,
            None,
            STATUS_TIMEOUT,
            &format!("`{counter}` to count nothing yet"),
            |node| node.text() == nothing,
        )?;
    }
    let one_removed = count(removed, "1")?;
    ctx.shot("push-only")?;

    // A file in the cloud folder alone is what a push-only mirror
    // removes.
    ctx.guest
        .sh_ok(&format!("echo cloud > ~/{CLOUD_ROOT}/{FILE}"))?;
    ctx.app().wait(
        MIRROR_REMOVED,
        None,
        STATUS_TIMEOUT,
        "the page to count the file that the mirror removed",
        |node| node.text() == one_removed,
    )?;
    ensure!(
        ctx.guest
            .succeeds(&format!("test ! -e ~/{CLOUD_ROOT}/{FILE}")),
        "the page counts a removal, and the file is still in the cloud folder"
    );
    ctx.shot("a-removal-counted")
}

fn cloud_folder_change(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = home(ctx)?;
    let old = format!("{home}/{CLOUD_ROOT}");
    let new = format!("{home}/VaporTest/cloud-2");
    ctx.guest.sh_ok(&format!("mkdir -p \"{new}\""))?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.profile_page(DEFAULT)?;
    let title = ctx.copy.get("folder_change_title_cloud")?.to_string();
    let words = as_paragraph(
        &[
            ctx.copy.get("folder_change_asks")?,
            ctx.copy.get("folder_change_keeps_both")?,
        ],
        "\n",
    );

    choose_in_panel(ctx, CHANGE_CLOUD, "~/VaporTest/cloud-2")?;
    wait_folder_question(ctx, &title, &words)?;
    ctx.shot("the-question")?;
    answer(ctx, CANCEL)?;
    ensure!(
        listed(ctx, DEFAULT)?.is_some_and(|row| row["cloudRoot"] == old),
        "Cancel changed the cloud folder"
    );

    choose_in_panel(ctx, CHANGE_CLOUD, "~/VaporTest/cloud-2")?;
    wait_folder_question(ctx, &title, &words)?;
    answer(ctx, CONFIRM)?;
    wait_listed(ctx, DEFAULT, "cloudRoot", &new)?;
    ctx.app().wait(
        CLOUD_FOLDER,
        None,
        READ_TIMEOUT,
        &format!("the page to show \"{new}\""),
        |node| node.text() == new,
    )?;
    wait_until(STATUS_TIMEOUT, "the daemon to ask about the folder", || {
        root_question(ctx, DEFAULT).unwrap_or(false)
    })?;
    ctx.shot("changed")
}

fn local_folder_change(ctx: &mut Ctx) -> Result<(), Failure> {
    const KEPT: &str = "kept.txt";
    let home = home(ctx)?;
    let old = format!("{home}/{LOCAL_ROOT}");
    let new = format!("{home}/VaporTest/local-2");
    ctx.guest.sh_ok(&format!("mkdir -p \"{new}\""))?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.guest.sh_ok(&format!("echo kept > \"{old}/{KEPT}\""))?;
    ctx.profile_page(DEFAULT)?;
    let title = ctx.copy.get("folder_change_title_mac")?.to_string();
    let words = ctx.copy.get("folder_change_asks_if_other")?.to_string();

    choose_in_panel(ctx, CHANGE_LOCAL, "~/VaporTest/local-2")?;
    wait_folder_question(ctx, &title, &words)?;
    ctx.shot("the-question")?;
    answer(ctx, CONFIRM)?;
    wait_listed(ctx, DEFAULT, "localRoot", &new)?;
    ctx.app().wait(
        LOCAL_FOLDER,
        None,
        READ_TIMEOUT,
        &format!("the page to show \"{new}\""),
        |node| node.text() == new,
    )?;
    wait_until(STATUS_TIMEOUT, "the daemon to ask about the folder", || {
        root_question(ctx, DEFAULT).unwrap_or(false)
    })?;
    ensure!(
        ctx.guest.succeeds(&format!("test -e \"{old}/{KEPT}\"")),
        "the old folder lost `{KEPT}`"
    );
    ctx.shot("changed")
}

/// Writes a file in both folders of the second profile, then removes it
/// on one side so that sync puts the other copy in a trash.
fn trash_a_file(ctx: &Ctx, file: &str, remove_from: &str) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!("echo {file} > ~/{WORK_LOCAL}/{file}"))?;
    wait_until(
        STATUS_TIMEOUT,
        &format!("`{file}` to reach the cloud folder"),
        || {
            ctx.guest
                .succeeds(&format!("test -e ~/{WORK_CLOUD}/{file}"))
        },
    )?;
    ctx.guest.sh_ok(&format!("rm ~/{remove_from}/{file}"))?;
    wait_until(
        STATUS_TIMEOUT,
        &format!("sync to remove the other copy of `{file}`"),
        || {
            ctx.guest.succeeds(&format!(
                "test ! -e ~/{WORK_LOCAL}/{file} && test ! -e ~/{WORK_CLOUD}/{file}"
            ))
        },
    )
}

fn profile_remove(ctx: &mut Ctx) -> Result<(), Failure> {
    const KEPT: &str = "kept.txt";
    ctx.open_settings(SettingsPage::First)?;
    add_work(ctx)?;
    ctx.guest
        .sh_ok(&format!("echo kept > ~/{WORK_LOCAL}/{KEPT}"))?;
    wait_until(STATUS_TIMEOUT, "the file to reach the cloud folder", || {
        ctx.guest
            .succeeds(&format!("test -e ~/{WORK_CLOUD}/{KEPT}"))
    })?;
    // One file in the trash of this Mac, and one in the trash of the
    // cloud folder.
    trash_a_file(ctx, "old-notes.txt", WORK_CLOUD)?;
    trash_a_file(ctx, "old-draft.txt", WORK_LOCAL)?;

    select_profile(ctx, WORK)?;
    ctx.app().click(REMOVE_PROFILE, None)?;
    let title = format(ctx, "profiles_settings_remove_title_format", &[WORK.1])?;
    wait_question(ctx, &title)?;
    ctx.shot("the-question")?;
    answer(ctx, CANCEL)?;
    ensure!(listed(ctx, WORK.0)?.is_some(), "Cancel removed the profile");

    ctx.app().click(REMOVE_PROFILE, None)?;
    wait_question(ctx, &title)?;
    answer(ctx, CONFIRM)?;
    let removed = format(ctx, "profiles_settings_removed_format", &[WORK.1])?;
    ctx.app().wait(
        REMOVED,
        None,
        STATUS_TIMEOUT,
        &format!("Settings to say \"{removed}\""),
        |node| node.text().contains(&removed),
    )?;
    ctx.app().wait_gone(&profile_row(WORK.0), None)?;
    ensure!(
        listed(ctx, WORK.0)?.is_none(),
        "`vapor profiles list` still has the profile"
    );
    ensure!(
        group(ctx, KEY_PROFILES)?
            .as_array()
            .is_none_or(|rows| rows.iter().all(|row| row["id"] != WORK.0)),
        "vapor.json still has the profile"
    );
    for root in [WORK_LOCAL, WORK_CLOUD] {
        ensure!(
            ctx.guest.succeeds(&format!("test -e ~/{root}/{KEPT}")),
            "the removal took `{KEPT}` out of ~/{root}"
        );
    }

    // The trash of this Mac is the one of Vapor, which empties itself;
    // the one of the cloud folder keeps its files.
    for (index, key) in [
        (0, "profiles_settings_removed_trash_purged"),
        (1, "profiles_settings_removed_trash_kept"),
    ] {
        let words = ctx.copy.get(key)?.to_string();
        ctx.app().wait(
            &format!("value~={words}"),
            Some(&format!("id=settings.profile.removed.trash.{index}")),
            READ_TIMEOUT,
            &format!("trash folder {index} to say \"{words}\""),
            Node::is_on_screen,
        )?;
    }
    ctx.shot("removed")
}

/// The directory of the sync state of the second profile.
fn work_state() -> String {
    format!("~/.vapor/state/profiles/{}", WORK.0)
}

/// Removes the second profile while its sync state cannot be deleted,
/// and waits for the row of the removal.
fn remove_while_locked(ctx: &mut Ctx, row: &str) -> Result<(), Failure> {
    select_profile(ctx, WORK)?;
    ctx.app().click(REMOVE_PROFILE, None)?;
    wait_question(
        ctx,
        &format(ctx, "profiles_settings_remove_title_format", &[WORK.1])?,
    )?;
    answer(ctx, CONFIRM)?;
    // The row names the profile and has the reason of the CLI.
    let title = format(ctx, "profiles_settings_removal_format", &[WORK.1])?;
    ctx.app().wait(
        &format!("value={title}"),
        Some(row),
        STATUS_TIMEOUT,
        "the row of the removal to name the profile",
        Node::is_on_screen,
    )?;
    let reason = removal_waits_for(ctx)?;
    ctx.app().wait_for(&format!("value={reason}"), Some(row))?;
    ensure!(
        listed(ctx, WORK.0)?.is_none(),
        "`vapor profiles list` lists a profile whose removal is under way"
    );
    ctx.shot("the-removal-waits")
}

/// Why the removal of the second profile is not over, as the CLI says it.
fn removal_waits_for(ctx: &Ctx) -> Result<String, Failure> {
    let list: Value = serde_json::from_str(&ctx.vapor_ok("profiles list --json")?)?;
    list["removals"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == WORK.0))
        .and_then(|row| row["waitsFor"]["message"].as_str())
        .map(str::to_string)
        .ok_or_else(|| Failure::new(format!("`profiles list` names no open removal: {list}")))
}

fn profile_removal_waits(ctx: &mut Ctx) -> Result<(), Failure> {
    let row = format!("id=settings.profiles.removal.{}", WORK.0);
    ctx.open_settings(SettingsPage::First)?;
    add_work(ctx)?;
    // A folder that nobody may change: the removal cannot delete it.
    ctx.guest.sh_ok(&format!("chflags uchg {}", work_state()))?;
    let waited = remove_while_locked(ctx, &row);
    // Always, so that the reset of the next scenario can delete it.
    let unlocked = ctx.guest.sh_ok(&format!("chflags nouchg {}", work_state()));
    waited?;
    unlocked?;

    ctx.app().click(
        &format!("id=settings.profiles.removal.{}.retry", WORK.0),
        Some(&row),
    )?;
    ctx.app().wait_gone(&row, None)?;
    ensure!(
        profile_state(ctx, WORK.0).is_none(),
        "the status still has the removed profile"
    );
    ensure!(
        ctx.guest.succeeds(&format!("test ! -e {}", work_state())),
        "the sync state of the removed profile is still there"
    );
    // `vapor.json` names neither any more.
    let name = |path: &'static str| path.rsplit('/').next().unwrap_or(path);
    for says in [
        format(
            ctx,
            "profiles_settings_removed_files_format",
            &[name(WORK_LOCAL), name(WORK_CLOUD)],
        )?,
        format(ctx, "profiles_settings_removed_format", &[WORK.1])?,
    ] {
        ctx.app().wait(
            REMOVED,
            None,
            READ_TIMEOUT,
            &format!("Settings to say \"{says}\""),
            |node| node.text().contains(&says),
        )?;
    }
    ctx.shot("the-removal-is-over")
}

fn profile_account(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.set_profile()?;
    // A package built with no client of Google Drive takes one from the
    // environment, which an app gets when it starts.
    ctx.guest.sh_ok(&format!(
        "launchctl setenv {} {FAKE_CLIENT_ID} && launchctl setenv {} {FAKE_CLIENT_SECRET}",
        env::VAPOR_GDRIVE_CLIENT_ID,
        env::VAPOR_GDRIVE_CLIENT_SECRET
    ))?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    finder_to_the_front(ctx)?;
    ctx.profile_page(DEFAULT)?;
    // The row goes once the CLI said that the provider has no account.
    ctx.app().wait_gone(ACCOUNT, None)?;
    ensure!(
        ctx.app().lacks(SIGN_IN, None),
        "a profile with its cloud folder on a disk offers a sign-in"
    );
    ctx.shot("no-account")?;

    let (id, name) = WORK;
    ctx.vapor_ok(&format!(
        "profiles add --id {id} --name {name} --provider gdrive \
         --local \"$HOME/{WORK_LOCAL}\" --cloud /Work"
    ))?;
    ctx.settings_page(SettingsPage::First)?;
    ctx.app().wait_for(&profile_row(id), None)?;
    select_profile(ctx, WORK)?;
    let signed_out = format(
        ctx,
        "profiles_settings_signed_out_format",
        &["Google Drive"],
    )?;
    ctx.app().wait(
        ACCOUNT,
        None,
        STATUS_TIMEOUT,
        &format!("the page to say \"{signed_out}\""),
        |node| node.text() == signed_out,
    )?;
    ctx.app().wait_for(SIGN_IN, None)?;
    ctx.shot("signed-out")?;

    // Cancel of a setup opened here signs out only what that setup
    // stored: the profile that exists keeps its entry and its state.
    let before = profile_entry(ctx, id)?;
    ensure!(!before.is_null(), "vapor.json has no entry for {id}");
    ctx.settings_page(SettingsPage::First)?;
    ctx.app().click(ADD_PROFILE, None)?;
    ctx.app().wait_for(SETUP_WINDOW, None)?;
    ctx.shot("the-setup")?;
    ctx.app().click(SETUP_CANCEL, Some(SETUP_WINDOW))?;
    ctx.app().wait_gone(SETUP_WINDOW, None)?;
    main_window_shows(ctx, ctx.copy.get("nav_settings")?)?;
    ctx.shot("after-the-setup")?;
    ensure!(
        profile_entry(ctx, id)? == before,
        "Cancel of the setup changed the entry of {id}"
    );
    let signed_in = sign_in_state(ctx, id)?;
    ensure!(
        signed_in == auth::STATE_SIGNED_OUT,
        "after Cancel of the setup, {id} is {signed_in}"
    );
    Ok(())
}

/// The entry of a profile in `vapor.json`, or `null` when it has none.
pub(super) fn profile_entry(ctx: &Ctx, id: &str) -> Result<Value, Failure> {
    Ok(group(ctx, KEY_PROFILES)?
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["id"] == id))
        .cloned()
        .unwrap_or_default())
}

/// The state that `vapor auth status --json` gives a profile.
pub(super) fn sign_in_state(ctx: &Ctx, id: &str) -> Result<String, Failure> {
    let report: Value = serde_json::from_str(&ctx.vapor_ok("auth status --json")?)?;
    Ok(report["profiles"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["profileId"] == id))
        .and_then(|row| row["state"].as_str())
        .unwrap_or_default()
        .to_string())
}
