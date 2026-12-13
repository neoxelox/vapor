//! The profiles in the main window: the switcher at the top of the
//! sidebar, the profile that the window opens on, and the Overview,
//! which shows every profile. The CLI sets the profiles up, so the app
//! learns of a change at its next read.

use vapor_e2e::wait::wait_until;
use vapor_e2e::{Failure, ensure};

use crate::scenario::{
    Ctx, GuestKind, MAIN_WINDOW, PROCESS_TIMEOUT, READ_TIMEOUT, SIDEBAR_OVERVIEW, STATUS_TIMEOUT,
    Scenario, Start,
};
use crate::scenarios::app::CLOSE_BUTTON;
use crate::ui::{APPEAR_TIMEOUT, Node};

const SWITCHER: &str = "id=sidebar.profile-switcher";
const NO_PROFILE: &str = "id=overview.no-profile";

/// The two profiles of these scenarios, in their order: the id and the
/// name.
pub const WORK: (&str, &str) = ("work", "Work");
pub const HOME: (&str, &str) = ("home", "Home");

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V59",
            name: "profile-switcher",
            proves: "with two profiles the switcher at the top of the sidebar lists both, and a click on the other one makes the app select it and the window name it",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: profile_switcher,
        },
        Scenario {
            id: "V60",
            name: "overview-profiles",
            proves: "the Overview shows every profile with its provider, its two folders, and its state, whatever profile is selected, and a disabled one says so and has no pause",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: overview_profiles,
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
            proves: "the window opens on the profile that needs the user and not on the last selected one, and the switcher marks it with its state, which goes from the open menu too when the profile needs nobody any more",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: profile_that_needs_you,
        },
        Scenario {
            id: "V63",
            name: "pause-one-profile",
            proves: "the pause of a profile on the Overview holds that profile alone, and its Resume starts it again",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: pause_one_profile,
        },
        Scenario {
            id: "V64",
            name: "no-profile",
            proves: "with no profile the switcher is there and says so, and the Overview says so too",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: no_profile,
        },
    ]
}

/// The selector of one profile in the open menu of the switcher.
fn switcher_item(id: &str) -> String {
    format!("id=sidebar.profile.{id}")
}

/// The selector of one part of the row of a profile on the Overview.
fn row(part: &str, id: &str) -> String {
    format!("id=overview.profile-{part}.{id}")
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
    ctx.app().wait(
        SWITCHER,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("the switcher to name \"{name}\""),
        |node| node.text() == name,
    )
}

/// Opens the menu of the switcher and waits for both profiles in it.
fn open_switcher(ctx: &Ctx) -> Result<[Node; 2], Failure> {
    ctx.app().open_menu(SWITCHER)?;
    let item = |(id, name): (&str, &str)| {
        ctx.app().wait(
            &switcher_item(id),
            None,
            APPEAR_TIMEOUT,
            &format!("the switcher to list \"{name}\""),
            |node| node.is_on_screen() && node.text() == name,
        )
    };
    Ok([item(WORK)?, item(HOME)?])
}

/// Chooses a profile in the open menu of the switcher. The menu takes a
/// moment to go, and a click in that moment reaches no other control.
pub fn choose_profile(ctx: &Ctx, (id, name): (&str, &str)) -> Result<(), Failure> {
    ctx.app().click(&switcher_item(id), None)?;
    ctx.app().wait_gone(&switcher_item(id), None)?;
    wait_switcher(ctx, name).map(drop)
}

fn select_profile(ctx: &Ctx, profile: (&str, &str)) -> Result<(), Failure> {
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
    let first_item = ctx.app().wait_for(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
    let top = |node: &Node| node.frame.map_or(i64::MAX, |frame| frame[1]);
    ensure!(
        top(&switcher) < top(&first_item),
        "the switcher is not above the items of the sidebar: {:?} and {:?}",
        switcher.frame,
        first_item.frame
    );
    ctx.shot("sidebar")?;

    let [work, home] = open_switcher(ctx)?;
    ensure!(
        top(&work) < top(&home),
        "the switcher does not keep the order of the profiles"
    );
    ctx.shot("switcher-open")?;
    choose_profile(ctx, HOME)?;
    // A pop-up button shows its own choice. The file says that the app
    // took it.
    let memory = ctx.guest.sh_ok("cat ~/.vapor/state/app.json")?;
    ensure!(
        memory.contains(HOME.0),
        "the app did not select the profile `{}`: {memory}",
        HOME.0
    );
    ctx.shot("home-selected")
}

/// One text of a row, which has to contain `expected`.
fn expect_row(ctx: &Ctx, part: &str, id: &str, expected: &str) -> Result<(), Failure> {
    ctx.app()
        .wait(
            &row(part, id),
            Some(MAIN_WINDOW),
            STATUS_TIMEOUT,
            &format!("the {part} of the profile `{id}` to show \"{expected}\""),
            |node| node.text().contains(expected),
        )
        .map(drop)
}

fn overview_profiles(ctx: &mut Ctx) -> Result<(), Failure> {
    add_two_profiles(ctx)?;
    ctx.open_main_window()?;
    let idle = ctx.copy.get("sync_state_idle_label")?.to_string();
    for (id, name) in [WORK, HOME] {
        let [local, cloud] = folders(id);
        expect_row(ctx, "name", id, name)?;
        expect_row(ctx, "provider", id, "Filesystem")?;
        expect_row(ctx, "local-folder", id, &format!("~/{local}"))?;
        expect_row(ctx, "cloud-folder", id, &format!("~/{cloud}"))?;
        expect_row(ctx, "state", id, &idle)?;
    }
    ctx.shot("overview-two-profiles")?;

    ctx.vapor_ok(&format!("profiles disable {}", HOME.0))?;
    let disabled = ctx.copy.get("profile_disabled")?.to_string();
    expect_row(ctx, "state", HOME.0, &disabled)?;
    ensure!(
        ctx.app().lacks(&row("pause", HOME.0), Some(MAIN_WINDOW))
            && ctx.app().exists(&row("pause", WORK.0), Some(MAIN_WINDOW)),
        "only the profile that runs has a pause"
    );
    ctx.shot("one-disabled")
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
    let needs_you = ctx.copy.get("sync_state_needs_you_label")?.to_string();
    expect_row(ctx, "state", HOME.0, &needs_you)?;
    // A window that is open stays on its profile.
    wait_switcher(ctx, WORK.1)?;
    ctx.app().open_menu(SWITCHER)?;
    // macOS joins the name of an item and its badge in this way, and the
    // closed switcher reads like its selected item.
    let marked = format!("{}, {needs_you}", HOME.1);
    ctx.app().wait(
        &switcher_item(HOME.0),
        None,
        APPEAR_TIMEOUT,
        &format!("the switcher to show \"{marked}\""),
        |node| node.is_on_screen() && node.text() == marked,
    )?;
    ctx.shot("switcher-marks-home")?;
    choose_profile(ctx, WORK)?;

    close_main_window(ctx)?;
    ctx.open_main_window()?;
    wait_switcher(ctx, &marked)?;
    ctx.shot("opened-on-home")?;

    // The menu changes while it is open, and it still works.
    ctx.app().open_menu(SWITCHER)?;
    ctx.vapor_ok(&format!("profiles set {} --mode two-way", HOME.0))?;
    for (id, name) in [WORK, HOME] {
        ctx.app().wait(
            &switcher_item(id),
            None,
            STATUS_TIMEOUT,
            &format!("the open menu of the switcher to show \"{name}\" with no mark"),
            |node| node.is_on_screen() && node.text() == name,
        )?;
    }
    ctx.shot("mark-gone-from-the-open-menu")?;
    choose_profile(ctx, WORK)
}

fn pause_one_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    add_two_profiles(ctx)?;
    ctx.open_main_window()?;
    let pause = row("pause", HOME.0);
    ctx.wait_text(&pause, Some(MAIN_WINDOW), "profile_pause", STATUS_TIMEOUT)?;
    ctx.app().click(&pause, Some(MAIN_WINDOW))?;
    wait_profile_state(ctx, HOME.0, "paused")?;
    // The app reads the daemon after the click, so this is not the timer.
    ctx.wait_text(&pause, Some(MAIN_WINDOW), "profile_resume", READ_TIMEOUT)?;
    let paused = ctx.copy.get("sync_state_paused_label")?.to_string();
    expect_row(ctx, "state", HOME.0, &paused)?;
    ensure!(
        profile_state(ctx, WORK.0).as_deref() == Some("running"),
        "the pause of one profile held the other one"
    );
    ctx.shot("home-paused")?;

    ctx.app().click(&pause, Some(MAIN_WINDOW))?;
    wait_profile_state(ctx, HOME.0, "running")?;
    ctx.wait_text(&pause, Some(MAIN_WINDOW), "profile_pause", READ_TIMEOUT)
        .map(drop)
}

fn no_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.wait_text(
        NO_PROFILE,
        Some(MAIN_WINDOW),
        "overview_no_profile",
        STATUS_TIMEOUT,
    )?;
    let switcher = ctx.wait_text(
        SWITCHER,
        Some(MAIN_WINDOW),
        "profile_switcher_empty",
        READ_TIMEOUT,
    )?;
    ensure!(
        !switcher.is_enabled(),
        "a switcher with no profile has nothing to choose"
    );
    ctx.shot("no-profile")
}
