//! An update whose new build may not read the synced folder.
//!
//! macOS asks a person before a program reads a folder in Documents, on the Desktop, or in
//! Downloads. A build with no Developer ID is another program for macOS after each update, so
//! the answer that a person gave to the last one can be gone. Until the next answer, the
//! folder is there and cannot be listed.
//!
//! A guest has System Integrity Protection off, and macOS asks nothing there. So the scenario
//! takes the right to read away from the folder itself. The daemon gets "permission denied"
//! then too, with another number of the error (`EACCES`, where a "no" of macOS gives `EPERM`).

use std::collections::BTreeMap;
use std::time::Duration;

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};

use super::settings::DEFAULT;
use super::update::wait_daemon_build;
use super::window::wait_profile_state;
use crate::scenario::{
    CLOUD_ROOT, Ctx, DIAGNOSTICS_STATUS_DETAIL, GuestKind, MAIN_WINDOW, OVERVIEW_ACTION,
    OVERVIEW_STATUS, PROCESS_TIMEOUT, SIDEBAR_OVERVIEW, STATUS_TIMEOUT, Scenario,
};

pub fn scenarios() -> Vec<Scenario> {
    vec![Scenario {
        id: "V218",
        name: "update-with-a-folder-that-cannot-be-read",
        proves: "after an install of this build over a published version, the synced folder in Documents cannot be read, and then not Documents itself: each time the profile holds, Home has a button that leads to the name of the folder and the cause; no question comes, no file is removed or replaced on either side, and a new file of the cloud waits; with the folder readable again sync goes on by itself, and no file from before is sent or fetched again",
        guest: GuestKind::Published,
        run: update_with_a_folder_that_cannot_be_read,
    }]
}

const DOCUMENTS: &str = "Documents";
const SYNCED: &str = "Documents/Vapor";
const FILES: usize = 30;
/// The daemon looks at a folder that it cannot read each 15 seconds.
const LOOKS_AGAIN: Duration = Duration::from_secs(40);

/// Each file under a folder of the guest: its path, with its number, its time, and its size.
fn files(ctx: &Ctx, folder: &str) -> Result<BTreeMap<String, String>, Failure> {
    let list = ctx.guest.sh_ok(&format!(
        "cd ~/{folder} && find . -type f ! -path '*/.vapor*' -exec stat -f '%N|%i %m %z' {{}} +"
    ))?;
    Ok(list
        .lines()
        .filter_map(|line| line.split_once('|'))
        .map(|(name, what)| (name.to_string(), what.to_string()))
        .collect())
}

fn is_quiet(ctx: &Ctx) -> bool {
    ctx.status()
        .is_some_and(|status| status["reconcile"]["state"] == "idle" && status["queued"] == 0)
}

fn run_reason(ctx: &Ctx) -> String {
    ctx.status()
        .and_then(|status| {
            status["profiles"][0]["run"]["reason"]
                .as_str()
                .map(str::to_string)
        })
        .unwrap_or_default()
}

fn open_questions(ctx: &Ctx) -> Result<usize, Failure> {
    let list: serde_json::Value = serde_json::from_str(&ctx.vapor_ok("decisions list --json")?)?;
    let list = list["decisions"].as_array();
    list.map(Vec::len)
        .ok_or_else(|| Failure::new("the CLI does not list the questions"))
}

/// Takes the right to read `folder` away, and gives it back whatever `act` does: the daemon
/// and the evidence need it.
fn unreadable(
    ctx: &mut Ctx,
    folder: &str,
    act: impl FnOnce(&mut Ctx) -> Result<(), Failure>,
) -> Result<(), Failure> {
    ctx.guest.sh_ok(&format!("chmod 000 ~/{folder}"))?;
    let outcome = act(ctx);
    ctx.guest.sh_ok(&format!("chmod 700 ~/{folder}"))?;
    outcome
}

/// The daemon holds, says why, asks nothing, and changes nothing in the cloud.
fn holds(ctx: &mut Ctx, what: &str, waits: &str) -> Result<(), Failure> {
    wait_profile_state(ctx, DEFAULT, "error")?;
    let reason = run_reason(ctx);
    ctx.note(format!("{what}: the daemon says \"{reason}\""));
    ensure!(
        reason.contains("permission denied") && reason.contains(DOCUMENTS),
        "the reason of the profile is \"{reason}\""
    );
    ctx.guest
        .sh_ok(&format!("echo '{waits}' > ~/{CLOUD_ROOT}/{waits}"))?;
    let cloud = files(ctx, CLOUD_ROOT)?;
    hold_for(LOOKS_AGAIN, "the cloud folder stays as it is", || {
        files(ctx, CLOUD_ROOT).is_ok_and(|now| now == cloud)
    })?;
    let asked = open_questions(ctx)?;
    ensure!(asked == 0, "{asked} questions about a folder that is there");

    ctx.open_main_window()?;
    let window = Some(MAIN_WINDOW);
    // The window can still be at Help from the time before.
    ctx.app().click(SIDEBAR_OVERVIEW, window)?;
    // Its button leads to the reason. The words of Home stand in the result.
    ctx.wait_text(OVERVIEW_ACTION, window, "home_see_why", STATUS_TIMEOUT)?;
    let home = ctx.app().wait_for(OVERVIEW_STATUS, window)?;
    ctx.note(format!("{what}: Home says \"{}\"", home.text()));
    ctx.shot(&format!("home-{what}"))?;
    ctx.app().click(OVERVIEW_ACTION, window)?;
    ctx.wait_page("settings_help")?;
    let help = ctx.app().wait(
        DIAGNOSTICS_STATUS_DETAIL,
        window,
        STATUS_TIMEOUT,
        "Help to name the folder and the cause",
        |node| {
            let text = node.text();
            text.contains(DOCUMENTS) && text.contains("permission denied")
        },
    )?;
    ctx.note(format!("{what}: Help says \"{}\"", help.text()));
    ctx.shot(&format!("help-{what}"))?;
    ctx.open_menu()?;
    ctx.shot(&format!("menu-{what}"))?;
    ctx.close_menu()
}

/// Sync goes on with no act of a person, and `waited` comes down.
fn goes_on(ctx: &Ctx, waited: &str) -> Result<(), Failure> {
    wait_profile_state(ctx, DEFAULT, "running")?;
    wait_until(STATUS_TIMEOUT * 2, "the file that waited to come", || {
        ctx.guest.succeeds(&format!("test -f ~/{SYNCED}/{waited}"))
    })?;
    wait_until(STATUS_TIMEOUT * 2, "the profile to end its work", || {
        is_quiet(ctx)
    })
}

fn update_with_a_folder_that_cannot_be_read(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install_previous()?;
    ctx.guest.sh_ok(&format!(
        "mkdir -p ~/{SYNCED}/letters ~/{CLOUD_ROOT} && cd ~/{SYNCED} && \
         for n in $(seq 1 {FILES}); do echo \"letter $n\" > letters/letter-$n.txt; done"
    ))?;
    ctx.vapor_ok(&format!("config set localRoot \"$HOME/{SYNCED}\""))?;
    ctx.vapor_ok(&format!("config set cloudRoot \"$HOME/{CLOUD_ROOT}\""))?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    wait_until(STATUS_TIMEOUT * 2, "the letters to reach the cloud", || {
        files(ctx, CLOUD_ROOT).is_ok_and(|there| there.len() >= FILES) && is_quiet(ctx)
    })?;
    let before = [files(ctx, SYNCED)?, files(ctx, CLOUD_ROOT)?];
    ensure!(before[0].len() == FILES, "{} letters here", before[0].len());

    // The published version could read the folder until its end.
    ctx.vapor_ok("service stop")?;
    wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
        !ctx.process_runs("vapord")
    })?;
    let first = "came-during-the-first-hold.txt";
    unreadable(ctx, SYNCED, |ctx| {
        ctx.install()?;
        ctx.vapor_ok("service start")?;
        wait_daemon_build(ctx, &ctx.build.version)?;
        holds(ctx, "folder", first)
    })?;
    goes_on(ctx, first)?;

    let second = "came-during-the-second-hold.txt";
    ctx.vapor_ok("service stop")?;
    unreadable(ctx, DOCUMENTS, |ctx| {
        ctx.vapor_ok("service start")?;
        wait_daemon_build(ctx, &ctx.build.version)?;
        holds(ctx, "documents", second)
    })?;
    goes_on(ctx, second)?;

    for (what, folder, before) in [
        ("this Mac", SYNCED, &before[0]),
        ("the cloud", CLOUD_ROOT, &before[1]),
    ] {
        let now = files(ctx, folder)?;
        let changed: Vec<&String> = (before.iter())
            .filter(|(name, was)| now.get(*name) != Some(*was))
            .map(|(name, _)| name)
            .collect();
        ensure!(
            changed.is_empty() && now.len() == before.len() + 2,
            "{what} has {} files, before it had {}; gone or written again: {changed:?}",
            now.len(),
            before.len()
        );
    }
    ctx.shot("sync-goes-on")
}
