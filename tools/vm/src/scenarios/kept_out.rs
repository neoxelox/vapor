//! A synced folder that the system does not let Vapor read.
//!
//! macOS asks a person before a program reads Documents, the Desktop, or
//! Downloads. A guest has System Integrity Protection off, and macOS asks
//! nothing there. So the scenario runs the daemon in a sandbox that refuses the
//! folder: the daemon gets the same error number as from a privacy rule. The
//! permissions of a folder give another one.

use std::collections::BTreeMap;
use std::time::Duration;

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};

use super::settings::DEFAULT;
use super::window::wait_profile_state;
use crate::scenario::{
    APP_PATH, CLOUD_ROOT, Ctx, GuestKind, MAIN_WINDOW, MENU, MENU_STATE_ACTION, OVERVIEW_ACTION,
    OVERVIEW_STATUS, OVERVIEW_STATUS_DETAIL, PROCESS_TIMEOUT, STATUS_TIMEOUT, Scenario,
    as_paragraph,
};

pub fn scenarios() -> Vec<Scenario> {
    vec![Scenario {
        id: "V219",
        name: "a-folder-that-macos-keeps-from-vapor",
        proves: "when macOS keeps the daemon out of the synced folder in Documents, Home, the menu, `vapor status`, and `vapor doctor` all name macOS, and the button of Home and of the menu opens Files and Folders in System Settings; when the permissions of the folder refuse it, they name these and no System Settings; no question comes, nothing is deleted or replaced on either side, a new file of the cloud waits, and with the folder readable again sync goes on by itself; a cloud folder on a disk that macOS refuses is named the same way, at the first contact and later",
        guest: GuestKind::Fresh,
        run: a_folder_that_macos_keeps_from_vapor,
    }]
}

const DOCUMENTS: &str = "Documents";
const SYNCED: &str = "Documents/Vapor";
const FILES: usize = 12;
/// The daemon looks at a folder that it cannot read each 15 seconds.
const LOOKS_AGAIN: Duration = Duration::from_secs(40);
/// These words are the ones of the daemon.
const MACOS: &str = "macOS keeps Vapor out";
const PERMISSIONS: &str = "permission denied";
/// The page of System Settings, in the words of macOS.
const PAGE: &str = "Files & Folders";

/// Each file under a folder of the guest, with its number, its time, and its size.
fn files(ctx: &Ctx, folder: &str) -> Result<BTreeMap<String, String>, Failure> {
    let list = ctx.guest.sh_ok(&format!(
        "cd ~/{folder} && find . -type f ! -path '*/.vapor*' ! -name .DS_Store \
         -exec stat -f '%N|%i %m %z' {{}} +"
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

fn stop_the_daemon(ctx: &Ctx) -> Result<(), Failure> {
    ctx.vapor_ok("service stop")?;
    wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
        !ctx.process_runs("vapord")
    })
}

/// The rules of the sandbox: no right to read or change `folder`.
fn refuse(ctx: &Ctx, folder: &str) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!(
            "printf '(version 1)(allow default)(deny file-read-data file-write* (subpath \"%s\"))' \
             \"$HOME/{folder}\" > ~/kept-out/rules.sb"
        ))
        .map(drop)
}

/// Puts a script in the place of the daemon that starts the real one in the
/// sandbox, with the name that the supervisor looks for.
fn keep_the_daemon_out(ctx: &Ctx, folder: &str) -> Result<(), Failure> {
    let daemon = format!("{APP_PATH}/Contents/MacOS/vapord");
    let start = format!(
        "#!/bin/bash\n\
         exec /usr/bin/sandbox-exec -f ~/kept-out/rules.sb \
         /bin/bash -c 'exec -a \"$0\" ~/kept-out/vapord \"$@\"' '{daemon}' \"$@\"\n"
    );
    ctx.guest.sh_ok(&format!(
        "mkdir -p ~/kept-out && sudo mv '{daemon}' ~/kept-out/vapord"
    ))?;
    ctx.guest.sh_with_input("cat > ~/kept-out/start", &start)?;
    ctx.guest.sh_ok(&format!(
        "chmod 755 ~/kept-out/start && sudo cp ~/kept-out/start '{daemon}'"
    ))?;
    refuse(ctx, folder)
}

fn let_the_daemon_in(ctx: &Ctx) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!(
            "sudo rm '{APP_PATH}/Contents/MacOS/vapord' && \
             sudo mv ~/kept-out/vapord '{APP_PATH}/Contents/MacOS/vapord'"
        ))
        .map(drop)
}

fn open_questions(ctx: &Ctx) -> Result<usize, Failure> {
    let list: serde_json::Value = serde_json::from_str(&ctx.vapor_ok("decisions list --json")?)?;
    let list = list["decisions"].as_array();
    list.map(Vec::len)
        .ok_or_else(|| Failure::new("the CLI does not list the questions"))
}

/// The daemon holds the profile for `cause` and changes nothing, and each
/// place says `why`. The file `waits` comes to the cloud in this time.
fn holds(ctx: &mut Ctx, cause: &str, why: &str, waits: &str) -> Result<(), Failure> {
    let is_macos = cause == MACOS;
    wait_profile_state(ctx, DEFAULT, "error")?;
    ctx.guest
        .sh_ok(&format!("echo {waits} > ~/{CLOUD_ROOT}/{waits}"))?;
    let before = [files(ctx, SYNCED), files(ctx, CLOUD_ROOT)];
    let [here, cloud] = before;
    let (here, cloud) = (here.ok(), cloud?);
    hold_for(LOOKS_AGAIN, "both folders stay as they are", || {
        files(ctx, CLOUD_ROOT).is_ok_and(|now| now == cloud) && files(ctx, SYNCED).ok() == here
    })?;
    ensure!(
        open_questions(ctx)? == 0,
        "a question about a folder that is there"
    );

    let repeated = ctx.guest.sh_ok(
        "awk '/vapord started/ {delete seen} /Updated run state/ {$1 = \"\"; seen[$0]++} \
         END {for (line in seen) if (seen[line] > 1) print seen[line], line}' \
         ~/.vapor/logs/vapord.log",
    )?;
    ensure!(
        repeated.trim().is_empty(),
        "a hold that lasts writes its line again: {repeated}"
    );

    let status = ctx.vapor_ok("status")?;
    let (state, doctor) = doctor_row(ctx)?;
    ensure!(state == "failure", "the doctor says {state}: {doctor}");
    for (what, text) in [("vapor status", status), ("vapor doctor", doctor)] {
        let line = text.lines().find(|line| line.contains(cause));
        let other = if is_macos { PERMISSIONS } else { MACOS };
        ensure!(
            line.is_some() && !text.contains(other) && text.contains("System Settings") == is_macos,
            "`{what}` does not name \"{cause}\" alone:\n{text}"
        );
        ctx.note(format!("{what}: {}", line.unwrap_or_default().trim()));
    }

    let window = Some(MAIN_WINDOW);
    ctx.open_main_window()?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        window,
        "headline_cannot_read",
        STATUS_TIMEOUT,
    )?;
    let detail = ctx.app().wait_for(OVERVIEW_STATUS_DETAIL, window)?;
    ensure!(detail.text() == why, "Home says \"{}\"", detail.text());
    let button = ctx.copy.get(if is_macos {
        "home_open_system_settings"
    } else {
        "home_see_why"
    })?;
    let shown = ctx.app().wait_for(OVERVIEW_ACTION, window)?;
    ensure!(
        shown.text() == button,
        "the button of Home is \"{}\"",
        shown.text()
    );
    let name = if is_macos { "macos" } else { "permissions" };
    ctx.shot(&format!("home-{name}"))?;
    ctx.open_menu()?;
    menu_says(ctx, why)?;
    let menu = Some(MENU);
    ensure!(
        ctx.app().lacks(MENU_STATE_ACTION, menu) != is_macos,
        "the menu has a button to System Settings: {}",
        !is_macos
    );
    ctx.shot(&format!("menu-{name}"))?;
    ctx.close_menu()
}

/// The menu, which is open, gives the title and `why` as one text.
fn menu_says(ctx: &Ctx, why: &str) -> Result<(), Failure> {
    let title = ctx.copy.get("headline_cannot_read")?;
    ctx.app()
        .wait_says(&as_paragraph(&[title, why], " "), Some(MENU))
}

/// Home, the menu, `vapor status`, and the doctor name the cloud folder that
/// macOS refuses, and no question comes.
fn names_the_cloud_folder(ctx: &mut Ctx, step: &str) -> Result<(), Failure> {
    let cloud = CLOUD_ROOT.rsplit('/').next().unwrap_or(CLOUD_ROOT);
    let why = ctx.copy.get("headline_kept_out_format")?;
    let why = why.replacen("%@", cloud, 1);
    ctx.open_main_window()?;
    let mut said = String::new();
    wait_until(
        STATUS_TIMEOUT,
        "Home to name the cloud folder on the disk",
        || {
            let detail = ctx.app().find(OVERVIEW_STATUS_DETAIL, Some(MAIN_WINDOW));
            said = detail
                .ok()
                .flatten()
                .map(|node| node.text().to_string())
                .unwrap_or_default();
            said == why
        },
    )
    .map_err(|failure| Failure::new(format!("{failure}; Home says \"{said}\"")))?;
    ctx.shot(step)?;
    ctx.open_menu()?;
    menu_says(ctx, &why)?;
    ctx.app().wait_for(MENU_STATE_ACTION, Some(MENU))?;
    ctx.close_menu()?;

    let home = ctx.guest.sh_ok("printf %s \"$HOME\"")?;
    let folder = serde_json::json!({ "path": format!("{home}/{CLOUD_ROOT}"), "by": "macos" });
    let status = ctx.status().unwrap_or_default();
    ensure!(
        status["profiles"][0]["refusedFolder"] == folder,
        "`vapor status --json` has {}",
        status["profiles"][0]
    );
    let (state, detail) = doctor_row(ctx)?;
    ensure!(
        state == "failure" && detail.contains(MACOS),
        "the doctor says {state}: {detail}"
    );
    ensure!(
        open_questions(ctx)? == 0,
        "a question about a cloud folder that is there"
    );
    Ok(())
}

/// What the doctor says of the profile: how the check ended, and why.
fn doctor_row(ctx: &Ctx) -> Result<(String, String), Failure> {
    let report: serde_json::Value = serde_json::from_slice(&ctx.vapor("doctor --json")?.stdout)?;
    let name = format!("profile:{DEFAULT}");
    let checks = report["checks"].as_array().cloned().unwrap_or_default();
    let row = checks
        .iter()
        .find(|check| check["name"] == name.as_str())
        .ok_or_else(|| Failure::new(format!("the doctor has no row {name}: {report}")))?;
    let text = |field: &str| row[field].as_str().unwrap_or_default().to_string();
    Ok((text("status"), text("detail")))
}

/// The button of Home and the one of the menu each open the page.
fn each_button_opens_the_page(ctx: &mut Ctx) -> Result<(), Failure> {
    for place in ["home", "menu"] {
        ctx.guest.sh_ok("pkill -x 'System Settings'; true")?;
        wait_until(PROCESS_TIMEOUT, "System Settings to end", || {
            !ctx.process_runs("System Settings")
        })?;
        if place == "home" {
            ctx.open_main_window()?;
            ctx.app().click(OVERVIEW_ACTION, Some(MAIN_WINDOW))?;
        } else {
            ctx.click_menu_item(MENU_STATE_ACTION)?;
        }
        let mut titles = Vec::new();
        wait_until(
            STATUS_TIMEOUT,
            "System Settings to show the page Files & Folders",
            || {
                titles = crate::ui::windows(ctx.guest)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|window| window.owner == "System Settings")
                    .map(|window| window.title)
                    .collect();
                titles.iter().any(|title| title == PAGE)
            },
        )
        .map_err(|failure| Failure::new(format!("{failure}; its windows are {titles:?}")))?;
        ctx.shot(&format!("the-page-from-{place}"))?;
    }
    ctx.guest
        .sh_ok("pkill -x 'System Settings'; true")
        .map(drop)
}

/// Sync goes on with no act of a person in Vapor, and `waited` comes down.
fn goes_on(ctx: &Ctx, waited: &str) -> Result<(), Failure> {
    wait_profile_state(ctx, DEFAULT, "running")?;
    wait_until(STATUS_TIMEOUT * 2, "the file that waited to come", || {
        ctx.guest.succeeds(&format!("test -f ~/{SYNCED}/{waited}"))
    })?;
    wait_until(STATUS_TIMEOUT * 2, "the profile to end its work", || {
        is_quiet(ctx)
    })?;
    ensure!(
        open_questions(ctx)? == 0,
        "a question after the folder came back"
    );
    let (state, detail) = doctor_row(ctx)?;
    ensure!(state == "ok", "the doctor still says {state}: {detail}");
    let waits = ctx.copy.get("headline_cannot_read")?;
    wait_until(STATUS_TIMEOUT, "Home to say it no more", || {
        !ctx.app().says(waits, Some(MAIN_WINDOW))
    })
}

fn a_folder_that_macos_keeps_from_vapor(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.guest.sh_ok(&format!(
        "mkdir -p ~/{SYNCED}/letters \"$(dirname ~/{CLOUD_ROOT})\" && cd ~/{SYNCED} && \
         for n in $(seq 1 {FILES}); do echo \"letter $n\" > letters/letter-$n.txt; done"
    ))?;
    ctx.vapor_ok(&format!("config set localRoot \"$HOME/{SYNCED}\""))?;
    ctx.vapor_ok(&format!("config set cloudRoot \"$HOME/{CLOUD_ROOT}\""))?;
    // At the first contact macOS keeps the daemon out of the folder that the
    // new cloud folder goes into.
    let above = CLOUD_ROOT.rsplit_once('/').map_or(CLOUD_ROOT, |it| it.0);
    keep_the_daemon_out(ctx, above)?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    names_the_cloud_folder(ctx, "home-at-the-first-contact")?;
    ensure!(
        ctx.guest.succeeds(&format!("test ! -e ~/{CLOUD_ROOT}"))
            && files(ctx, SYNCED)?.len() == FILES,
        "something moved before the first contact"
    );
    stop_the_daemon(ctx)?;
    let_the_daemon_in(ctx)?;
    ctx.vapor_ok("service start")?;
    wait_until(STATUS_TIMEOUT * 2, "the letters to reach the cloud", || {
        files(ctx, CLOUD_ROOT).is_ok_and(|there| there.len() >= FILES) && is_quiet(ctx)
    })?;
    let before = [files(ctx, SYNCED)?, files(ctx, CLOUD_ROOT)?];

    let first = "came-while-macos-kept-vapor-out.txt";
    stop_the_daemon(ctx)?;
    keep_the_daemon_out(ctx, DOCUMENTS)?;
    ctx.vapor_ok("service start")?;
    let kept_out = ctx.copy.get("headline_kept_out_format")?;
    let kept_out = kept_out.replacen("%@", "Documents", 1);
    holds(ctx, MACOS, &kept_out, first)?;
    each_button_opens_the_page(ctx)?;

    // The adopted cloud folder on a disk.
    stop_the_daemon(ctx)?;
    refuse(ctx, CLOUD_ROOT)?;
    ctx.vapor_ok("service start")?;
    names_the_cloud_folder(ctx, "home-cloud-folder")?;

    stop_the_daemon(ctx)?;
    let_the_daemon_in(ctx)?;
    ctx.vapor_ok("service start")?;
    goes_on(ctx, first)?;

    let second = "came-while-the-permissions-refused.txt";
    let no_permission = ctx.copy.get("headline_no_permission_format")?;
    let no_permission = no_permission.replacen("%@", "Vapor", 1);
    stop_the_daemon(ctx)?;
    ctx.guest.sh_ok(&format!("chmod 000 ~/{SYNCED}"))?;
    ctx.vapor_ok("service start")?;
    let outcome = holds(ctx, PERMISSIONS, &no_permission, second);
    // Nobody starts the daemon again.
    ctx.guest.sh_ok(&format!("chmod 700 ~/{SYNCED}"))?;
    outcome?;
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
