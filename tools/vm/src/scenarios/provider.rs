//! The change of the provider of a profile that exists: "Change…" in
//! Settings opens the setup window for it. Nothing changes before the
//! last button.

use std::time::Duration;

use serde_json::{Value, json};

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::{auth, provider};

use super::app::{CLOSE_BUTTON, finder_to_the_front};
use super::keychain::TOKEN;
use super::settings::{
    DEFAULT, open_settings, profile_entry, settings_is_in_front, sign_in_state, wait_listed,
};
use super::setup::{
    CLOUD_PATH, CLOUD_RESULT, FOLDERS_MESSAGE, accept_in_the_browser, expect_go_on, go_on, home,
    set_folder, stand_in_for_google, syncs, text, wait_shows, wait_step, wait_window,
};
use super::window::wait_profile_state;
use crate::scenario::{
    CLI_PATH, CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, PROCESS_TIMEOUT, READ_TIMEOUT, SETUP_CANCEL,
    SETUP_WINDOW, STATUS_TIMEOUT, Scenario, SettingsTab, Start,
};
use crate::ui::Node;

const PROVIDER: &str = "id=settings.profile.provider";
const CHANGE_PROVIDER: &str = "id=settings.profile.provider.change";
const ACCOUNT: &str = "id=settings.profile.account";
const EFFECT: &str = "id=setup.change-effect";
const FOLDERS_TRY_AGAIN: &str = "id=folders.try-again";
const PROVIDER_CHANGES: &str = "id=settings.profile.provider.changes";
const MODE: &str = "id=settings.profile.mode";

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V144",
            name: "provider-change-to-disk",
            proves: "Change… of the provider of a Google Drive profile opens the setup with that provider off and the name of the profile in the title of its window, while the other settings of the profile wait; the setup asks for no sign-in and no local folder, and says on the last step what happens; vapor.json and the sign-in stay as they are until Change Provider, which gives the profile a new folder on a disk with the files of this Mac, leaves no sign-in, and brings Settings back to the front",
            guest: GuestKind::Shared(Start::Profile),
            run: change_to_disk,
        },
        Scenario {
            id: "V145",
            name: "provider-change-cancel",
            proves: "a profile on a disk folder signs in to Google Drive in the setup of the change and syncs on, a cloud folder that nobody can look at stops the change and Try Again looks at it again, and Cancel removes that sign-in and leaves vapor.json and the sync as they were, with Settings back in front of the browser and the settings of the profile on again; when a terminal finishes the change while a second setup is open, the close of its window leaves the sign-in that the profile uses now",
            // The app gets a client of Google Drive when it starts, and
            // no shared guest keeps it.
            guest: GuestKind::Fresh,
            run: cancel,
        },
    ]
}

/// The sign-ins that wait for the change of a provider.
fn switching(ctx: &Ctx) -> Result<Value, Failure> {
    let report: Value = serde_json::from_str(&ctx.vapor_ok("auth status --json")?)?;
    Ok(report["switching"].clone())
}

/// Waits until the Profiles tab names the provider `name`.
fn wait_provider(ctx: &Ctx, name: &str) -> Result<(), Failure> {
    ctx.app()
        .wait(
            PROVIDER,
            None,
            STATUS_TIMEOUT,
            &format!("the tab to name the provider \"{name}\""),
            |node| node.text() == name,
        )
        .map(drop)
}

/// Opens the setup with Change… of the provider, on its first step,
/// where the provider `current` is off, and chooses `provider`.
fn choose_another(ctx: &mut Ctx, current: &str, provider: &str) -> Result<(), Failure> {
    ctx.app().wait(
        CHANGE_PROVIDER,
        None,
        READ_TIMEOUT,
        "Change… of the provider to be on",
        Node::is_enabled,
    )?;
    ctx.app().click(CHANGE_PROVIDER, None)?;
    wait_window(ctx)?;
    wait_step(ctx, "setup_change_provider_title_format", &[DEFAULT])?;
    // Each step says which profile: the title of the window has its name.
    let title = text(ctx, "setup_change_window_title_format", &[DEFAULT])?;
    ctx.app().wait(
        SETUP_WINDOW,
        None,
        READ_TIMEOUT,
        &format!("the window to have the title \"{title}\""),
        |node| node.title.as_deref() == Some(title.as_str()),
    )?;
    ctx.wait_text(
        PROVIDER_CHANGES,
        None,
        "profiles_settings_provider_changes",
        READ_TIMEOUT,
    )?;
    ensure!(
        !ctx.app().wait_for(MODE, None)?.is_enabled(),
        "the mode of the profile can change while the setup counts on it"
    );
    let choice = |id: &str| format!("id=setup.provider.{id}");
    let node = ctx.app().wait_for(&choice(current), Some(SETUP_WINDOW))?;
    ensure!(
        !node.is_enabled(),
        "the provider that the profile has can be chosen"
    );
    expect_go_on(ctx, false)?;
    ctx.app().click(&choice(provider), Some(SETUP_WINDOW))?;
    ctx.shot("the-provider")?;
    go_on(ctx)
}

fn change_to_disk(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = home(ctx)?;
    let (local, before) = (
        format!("{home}/{LOCAL_ROOT}"),
        format!("{home}/{CLOUD_ROOT}"),
    );
    let new = format!("{home}/VaporTest/another-cloud");
    wait_profile_state(ctx, DEFAULT, "running")?;
    syncs(ctx, &local, &before, "kept.txt")?;
    // The profile as one that syncs with Google Drive, with a fake
    // sign-in. The guest has no route to Google.
    ctx.vapor_ok("config set provider gdrive")?;
    ctx.vapor_ok("config set cloudRoot /Vapor")?;
    ctx.guest.sh_ok(&format!(
        "printf '%s\\n' '{TOKEN}' | '{CLI_PATH}' auth login --token -"
    ))?;

    finder_to_the_front(ctx)?;
    open_settings(ctx, SettingsTab::Profiles)?;
    wait_provider(ctx, "Google Drive")?;
    ctx.shot("settings-before")?;
    choose_another(ctx, provider::GDRIVE, provider::FILESYSTEM)?;

    // A folder on a disk has no account, and the local folder stays.
    wait_step(ctx, "setup_cloud_title", &[])?;
    set_folder(
        ctx,
        CLOUD_PATH,
        &new,
        CLOUD_RESULT,
        &text(ctx, "setup_change_folder_new_format", &[&new])?,
    )?;
    ctx.shot("the-cloud-folder")?;
    go_on(ctx)?;

    wait_step(ctx, "setup_change_title_format", &[DEFAULT])?;
    let place = text(
        ctx,
        "setup_summary_cloud_format",
        &["/Vapor", "Google Drive"],
    )?;
    let words = [
        text(ctx, "profiles_settings_change_makes_format", &[&new])?,
        text(ctx, "profiles_settings_change_deletes_nothing", &[])?,
        text(ctx, "profiles_settings_change_old_stays_format", &[&place])?,
        text(ctx, "setup_change_signs_out_format", &["Google Drive"])?,
    ]
    .join(" ");
    wait_shows(ctx, EFFECT, &words)?;
    ctx.shot("what-happens")?;
    wait_listed(ctx, DEFAULT, "provider", provider::GDRIVE)?;
    let state = sign_in_state(ctx, DEFAULT)?;
    ensure!(
        state == auth::STATE_SIGNED_IN,
        "before the last button the profile is {state}"
    );

    go_on(ctx)?;
    ctx.app().wait_gone(SETUP_WINDOW, None)?;
    wait_listed(ctx, DEFAULT, "provider", provider::FILESYSTEM)?;
    wait_listed(ctx, DEFAULT, "cloudRoot", &new)?;
    ensure!(
        switching(ctx)? == json!([]),
        "the sign-in to Google Drive is still stored"
    );
    wait_until(
        STATUS_TIMEOUT,
        "the new folder to hold the file of this Mac",
        || ctx.guest.succeeds(&format!("test -f \"{new}/kept.txt\"")),
    )?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.wait_text(
        ACCOUNT,
        None,
        "profiles_settings_no_account",
        STATUS_TIMEOUT,
    )?;
    expect_settings_on(ctx)?;
    ensure!(
        ctx.guest.succeeds(&format!(
            "test -f \"{local}/kept.txt\" && test -f \"{before}/kept.txt\""
        )),
        "the change deleted a file"
    );
    settings_is_in_front(ctx, "settings_tab_profiles")?;
    ctx.shot("settings-after")
}

fn cancel(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.set_profile()?;
    stand_in_for_google(ctx)?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    let home = home(ctx)?;
    let (local, cloud) = (
        format!("{home}/{LOCAL_ROOT}"),
        format!("{home}/{CLOUD_ROOT}"),
    );
    let before = profile_entry(ctx, DEFAULT)?;

    open_settings(ctx, SettingsTab::Profiles)?;
    choose_another(ctx, provider::FILESYSTEM, provider::GDRIVE)?;
    accept_in_the_browser(ctx)?;
    go_on(ctx)?;
    ensure!(
        switching(ctx)? == json!([{ "profileId": DEFAULT, "provider": provider::GDRIVE }]),
        "the sign-in does not wait for the change"
    );

    // The guest reaches the two hosts of the sign-in only.
    wait_step(ctx, "setup_cloud_title", &[])?;
    ctx.app().wait_for(FOLDERS_MESSAGE, Some(SETUP_WINDOW))?;
    let stops = text(ctx, "setup_change_folder_unchecked_format", &[""])?;
    ctx.app().wait(
        CLOUD_RESULT,
        Some(SETUP_WINDOW),
        READ_TIMEOUT * 4,
        "the step to say that nobody could look at the folder",
        |node| node.text().starts_with(&stops),
    )?;
    expect_go_on(ctx, false)?;
    ctx.shot("the-folder-was-not-looked-at")?;
    // "Try Again" asks about the folder too, and not only for the list.
    let checks = cloud_checks(ctx)?;
    ctx.app().click(FOLDERS_TRY_AGAIN, Some(SETUP_WINDOW))?;
    wait_until(
        READ_TIMEOUT * 4,
        "Try Again to look at the folder again",
        || cloud_checks(ctx).is_ok_and(|now| now > checks),
    )?;
    expect_go_on(ctx, false)?;
    syncs(ctx, &local, &cloud, "while-it-waits.txt")?;

    ctx.app().click(SETUP_CANCEL, Some(SETUP_WINDOW))?;
    ctx.app().wait_gone(SETUP_WINDOW, None)?;
    wait_until(PROCESS_TIMEOUT, "Cancel to remove the sign-in", || {
        switching(ctx).is_ok_and(|waiting| waiting == json!([]))
    })?;
    ensure!(
        profile_entry(ctx, DEFAULT)? == before,
        "Cancel changed the entry of the profile"
    );
    syncs(ctx, &local, &cloud, "after-cancel.txt")?;
    wait_provider(ctx, "Filesystem")?;
    settings_is_in_front(ctx, "settings_tab_profiles")?;
    expect_settings_on(ctx)?;
    ctx.shot("after-cancel")?;

    // The same again, and a terminal finishes the change while the setup
    // is open. The profile uses the sign-in now, so the close of the
    // window leaves it.
    choose_another(ctx, provider::FILESYSTEM, provider::GDRIVE)?;
    accept_in_the_browser(ctx)?;
    let change = json!({ "provider": provider::GDRIVE, "cloud": "/Vapor" });
    ctx.guest.sh_ok(&format!(
        "printf '%s' '{change}' | '{CLI_PATH}' profiles set {DEFAULT} --stdin --json"
    ))?;
    ctx.app().press(CLOSE_BUTTON, Some(SETUP_WINDOW))?;
    ctx.app().wait_gone(SETUP_WINDOW, None)?;
    wait_provider(ctx, "Google Drive")?;
    hold_for(
        Duration::from_secs(5),
        "the sign-in that the profile uses to stay",
        || sign_in_state(ctx, DEFAULT).is_ok_and(|state| state == auth::STATE_SIGNED_IN),
    )?;
    expect_settings_on(ctx)?;
    ctx.shot("after-the-terminal")
}

/// How many times the setup looked at a cloud folder, as the log of the
/// app says.
fn cloud_checks(ctx: &Ctx) -> Result<usize, Failure> {
    let count = ctx.guest.sh_ok(
        "grep -c 'Checked a folder of the setup.*folder=cloud' ~/.vapor/logs/vapor.log; true",
    )?;
    count
        .trim()
        .parse()
        .map_err(|error| Failure::new(format!("`{count}` is not a count: {error}")))
}

/// The settings of the profile that waited for the setup are on again.
fn expect_settings_on(ctx: &Ctx) -> Result<(), Failure> {
    ctx.app().wait(
        MODE,
        None,
        READ_TIMEOUT,
        "the mode of the profile to be on again",
        Node::is_enabled,
    )?;
    ensure!(
        ctx.app().lacks(PROVIDER_CHANGES, None),
        "the tab still says that the change of the provider is open"
    );
    Ok(())
}
