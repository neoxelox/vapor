//! The places of the main window and the menu, in both themes. Each place
//! opens from the sidebar with its own title, and each page of Settings goes
//! back to the first one. The screenshots of this scenario are the ones that
//! a person judges the look from.

use std::time::Duration;

use vapor_e2e::Failure;
use vapor_e2e::wait::wait_until;
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;

use super::decisions::{make_conflicts, wait_row};
use crate::scenario::{
    CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, OVERVIEW_STATUS, READ_TIMEOUT,
    SETTINGS_BACK, SIDEBAR_DECISIONS, SIDEBAR_OVERVIEW, SIDEBAR_SETTINGS, STATUS_TIMEOUT, Scenario,
    SettingsPage, Start,
};
use crate::ui::{self, Node};

const SWITCHER: &str = "id=sidebar.profile-switcher";
const ADD_PROFILE: &str = "id=sidebar.add-profile";
const RECENT_FILE: &str = "id=overview.recent-file";

/// The places with a title at the head of the page, and its text.
const PLACES: [(&str, &str); 3] = [
    ("activity", "nav_activity"),
    ("analytics", "nav_analytics"),
    ("trash", "nav_trash"),
];

const PAGES: [(&str, SettingsPage); 4] = [
    ("performance", SettingsPage::Performance),
    ("ignored", SettingsPage::Ignored),
    ("trash", SettingsPage::Trash),
    ("help", SettingsPage::Help),
];

/// The themes of macOS, and whether each one is the dark one.
const THEMES: [(&str, bool); 2] = [("light", false), ("dark", true)];

pub fn scenarios() -> Vec<Scenario> {
    vec![Scenario {
        id: "V165",
        name: "every-place",
        proves: "each place opens from the sidebar with its own title, each page of Settings opens and goes back, the list of the switcher and the menu open and close, and Review shows while a question waits, in the light and in the dark theme, which the app follows while it runs",
        guest: GuestKind::Shared(Start::Profile),
        run: every_place,
    }]
}

fn every_place(ctx: &mut Ctx) -> Result<(), Failure> {
    // Names of kinds that a person has, so that Home and Activity show what
    // they show on a normal day.
    ctx.guest.sh_ok(&format!(
        "cd \"$HOME/{LOCAL_ROOT}\" && for f in 'Trip Budget.xlsx' 'Lisbon at Night.jpg' \
         'Kitchen Ideas.key' 'Packing List.md' 'Rental Agreement.pdf'; do \
         head -c 40000 /dev/urandom > \"$f\"; done"
    ))?;
    wait_until(STATUS_TIMEOUT, "the files to sync", || {
        ctx.status()
            .is_some_and(|status| status["queued"].as_u64() == Some(0))
            && ctx.guest.succeeds(&format!(
                "test -f \"$HOME/{CLOUD_ROOT}/Rental Agreement.pdf\""
            ))
    })?;
    let result = in_both_themes(ctx);
    // The guest is shared: the next scenario gets the theme that it had.
    result.and(ui::set_dark(ctx.guest, false))
}

fn in_both_themes(ctx: &mut Ctx) -> Result<(), Failure> {
    for (theme, is_dark) in THEMES {
        ui::set_dark(ctx.guest, is_dark)?;
        wait_theme(ctx, is_dark)?;
        look_around(ctx, theme)?;
    }
    questions_in_both_themes(ctx)
}

fn questions_in_both_themes(ctx: &mut Ctx) -> Result<(), Failure> {
    let question = make_conflicts(ctx, &["Itinerary.md"])?.remove(0);
    for (theme, is_dark) in THEMES {
        ui::set_dark(ctx.guest, is_dark)?;
        ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
        ctx.wait_text(
            OVERVIEW_STATUS,
            Some(MAIN_WINDOW),
            "headline_needs_you",
            STATUS_TIMEOUT,
        )?;
        shot(ctx, &format!("{theme}-home-asks"))?;
        ctx.app().click(SIDEBAR_DECISIONS, Some(MAIN_WINDOW))?;
        ctx.wait_page("nav_review")?;
        shot(ctx, &format!("{theme}-review"))?;
        wait_row(ctx, &question)?;
        shot_of_the_menu(ctx, &format!("{theme}-menu-asks"))?;
    }
    Ok(())
}

/// Prints the three colours of the first point of a picture. The head of the
/// file says where the points start.
const FIRST_POINT: &str = "import struct; d = open('/tmp/ground.bmp', 'rb').read(); \
                           s = struct.unpack('<I', d[10:14])[0]; print(*d[s:s + 3])";

/// Waits until the window, which is open since the last theme, has the ground
/// of this one: a point under the places in the sidebar is dark or light.
pub(super) fn wait_theme(ctx: &Ctx, is_dark: bool) -> Result<(), Failure> {
    ctx.open_main_window()?;
    let [x, y, _, height] = ctx.app().wait_for(MAIN_WINDOW, None)?.area()?;
    let point = [x + 90, y + height - 100];
    wait_until(
        READ_TIMEOUT,
        &format!(
            "the window to be {}",
            if is_dark { "dark" } else { "light" }
        ),
        || is_dark_at(ctx, point) == Some(is_dark),
    )
}

/// Whether the screen is dark at a point: each of its colours is, or none.
pub(super) fn is_dark_at(ctx: &Ctx, [x, y]: [i64; 2]) -> Option<bool> {
    let bytes = ctx
        .guest
        .sh_ok(&format!(
            "screencapture -x -R{x},{y},1,1 -t bmp /tmp/ground.bmp && python3 -c \"{FIRST_POINT}\""
        ))
        .ok()?;
    let parts: Vec<u8> = bytes
        .split_whitespace()
        .filter_map(|byte| byte.parse().ok())
        .collect();
    let is_dark = *parts.first()? < 128;
    (parts.len() == 3 && parts.iter().all(|part| (*part < 128) == is_dark)).then_some(is_dark)
}

fn look_around(ctx: &mut Ctx, theme: &str) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "sync_state_idle_label",
        STATUS_TIMEOUT,
    )?;
    // The tiles come with the first answer of the daemon.
    ctx.app().wait(
        RECENT_FILE,
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        "Home to show the last files",
        Node::is_on_screen,
    )?;
    shot(ctx, &format!("{theme}-home"))?;
    shot_of_the_menu(ctx, &format!("{theme}-menu"))?;

    ctx.app().click(SWITCHER, Some(MAIN_WINDOW))?;
    ctx.app().wait_for(ADD_PROFILE, Some(MAIN_WINDOW))?;
    shot(ctx, &format!("{theme}-switcher"))?;
    // The list lies over the window, so the row of the profile closes it.
    ctx.app().click(
        &format!("id=sidebar.profile.{DEFAULT_PROFILE_ID}"),
        Some(MAIN_WINDOW),
    )?;
    ctx.app().wait_gone(ADD_PROFILE, None)?;

    for (place, title) in PLACES {
        ctx.app()
            .click(&format!("id=sidebar.{place}"), Some(MAIN_WINDOW))?;
        ctx.wait_page(title)?;
        shot(ctx, &format!("{theme}-{place}"))?;
    }
    ctx.app().click(SIDEBAR_SETTINGS, Some(MAIN_WINDOW))?;
    ctx.wait_page("nav_settings")?;
    shot(ctx, &format!("{theme}-settings"))?;
    for (name, page) in PAGES {
        ctx.settings_page(page)?;
        shot(ctx, &format!("{theme}-settings-{name}"))?;
        ctx.app().click(SETTINGS_BACK, Some(MAIN_WINDOW))?;
        ctx.wait_page("nav_settings")?;
    }
    ctx.profile_page(DEFAULT_PROFILE_ID)?;
    shot(ctx, &format!("{theme}-settings-profile"))?;
    ctx.app().click(SETTINGS_BACK, Some(MAIN_WINDOW))?;
    ctx.wait_page("nav_settings")
}

fn shot_of_the_menu(ctx: &mut Ctx, name: &str) -> Result<(), Failure> {
    ctx.open_menu()?;
    shot(ctx, name)?;
    ctx.close_menu()
}

/// A page moves for a quarter of a second when it opens, a theme fades for
/// a little longer, and so does a chart that grows. A picture before that
/// shows none of them as it is.
fn shot(ctx: &mut Ctx, name: &str) -> Result<(), Failure> {
    std::thread::sleep(Duration::from_millis(900));
    ctx.shot(name)
}
