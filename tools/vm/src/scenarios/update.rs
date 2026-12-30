//! An update of the install and its rollback: the installer of an
//! older build, the installer of this build over it, and the older one
//! again over that one. Each install keeps one set of jobs, one login
//! item, the command, the settings, and the synced files, and the app
//! that runs starts itself again as the build that is installed.

use std::fs;
use std::time::Duration;

use serde_json::Value;
use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::install as names;
use vapor_shared::constants::runtime::{
    CONFIGURATION_FILE_NAME, DAEMON_LOG_FILE_NAME, SQLITE_DATABASE_FILE_NAME,
};
use vapor_shared::constants::service::{
    DAEMON_LABEL, HEALTH_TICK_INTERVAL_SECONDS, STATUS_RUNNING, SUPERVISOR_LABEL,
};

use super::app::CLOSE_BUTTON;
use super::menu;
use super::settings::ADD_PROFILE;
use crate::scenario::{
    APP_PATH, CLI_PATH, CLOUD_ROOT, Ctx, DIAGNOSTICS_VERSION, GuestKind, LOCAL_ROOT, MAIN_WINDOW,
    MENU_QUIT, MENU_STATE_ACTION, PROCESS_TIMEOUT, SETUP_CANCEL, SETUP_WINDOW, Scenario,
    SettingsPage,
};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V143",
            name: "update-and-rollback",
            proves: "an install of this build over an older one, and of the older one over this one, each make the app that runs start itself again as the installed build, with no quit, no open, and no window, and leave the two jobs of Vapor from their two files and no other, running the installed build, one login item, the command linked to the CLI of the app, the settings, and the synced files, with a new file still syncing; the same holds after Quit and an open",
            guest: GuestKind::Update,
            run: update_and_rollback,
        },
        Scenario {
            id: "V153",
            name: "update-waits-for-window",
            proves: "with the main window open, at Home or at a page of Settings, or with the setup of a profile open alone, an install leaves the app and its window as they are, and the app starts itself again as the installed build when the window closes",
            guest: GuestKind::Update,
            run: update_waits_for_window,
        },
        Scenario {
            id: "V154",
            name: "update-keeps-sync-stopped",
            proves: "after `vapor service stop`, an install makes the app start itself again and starts no daemon, and Turn On Sync then runs the installed build; an app that is moved away and back stays the process that it was",
            guest: GuestKind::Update,
            run: update_keeps_sync_stopped,
        },
    ]
}

/// How long the app takes to start itself again after an install. macOS
/// tells it about the change of its bundle some seconds later.
const APP_UPDATE_TIMEOUT: Duration = Duration::from_secs(30);

/// Longer than the first read of the daemon after a start.
const NO_WINDOW_COMES: Duration = Duration::from_secs(5);

/// Longer than the app waits for macOS to report a change of its bundle.
const APP_STAYS: Duration = Duration::from_secs(12);

/// Longer than one tick of the supervisor, which starts a daemon that
/// is meant to run.
const DAEMON_STAYS_DOWN: Duration = Duration::from_secs(HEALTH_TICK_INTERVAL_SECONDS + 10);

/// What the app logs when it starts the installed build, and when it
/// waits for its user first.
const STARTS_ITSELF_LINE: &str = "starting the installed build";
const WAITS_LINE: &str = "the app starts again when it is not in use";
const LAUNCHED_LINE: &str = "Vapor app launched";

/// How long an install takes to reach the daemon while the app is
/// open. The supervisor looks at its own binary once in each health
/// interval and ends itself when the installer replaced it; launchd
/// starts the installed one, which replaces the daemon of the other
/// build.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(2 * HEALTH_TICK_INTERVAL_SECONDS + 60);

/// How long a new file gets to reach the cloud folder. A daemon whose
/// database was set aside reconciles the whole scope first.
const SYNC_TIMEOUT: Duration = Duration::from_secs(120);

/// What the daemon logs when it sets aside a database of another
/// schema version.
const SET_ASIDE_LINE: &str = "has another schema version";

fn update_and_rollback(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install_previous()?;
    let older = app_version(ctx)?;
    let newer = ctx.build.version.clone();
    ensure!(
        older != newer,
        "the older installer holds this build, {newer}, so nothing would be updated"
    );
    ctx.note(format!("the older build is {older}; this build is {newer}"));

    ctx.guest
        .sh_ok(&format!("mkdir -p ~/{LOCAL_ROOT} ~/{CLOUD_ROOT}"))?;
    ctx.vapor_ok(&format!("config set localRoot \"$HOME/{LOCAL_ROOT}\""))?;
    ctx.vapor_ok(&format!("config set cloudRoot \"$HOME/{CLOUD_ROOT}\""))?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    wait_daemon_build(ctx, &older)?;
    wait_until(
        PROCESS_TIMEOUT,
        "macOS to save the login item of the app",
        || ctx.login_item_saved(),
    )?;
    installed_as(ctx, "older", &older)?;
    let mut files = Vec::new();
    keeps_syncing(ctx, "older", &mut files)?;
    // What the user had. Every later install and start keeps it.
    let configuration = configuration(ctx)?;
    let mut schema = schema_version(ctx)?;
    ctx.note(format!(
        "the state database of {older} has schema version {schema}"
    ));
    ctx.shot("older")?;

    for (step, back) in [("update", false), ("rollback", true)] {
        let to = if back { &older } else { &newer };
        let apps = app_processes(ctx)?;
        let set_aside_before = set_aside(ctx, None)?;
        let set_aside_of_schema = set_aside(ctx, Some(schema))?;
        let set_aside_lines_before = set_aside_lines(ctx)?;

        // With the app and the daemon running, as a user installs.
        if back {
            ctx.install_previous()?;
        } else {
            ctx.install()?;
        }
        started_itself_again(ctx, step, &apps)?;
        // Before a click changes the screen.
        ctx.shot(&format!("{step}-app-started-itself"))?;
        wait_daemon_build(ctx, to)?;
        installed_as(ctx, step, to)?;
        shows_build(ctx, step, to)?;
        let itself = app_processes(ctx)?;
        configuration_kept(ctx, step, &configuration)?;
        keeps_syncing(ctx, step, &mut files)?;

        // The file synced, so the daemon of the installed build has
        // opened the database.
        let after = schema_version(ctx)?;
        let set_aside_after = set_aside(ctx, None)?;
        if after == schema {
            ensure!(
                set_aside_after == set_aside_before,
                "the {step} set a state database aside, and its schema version stayed {schema}"
            );
        } else {
            ensure!(
                set_aside_after == set_aside_before + 1,
                "the {step} changed the schema version from {schema} to {after}, and the databases next to it went from {set_aside_before} to {set_aside_after}, expected one more"
            );
            ensure!(
                set_aside(ctx, Some(schema))? == set_aside_of_schema + 1,
                "the {step} changed the schema version from {schema} to {after}, and the database next to it is not the one of version {schema}"
            );
            // An older build does not know the database of a newer one. This
            // build carries an older one over, and the file is the copy of it.
            ensure!(
                (set_aside_lines(ctx)? > set_aside_lines_before) == back,
                "the {step} changed the schema version from {schema} to {after}, and the log of the daemon says something else about the database than that it {}",
                if back {
                    "was set aside"
                } else {
                    "was carried over"
                }
            );
            ctx.note(format!(
                "the {step} changed the schema version from {schema} to {after}"
            ));
            schema = after;
        }
        ctx.shot(step)?;

        // The next start of the app is the installed build.
        ctx.click_menu_item(MENU_QUIT)?;
        wait_until(PROCESS_TIMEOUT, "the app to end", || {
            !ctx.process_runs("Vapor")
        })?;
        wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
            !ctx.process_runs("vapord")
        })?;
        ctx.launch_app()?;
        ctx.wait_service_running()?;
        let reopened = app_processes(ctx)?;
        ensure!(
            reopened.len() == 1,
            "after the {step} and an open, the app runs as {} processes",
            reopened.len()
        );
        ensure!(
            !itself.contains(&reopened[0]),
            "after the {step} and a quit, the app process from before the quit still runs"
        );
        let again = format!("{step}-open-again");
        shows_build(ctx, &again, to)?;
        wait_daemon_build(ctx, to)?;
        installed_as(ctx, &again, to)?;
        configuration_kept(ctx, &again, &configuration)?;
        keeps_syncing(ctx, &again, &mut files)?;
        ensure!(
            set_aside(ctx, None)? == set_aside_after,
            "after the {again}, the daemon set a state database aside"
        );
        ctx.shot(&again)?;
    }
    Ok(())
}

fn update_waits_for_window(ctx: &mut Ctx) -> Result<(), Failure> {
    let (older, newer) = older_build_runs(ctx)?;

    ctx.open_main_window()?;
    let apps = app_processes(ctx)?;
    let waits = app_log_lines(ctx, WAITS_LINE)?;
    ctx.install()?;
    waits_for_its_window(ctx, "main window", &apps, waits, MAIN_WINDOW)?;
    ctx.shot("main-window-open")?;
    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    started_itself_again(ctx, "close of the main window", &apps)?;
    shows_build(ctx, "close of the main window", &newer)?;
    ctx.shot("main-window-closed")?;

    ctx.open_settings(SettingsPage::Performance)?;
    let apps = app_processes(ctx)?;
    let waits = app_log_lines(ctx, WAITS_LINE)?;
    ctx.install_previous()?;
    waits_for_its_window(ctx, "window at Settings", &apps, waits, MAIN_WINDOW)?;
    ctx.wait_page("settings_performance")?;
    ctx.shot("settings-open")?;
    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    started_itself_again(ctx, "close of the window at Settings", &apps)?;
    shows_build(ctx, "close of the window at Settings", &older)?;

    // The setup alone, which a click on Cancel closes and no button of
    // the window.
    ctx.open_settings(SettingsPage::First)?;
    ctx.app().click(ADD_PROFILE, Some(MAIN_WINDOW))?;
    ctx.app().wait_for(SETUP_WINDOW, None)?;
    // The setup can stand over the button, which a press reaches.
    ctx.app().press(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    ctx.app().wait_gone(MAIN_WINDOW, None)?;
    let apps = app_processes(ctx)?;
    let waits = app_log_lines(ctx, WAITS_LINE)?;
    ctx.install()?;
    waits_for_its_window(ctx, "setup", &apps, waits, SETUP_WINDOW)?;
    ctx.shot("setup-open")?;
    ctx.app().click(SETUP_CANCEL, Some(SETUP_WINDOW))?;
    started_itself_again(ctx, "cancel of the setup", &apps)?;
    shows_build(ctx, "cancel of the setup", &newer)
}

fn update_keeps_sync_stopped(ctx: &mut Ctx) -> Result<(), Failure> {
    let (_, newer) = older_build_runs(ctx)?;
    ctx.vapor_ok("service stop")?;
    wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
        !ctx.process_runs("vapord")
    })?;

    let apps = app_processes(ctx)?;
    ctx.install()?;
    started_itself_again(ctx, "update", &apps)?;
    hold_for(
        DAEMON_STAYS_DOWN,
        "no daemon runs after the update, because the user stopped it",
        || !ctx.process_runs("vapord"),
    )?;
    let reason = ctx.copy.get("sync_state_stopped_detail")?.to_string();
    menu::expect_status(ctx, "sync_state_stopped_label", &reason, "stopped")?;
    ctx.close_menu()?;

    // A move by hand is no install.
    let apps = app_processes(ctx)?;
    let aside = "/Applications/Vapor aside.app";
    ctx.guest
        .sh_ok(&format!("sudo mv '{APP_PATH}' '{aside}'"))?;
    let stays = hold_for(
        APP_STAYS,
        "the app that was moved away to stay the one process",
        || app_processes(ctx).is_ok_and(|now| now == apps),
    );
    // The reason of the first failure stays.
    let back = ctx.guest.sh_ok(&format!("sudo mv '{aside}' '{APP_PATH}'"));
    stays.and(back.map(drop))?;
    hold_for(
        APP_STAYS,
        "the app that was moved back to stay the one process",
        || app_processes(ctx).is_ok_and(|now| now == apps),
    )?;

    ctx.click_menu_item(MENU_STATE_ACTION)?;
    wait_daemon_build(ctx, &newer)
}

/// The older build with one profile, its app, and its daemon. Gives the
/// versions of the older build and of this one.
fn older_build_runs(ctx: &mut Ctx) -> Result<(String, String), Failure> {
    ctx.install_previous()?;
    let older = app_version(ctx)?;
    let newer = ctx.build.version.clone();
    ensure!(
        older != newer,
        "the older installer holds this build, {newer}, so nothing would be updated"
    );
    ctx.set_profile()?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    wait_daemon_build(ctx, &older)?;
    Ok((older, newer))
}

// -- The app that starts itself again -----------------------------------

/// Waits until one process of the app runs that is none of `before`,
/// with its menu bar item and no window. Notes how long the menu bar
/// had no item of Vapor, from the log of the app.
fn started_itself_again(ctx: &mut Ctx, step: &str, before: &[u32]) -> Result<(), Failure> {
    ensure!(
        before.len() == 1,
        "before the {step}, the app runs as {before:?}, expected one process"
    );
    let mut now = Vec::new();
    wait_until(
        APP_UPDATE_TIMEOUT,
        &format!("the app to start itself again after the {step}"),
        || {
            now = app_processes(ctx).unwrap_or_default();
            now.len() == 1 && now != before
        },
    )
    .map_err(|failure| Failure::new(format!("{failure}; it runs as {now:?}, before {before:?}")))?;
    ctx.wait_menu_bar_item()?;
    // The first read of the daemon comes after the menu bar item, and it
    // is what could open a window.
    hold_for(
        NO_WINDOW_COMES,
        &format!("the app that started itself after the {step} to be one process with no window"),
        || {
            app_processes(ctx).is_ok_and(|processes| processes == now)
                && ctx
                    .app()
                    .tree()
                    .is_ok_and(|nodes| nodes.iter().all(|node| node.role != "AXWindow"))
        },
    )?;

    let log = ctx.app_log()?;
    let at = |line: Option<&str>| -> Option<u64> { line?.split_whitespace().next()?.parse().ok() };
    let old = at(log
        .lines()
        .rev()
        .find(|line| line.contains(STARTS_ITSELF_LINE)));
    let new = at(log.lines().rev().find(|line| line.contains(LAUNCHED_LINE)));
    match (old, new) {
        (Some(old), Some(new)) if new >= old => ctx.note(format!(
            "after the {step}, the new app launched {} ms after the old one asked for it",
            new - old
        )),
        _ => ctx.note(format!(
            "after the {step}, the log of the app does not say when it started itself"
        )),
    }
    Ok(())
}

/// The app says in its log that the installed build waits, and then it
/// stays the process that it was, with its window.
fn waits_for_its_window(
    ctx: &Ctx,
    what: &str,
    before: &[u32],
    lines: usize,
    window: &str,
) -> Result<(), Failure> {
    wait_until(
        APP_UPDATE_TIMEOUT,
        &format!("the app to find the installed build with the {what} open"),
        || app_log_lines(ctx, WAITS_LINE).is_ok_and(|now| now > lines),
    )?;
    hold_for(
        APP_STAYS,
        &format!("the app to stay one process with the {what} open"),
        || app_processes(ctx).is_ok_and(|now| now == before) && ctx.app().exists(window, None),
    )
}

fn app_log_lines(ctx: &Ctx, text: &str) -> Result<usize, Failure> {
    Ok(ctx
        .app_log()?
        .lines()
        .filter(|line| line.contains(text))
        .count())
}

// -- What an install leaves ---------------------------------------------

/// What an install of `version` leaves: the app, one set of jobs that
/// runs that build with no crash counted, the command, and one login
/// item.
pub(super) fn installed_as(ctx: &Ctx, step: &str, version: &str) -> Result<(), Failure> {
    let app = app_version(ctx)?;
    ensure!(
        app == version,
        "after the {step}, {APP_PATH} is the build {app}, expected {version}"
    );
    one_set_of_jobs(ctx, step, version)?;

    let cli = ctx.vapor_ok("--version")?;
    ensure!(
        names_build(&cli, version),
        "after the {step}, `vapor --version` prints `{}`, expected the build {version}",
        cli.trim()
    );
    let service: Value = serde_json::from_str(&ctx.vapor_ok("service status --json")?)?;
    ensure!(
        service["status"] == STATUS_RUNNING && service["supervisorInstalled"] == true,
        "after the {step}, `vapor service status` gives {service}"
    );
    ensure!(
        service["crashLoop"]["consecutiveCrashes"] == 0,
        "after the {step}, `vapor service status` counts a crash: {service}"
    );
    let link = ctx.guest.sh_ok(&format!("readlink '{CLI_PATH}'"))?;
    ensure!(
        link.trim() == names::MACOS_INSTALLED_CLI_PATH,
        "after the {step}, {CLI_PATH} links to `{}`, expected {}",
        link.trim(),
        names::MACOS_INSTALLED_CLI_PATH
    );
    one_login_item(ctx, step)
}

/// The job files of Vapor in the three folders of launchd, and the jobs
/// with its labels: exactly the two of the build, each file with its
/// program in the installed app, and both running.
fn one_set_of_jobs(ctx: &Ctx, step: &str, version: &str) -> Result<(), Failure> {
    let prefix = names::MACOS_BUNDLE_ID;
    let files = ctx.guest.sh_ok(&format!(
        "find ~/Library/LaunchAgents /Library/LaunchAgents /Library/LaunchDaemons \
         -maxdepth 1 -name '{prefix}*' 2>/dev/null | sed \"s|^$HOME/|~/|\" | sort"
    ))?;
    let files: Vec<&str> = files.lines().collect();
    let expected = [
        format!("~/Library/LaunchAgents/{DAEMON_LABEL}.plist"),
        format!("~/Library/LaunchAgents/{SUPERVISOR_LABEL}.plist"),
    ];
    ensure!(
        files == expected,
        "after the {step}, the job files of Vapor are {files:?}, expected {expected:?}"
    );
    for label in [DAEMON_LABEL, SUPERVISOR_LABEL] {
        let program = ctx.guest.sh_ok(&format!(
            "plutil -extract ProgramArguments.0 raw -o - ~/Library/LaunchAgents/{label}.plist"
        ))?;
        ensure!(
            program.trim().starts_with(&format!("{APP_PATH}/")),
            "after the {step}, the job {label} runs `{}`, which is not in {APP_PATH}",
            program.trim()
        );
    }

    let jobs = ctx.guest.sh_ok(&format!(
        "launchctl list | awk 'index($3, \"{prefix}\") == 1 {{ print $3 }}' | sort"
    ))?;
    let jobs: Vec<&str> = jobs.lines().collect();
    ensure!(
        jobs == [DAEMON_LABEL, SUPERVISOR_LABEL],
        "after the {step}, launchd has the jobs {jobs:?} of Vapor, expected {DAEMON_LABEL} and {SUPERVISOR_LABEL}"
    );
    ensure!(
        ctx.job_runs(DAEMON_LABEL) && ctx.job_runs(SUPERVISOR_LABEL),
        "after the {step}, a job of {version} does not run"
    );
    Ok(())
}

/// The records of the background task manager of macOS: exactly one of
/// the app and one of each job, each switched on. macOS records a job
/// some seconds after launchd has it, so the check waits until each has
/// a record. The last dump goes with the evidence.
fn one_login_item(ctx: &Ctx, step: &str) -> Result<(), Failure> {
    let mut dump = String::new();
    let recorded = wait_until(
        PROCESS_TIMEOUT,
        "macOS to record the app and both jobs, each switched on and allowed",
        || {
            dump = ctx
                .guest
                .sh_ok("sudo sfltool dumpbtm 2>/dev/null")
                .unwrap_or_default();
            items_of(&dump).iter().all(|(_, found)| {
                !found.is_empty() && found.iter().all(|record| missing_flag(record).is_none())
            })
        },
    );
    fs::write(ctx.dir().join(format!("btm-{step}.txt")), &dump)?;
    for (what, found) in items_of(&dump) {
        ensure!(
            found.len() == 1,
            "after the {step}, macOS has {} records of {what}, expected one (btm-{step}.txt)",
            found.len()
        );
        if let Some(flag) = missing_flag(&found[0]) {
            return Err(Failure::new(format!(
                "after the {step}, the disposition of the record of {what} does not have `{flag}`:\n{}",
                found[0].join("\n")
            )));
        }
    }
    recorded
}

/// The records of the app and of each job of Vapor in a dump of
/// `sfltool dumpbtm`. The app is found by its bundle identifier, and a
/// job by its identifier, which is its type, a dot, and its label.
fn items_of(dump: &str) -> [(&'static str, Vec<Vec<&str>>); 3] {
    let records = records(dump);
    let with = |matches: &dyn Fn(&str) -> bool| -> Vec<Vec<&str>> {
        records
            .iter()
            .filter(|record| record.iter().any(|line| matches(line)))
            .cloned()
            .collect()
    };
    let app_line = format!("Bundle Identifier: {}", names::MACOS_BUNDLE_ID);
    let job = |label: &str| {
        let end = format!(".{label}");
        with(&|line: &str| {
            line.strip_prefix("Identifier: ")
                .is_some_and(|identifier| identifier.ends_with(&end))
        })
    };
    [
        ("the app", with(&|line: &str| line == app_line)),
        ("the daemon job", job(DAEMON_LABEL)),
        ("the supervisor job", job(SUPERVISOR_LABEL)),
    ]
}

/// The records of `sfltool dumpbtm`, each as its lines. A record starts
/// with a line such as `#3:` and ends at an empty line.
fn records(dump: &str) -> Vec<Vec<&str>> {
    let mut records: Vec<Vec<&str>> = Vec::new();
    let mut open = false;
    for line in dump.lines().map(str::trim) {
        let starts_record = line
            .strip_prefix('#')
            .and_then(|rest| rest.strip_suffix(':'))
            .is_some_and(|number| number.parse::<u32>().is_ok());
        if starts_record {
            records.push(Vec::new());
            open = true;
        } else if line.is_empty() {
            open = false;
        } else if open && let Some(record) = records.last_mut() {
            record.push(line);
        }
    }
    records
}

/// The flag that a record lacks for its item to run, if any. Apple does
/// not document `sfltool`; its dump gives the state of an item as a list
/// of flags, such as `Disposition: [enabled, allowed, notified] (0xb)`.
/// `enabled` or `disabled` says whether the item is switched on, and
/// `allowed` or `disallowed` is the switch of the user in Login Items of
/// System Settings. A failure prints the record, so a change of that
/// format reads as one.
fn missing_flag(record: &[&str]) -> Option<&'static str> {
    let flags: Vec<&str> = record
        .iter()
        .find_map(|line| line.strip_prefix("Disposition: ["))
        .and_then(|rest| rest.split_once(']'))
        .map(|(list, _)| list.split(',').map(str::trim).collect())
        .unwrap_or_default();
    [("enabled", "disabled"), ("allowed", "disallowed")]
        .into_iter()
        .find(|(on, off)| !flags.contains(on) || flags.contains(off))
        .map(|(on, _)| on)
}

// -- Builds -------------------------------------------------------------

/// The build of the app on disk, from its bundle.
pub(super) fn app_version(ctx: &Ctx) -> Result<String, Failure> {
    Ok(ctx
        .guest
        .sh_ok(&format!(
            "plutil -extract VaporVersion raw -o - '{APP_PATH}/Contents/Info.plist'"
        ))?
        .trim()
        .to_string())
}

/// Whether `text`, such as `vapor 0.2.0 (abc1234)`, names `version` as
/// one word, so 0.2.0-alpha.1 is not found in 0.2.0-alpha.10.
fn names_build(text: &str, version: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .any(|word| word == version)
}

/// Waits until the daemon that answers is the build `version`.
pub(super) fn wait_daemon_build(ctx: &Ctx, version: &str) -> Result<(), Failure> {
    let expected = format!("vapord/{version}");
    wait_until(
        UPDATE_TIMEOUT,
        &format!("the daemon of the build {version} to answer"),
        || {
            ctx.status()
                .is_some_and(|status| status["daemon"] == expected.as_str())
        },
    )
}

/// The process ids of the app.
fn app_processes(ctx: &Ctx) -> Result<Vec<u32>, Failure> {
    let output = ctx.guest.sh("pgrep -x Vapor")?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect())
}

/// The page Help of the app names the build `version`.
fn shows_build(ctx: &Ctx, step: &str, version: &str) -> Result<(), Failure> {
    let shown = shown_build(ctx)?;
    ensure!(
        names_build(&shown, version),
        "after the {step}, Help shows `{shown}`; the installed build is {version}"
    );
    Ok(())
}

/// The build that Help of the app shows, which is the code that runs,
/// whatever is on disk.
fn shown_build(ctx: &Ctx) -> Result<String, Failure> {
    ctx.open_main_window()?;
    ctx.settings_page(SettingsPage::Help)?;
    let shown = ctx
        .app()
        .wait_for(DIAGNOSTICS_VERSION, Some(MAIN_WINDOW))?
        .text()
        .to_string();
    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    wait_until(PROCESS_TIMEOUT, "the main window to close", || {
        ctx.app().lacks(MAIN_WINDOW, None)
    })?;
    Ok(shown)
}

// -- What the user had --------------------------------------------------

fn configuration(ctx: &Ctx) -> Result<Value, Failure> {
    Ok(serde_json::from_str(&ctx.guest.sh_ok(&format!(
        "cat ~/.vapor/{CONFIGURATION_FILE_NAME}"
    ))?)?)
}

/// Every key of the settings that the user had keeps its value. A build
/// may add a key; that is a note of the run.
fn configuration_kept(ctx: &mut Ctx, step: &str, before: &Value) -> Result<(), Failure> {
    let after = configuration(ctx)?;
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return Err(Failure::new(format!(
            "after the {step}, {CONFIGURATION_FILE_NAME} is not an object"
        )));
    };
    for (key, value) in before {
        ensure!(
            after.get(key) == Some(value),
            "after the {step}, `{key}` in {CONFIGURATION_FILE_NAME} is {:?}, before it was {value}",
            after.get(key)
        );
    }
    let added: Vec<&String> = after
        .keys()
        .filter(|key| !before.contains_key(*key))
        .collect();
    if !added.is_empty() {
        ctx.note(format!(
            "after the {step}, {CONFIGURATION_FILE_NAME} has the new keys {added:?}"
        ));
    }
    Ok(())
}

/// A new file syncs; then, when the daemon has no scan and nothing in
/// its queue, both folders hold every file that synced. The daemon
/// queues its scan at start, before other work, so a scan that removed
/// a file shows here.
fn keeps_syncing(ctx: &Ctx, step: &str, files: &mut Vec<String>) -> Result<(), Failure> {
    sync_new_file(ctx, step, files)?;
    wait_until(
        SYNC_TIMEOUT,
        &format!("the daemon to finish its scans and its queue after the {step}"),
        || {
            ctx.status().is_some_and(|status| {
                status["reconcile"]["state"] == "idle" && status["queued"] == 0
            })
        },
    )?;
    files_kept(ctx, step, files)
}

/// Writes a new file into the local folder and waits until the cloud
/// folder has it.
fn sync_new_file(ctx: &Ctx, name: &str, files: &mut Vec<String>) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!("echo '{name}' > ~/{LOCAL_ROOT}/{name}.txt"))?;
    wait_until(
        SYNC_TIMEOUT,
        &format!("`{name}.txt` to reach the cloud folder"),
        || {
            ctx.guest.succeeds(&format!(
                "test \"$(cat ~/{CLOUD_ROOT}/{name}.txt 2>/dev/null)\" = '{name}'"
            ))
        },
    )?;
    files.push(name.to_string());
    Ok(())
}

/// Both folders hold exactly the files that synced, each with its
/// content.
fn files_kept(ctx: &Ctx, step: &str, files: &[String]) -> Result<(), Failure> {
    let mut expected: Vec<String> = files.iter().map(|name| format!("{name}.txt")).collect();
    expected.sort();
    for root in [LOCAL_ROOT, CLOUD_ROOT] {
        let listing = ctx.guest.sh_ok(&format!("ls -1 ~/{root} | sort"))?;
        let listing: Vec<&str> = listing.lines().collect();
        ensure!(
            listing == expected,
            "after the {step}, ~/{root} holds {listing:?}, expected {expected:?}"
        );
        for name in files {
            ensure!(
                ctx.guest
                    .succeeds(&format!("test \"$(cat ~/{root}/{name}.txt)\" = '{name}'")),
                "after the {step}, ~/{root}/{name}.txt changed"
            );
        }
    }
    Ok(())
}

// -- The state database -------------------------------------------------

/// The folder of the state database of the profile.
pub(super) fn state_dir(ctx: &Ctx) -> Result<String, Failure> {
    let found = ctx.guest.sh_ok(&format!(
        "find ~/.vapor/state -name {SQLITE_DATABASE_FILE_NAME} -type f"
    ))?;
    let found: Vec<&str> = found.lines().collect();
    ensure!(
        found.len() == 1,
        "the runtime directory holds {} state databases, expected one: {found:?}",
        found.len()
    );
    Ok(found[0]
        .rsplit_once('/')
        .map_or(".", |(dir, _)| dir)
        .to_string())
}

fn schema_version(ctx: &Ctx) -> Result<u32, Failure> {
    let dir = state_dir(ctx)?;
    let version = ctx.guest.sh_ok(&format!(
        "sqlite3 -readonly '{dir}/{SQLITE_DATABASE_FILE_NAME}' 'SELECT schema_version FROM schema_meta'"
    ))?;
    version
        .trim()
        .parse()
        .map_err(|_| Failure::new(format!("the schema version reads `{}`", version.trim())))
}

/// How many lines of the logs of the daemon say that it set a database
/// aside.
pub(super) fn set_aside_lines(ctx: &Ctx) -> Result<usize, Failure> {
    // `grep -c` prints 0 and fails when no line matches.
    let count = ctx.guest.sh_ok(&format!(
        "cat ~/.vapor/logs/{DAEMON_LOG_FILE_NAME}* 2>/dev/null | grep -c '{SET_ASIDE_LINE}' || true"
    ))?;
    count
        .trim()
        .parse()
        .map_err(|_| Failure::new(format!("cannot count the lines of the log: `{count}`")))
}

/// How many databases are next to the state database, set aside or as the
/// copy of one that was carried over: of the schema version `schema`, or,
/// with `None`, of any version and also damaged ones.
pub(super) fn set_aside(ctx: &Ctx, schema: Option<u32>) -> Result<usize, Failure> {
    let dir = state_dir(ctx)?;
    let db = SQLITE_DATABASE_FILE_NAME;
    let names = match schema {
        Some(schema) => format!("-name '{db}.schema-v{schema}-*'"),
        None => format!("\\( -name '{db}.schema-v*' -o -name '{db}.corrupt-*' \\)"),
    };
    let count = ctx
        .guest
        .sh_ok(&format!("find '{dir}' -maxdepth 1 {names} | wc -l"))?;
    count
        .trim()
        .parse()
        .map_err(|_| Failure::new(format!("cannot count the databases set aside: `{count}`")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dump_gives_each_item_of_vapor_its_whole_records() {
        let bundle = names::MACOS_BUNDLE_ID;
        let dump = format!(
            "\
 Items:

 #1:
                 Type: legacy agent (0x10008)
          Disposition: [disabled, allowed, notified] (0xa)
           Identifier: 8.{DAEMON_LABEL}
 Embedded Item Identifiers:
    #1: 16.{SUPERVISOR_LABEL}

 #2:
                 Type: legacy agent (0x10008)
          Disposition: [enabled, disallowed, notified] (0x9)
           Identifier: 8.{SUPERVISOR_LABEL}

 #3:
                 Type: app (0x2)
          Disposition: [enabled, allowed, notified] (0xb)
           Identifier: 2.{bundle}
    Bundle Identifier: {bundle}

 Items:
           Identifier: 8.{DAEMON_LABEL}
"
        );
        let found: Vec<(usize, Option<&str>)> = items_of(&dump)
            .iter()
            .map(|(_, records)| (records.len(), missing_flag(&records[0])))
            .collect();
        // The app; the daemon job, switched off; the supervisor job, which
        // the user does not allow.
        assert_eq!(
            found,
            [(1, None), (1, Some("enabled")), (1, Some("allowed"))]
        );
    }
}
