//! Activity: the events of the selected profile, with a run of synced
//! files as one group. A row of a file says in a few words what happened,
//! and in the words of the daemon under the pointer; a row of any other
//! event has the words of the daemon. The installed `vapor timeline
//! --json` gives every expected text, so a scenario compares the screen
//! with the answer that the app reads too.

use std::time::Duration;

use serde_json::Value;

use vapor_e2e::wait::{wait_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::config::{DEFAULT_TIMELINE_LIMIT, KEY_TIMELINE_LIMIT};
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;
use vapor_shared::constants::timeline::{
    ACTION_ADDED, ACTION_MOVED, ACTION_REMOVED, INSTALL_PROFILE_ID, KIND_CONFIG, KIND_FILE,
    KIND_RECONCILE, MIN_ENTRIES,
};

use crate::scenario::{
    APP_PATH, CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, OVERVIEW_STATUS,
    PROCESS_TIMEOUT, READ_TIMEOUT, SIDEBAR_ACTIVITY, SIDEBAR_OVERVIEW, STATUS_TIMEOUT, Scenario,
    SettingsPage, Start,
};
use crate::scenarios::window::{HOME, WORK, select_profile, wait_a_profile};
use crate::ui::Node;

/// The choice between the files and everything.
const FILTER: &str = "id=activity.filter";
/// What the pane says when it has no event to show, and why.
const MESSAGE: &str = "id=activity.message";
const EVENT_MESSAGE: &str = "id=activity.event-message";
const EVENT_KIND: &str = "id=activity.event-kind";
const OUTDATED: &str = "id=activity.outdated";
/// The row of a group of files, and the name and the size of a file.
const FILE_RUN: &str = "id=activity.file-run";
const FILE_NAME: &str = "id=activity.file-name";
const FILE_SIZE: &str = "id=activity.file-size";
/// The line under the list: how many older files it no longer has.
const OLDER_FILES: &str = "id=activity.older-files";
/// The buttons of a window, controls of macOS.
const CLOSE_BUTTON: &str = "subrole=AXCloseButton";
const MINIMIZE_BUTTON: &str = "subrole=AXMinimizeButton";

/// The one profile of a guest that starts with one.
const DEFAULT: &str = DEFAULT_PROFILE_ID;

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V72",
            name: "activity-of-a-file",
            proves: "Activity names a file that reached the cloud folder and leaves out what Vapor notes about itself, and with Everything it lists the events of the daemon with the newest first; after its deletion on this Mac the two rows of the file are one closed group that says what they did, and it opens to the deletion above the upload",
            guest: GuestKind::Shared(Start::Profile),
            run: activity_of_a_file,
        },
        Scenario {
            id: "V73",
            name: "activity-of-one-profile",
            proves: "with no profile Activity says so; with two it lists the events of the selected one, and another selection changes the list; a change of the settings is in both, marked as one of all profiles",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: activity_of_one_profile,
        },
        Scenario {
            id: "V74",
            name: "activity-with-no-daemon",
            proves: "when the daemon stops answering Activity keeps its list under a notice with the reason of the CLI, a page that opens then shows the same list and the same notice, and the notice goes when the daemon is back",
            guest: GuestKind::Shared(Start::Profile),
            run: activity_with_no_daemon,
        },
        Scenario {
            id: "V75",
            name: "activity-off-the-screen",
            proves: "the app asks for the timeline with each read of the daemon while Activity is on the screen, and never while Settings shows, the window is minimized, or it is closed",
            guest: GuestKind::Shared(Start::Profile),
            run: activity_off_the_screen,
        },
        Scenario {
            id: "V107",
            name: "activity-of-a-group-of-files",
            proves: "files that sync one after the other are one row that gives their number, their direction, and what they did; it opens to the files and closes again, and it stays open while more files join it",
            guest: GuestKind::Shared(Start::Profile),
            run: activity_of_a_group_of_files,
        },
        Scenario {
            id: "V108",
            name: "activity-of-a-file-alone",
            proves: "a file alone is a plain row with its name, what happened to it, its size, and the words of the daemon under the pointer; those of a move name the old place; when the timeline no longer has older files, the group of the oldest one says \"At least\" and the line under the list gives their number",
            guest: GuestKind::Shared(Start::Profile),
            run: activity_of_a_file_alone,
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

/// The answer of `vapor timeline --json`.
fn timeline(ctx: &Ctx) -> Option<Value> {
    let output = ctx.vapor("timeline --json").ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

/// The events that the pane shows for a profile, the newest first.
fn events(ctx: &Ctx, profile: &str) -> Option<Vec<Value>> {
    let answer = timeline(ctx)?;
    let mut events = answer["entries"].as_array()?.clone();
    events
        .retain(|event| event["profileId"] == profile || event["profileId"] == INSTALL_PROFILE_ID);
    events.reverse();
    Some(events)
}

fn message(event: &Value) -> &str {
    event["message"].as_str().unwrap_or_default()
}

/// A text of the daemon as a line on a page, where it begins with a
/// capital letter.
pub fn as_sentence(text: &str) -> String {
    let mut letters = text.chars();
    letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}

/// The words of the daemon for an event, as Activity shows them.
pub(super) fn words(event: &Value) -> String {
    as_sentence(message(event))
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
    wait_file_within(ctx, STATUS_TIMEOUT, profile, path, action)
}

/// [`wait_file`] with its limit, for a cloud that takes its time.
pub(super) fn wait_file_within(
    ctx: &Ctx,
    limit: Duration,
    profile: &str,
    path: &str,
    action: &str,
) -> Result<Value, Failure> {
    wait_for(
        limit,
        &format!("the timeline to have a row `{action}` for the file `{path}`"),
        || {
            events(ctx, profile)?.into_iter().find(|event| {
                event["kind"] == KIND_FILE && event["path"] == path && event["action"] == action
            })
        },
    )
}

/// Starts the daemon again on neutral inputs, so that the timeline holds
/// the events of this scenario alone, and waits for the scan at its
/// start, whose row would end a group of files.
pub(super) fn fresh_timeline(ctx: &Ctx) -> Result<(), Failure> {
    wait_running(ctx, DEFAULT)?;
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_running(ctx, DEFAULT)?;
    wait_event(ctx, DEFAULT, KIND_RECONCILE, LOCAL_ROOT).map(drop)
}

/// Writes each file in the local folder, and waits for its row.
fn write_files(ctx: &Ctx, names: &[&str]) -> Result<(), Failure> {
    let writes: Vec<String> = names
        .iter()
        .map(|name| format!("echo {name} > ~/{LOCAL_ROOT}/{name}"))
        .collect();
    ctx.guest.sh_ok(&writes.join(" && "))?;
    for name in names {
        wait_file(ctx, DEFAULT, name, ACTION_ADDED)?;
    }
    Ok(())
}

/// Removes files of the local folder and waits until they left the cloud
/// folder too, so that no row of theirs comes into the next scenario.
fn remove_files(ctx: &Ctx, names: &[&str]) -> Result<(), Failure> {
    let paths: Vec<String> = names
        .iter()
        .map(|name| format!("~/{LOCAL_ROOT}/{name}"))
        .collect();
    ctx.guest.sh_ok(&format!("rm -r {}", paths.join(" ")))?;
    let checks: Vec<String> = names
        .iter()
        .map(|name| format!("test ! -e ~/{CLOUD_ROOT}/{name}"))
        .collect();
    wait_until(
        STATUS_TIMEOUT,
        "the files to leave the cloud folder",
        || ctx.guest.succeeds(&checks.join(" && ")),
    )
}

fn stop_daemon(ctx: &Ctx) -> Result<(), Failure> {
    ctx.vapor_ok("service stop")?;
    wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
        !ctx.process_runs("vapord")
    })
}

// -- The pane ---------------------------------------------------------

/// Opens Activity, which shows the files and what concerns the user.
fn open_files(ctx: &Ctx) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.app()
        .click(SIDEBAR_ACTIVITY, Some(MAIN_WINDOW))
        .map(drop)
}

/// Opens Activity with everything that the daemon noted.
pub fn open_activity(ctx: &Ctx) -> Result<(), Failure> {
    open_files(ctx)?;
    show_everything(ctx)
}

fn show_everything(ctx: &Ctx) -> Result<(), Failure> {
    let item = format!("title={}", ctx.copy.get("activity_filter_everything")?);
    ctx.app().open_menu(FILTER)?;
    ctx.app().wait(
        &item,
        None,
        READ_TIMEOUT,
        "the choice of Activity to offer everything",
        Node::is_on_screen,
    )?;
    ctx.app().click(&item, None)?;
    ctx.app().wait_gone(&item, None)
}

/// The controls of the app with this identifier, from the top.
fn nodes(ctx: &Ctx, selector: &str) -> Option<Vec<Node>> {
    let identifier = selector.trim_start_matches("id=");
    Some(
        ctx.app()
            .tree()
            .ok()?
            .into_iter()
            .filter(|node| node.id.as_deref() == Some(identifier))
            .collect(),
    )
}

/// What the pane says of each event in the words of the daemon, from the
/// top: the line of the row, and for a file what its name explains.
pub fn shown(ctx: &Ctx) -> Option<Vec<String>> {
    let has = |node: &Node, selector: &str| {
        node.id.as_deref() == Some(selector.trim_start_matches("id="))
    };
    Some(
        ctx.app()
            .tree()
            .ok()?
            .iter()
            .filter_map(|node| {
                if has(node, FILE_NAME) {
                    Some(node.help.clone().unwrap_or_default())
                } else {
                    has(node, EVENT_MESSAGE).then(|| node.text().to_string())
                }
            })
            .collect(),
    )
}

/// What the row of each file says under its name, from the top.
pub(super) fn what_happened(ctx: &Ctx) -> Option<Vec<String>> {
    Some(
        nodes(ctx, FILE_SIZE)?
            .iter()
            .map(|node| node.text().to_string())
            .collect(),
    )
}

/// The names of the files that the pane shows, from the top.
fn names(ctx: &Ctx) -> Option<Vec<String>> {
    Some(
        nodes(ctx, FILE_NAME)?
            .iter()
            .filter(|node| node.is_on_screen())
            .map(|node| node.text().to_string())
            .collect(),
    )
}

/// Waits until the pane shows the names of these files.
fn wait_names(ctx: &Ctx, files: &[&str]) -> Result<(), Failure> {
    let mut last = Vec::new();
    wait_for(
        READ_TIMEOUT,
        &format!("the pane to name the files {files:?}"),
        || {
            last = names(ctx)?;
            files
                .iter()
                .all(|file| last.iter().any(|name| name == file))
                .then_some(())
        },
    )
    .map_err(|failure| Failure::new(format!("{failure}; the pane names {last:?}")))
}

/// What VoiceOver reads for a group of files: its title, what its files
/// did, and its time.
fn label(run: &Node) -> &str {
    run.desc
        .as_deref()
        .filter(|text| !text.is_empty())
        .or(run.title.as_deref())
        .unwrap_or_default()
}

/// Whether a group gives this title and each of these actions.
fn says(run: &Node, title: &str, actions: &[String]) -> bool {
    let label = label(run);
    label.starts_with(&format!("{title}, "))
        && actions.iter().all(|action| label.contains(action.as_str()))
}

/// The title of a group of `files` files that went to the cloud.
fn title_up(ctx: &Ctx, files: usize) -> Result<String, Failure> {
    let files = match files {
        1 => ctx.copy.get("activity_run_files_one")?.to_string(),
        count => ctx
            .copy
            .get("activity_run_files_format")?
            .replace("%lld", &count.to_string()),
    };
    Ok(ctx
        .copy
        .get("activity_run_up_format")?
        .replace("%@", &files))
}

/// What `count` files of a group did, in the words of `key`.
fn did(ctx: &Ctx, key: &str, count: usize) -> Result<String, Failure> {
    Ok(ctx.copy.get(key)?.replace("%lld", &count.to_string()))
}

/// Waits until the pane shows a group of files that `accept` takes.
fn wait_run(ctx: &Ctx, what: &str, accept: impl Fn(&Node) -> bool) -> Result<Node, Failure> {
    let mut last = Vec::new();
    wait_for(STATUS_TIMEOUT, what, || {
        let runs = nodes(ctx, FILE_RUN)?;
        last = runs
            .iter()
            .map(|run| {
                format!(
                    "{} ({})",
                    label(run),
                    run.value.as_deref().unwrap_or_default()
                )
            })
            .collect();
        runs.into_iter().find(|run| accept(run))
    })
    .map_err(|failure| Failure::new(format!("{failure}; the pane shows the groups {last:?}")))
}

/// Opens or closes a group of files through accessibility, as VoiceOver
/// does: a press on its row, which the driver finds by its label.
fn press_run(ctx: &Ctx, run: &Node) -> Result<(), Failure> {
    let attribute = if run.desc.as_deref().is_some_and(|text| !text.is_empty()) {
        "desc"
    } else {
        "title"
    };
    ctx.app()
        .press(&format!("{attribute}={}", label(run)), Some(MAIN_WINDOW))
        .map(drop)
}

/// Opens each closed group of files, so that each event has a row of its
/// own. Gives whether every group was open already.
fn open_runs(ctx: &Ctx) -> Option<bool> {
    let closed = ctx.copy.get("row_closed").ok()?;
    let mut were_open = true;
    for run in nodes(ctx, FILE_RUN)? {
        if run.value.as_deref() == Some(closed) {
            press_run(ctx, &run).ok()?;
            were_open = false;
        }
    }
    Some(were_open)
}

/// Waits until the pane shows the events of `profile` from the newest
/// on, with each group of files open. macOS gives only the rows that are
/// on the screen, so a long list is compared as far as it shows.
pub(super) fn wait_list(ctx: &Ctx, profile: &str) -> Result<Vec<String>, Failure> {
    let mut last = (Vec::new(), Vec::new());
    let mut opening = false;
    wait_for(
        STATUS_TIMEOUT,
        &format!("the pane to list the events of `{profile}`"),
        || {
            // A group that opens now shows its rows at a later read.
            opening = !open_runs(ctx)?;
            if opening {
                return None;
            }
            let expected: Vec<String> = events(ctx, profile)?.iter().map(words).collect();
            let shown = shown(ctx)?;
            let is_same = !shown.is_empty() && expected.starts_with(&shown);
            last = (shown, expected);
            is_same.then(|| last.0.clone())
        },
    )
    .map_err(|failure| {
        let closed = if opening {
            "; a group stays closed after a press"
        } else {
            ""
        };
        Failure::new(format!(
            "{failure}{closed}; the pane shows {:?}, the CLI gives {:?}",
            last.0, last.1
        ))
    })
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
    fresh_timeline(ctx)?;
    ctx.guest
        .sh_ok(&format!("echo draft > ~/{LOCAL_ROOT}/{FILE}"))?;
    wait_until(STATUS_TIMEOUT, "the file to reach the cloud folder", || {
        ctx.guest.succeeds(&format!(
            "cmp -s ~/{LOCAL_ROOT}/{FILE} ~/{CLOUD_ROOT}/{FILE}"
        ))
    })?;

    let upload = wait_file(ctx, DEFAULT, FILE, ACTION_ADDED)?;

    open_files(ctx)?;
    wait_names(ctx, &[FILE])?;
    ctx.shot("the-files")?;
    let files = shown(ctx).unwrap_or_default();
    ensure!(
        files == [words(&upload)],
        "the pane must show the file alone, not {files:?}"
    );
    show_everything(ctx)?;
    let before = wait_list(ctx, DEFAULT)?;
    wait_names(ctx, &[FILE])?;
    ctx.shot("after-the-upload")?;
    ensure!(
        before.len() > 1 && before.contains(&words(&upload)),
        "the pane does not show \"{}\" and what Vapor noted: {before:?}",
        words(&upload)
    );

    ctx.guest.sh_ok(&format!("rm ~/{LOCAL_ROOT}/{FILE}"))?;
    let removal = wait_file(ctx, DEFAULT, FILE, ACTION_REMOVED)?;
    // Two rows of one file, a moment apart: one group that counts one
    // file, closed until the user opens it.
    let closed = ctx.copy.get("row_closed")?;
    let title = title_up(ctx, 1)?;
    let actions = [
        did(ctx, "activity_run_added_format", 1)?,
        did(ctx, "activity_run_removed_format", 1)?,
    ];
    let run = wait_run(
        ctx,
        &format!("the pane to show one closed group \"{title}\""),
        |run| run.value.as_deref() == Some(closed) && says(run, &title, &actions),
    )?;
    ensure!(
        names(ctx).is_some_and(|names| names.is_empty()),
        "a closed group shows the names of its files"
    );
    ctx.shot("after-the-deletion")?;

    let after = wait_list(ctx, DEFAULT)?;
    let open = ctx.copy.get("row_open")?;
    wait_run(ctx, "the group to say that it is open", |run| {
        run.value.as_deref() == Some(open) && says(run, &title, &actions)
    })?;
    ctx.shot("the-group-open")?;
    ensure!(
        after.len() > before.len() && after.ends_with(&before) && after.contains(&words(&removal)),
        "the open group does not show the deletion above the earlier events: {after:?} after {before:?}"
    );
    ctx.note(format!("the group says: {}", label(&run)));
    Ok(())
}

fn activity_of_one_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    open_activity(ctx)?;
    ctx.wait_text(MESSAGE, Some(MAIN_WINDOW), "no_profile_title", READ_TIMEOUT)?;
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
    wait_a_profile(ctx, &[WORK.1, HOME.1])?;
    let mark = ctx
        .copy
        .get("activity_all_profiles_format")?
        .replace("%@", ctx.copy.get("activity_kind_config")?);
    for (profile, other) in [(HOME, WORK), (WORK, HOME)] {
        select_profile(ctx, profile)?;
        let list = wait_list(ctx, profile.0)?;
        ctx.shot(&format!("the-events-of-{}", profile.0))?;
        ensure!(
            list.contains(&words(&settings)),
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
    // What the app knew last stands there again, and says that it is old.
    ctx.app().wait(
        OUTDATED,
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        &format!("the page that opens to say \"{notice}\""),
        |node| node.text() == notice,
    )?;
    let again = shown(ctx).unwrap_or_default();
    ensure!(
        again == kept,
        "the page that opens shows {again:?}, and before it had {kept:?}"
    );
    ctx.shot("opened-with-no-daemon")?;

    ctx.vapor_ok("service start")?;
    wait_running(ctx, DEFAULT)?;
    wait_list(ctx, DEFAULT)?;
    ctx.app().wait_gone(OUTDATED, Some(MAIN_WINDOW))?;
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

/// A read of the daemon, by the timer of the app or after a message of the
/// daemon. Only the timer asks for the status of the service before it.
const LOOK: &str = "arguments=status --json";

/// The most reads of the daemon in the time of two reads by the timer. The
/// clicks of a scenario change what the daemon says, and each change is a read.
const MOST_LOOKS: usize = 6;

/// How many times the app read the daemon, and how many times it asked for the
/// timeline, both by one read of its log.
fn looks_and_timelines(ctx: &Ctx) -> Result<[usize; 2], Failure> {
    let log = ctx
        .guest
        .sh_ok("grep 'Running vapor CLI command' ~/.vapor/logs/vapor.log; true")?;
    Ok([LOOK, TIMELINE].map(|command| log.lines().filter(|line| line.contains(command)).count()))
}

/// Waits for two more reads of the daemon by the timer of the app, and
/// gives how many times the app read the daemon meanwhile, and how many
/// times it asked for the timeline. The second read starts after everything
/// that the first one caused.
fn in_two_reads(ctx: &Ctx, place: &str) -> Result<[usize; 2], Failure> {
    const READ: &str = "service status --json";
    let reads = commands(ctx, READ)?;
    let before = looks_and_timelines(ctx)?;
    wait_until(
        STATUS_TIMEOUT * 2,
        &format!("two reads of the daemon {place}"),
        || commands(ctx, READ).is_ok_and(|count| count >= reads + 2),
    )?;
    let after = looks_and_timelines(ctx)?;
    Ok([after[0] - before[0], after[1] - before[1]])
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

    // Home and the menu show the last files, so they read it too.
    ctx.open_settings(SettingsPage::First)?;
    let expect_none = |ctx: &Ctx, place: &str| {
        let [_, count] = in_two_reads(ctx, place)?;
        ensure!(
            count == 0,
            "the app read the timeline {count} time(s) {place}"
        );
        Ok(())
    };
    expect_none(ctx, "with Settings on the screen")?;

    ctx.app().click(SIDEBAR_ACTIVITY, Some(MAIN_WINDOW))?;
    show_everything(ctx)?;
    wait_list(ctx, DEFAULT)?;
    let [looks, count] = in_two_reads(ctx, "with the pane on the screen")?;
    ensure!(
        looks <= MOST_LOOKS,
        "the app read the daemon {looks} times in two reads by its timer"
    );
    // The read that brought the pane to the screen can end in this time.
    ensure!(
        (1..=looks + 1).contains(&count),
        "{looks} reads of the daemon gave {count} reads of the timeline"
    );
    ctx.note(format!(
        "with the pane on the screen, {looks} reads of the daemon gave {count} of the timeline"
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

fn activity_of_a_group_of_files(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILES: [&str; 5] = [
        "group-1.txt",
        "group-2.txt",
        "group-3.txt",
        "group-4.txt",
        "group-5.txt",
    ];
    fresh_timeline(ctx)?;
    let closed = ctx.copy.get("row_closed")?;
    let open = ctx.copy.get("row_open")?;

    write_files(ctx, &FILES[..3])?;
    open_activity(ctx)?;
    let three = title_up(ctx, 3)?;
    let added = [did(ctx, "activity_run_added_format", 3)?];
    let run = wait_run(
        ctx,
        &format!("the pane to show one closed group \"{three}\""),
        |run| run.value.as_deref() == Some(closed) && says(run, &three, &added),
    )?;
    ensure!(
        names(ctx).is_some_and(|names| names.is_empty()),
        "a closed group shows the names of its files"
    );
    ctx.shot("a-closed-group")?;

    press_run(ctx, &run)?;
    wait_run(ctx, "the group to open", |run| {
        run.value.as_deref() == Some(open) && says(run, &three, &added)
    })?;
    wait_names(ctx, &FILES[..3])?;
    ctx.shot("an-open-group")?;

    write_files(ctx, &FILES[3..])?;
    let five = title_up(ctx, 5)?;
    let added = [did(ctx, "activity_run_added_format", 5)?];
    let run = wait_run(ctx, &format!("the open group to say \"{five}\""), |run| {
        run.value.as_deref() == Some(open) && says(run, &five, &added)
    })?;
    wait_names(ctx, &FILES)?;
    ctx.shot("more-files-in-the-open-group")?;

    press_run(ctx, &run)?;
    wait_run(ctx, "the group to close", |run| {
        run.value.as_deref() == Some(closed) && says(run, &five, &added)
    })?;
    wait_until(READ_TIMEOUT, "the names of the files to go away", || {
        names(ctx).is_some_and(|names| names.is_empty())
    })?;
    ctx.shot("closed-again")?;
    ctx.note(format!("the group says: {}", label(&run)));
    remove_files(ctx, &FILES)
}

/// Waits until the row of `name` explains the event in the words of the
/// daemon.
fn expect_words(ctx: &Ctx, name: &str, event: &Value) -> Result<(), Failure> {
    let expected = words(event);
    wait_until(
        READ_TIMEOUT,
        &format!("the row of `{name}` to explain \"{expected}\""),
        || {
            nodes(ctx, FILE_NAME).is_some_and(|rows| {
                rows.iter()
                    .any(|row| row.text() == name && row.help.as_deref() == Some(&expected))
            })
        },
    )
}

fn activity_of_a_file_alone(ctx: &mut Ctx) -> Result<(), Failure> {
    const ALONE: &str = "alone.txt";
    const MOVED: &str = "moved.txt";
    const MANY: &str = "many";
    /// A size and the way macOS writes it for a file.
    const SIZE: (u64, &str) = (5_000, "5 kB");
    // macOS puts a space that does not break into a size.
    let plain = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    fresh_timeline(ctx)?;

    ctx.guest.sh_ok(&format!(
        "head -c {} /dev/zero > ~/{LOCAL_ROOT}/{ALONE}",
        SIZE.0
    ))?;
    let added = wait_file(ctx, DEFAULT, ALONE, ACTION_ADDED)?;
    open_activity(ctx)?;
    wait_names(ctx, &[ALONE])?;
    let detail = ctx
        .copy
        .get("facts_format")?
        .replacen("%@", ctx.copy.get("file_added_cloud")?, 1)
        .replacen("%@", SIZE.1, 1);
    ctx.app().wait(
        FILE_SIZE,
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        &format!("the row to say \"{detail}\""),
        |node| plain(node.text()) == detail,
    )?;
    expect_words(ctx, ALONE, &added)?;
    ensure!(
        nodes(ctx, FILE_RUN).is_some_and(|runs| runs.is_empty()),
        "a file alone is in a group"
    );
    ctx.shot("a-file-alone")?;

    // The move joins the row of the upload: one group of one file.
    ctx.guest
        .sh_ok(&format!("mv ~/{LOCAL_ROOT}/{ALONE} ~/{LOCAL_ROOT}/{MOVED}"))?;
    let moved = wait_file(ctx, DEFAULT, MOVED, ACTION_MOVED)?;
    ensure!(
        message(&moved).contains(ALONE),
        "the row of the move does not name the old place: {}",
        message(&moved)
    );
    let closed = ctx.copy.get("row_closed")?;
    let one = title_up(ctx, 1)?;
    let actions = [
        did(ctx, "activity_run_added_format", 1)?,
        did(ctx, "activity_run_moved_format", 1)?,
    ];
    let run = wait_run(
        ctx,
        &format!("the pane to show one closed group \"{one}\""),
        |run| run.value.as_deref() == Some(closed) && says(run, &one, &actions),
    )?;
    press_run(ctx, &run)?;
    let open = ctx.copy.get("row_open")?;
    wait_run(ctx, "the group to say that it is open", |run| {
        run.value.as_deref() == Some(open) && says(run, &one, &actions)
    })?;
    wait_names(ctx, &[MOVED])?;
    expect_words(ctx, MOVED, &moved)?;
    ctx.shot("a-move")?;

    // More files than the list keeps.
    let count = MIN_ENTRIES + 6;
    ctx.vapor_ok(&format!("config set {KEY_TIMELINE_LIMIT} {MIN_ENTRIES}"))?;
    wait_event(ctx, INSTALL_PROFILE_ID, KIND_CONFIG, KEY_TIMELINE_LIMIT)?;
    ctx.guest.sh_ok(&format!(
        "mkdir ~/{LOCAL_ROOT}/{MANY} && for i in $(seq 1 {count}); do echo $i > ~/{LOCAL_ROOT}/{MANY}/$i.txt; done"
    ))?;
    wait_until(
        STATUS_TIMEOUT,
        "every file to have a row, listed or no longer listed",
        || {
            timeline(ctx).is_some_and(|answer| {
                let listed = answer["entries"].as_array().map_or(0, |entries| {
                    entries
                        .iter()
                        .filter(|entry| entry["kind"] == KIND_FILE && entry["profileId"] == DEFAULT)
                        .count()
                });
                let older = answer["olderFiles"][DEFAULT].as_u64().unwrap_or_default();
                listed as u64 + older >= count as u64 + 2
            })
        },
    )?;

    let format = ctx.copy.get("activity_run_at_least_format")?;
    let at_least = format.split("%@").next().unwrap_or_default();
    let format = ctx.copy.get("activity_run_up_format")?;
    let up = format.split("%@").last().unwrap_or_default();
    let run = wait_run(
        ctx,
        "the pane to show a group that says it may have had more files",
        |run| label(run).starts_with(at_least) && label(run).contains(up),
    )?;
    let one = ctx.copy.get("activity_older_files_one")?;
    let format = ctx.copy.get("activity_older_files_format")?;
    let mut last = (String::new(), String::new());
    wait_for(
        STATUS_TIMEOUT,
        "the line under the list to give the number of the older files",
        || {
            let older = timeline(ctx)?["olderFiles"][DEFAULT]
                .as_u64()
                .filter(|older| *older > 0)?;
            let expected = match older {
                1 => one.to_string(),
                older => format.replace("%lld", &older.to_string()),
            };
            let shown = ctx
                .app()
                .find(OLDER_FILES, Some(MAIN_WINDOW))
                .ok()
                .flatten()
                .map(|node| node.text().to_string())
                .unwrap_or_default();
            let is_same = shown == expected;
            last = (shown, expected);
            is_same.then_some(())
        },
    )
    .map_err(|failure| {
        Failure::new(format!(
            "{failure}; the pane says \"{}\", the CLI counts \"{}\"",
            last.0, last.1
        ))
    })?;
    ctx.shot("what-the-pane-no-longer-has")?;
    ctx.note(format!(
        "the group says: {}; and under the list: {}",
        label(&run),
        last.0
    ));

    ctx.vapor_ok(&format!(
        "config set {KEY_TIMELINE_LIMIT} {DEFAULT_TIMELINE_LIMIT}"
    ))?;
    remove_files(ctx, &[MANY, MOVED])
}
