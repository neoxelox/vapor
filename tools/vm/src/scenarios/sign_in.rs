//! The browser sign-in that a user starts from the app: the button
//! works while a sign-in waits, each profile has its own, the app comes
//! back when the browser is done, and no command outlives what started
//! it. The guest has no route to the Internet, so a page of Google that
//! has to answer is a stand-in in the guest (`google.py`).

use std::fs;
use std::time::Duration;

use vapor_e2e::wait::{hold_for, wait_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_platform::secrets::LOCKED_LOGIN_KEYCHAIN;
use vapor_shared::constants::env;

use super::keychain::{
    FAKE_CLIENT_ID, FAKE_CLIENT_SECRET, GUEST_PASSWORD, LOGIN_KEYCHAIN, restart_daemon,
    restore_keychain,
};
use crate::guest::guest_results;
use crate::scenario::{
    APP_BUNDLE_ID, Ctx, GuestKind, MAIN_WINDOW, MENU_QUIT, NOTICE_ACTION_FAILURE,
    NOTICE_SIGN_IN_BUTTON, OVERVIEW_STATUS, PROCESS_TIMEOUT, READ_TIMEOUT, STATUS_TIMEOUT,
    Scenario, Start,
};
use crate::ui::{self, Node, Ui};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V67",
            name: "sign-in-again-while-one-waits",
            proves: "while a sign-in waits for the browser the button stays active, and a press ends the command that waits and starts a new one, so one command runs and no other",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: sign_in_again,
        },
        Scenario {
            id: "V68",
            name: "sign-in-brings-the-app-back",
            proves: "with the browser in front, Open Vapor brings the open main window to the front, and so does a sign-in that the user accepts, also when the window was closed; the browser shows the page that says so, and the notice of that profile goes once the daemon read the sign-in",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: sign_in_brings_the_app_back,
        },
        Scenario {
            id: "V69",
            name: "sign-ins-of-two-profiles",
            proves: "with two profiles that need a sign-in, each has its own button and both can wait at one time, and a sign-in that fails says why under the button of its profile while the other still waits",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: sign_ins_of_two_profiles,
        },
        Scenario {
            id: "V70",
            name: "quit-ends-a-sign-in",
            proves: "Quit Vapor ends the sign-in that waits for the browser, so no command of it stays",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: quit_ends_a_sign_in,
        },
    ]
}

const NOTICE_SIGN_IN_PROGRESS: &str = "id=notice.sign-in-progress";
const CLOSE_BUTTON: &str = "subrole=AXCloseButton";

/// A profile of a scenario: its id, and its name in the app.
type Profile = (&'static str, &'static str);
const HOME: Profile = ("home", "Home");
const WORK: Profile = ("work", "Work");

pub(super) const GOOGLE: &str = include_str!("google.py");

/// Runs `body` with the main window open on `profiles`, which all need
/// a sign-in, and leaves the shared guest as it was.
fn with_profiles_that_ask(
    ctx: &mut Ctx,
    profiles: &[Profile],
    body: fn(&mut Ctx) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let result = ask_for_sign_ins(ctx, profiles).and_then(|()| body(ctx));
    // The next scenario must not find a browser, and the one that
    // proves that none opened least of all.
    let _ = ctx.guest.sh("pkill -x Safari");
    for (id, _) in profiles {
        let _ = ctx.vapor(&format!("auth logout --profile {id}"));
    }
    result.and(restore_keychain(ctx))
}

fn ask_for_sign_ins(ctx: &mut Ctx, profiles: &[Profile]) -> Result<(), Failure> {
    // A package built with no client of Google Drive takes one from the
    // environment, which an app gets when it starts.
    ctx.guest.sh_ok(&format!(
        "launchctl setenv {} {FAKE_CLIENT_ID} && launchctl setenv {} {FAKE_CLIENT_SECRET}",
        env::VAPOR_GDRIVE_CLIENT_ID,
        env::VAPOR_GDRIVE_CLIENT_SECRET
    ))?;
    for (id, name) in profiles {
        ctx.vapor_ok(&format!(
            "profiles add --id {id} --name {name} --provider gdrive \
             --local \"$HOME/VaporTest/drive-{id}\" --cloud /VaporTest-{id}"
        ))?;
    }
    restart_daemon(ctx)?;
    wait_until(
        Duration::from_secs(120),
        "the daemon to ask for every sign-in",
        || asking(ctx) == profiles.len(),
    )?;
    ctx.restart_app()?;
    ctx.open_main_window()?;
    for (id, _) in profiles {
        ctx.app().wait(
            NOTICE_SIGN_IN_BUTTON,
            Some(&row(id)),
            STATUS_TIMEOUT,
            &format!("the Overview to offer the sign-in of `{id}`"),
            Node::is_enabled,
        )?;
    }
    Ok(())
}

/// How many profiles the daemon holds for a sign-in.
fn asking(ctx: &Ctx) -> usize {
    ctx.status()
        .and_then(|status| {
            Some(
                status["profiles"]
                    .as_array()?
                    .iter()
                    .filter(|profile| profile["signInRequired"] == true)
                    .count(),
            )
        })
        .unwrap_or_default()
}

/// The part of the notice that is about one profile.
fn row(profile: &str) -> String {
    format!("id=notice.sign-in-profile.{profile}")
}

/// The processes of the sign-ins of `profile` that run, or of every
/// profile. The brackets keep the pattern from matching its own shell.
fn sign_in_processes(ctx: &Ctx, profile: Option<&str>) -> Result<Vec<String>, Failure> {
    let pattern = match profile {
        Some(profile) => format!("[v]apor auth login --profile {profile} "),
        None => "[v]apor auth login".to_string(),
    };
    Ok(ctx
        .guest
        .sh_ok(&format!("pgrep -f '{pattern}'; true"))?
        .split_whitespace()
        .map(str::to_string)
        .collect())
}

/// Brings the window of the app in front of the browser, as the user
/// does with Open Vapor.
fn go_back_to_the_app(ctx: &Ctx) -> Result<(), Failure> {
    ctx.open_main_window()?;
    wait_for_the_app_in_front(ctx)
}

/// Puts the browser, which runs, in front of the app again.
fn go_back_to_the_browser(ctx: &Ctx) -> Result<(), Failure> {
    ctx.guest.sh_ok("open -a Safari")?;
    wait_for_the_front(ctx, SAFARI)
}

/// Presses the button of `profile`, waits for the browser, and gives
/// the one process of the sign-in, which is none of `before`.
fn press_sign_in(ctx: &Ctx, profile: &str, before: &[String]) -> Result<String, Failure> {
    go_back_to_the_app(ctx)?;
    ctx.app()
        .click(NOTICE_SIGN_IN_BUTTON, Some(&row(profile)))?;
    let mut last = Vec::new();
    let process = wait_for(
        PROCESS_TIMEOUT,
        &format!("one new sign-in of `{profile}` to run, and no other"),
        || {
            last = sign_in_processes(ctx, Some(profile)).unwrap_or_default();
            match last.as_slice() {
                [only] if !before.contains(only) => Some(only.clone()),
                _ => None,
            }
        },
    )
    .map_err(|failure| Failure::new(format!("{failure}; before {before:?}, now {last:?}")))?;
    wait_for_the_front(ctx, SAFARI)?;
    Ok(process)
}

/// Waits until the row of `profile` says that its sign-in waits, with
/// an active button that starts another.
fn wait_for_the_wait(ctx: &Ctx, profile: &str) -> Result<(), Failure> {
    let row = row(profile);
    ctx.wait_text(
        NOTICE_SIGN_IN_PROGRESS,
        Some(&row),
        "sign_in_waiting_for_browser",
        READ_TIMEOUT,
    )?;
    let button = ctx.wait_text(
        NOTICE_SIGN_IN_BUTTON,
        Some(&row),
        "sign_in_again_button",
        READ_TIMEOUT,
    )?;
    ensure!(
        button.is_enabled(),
        "the button of `{profile}` is off while its sign-in waits"
    );
    Ok(())
}

fn sign_in_again(ctx: &mut Ctx) -> Result<(), Failure> {
    with_profiles_that_ask(ctx, &[HOME], |ctx| {
        let (home, _) = HOME;
        ctx.shot("sign-in-required")?;
        let first = press_sign_in(ctx, home, &[])?;
        go_back_to_the_app(ctx)?;
        wait_for_the_wait(ctx, home)?;
        ctx.shot("sign-in-waits")?;

        let second = press_sign_in(ctx, home, std::slice::from_ref(&first))?;
        ensure!(
            !ctx.guest.succeeds(&format!("kill -0 {first}")),
            "the process {first} of the first sign-in still runs"
        );
        ctx.note(format!(
            "the first sign-in was process {first}, the second is {second}"
        ));
        // The end of the first one is no news: the second waits on.
        go_back_to_the_app(ctx)?;
        hold_for(Duration::from_secs(5), "the second sign-in waits", || {
            sign_in_processes(ctx, None).is_ok_and(|all| all == [second.clone()])
                && ctx.app().lacks(NOTICE_ACTION_FAILURE, Some(MAIN_WINDOW))
        })?;
        wait_for_the_wait(ctx, home)?;
        ctx.shot("the-second-sign-in-waits")
    })
}

fn sign_ins_of_two_profiles(ctx: &mut Ctx) -> Result<(), Failure> {
    with_profiles_that_ask(ctx, &[HOME, WORK], |ctx| {
        let ((home, _), (work, _)) = (HOME, WORK);
        ctx.shot("two-sign-ins-required")?;
        let at_home = press_sign_in(ctx, home, &[])?;
        press_sign_in(ctx, work, &[])?;
        go_back_to_the_app(ctx)?;
        wait_for_the_wait(ctx, home)?;
        wait_for_the_wait(ctx, work)?;
        ctx.shot("both-sign-ins-wait")?;

        // The CLI looks at the keychain before it opens the browser, so
        // a locked one fails the new sign-in of one profile at once.
        ctx.guest
            .sh_ok(&format!("security lock-keychain {LOGIN_KEYCHAIN}"))?;
        ctx.app().click(NOTICE_SIGN_IN_BUTTON, Some(&row(work)))?;
        let reason = ctx.app().wait(
            NOTICE_ACTION_FAILURE,
            Some(&row(work)),
            READ_TIMEOUT,
            "the reason of the failed sign-in under its button",
            |node| node.text().contains(LOCKED_LOGIN_KEYCHAIN),
        )?;
        ctx.note(format!("under the button of Work: {}", reason.text()));
        ctx.wait_text(
            NOTICE_SIGN_IN_BUTTON,
            Some(&row(work)),
            "sign_in_button",
            READ_TIMEOUT,
        )?;
        ctx.shot("one-failed-and-one-waits")?;

        wait_for_the_wait(ctx, home)?;
        ensure!(
            ctx.app().lacks(NOTICE_ACTION_FAILURE, Some(&row(home))),
            "the reason of one profile shows at the other"
        );
        let running = sign_in_processes(ctx, None)?;
        ensure!(
            running == [at_home.clone()],
            "only the sign-in {at_home} must run, and these do: {running:?}"
        );
        ctx.guest
            .sh_ok(&format!(
                "security unlock-keychain -p {GUEST_PASSWORD} {LOGIN_KEYCHAIN}"
            ))
            .map(drop)
    })
}

fn quit_ends_a_sign_in(ctx: &mut Ctx) -> Result<(), Failure> {
    with_profiles_that_ask(ctx, &[HOME], |ctx| {
        let waiting = press_sign_in(ctx, HOME.0, &[])?;
        ctx.click_menu_item(MENU_QUIT)?;
        wait_until(PROCESS_TIMEOUT, "the app to end", || {
            !ctx.process_runs("Vapor")
        })?;
        wait_until(
            Duration::from_secs(5),
            &format!("the sign-in {waiting} to end with the app"),
            || sign_in_processes(ctx, None).is_ok_and(|all| all.is_empty()),
        )
    })
}

fn sign_in_brings_the_app_back(ctx: &mut Ctx) -> Result<(), Failure> {
    fs::write(ctx.dir().join("google.py"), GOOGLE)?;
    let result = with_profiles_that_ask(ctx, &[HOME, WORK], |ctx| {
        google(ctx, "start")?;
        // The window is open behind the browser. Open Vapor brings it to
        // the front, and so does a sign-in that the user accepts.
        press_sign_in(ctx, HOME.0, &[])?;
        ctx.shot("the-browser-is-in-front")?;
        go_back_to_the_app(ctx)?;
        ctx.shot("open-vapor-brings-the-window-back")?;
        go_back_to_the_browser(ctx)?;
        accept_and_come_back(ctx, HOME.0, "window-open")?;
        ensure!(
            ctx.app().exists(&row(WORK.0), Some(MAIN_WINDOW)),
            "the sign-in of one profile took the notice of the other away"
        );

        // The user closed the window while the browser had the page.
        press_sign_in(ctx, WORK.0, &[])?;
        go_back_to_the_app(ctx)?;
        ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
        ctx.app().wait_gone(MAIN_WINDOW, None)?;
        go_back_to_the_browser(ctx)?;
        accept_and_come_back(ctx, WORK.0, "window-closed")?;
        go_back_to_the_browser(ctx)?;
        ctx.shot("the-page-at-the-end")
    });
    let stopped = google(ctx, "stop");
    result.and(stopped)
}

/// Runs a step of the stand-in for Google in the guest.
pub(super) fn google(ctx: &Ctx, step: &str) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!(
            "python3 '{}/{}/google.py' {step}",
            guest_results(),
            ctx.slug
        ))
        .map(drop)
}

/// The user accepts in the browser. The browser shows the page of Vapor,
/// the app comes to the front with its window, and the notice of
/// `profile` goes.
fn accept_and_come_back(ctx: &mut Ctx, profile: &str, shot: &str) -> Result<(), Failure> {
    google(ctx, "accept")?;
    wait_for_the_app_in_front(ctx)?;
    Ui::new(ctx.guest, SAFARI).wait_for(AUTHORIZED_PAGE, None)?;
    ctx.shot(&format!("{shot}-the-app-is-back"))?;
    // Well inside one tick of the timer, the daemon has read the
    // sign-in and the app has read the daemon.
    wait_until(
        Duration::from_secs(25),
        &format!("the notice of `{profile}` to go"),
        || {
            ctx.app().exists(OVERVIEW_STATUS, Some(MAIN_WINDOW))
                && ctx.app().lacks(&row(profile), Some(MAIN_WINDOW))
        },
    )?;
    ctx.shot(&format!("{shot}-signed-in"))?;
    ensure!(
        sign_in_processes(ctx, None)?.is_empty(),
        "a command of the sign-in still runs"
    );
    Ok(())
}

pub(super) const SAFARI: &str = "com.apple.Safari";
/// The text of the page that `vapor auth login` answers the browser with.
const AUTHORIZED_PAGE: &str = "value=Vapor is authorized. You can close this tab.";

pub(super) fn wait_for_the_front(ctx: &Ctx, app: &str) -> Result<(), Failure> {
    let mut last = None;
    wait_until(
        PROCESS_TIMEOUT,
        &format!("`{app}` to be the app in front"),
        || {
            last = front_app(ctx);
            last.as_deref() == Some(app)
        },
    )
    .map_err(|failure| Failure::new(format!("{failure}; in front is {last:?}")))
}

/// Waits until macOS has the app in front, and the main window of the
/// app before the windows of every other app.
pub fn wait_for_the_app_in_front(ctx: &Ctx) -> Result<(), Failure> {
    wait_for_the_front(ctx, APP_BUNDLE_ID)?;
    wait_until(PROCESS_TIMEOUT, "the main window to be in front", || {
        let first = ui::windows(ctx.guest)
            .unwrap_or_default()
            .into_iter()
            // Layer 0 has the windows of apps, the one in front first.
            .find(|window| window.layer == 0);
        first.is_some_and(|window| window.owner == "Vapor") && ctx.app().exists(MAIN_WINDOW, None)
    })
}

/// The bundle identifier of the app that is in front.
fn front_app(ctx: &Ctx) -> Option<String> {
    let script = "id of app (path to frontmost application as text)";
    let output = ctx.guest.sh_ok(&format!("osascript -e '{script}'")).ok()?;
    Some(output.trim().to_string())
}
