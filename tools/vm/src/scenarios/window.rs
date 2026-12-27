//! The profiles in the main window: the switcher at the bottom of the
//! sidebar, the profile that the window opens on, and Home, which shows
//! that profile. The CLI sets the profiles up, so the app
//! learns of a change at its next read.

use vapor_e2e::wait::wait_until;
use vapor_e2e::{Failure, ensure};

use crate::scenario::{
    Ctx, GuestKind, MAIN_WINDOW, OVERVIEW_ACTION, OVERVIEW_PAUSE, OVERVIEW_RESUME, OVERVIEW_STATUS,
    OVERVIEW_SYNC_NOW, PROCESS_TIMEOUT, READ_TIMEOUT, SIDEBAR_SETTINGS, STATUS_TIMEOUT, Scenario,
    Start,
};
use crate::scenarios::app::CLOSE_BUTTON;
use crate::ui::{self, APPEAR_TIMEOUT, Node};

const SWITCHER: &str = "id=sidebar.profile-switcher";

/// The two profiles of these scenarios, in their order: the id and the
/// name.
pub const WORK: (&str, &str) = ("work", "Work");
pub const HOME: (&str, &str) = ("home", "Home");

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V59",
            name: "profile-switcher",
            proves: "with two profiles the switcher at the bottom of the sidebar lists both in their order, and a click on the other one makes the app select it and the window name it",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: profile_switcher,
        },
        Scenario {
            id: "V60",
            name: "home-of-each-profile",
            proves: "Home shows the profile that the window shows, with its two folders, its provider, and its state, and shows the other one after the switcher; one that is disabled says so there and in the list, and has no pause",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: home_of_each_profile,
        },
        Scenario {
            id: "V61",
            name: "last-selected-profile",
            proves: "the window opens on the profile that the user selected last, also after a new start of the app, which keeps the selection in a file that only the user can read",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: last_selected_profile,
        },
        Scenario {
            id: "V62",
            name: "profile-that-needs-you",
            proves: "the window opens on the profile that needs the user and not on the last selected one, and the list of the switcher says its state, which changes in the open list too when the profile needs nobody any more",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: profile_that_needs_you,
        },
        Scenario {
            id: "V63",
            name: "pause-one-profile",
            proves: "the pause on Home names its profile and holds that profile alone, Home offers no sync by hand meanwhile, and its Resume starts it again",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: pause_one_profile,
        },
        Scenario {
            id: "V64",
            name: "no-profile",
            proves: "with no profile Home offers the setup, and there is no switcher and no folder",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: no_profile,
        },
    ]
}

/// The selector of one profile in the open list of the switcher.
fn switcher_item(id: &str) -> String {
    format!("id=sidebar.profile.{id}")
}

/// The selector of one of the two folders of a profile on Home.
fn folder(side: &str, id: &str) -> String {
    format!("id=overview.profile-{side}-folder.{id}")
}

/// The folders of a profile under the home directory of the guest.
pub(super) fn folders(id: &str) -> [String; 2] {
    [format!("VaporTest/{id}"), format!("VaporTest/{id}-cloud")]
}

/// Adds both profiles and waits until the daemon runs them.
pub fn add_two_profiles(ctx: &Ctx) -> Result<(), Failure> {
    for (id, name) in [WORK, HOME] {
        let [local, cloud] = folders(id);
        ctx.vapor_ok(&format!(
            "profiles add --id {id} --name {name} --provider filesystem \
             --local \"$HOME/{local}\" --cloud \"$HOME/{cloud}\""
        ))?;
    }
    for (id, _) in [WORK, HOME] {
        wait_profile_state(ctx, id, "running")?;
    }
    Ok(())
}

pub fn wait_profile_state(ctx: &Ctx, id: &str, state: &str) -> Result<(), Failure> {
    wait_until(
        PROCESS_TIMEOUT,
        &format!("the daemon to report the profile `{id}` as `{state}`"),
        || profile_state(ctx, id).as_deref() == Some(state),
    )
}

pub fn profile_state(ctx: &Ctx, id: &str) -> Option<String> {
    ctx.status()?["profiles"]
        .as_array()?
        .iter()
        .find(|profile| profile["id"] == id)?["run"]["state"]
        .as_str()
        .map(str::to_string)
}

/// Waits until the switcher names the profile that the window shows.
pub fn wait_switcher(ctx: &Ctx, name: &str) -> Result<Node, Failure> {
    let label = ctx
        .copy
        .get("profile_switcher_label_format")?
        .replacen("%@", name, 1);
    // The state of the profile follows its name.
    let lead = label.trim_end_matches("%@").to_string();
    ctx.app().wait(
        SWITCHER,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("the switcher to say \"{lead}…\""),
        |node| node.label().starts_with(&lead),
    )
}

/// Waits until the switcher names one of the profiles, as after the CLI
/// added them with the app open. Its value is the two folders of the profile.
pub fn wait_a_profile(ctx: &Ctx, names: &[&str]) -> Result<(), Failure> {
    ctx.app()
        .wait(
            SWITCHER,
            Some(MAIN_WINDOW),
            STATUS_TIMEOUT,
            "the switcher to name a profile",
            |node| names.iter().any(|name| node.label().contains(name)),
        )
        .map(drop)
}

/// Waits until the switcher says the state of `key` for the profile that
/// the window shows.
pub fn wait_switcher_state(ctx: &Ctx, key: &str) -> Result<(), Failure> {
    let state = ctx.copy.get(key)?.to_string();
    ctx.app()
        .wait(
            SWITCHER,
            Some(MAIN_WINDOW),
            STATUS_TIMEOUT,
            &format!("the switcher to say \"{state}\""),
            |node| node.label().ends_with(&state),
        )
        .map(drop)
}

/// What the list of the switcher says for a profile in the state of `key`.
fn list_text(ctx: &Ctx, name: &str, key: &str) -> Result<String, Failure> {
    Ok(ctx
        .copy
        .get("profile_switcher_label_format")?
        .replacen("%@", name, 1)
        .replacen("%@", ctx.copy.get(key)?, 1))
}

/// Waits until the open list of the switcher says the state of `key` for a
/// profile.
fn wait_listed(ctx: &Ctx, (id, name): (&str, &str), key: &str) -> Result<Node, Failure> {
    let text = list_text(ctx, name, key)?;
    ctx.app().wait(
        &switcher_item(id),
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("the list of the switcher to say \"{text}\""),
        |node| node.is_on_screen() && node.text() == text,
    )
}

/// Opens the list of the switcher and waits for both profiles in it.
fn open_switcher(ctx: &Ctx) -> Result<[Node; 2], Failure> {
    ctx.app().click(SWITCHER, Some(MAIN_WINDOW))?;
    let item = |(id, name): (&str, &str)| {
        ctx.app().wait(
            &switcher_item(id),
            Some(MAIN_WINDOW),
            APPEAR_TIMEOUT,
            &format!("the switcher to list \"{name}\""),
            |node| node.is_on_screen() && node.text().contains(name),
        )
    };
    Ok([item(WORK)?, item(HOME)?])
}

/// Chooses a profile in the open list of the switcher. The list takes a
/// moment to go, and a click in that moment reaches no other control.
fn choose_profile(ctx: &Ctx, (id, name): (&str, &str)) -> Result<(), Failure> {
    ctx.app().click(&switcher_item(id), None)?;
    ctx.app().wait_gone(&switcher_item(id), None)?;
    wait_switcher(ctx, name).map(drop)
}

pub fn select_profile(ctx: &Ctx, profile: (&str, &str)) -> Result<(), Failure> {
    open_switcher(ctx)?;
    choose_profile(ctx, profile)
}

fn close_main_window(ctx: &Ctx) -> Result<(), Failure> {
    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    ctx.app().wait_gone(MAIN_WINDOW, None)
}

fn profile_switcher(ctx: &mut Ctx) -> Result<(), Failure> {
    add_two_profiles(ctx)?;
    ctx.open_main_window()?;

    // With nothing selected yet and nobody needed, the first profile.
    let switcher = wait_switcher(ctx, WORK.1)?;
    let last_item = ctx.app().wait_for(SIDEBAR_SETTINGS, Some(MAIN_WINDOW))?;
    let top = |node: &Node| node.frame.map_or(i64::MAX, |frame| frame[1]);
    ensure!(
        top(&switcher) > top(&last_item),
        "the switcher is not under the items of the sidebar: {:?} and {:?}",
        switcher.frame,
        last_item.frame
    );
    ctx.shot("sidebar")?;

    let [work, home] = open_switcher(ctx)?;
    ensure!(
        top(&work) < top(&home),
        "the switcher does not keep the order of the profiles"
    );
    ctx.shot("switcher-open")?;
    choose_profile(ctx, HOME)?;
    // The file says that the app keeps the choice.
    let memory = ctx.guest.sh_ok("cat ~/.vapor/state/app.json")?;
    ensure!(
        memory.contains(HOME.0),
        "the app did not select the profile `{}`: {memory}",
        HOME.0
    );
    ctx.shot("home-selected")
}

/// Home shows the profile `id`: its headline is the state of `key`, and its
/// two folders have the names and the places that they have.
fn expect_home(ctx: &Ctx, id: &str, key: &str) -> Result<(), Failure> {
    ctx.wait_text(OVERVIEW_STATUS, Some(MAIN_WINDOW), key, STATUS_TIMEOUT)?;
    let [local, cloud] = folders(id);
    for (side, path, place) in [
        ("local", local, "place_mac"),
        ("cloud", cloud, "place_cloud"),
    ] {
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        let place = ctx.copy.get(place)?;
        ctx.app().wait(
            &folder(side, id),
            Some(MAIN_WINDOW),
            STATUS_TIMEOUT,
            &format!("Home to show the {side} folder \"{name}\", \"{place}\""),
            |node| {
                node.is_on_screen() && node.text().contains(&name) && node.text().contains(place)
            },
        )?;
    }
    Ok(())
}

fn home_of_each_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    add_two_profiles(ctx)?;
    ctx.open_main_window()?;
    wait_switcher(ctx, WORK.1)?;
    expect_home(ctx, WORK.0, "sync_state_idle_label")?;
    ensure!(
        ctx.app().lacks(&folder("local", HOME.0), Some(MAIN_WINDOW)),
        "Home shows a folder of the profile that is not selected"
    );
    ctx.shot("home-of-work")?;
    select_profile(ctx, HOME)?;
    expect_home(ctx, HOME.0, "sync_state_idle_label")?;
    ctx.app().wait_for(OVERVIEW_PAUSE, Some(MAIN_WINDOW))?;
    ctx.shot("home-of-home")?;

    ctx.vapor_ok(&format!("profiles disable {}", HOME.0))?;
    expect_home(ctx, HOME.0, "sync_state_turned_off_label")?;
    ensure!(
        ctx.app().lacks(OVERVIEW_PAUSE, Some(MAIN_WINDOW))
            && ctx.app().lacks(OVERVIEW_RESUME, Some(MAIN_WINDOW)),
        "a profile that is off has a pause"
    );
    open_switcher(ctx)?;
    wait_listed(ctx, HOME, "profile_disabled")?;
    ctx.shot("one-disabled")?;
    choose_profile(ctx, WORK)
}

fn last_selected_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    add_two_profiles(ctx)?;
    ctx.open_main_window()?;
    wait_switcher(ctx, WORK.1)?;
    select_profile(ctx, HOME)?;

    close_main_window(ctx)?;
    ctx.open_main_window()?;
    wait_switcher(ctx, HOME.1)?;

    let mode = ctx.guest.sh_ok("stat -f %Lp ~/.vapor/state/app.json")?;
    ensure!(
        mode.trim() == "600",
        "the file of the last selection has the mode {}",
        mode.trim()
    );

    ctx.restart_app()?;
    ctx.open_main_window()?;
    wait_switcher(ctx, HOME.1)?;
    ctx.shot("after-a-new-start")
}

fn profile_that_needs_you(ctx: &mut Ctx) -> Result<(), Failure> {
    add_two_profiles(ctx)?;
    ctx.open_main_window()?;
    wait_switcher(ctx, WORK.1)?;
    select_profile(ctx, WORK)?;

    // A one-way mode waits for the user to confirm it.
    ctx.vapor_ok(&format!("profiles set {} --mode pull-only", HOME.0))?;
    open_switcher(ctx)?;
    wait_listed(ctx, HOME, "sync_state_needs_you_label")?;
    ctx.shot("switcher-marks-home")?;
    // The app knows of it now, and a window that is open stays on its
    // profile. The open list covers the switcher, and Escape closes it.
    ui::press_escape(ctx.guest)?;
    ctx.app().wait_gone(&switcher_item(HOME.0), None)?;
    wait_switcher(ctx, WORK.1)?;

    close_main_window(ctx)?;
    ctx.open_main_window()?;
    wait_switcher(ctx, HOME.1)?;
    wait_switcher_state(ctx, "sync_state_needs_you_label")?;
    ctx.shot("opened-on-home")?;

    // The list changes while it is open, and it still works.
    open_switcher(ctx)?;
    ctx.vapor_ok(&format!("profiles set {} --mode two-way", HOME.0))?;
    for profile in [WORK, HOME] {
        wait_listed(ctx, profile, "sync_state_idle_label")?;
    }
    ctx.shot("mark-gone-from-the-open-list")?;
    choose_profile(ctx, WORK)
}

/// Waits for the pause button of Home, or the one that ends the pause, with
/// the name of the profile that it is for.
fn wait_pause(ctx: &Ctx, button: &str, key: &str, name: &str) -> Result<(), Failure> {
    let title = ctx.copy.get(key)?.replace("%@", name);
    ctx.app()
        .wait(
            button,
            Some(MAIN_WINDOW),
            // The app reads the daemon after a click, so this is not the
            // timer.
            READ_TIMEOUT,
            &format!("Home to offer \"{title}\""),
            |node| node.is_on_screen() && node.is_enabled() && node.text() == title,
        )
        .map(drop)
}

fn pause_one_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    add_two_profiles(ctx)?;
    ctx.open_main_window()?;
    select_profile(ctx, HOME)?;
    wait_pause(ctx, OVERVIEW_PAUSE, "home_pause_format", HOME.1)?;
    ctx.app().click(OVERVIEW_PAUSE, Some(MAIN_WINDOW))?;
    wait_profile_state(ctx, HOME.0, "paused")?;
    wait_pause(ctx, OVERVIEW_RESUME, "home_resume_format", HOME.1)?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "sync_state_paused_label",
        STATUS_TIMEOUT,
    )?;
    ensure!(
        profile_state(ctx, WORK.0).as_deref() == Some("running"),
        "the pause of one profile held the other one"
    );
    ctx.app().wait_gone(OVERVIEW_SYNC_NOW, Some(MAIN_WINDOW))?;
    ctx.shot("home-paused")?;

    ctx.app().click(OVERVIEW_RESUME, Some(MAIN_WINDOW))?;
    wait_profile_state(ctx, HOME.0, "running")?;
    wait_pause(ctx, OVERVIEW_PAUSE, "home_pause_format", HOME.1)?;
    ctx.app()
        .wait_for(OVERVIEW_SYNC_NOW, Some(MAIN_WINDOW))
        .map(drop)
}

fn no_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "headline_welcome",
        STATUS_TIMEOUT,
    )?;
    ctx.wait_text(
        OVERVIEW_ACTION,
        Some(MAIN_WINDOW),
        "setup_open",
        READ_TIMEOUT,
    )?;
    ensure!(
        ctx.app().lacks(SWITCHER, Some(MAIN_WINDOW))
            && ctx.app().lacks(OVERVIEW_PAUSE, Some(MAIN_WINDOW)),
        "with no profile there is nothing to switch and nothing to pause"
    );
    let folders: Vec<String> = ctx
        .app()
        .tree()?
        .into_iter()
        .filter_map(|node| node.id)
        .filter(|id| id.starts_with("overview.profile-"))
        .collect();
    ensure!(
        folders.is_empty(),
        "with no profile Home shows a folder: {folders:?}"
    );
    ctx.shot("no-profile")
}
