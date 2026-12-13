//! The Activity pane: the events of the selected profile, in the words
//! of the daemon. The installed `vapor timeline --json` gives every
//! expected text, so a scenario compares the screen with the answer
//! that the app reads too.

use serde_json::Value;

use vapor_e2e::wait::{wait_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::timeline::{
    ACTION_ADDED, ACTION_REMOVED, INSTALL_PROFILE_ID, KIND_CONFIG, KIND_FILE, KIND_RECONCILE,
};

use crate::scenario::{
    APP_PATH, CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, OVERVIEW_STATUS,
    PROCESS_TIMEOUT, READ_TIMEOUT, SIDEBAR_OVERVIEW, STATUS_TIMEOUT, Scenario, Start,
};

const SIDEBAR_ACTIVITY: &str = "id=sidebar.activity";
const SWITCHER: &str = "id=sidebar.profile-switcher";
/// What the pane says when it has no event to show, and why.
const MESSAGE: &str = "id=activity.message";
const MESSAGE_DETAIL: &str = "id=activity.message-detail";
const EVENT_MESSAGE: &str = "id=activity.event-message";
const EVENT_KIND: &str = "id=activity.event-kind";
const OUTDATED: &str = "id=activity.outdated";
/// The buttons of a window, controls of macOS.
const CLOSE_BUTTON: &str = "subrole=AXCloseButton";
const MINIMIZE_BUTTON: &str = "subrole=AXMinimizeButton";

/// The one profile of a guest that starts with one.
const DEFAULT: &str = "default";
/// The two profiles of the other scenarios: the id and the name.
const WORK: (&str, &str) = ("work", "Work");
const HOME: (&str, &str) = ("home", "Home");

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V72",
            name: "activity-of-a-file",
            proves: "the Activity pane lists the events of the daemon with the newest first, and names a file that reached the cloud folder and, after its deletion on this Mac, the file that left it",
            guest: GuestKind::Shared(Start::Profile),
            run: activity_of_a_file,
        },
        Scenario {
            id: "V73",
            name: "activity-of-one-profile",
            proves: "with no profile the Activity pane says so; with two it lists the events of the selected one, and another selection changes the list; a change of the settings is in both, marked as one of all profiles",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: activity_of_one_profile,
        },
        Scenario {
            id: "V74",
            name: "activity-with-no-daemon",
            proves: "when the daemon stops answering the Activity pane keeps its list under a notice with the reason of the CLI, a pane that opens then shows the reason alone, and the list comes back with the daemon",
            guest: GuestKind::Shared(Start::Profile),
            run: activity_with_no_daemon,
        },
        Scenario {
            id: "V75",
            name: "activity-off-the-screen",
            proves: "the app asks for the timeline with each read of the daemon while the Activity pane is on the screen, and never while another pane shows, the window is minimized, or it is closed",
            guest: GuestKind::Shared(Start::Profile),
            run: activity_off_the_screen,
        },
    ]
}

// -- The daemon, as the installed CLI gives it ------------------------

fn wait_running(ctx: &Ctx, id: &str) -> Result<(), Failure> {
    wait_until(
        PROCESS_TIMEOUT,
        &format!("the daemon to run the profile `{id}`"),
        || {
            ctx.status().is_some_and(|status| {
                status["profiles"].as_array().is_some_and(|profiles| {
                    profiles
                        .iter()
                        .any(|profile| profile["id"] == id && profile["run"]["state"] == "running")
                })
            })
        },
    )
}

/// The events that the pane shows for a profile, the newest first.
fn events(ctx: &Ctx, profile: &str) -> Option<Vec<Value>> {
    let output = ctx.vapor("timeline --json").ok()?;
    if !output.status.success() {
        return None;
    }
    let answer: Value = serde_json::from_slice(&output.stdout).ok()?;
    let mut events = answer["entries"].as_array()?.clone();
    events
        .retain(|event| event["profileId"] == profile || event["profileId"] == INSTALL_PROFILE_ID);
    events.reverse();
    Some(events)
}

fn message(event: &Value) -> &str {
    event["message"].as_str().unwrap_or_default()
}

/// Waits for an event of this kind that names `subject`.
fn wait_event(ctx: &Ctx, profile: &str, kind: &str, subject: &str) -> Result<Value, Failure> {
    wait_for(
        STATUS_TIMEOUT,
        &format!("the timeline to have an event `{kind}` that names `{subject}`"),
        || {
            events(ctx, profile)?
                .into_iter()
                .find(|event| event["kind"] == kind && message(event).contains(subject))
        },
    )
}

/// Waits for the row of the file at `path` with this action.
fn wait_file(ctx: &Ctx, profile: &str, path: &str, action: &str) -> Result<Value, Failure> {
    wait_for(
        STATUS_TIMEOUT,
        &format!("the timeline to have a row `{action}` for the file `{path}`"),
        || {
            events(ctx, profile)?.into_iter().find(|event| {
                event["kind"] == KIND_FILE && event["path"] == path && event["action"] == action
            })
        },
    )
}

fn stop_daemon(ctx: &Ctx) -> Result<(), Failure> {
    ctx.vapor_ok("service stop")?;
    wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
        !ctx.process_runs("vapord")
    })
}

// -- The pane ---------------------------------------------------------

fn open_activity(ctx: &Ctx) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.app()
        .click(SIDEBAR_ACTIVITY, Some(MAIN_WINDOW))
        .map(drop)
}

/// The messages that the pane shows, from the top.
fn shown(ctx: &Ctx) -> Option<Vec<String>> {
    let identifier = EVENT_MESSAGE.trim_start_matches("id=");
    Some(
        ctx.app()
            .tree()
            .ok()?
            .iter()
            .filter(|node| node.id.as_deref() == Some(identifier))
            .map(|node| node.text().to_string())
            .collect(),
    )
}

/// Waits until the pane shows the events of `profile` from the newest
/// on. macOS gives only the rows that are on the screen, so a long list
/// is compared as far as it shows.
fn wait_list(ctx: &Ctx, profile: &str) -> Result<Vec<String>, Failure> {
    let mut last = (Vec::new(), Vec::new());
    wait_for(
        STATUS_TIMEOUT,
        &format!("the pane to list the events of `{profile}`"),
        || {
            let expected: Vec<String> = events(ctx, profile)?
                .iter()
                .map(|event| message(event).to_string())
                .collect();
            let shown = shown(ctx)?;
            let is_same = !shown.is_empty() && expected.starts_with(&shown);
            last = (shown, expected);
            is_same.then(|| last.0.clone())
        },
    )
    .map_err(|failure| {
        Failure::new(format!(
            "{failure}; the pane shows {:?}, the CLI gives {:?}",
            last.0, last.1
        ))
    })
}

/// Selects a profile in the switcher.
fn select_profile(ctx: &Ctx, (id, name): (&str, &str)) -> Result<(), Failure> {
    let item = format!("id=sidebar.profile.{id}");
    ctx.app().click(SWITCHER, Some(MAIN_WINDOW))?;
    ctx.app().click(&item, None)?;
    ctx.app().wait_gone(&item, None)?;
    ctx.app()
        .wait(
            SWITCHER,
            Some(MAIN_WINDOW),
            READ_TIMEOUT,
            &format!("the switcher to name \"{name}\""),
            |node| node.text() == name,
        )
        .map(drop)
}

/// The reason that the CLI gives when the daemon does not answer.
fn reason_of_no_answer(ctx: &Ctx) -> Result<String, Failure> {
    let output = ctx.vapor("timeline --json")?;
    ensure!(
        !output.status.success(),
        "`vapor timeline` answers with no daemon"
    );
    let text = String::from_utf8_lossy(&output.stderr);
    text.trim()
        .strip_prefix("vapor: ")
        .map(str::to_string)
        .ok_or_else(|| Failure::new(format!("`vapor timeline` gives no reason: {text}")))
}

// -- The scenarios ----------------------------------------------------

fn activity_of_a_file(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILE: &str = "meeting-notes.txt";
    wait_running(ctx, DEFAULT)?;
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_running(ctx, DEFAULT)?;
    ctx.guest
        .sh_ok(&format!("echo draft > ~/{LOCAL_ROOT}/{FILE}"))?;
    wait_until(STATUS_TIMEOUT, "the file to reach the cloud folder", || {
        ctx.guest.succeeds(&format!(
            "cmp -s ~/{LOCAL_ROOT}/{FILE} ~/{CLOUD_ROOT}/{FILE}"
        ))
    })?;

    let upload = wait_file(ctx, DEFAULT, FILE, ACTION_ADDED)?;

    open_activity(ctx)?;
    let before = wait_list(ctx, DEFAULT)?;
    ctx.shot("after-the-upload")?;
    ensure!(
        before.iter().any(|shown| shown == message(&upload)),
        "the pane does not show \"{}\": {before:?}",
        message(&upload)
    );

    ctx.guest.sh_ok(&format!("rm ~/{LOCAL_ROOT}/{FILE}"))?;
    let event = wait_file(ctx, DEFAULT, FILE, ACTION_REMOVED)?;
    ctx.app().wait(
        &format!("value={}", message(&event)),
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("the pane to show \"{}\"", message(&event)),
        |node| node.is_on_screen(),
    )?;
    let after = wait_list(ctx, DEFAULT)?;
    ctx.shot("after-the-deletion")?;
    ensure!(
        after.len() > before.len() && after.ends_with(&before),
        "the new events are not above the earlier ones: {after:?} after {before:?}"
    );
    ctx.note(format!("the pane shows: {}", message(&event)));
    Ok(())
}

fn activity_of_one_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    open_activity(ctx)?;
    ctx.wait_text(
        MESSAGE,
        Some(MAIN_WINDOW),
        "profile_switcher_empty",
        READ_TIMEOUT,
    )?;
    ctx.shot("no-profile")?;

    for (id, name) in [WORK, HOME] {
        ctx.vapor_ok(&format!(
            "profiles add --id {id} --name {name} --provider filesystem \
             --local \"$HOME/VaporTest/{id}\" --cloud \"$HOME/VaporTest/{id}-cloud\""
        ))?;
    }
    for (id, _) in [WORK, HOME] {
        wait_running(ctx, id)?;
        wait_event(ctx, id, KIND_RECONCILE, &format!("VaporTest/{id}"))?;
    }
    ctx.vapor_ok("config set timelineLimit 500")?;
    let settings = wait_event(ctx, INSTALL_PROFILE_ID, KIND_CONFIG, "timelineLimit")?;

    // The CLI added the profiles with the app open.
    ctx.app().wait(
        SWITCHER,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        "the switcher to name a profile",
        |node| [WORK.1, HOME.1].contains(&node.text()),
    )?;
    let mark = ctx
        .copy
        .get("activity_all_profiles_format")?
        .replace("%@", ctx.copy.get("activity_kind_config")?);
    for (profile, other) in [(HOME, WORK), (WORK, HOME)] {
        select_profile(ctx, profile)?;
        let list = wait_list(ctx, profile.0)?;
        ctx.shot(&format!("the-events-of-{}", profile.0))?;
        ensure!(
            list.iter().any(|shown| shown == message(&settings)),
            "the change of the settings is not in the list of `{}`: {list:?}",
            profile.0
        );
        ctx.app()
            .wait_for(&format!("value={mark}"), Some(MAIN_WINDOW))?;
        let folder = |id: &str| format!("VaporTest/{id}");
        ensure!(
            list.iter().any(|shown| shown.contains(&folder(profile.0)))
                && !list.iter().any(|shown| shown.contains(&folder(other.0))),
            "the list of `{}` does not have its own events alone: {list:?}",
            profile.0
        );
    }
    Ok(())
}

fn activity_with_no_daemon(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_running(ctx, DEFAULT)?;
    open_activity(ctx)?;
    let before = wait_list(ctx, DEFAULT)?;
    ensure!(
        ctx.app().lacks(OUTDATED, Some(MAIN_WINDOW)),
        "the pane calls a new list an old one"
    );

    stop_daemon(ctx)?;
    let reason = reason_of_no_answer(ctx)?;
    let notice = ctx
        .copy
        .get("activity_outdated_format")?
        .replace("%@", &reason);
    ctx.app().wait(
        OUTDATED,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("the pane to say \"{notice}\""),
        |node| node.text() == notice,
    )?;
    ctx.shot("the-daemon-stopped")?;
    let kept = shown(ctx).unwrap_or_default();
    ensure!(
        !kept.is_empty() && kept.ends_with(&before[before.len() - 1..]),
        "the pane did not keep its list: {kept:?}, and before {before:?}"
    );

    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    ctx.app().wait_gone(MAIN_WINDOW, None)?;
    open_activity(ctx)?;
    ctx.wait_text(
        MESSAGE,
        Some(MAIN_WINDOW),
        "activity_unreadable_title",
        READ_TIMEOUT,
    )?;
    ctx.app().wait(
        MESSAGE_DETAIL,
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        &format!("the pane to give the reason \"{reason}\""),
        |node| node.text() == reason,
    )?;
    ctx.shot("opened-with-no-daemon")?;

    ctx.vapor_ok("service start")?;
    wait_running(ctx, DEFAULT)?;
    wait_list(ctx, DEFAULT)?;
    ctx.shot("the-daemon-is-back")
}

/// How many times the app started a `vapor` command whose arguments
/// start with `command`, as its log says.
fn commands(ctx: &Ctx, command: &str) -> Result<usize, Failure> {
    let count = ctx.guest.sh_ok(&format!(
        "grep -c 'Running vapor CLI command.*{command}' ~/.vapor/logs/vapor.log; true"
    ))?;
    count
        .trim()
        .parse()
        .map_err(|error| Failure::new(format!("`{count}` is not a count: {error}")))
}

const TIMELINE: &str = "timeline --json";

/// Waits for two more reads of the daemon by the timer of the app, and
/// gives how many times the app asked for the timeline meanwhile. The
/// second read starts after everything that the first one caused.
fn timelines_in_two_reads(ctx: &Ctx, place: &str) -> Result<usize, Failure> {
    const READ: &str = "service status --json";
    let reads = commands(ctx, READ)?;
    let timelines = commands(ctx, TIMELINE)?;
    wait_until(
        STATUS_TIMEOUT * 2,
        &format!("two reads of the daemon {place}"),
        || commands(ctx, READ).is_ok_and(|count| count >= reads + 2),
    )?;
    Ok(commands(ctx, TIMELINE)? - timelines)
}

fn activity_off_the_screen(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_running(ctx, DEFAULT)?;
    // The app logs each command that it starts at the level `debug`.
    ctx.guest.sh_ok("pkill -x Vapor; true")?;
    wait_until(PROCESS_TIMEOUT, "the app to end", || {
        !ctx.process_runs("Vapor")
    })?;
    ctx.guest
        .sh_ok(&format!("open --env VAPOR_LOG_LEVEL=debug '{APP_PATH}'"))?;
    ctx.wait_menu_bar_item()?;

    ctx.open_main_window()?;
    ctx.app().wait_for(OVERVIEW_STATUS, Some(MAIN_WINDOW))?;
    let expect_none = |ctx: &Ctx, place: &str| {
        let count = timelines_in_two_reads(ctx, place)?;
        ensure!(
            count == 0,
            "the app read the timeline {count} time(s) {place}"
        );
        Ok(())
    };
    expect_none(ctx, "with another pane on the screen")?;

    ctx.app().click(SIDEBAR_ACTIVITY, Some(MAIN_WINDOW))?;
    wait_list(ctx, DEFAULT)?;
    let count = timelines_in_two_reads(ctx, "with the pane on the screen")?;
    ensure!(
        (1..=2).contains(&count),
        "two reads of the daemon gave {count} reads of the timeline"
    );
    ctx.note(format!(
        "with the pane on the screen, two reads of the daemon gave {count} of the timeline"
    ));

    ctx.app().click(MINIMIZE_BUTTON, Some(MAIN_WINDOW))?;
    ctx.shot("minimized")?;
    expect_none(ctx, "with the window minimized")?;

    let before = commands(ctx, TIMELINE)?;
    ctx.open_main_window()?;
    wait_until(READ_TIMEOUT, "a read for the pane that is back", || {
        commands(ctx, TIMELINE).is_ok_and(|count| count > before)
    })?;
    ctx.app()
        .wait(
            EVENT_KIND,
            Some(MAIN_WINDOW),
            READ_TIMEOUT,
            "the pane to show its events again",
            |node| node.is_on_screen(),
        )
        .map(drop)?;

    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    ctx.app().wait_gone(MAIN_WINDOW, None)?;
    expect_none(ctx, "with the window closed")?;
    ctx.open_main_window()?;
    ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
    ctx.app()
        .wait_for(OVERVIEW_STATUS, Some(MAIN_WINDOW))
        .map(drop)
}
