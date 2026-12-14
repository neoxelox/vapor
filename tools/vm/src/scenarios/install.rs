//! What the installer and the first start do to a Mac that never had
//! Vapor, and what its launchd does with the jobs of Vapor. Each
//! scenario gets a fresh guest, because a second install or a second
//! first start proves nothing about the first.

use std::collections::BTreeMap;
use std::time::Duration;

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_platform::service::contract::{LABEL_PREFIX, POINTS};
use vapor_shared::constants::service::{DAEMON_LABEL, SUPERVISOR_LABEL};

use crate::guest::{guest_results, guest_stage};
use crate::scenario::{
    APP_MENU_SETTINGS, APP_PATH, CLI_PATH, Ctx, GuestKind, MAIN_WINDOW, NOTICE_ACTION_FAILURE,
    OVERVIEW_AUTO_LAUNCH, PROCESS_TIMEOUT, SETTINGS_USE_GITIGNORE, STATUS_TIMEOUT, Scenario,
    SettingsTab,
};
use crate::service_contract::{PROGRAM, PointResult, Report};
use crate::ui::{self, Node};

/// The round trip waits through a crash-loop backoff and takes about
/// 85 s on an idle guest.
const ROUND_TRIP_TIMEOUT: Duration = Duration::from_secs(600);

/// The contract takes about two minutes on an idle guest. A point that
/// waits in vain waits a minute and a half, so a native installer that
/// breaks every point still ends within this.
const CONTRACT_TIMEOUT: Duration = Duration::from_secs(1200);

/// Names of the debug binaries the e2e harness needs, as the runner
/// stages them under `e2e/` in the stage share.
pub const E2E_BINARIES: &[&str] = &["vapor", "vapord", "vapor-e2e"];

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V01",
            name: "install",
            proves: "the installer puts Vapor.app in /Applications and `vapor` on the PATH at the version of the build, with the licence notices of the Lucide icons, of each Rust crate, and of the Rust standard library in the app, and starts nothing",
            guest: GuestKind::Fresh,
            run: install,
        },
        Scenario {
            id: "V02",
            name: "first-start",
            proves: "the first start of the app on an install with a profile from a terminal registers the daemon, its supervisor, and the login item, shows the menu bar item, and opens no window",
            guest: GuestKind::Fresh,
            run: first_start,
        },
        Scenario {
            id: "V03",
            name: "start-at-login",
            proves: "after a restart of the Mac the app, the daemon, and the supervisor run again without the user, and no window opens",
            guest: GuestKind::Fresh,
            run: start_at_login,
        },
        Scenario {
            id: "V04",
            name: "service-round-trip",
            proves: "the launchd round trip of Tier E2E (R01) passes on a Mac with the real launchd and no Vapor installed",
            guest: GuestKind::Fresh,
            run: service_round_trip,
        },
        Scenario {
            id: "V28",
            name: "service-contract",
            proves: "the native `ServiceInstaller` keeps every point of its contract against the real launchd of a Mac",
            guest: GuestKind::Fresh,
            run: service_contract,
        },
        Scenario {
            id: "V31",
            name: "auto-launch-follows-the-key",
            proves: "`vapor config set autoLaunch` removes and registers the daemon job and the supervisor job, the next start of the app removes or registers its login item to match, and after a refused toggle the switch shows the key and the Overview says why under it",
            guest: GuestKind::Fresh,
            run: auto_launch_follows_the_key,
        },
        Scenario {
            id: "V32",
            name: "a-sandbox-never-changes-the-real-service",
            proves: "no command run with another runtime directory or another HOME removes, replaces, or stops the service of the real install",
            guest: GuestKind::Fresh,
            run: a_sandbox_never_changes_the_real_service,
        },
        Scenario {
            id: "V45",
            name: "first-start-writes-no-default",
            proves: "after the first start with a profile from a terminal vapor.json holds that profile and the identity of the device and no default, the runtime directory is private to the user, and a setting changed in Settings adds its own key only",
            guest: GuestKind::Fresh,
            run: first_start_writes_no_default,
        },
    ]
}

fn ensure_no_vapor(ctx: &Ctx, when: &str) -> Result<(), Failure> {
    ensure!(
        !ctx.process_runs("Vapor") && !ctx.process_runs("vapord"),
        "{when}: a Vapor process runs"
    );
    ensure!(
        !ctx.job_loaded(DAEMON_LABEL) && !ctx.job_loaded(SUPERVISOR_LABEL),
        "{when}: launchd has a Vapor job"
    );
    ensure!(
        !ctx.guest.succeeds("test -e ~/.vapor"),
        "{when}: the runtime directory ~/.vapor exists"
    );
    Ok(())
}

fn install(ctx: &mut Ctx) -> Result<(), Failure> {
    ensure!(
        !ctx.guest
            .succeeds(&format!("test -e '{APP_PATH}' || test -e '{CLI_PATH}'")),
        "a fresh guest must not have Vapor"
    );
    ensure_no_vapor(ctx, "before the install")?;

    ctx.install()?;

    for binary in [
        "Contents/MacOS/Vapor",
        "Contents/MacOS/vapord",
        "Contents/Helpers/vapor",
    ] {
        ensure!(
            ctx.guest
                .succeeds(&format!("test -x '{APP_PATH}/{binary}'")),
            "the installed app has no executable {binary}"
        );
    }
    let link = ctx.guest.sh_ok(&format!("readlink '{CLI_PATH}'"))?;
    ensure!(
        link.trim() == format!("{APP_PATH}/Contents/Helpers/vapor"),
        "{CLI_PATH} must link to the CLI inside the app, it links to `{}`",
        link.trim()
    );
    ensure_notices(ctx)?;
    // A new login shell of the user finds `vapor` by name. The shell
    // starts with an empty environment, so the search path is the one
    // macOS gives a user, not one that the harness set.
    let version = ctx.guest.sh_ok(
        "/usr/bin/env -i HOME=\"$HOME\" USER=\"$USER\" LOGNAME=\"$USER\" /bin/zsh -lc 'vapor --version'",
    )?;
    ensure!(
        version.contains(&ctx.build.version),
        "`vapor --version` says `{}`, the build is {}",
        version.trim(),
        ctx.build.version
    );
    ensure_no_vapor(ctx, "after the install and before the first start")?;

    // For the reader of the evidence: the app as Finder shows it.
    ctx.guest.sh_ok(&format!("open -R '{APP_PATH}'"))?;
    wait_until(
        PROCESS_TIMEOUT,
        "Finder to show the Applications folder",
        || {
            ui::windows(ctx.guest).is_ok_and(|all| {
                all.iter()
                    .any(|window| window.owner == "Finder" && window.title == "Applications")
            })
        },
    )?;
    ctx.shot("installed")
}

/// The licence notices of the work of other projects in the installed
/// app: the Lucide icons, then a line and a text for each Rust crate
/// that the two binaries link, and the file of the Rust project for its
/// standard library. `clap` is in the CLI, `ring` and `rusqlite` are in
/// both, and `hashbrown` is in the standard library.
fn ensure_notices(ctx: &Ctx) -> Result<(), Failure> {
    let notices = ctx.guest.sh_ok(&format!(
        "cat '{APP_PATH}/Contents/Resources/Acknowledgments.txt'"
    ))?;
    let (head, rust) = notices
        .split_once("\nRust crates\n")
        .unwrap_or((notices.as_str(), ""));
    ensure!(
        head.contains("Lucide (https://lucide.dev)") && head.contains("ISC License"),
        "the notices in the app do not hold the licence of the Lucide icons"
    );
    ensure!(
        !rust.is_empty(),
        "the notices in the app do not hold the notices of the Rust crates"
    );
    ensure!(
        head.contains("Acknowledgments-RustStandardLibrary.html"),
        "the notices in the app do not name the file of the Rust standard library"
    );
    let standard_library = ctx.guest.sh_ok(&format!(
        "f='{APP_PATH}/Contents/Resources/Acknowledgments-RustStandardLibrary.html'; \
         if [ -s \"$f\" ] && grep -q hashbrown \"$f\"; then echo held; fi"
    ))?;
    ensure!(
        standard_library.trim() == "held",
        "the app holds no notices of the Rust standard library"
    );
    let count: Option<usize> = rust
        .lines()
        .find_map(|line| line.strip_prefix("The programs hold the code of the "))
        .and_then(|rest| rest.split(' ').next())
        .and_then(|number| number.parse().ok());
    let index: Vec<&str> = rust
        .split("\n====")
        .next()
        .unwrap_or_default()
        .lines()
        .filter(|line| line.ends_with(']') && line.contains(": "))
        .collect();
    ensure!(
        count.is_some_and(|count| count > 0 && count == index.len()),
        "the notices in the app say {count:?} crates and list {}",
        index.len()
    );
    for linked in ["clap ", "ring ", "rusqlite "] {
        ensure!(
            index.iter().any(|line| line.starts_with(linked)),
            "the notices in the app list no crate `{}`",
            linked.trim()
        );
    }
    Ok(())
}

fn first_start(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.set_profile()?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;

    for label in [DAEMON_LABEL, SUPERVISOR_LABEL] {
        ensure!(
            ctx.guest
                .succeeds(&format!("test -f ~/Library/LaunchAgents/{label}.plist")),
            "the first start wrote no LaunchAgent for {label}"
        );
    }
    ensure!(
        ctx.guest.succeeds("test -f ~/.vapor/vapor.json"),
        "the first start wrote no ~/.vapor/vapor.json"
    );
    wait_until(
        PROCESS_TIMEOUT,
        "the daemon to answer `vapor status`",
        || ctx.status().is_some(),
    )?;

    wait_until(
        PROCESS_TIMEOUT,
        "macOS to record Vapor as a login item that is switched on",
        || ctx.login_item_registered(),
    )?;
    // macOS tells the user about a new login item with a notification
    // that names the app.
    wait_until(
        PROCESS_TIMEOUT,
        "macOS to show the notification for the login item of Vapor",
        || {
            ui::notifications(ctx.guest).is_ok_and(|all| {
                all.iter()
                    .any(|notification| notification.body.contains("“Vapor”"))
            })
        },
    )?;
    ctx.shot_with_notifications("first-start")?;

    // The app starts in the menu bar only.
    ensure!(
        ctx.no_window_open(),
        "the first start must leave the app running with no window"
    );
    ctx.open_menu()?;
    ctx.shot("menu")
}

/// The keys of `vapor.json` in the guest, in order.
fn written_keys(ctx: &Ctx) -> Result<Vec<String>, Failure> {
    let file: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(&ctx.guest.sh_ok("cat ~/.vapor/vapor.json")?)?;
    Ok(file.into_keys().collect())
}

/// A value in the file wins over a default, so a default that the app
/// writes down keeps a device on it when a later build has a better one.
fn first_start_writes_no_default(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.set_profile()?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    wait_until(
        PROCESS_TIMEOUT,
        "the daemon to answer `vapor status`",
        || ctx.status().is_some(),
    )?;
    // The profile of the terminal, and the name that tells this device
    // from the others of the account. Start at login has no key until
    // the user changes it.
    let first = ["cloudRoot", "deviceId", "localRoot"];
    wait_until(
        PROCESS_TIMEOUT,
        "the daemon to write the identity of the device",
        || written_keys(ctx).is_ok_and(|keys| keys.iter().any(|key| key == "deviceId")),
    )?;
    // The window reads the settings too, and Settings shows them all.
    ctx.open_main_window()?;
    ctx.app().press(APP_MENU_SETTINGS, None)?;
    ctx.settings_tab(SettingsTab::IgnoreRules)?;
    let toggle = ctx.app().wait_for(SETTINGS_USE_GITIGNORE, None)?;
    let keys = written_keys(ctx)?;
    ensure!(
        keys == first,
        "after the first start vapor.json holds the keys {keys:?}, expected {first:?}"
    );
    ctx.note(format!("after the first start: {}", keys.join(", ")));
    // The runtime directory is private, whichever program made it.
    let modes = ctx
        .guest
        .sh_ok("cd ~/.vapor && stat -f '%Lp %N' . logs logs/vapor.log")?;
    ensure!(
        modes
            .lines()
            .eq(["700 .", "700 logs", "600 logs/vapor.log"]),
        "other users of the Mac can read the runtime directory: {modes}"
    );

    ctx.app().click(SETTINGS_USE_GITIGNORE, None)?;
    wait_until(
        PROCESS_TIMEOUT,
        "the changed setting to reach vapor.json",
        || written_keys(ctx).is_ok_and(|keys| keys.len() > first.len()),
    )?;
    let keys = written_keys(ctx)?;
    ensure!(
        keys == ["cloudRoot", "deviceId", "localRoot", "useGitignore"],
        "after one changed setting vapor.json holds the keys {keys:?}"
    );
    let value = ctx.vapor_ok("config get useGitignore")?;
    ensure!(
        toggle.is_on() && value.trim() == "false",
        "the toggle was {} and `vapor config get useGitignore` now says {}",
        toggle.is_on(),
        value.trim()
    );
    ctx.note(format!("after one changed setting: {}", keys.join(", ")));
    ctx.shot("one-setting-changed")
}

fn start_at_login(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.set_profile()?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    // The app registers its login item after the service is up, and
    // macOS writes it to disk a few seconds later. A restart before
    // that loses the item, and proves nothing about a start at login.
    wait_until(
        PROCESS_TIMEOUT,
        "macOS to save Vapor as a login item that is switched on",
        || ctx.login_item_saved(),
    )?;
    ctx.shot("before-restart")?;

    ctx.restart_guest()?;

    // Nothing starts the app here: the login item must.
    wait_until(PROCESS_TIMEOUT, "the app to start at login", || {
        ctx.process_runs("Vapor")
    })?;
    ctx.wait_menu_bar_item()?;
    ctx.wait_service_running()?;
    wait_until(
        PROCESS_TIMEOUT,
        "the daemon to answer `vapor status`",
        || ctx.status().is_some(),
    )?;
    hold_for(
        Duration::from_secs(5),
        "the app keeps running with no window after a start at login",
        || ctx.no_window_open(),
    )?;
    ctx.shot("after-restart")
}

/// Runs scenario R01 of the Tier E2E harness inside the guest. On a
/// contributor's Mac that scenario is refused, because it installs a
/// real LaunchAgent; a fresh guest is the disposable machine it needs.
fn service_round_trip(ctx: &mut Ctx) -> Result<(), Failure> {
    let stage = guest_stage();
    ensure!(
        ctx.guest
            .succeeds(&format!("test -x '{stage}/e2e/vapor-e2e'")),
        "the stage has no e2e harness; run the tier through ./scripts/vm.sh, which builds it"
    );
    let report = format!("{}/{}/e2e-report.json", guest_results(), ctx.slug);
    let root = "$HOME/vapor-e2e";
    let copy = "mkdir -p \"$HOME/vapor-e2e/target/debug\" && cp";
    let binaries: Vec<String> = E2E_BINARIES
        .iter()
        .map(|name| format!("'{stage}/e2e/{name}'"))
        .collect();
    ctx.guest.sh_ok(&format!(
        "{copy} {} \"{root}/target/debug/\"",
        binaries.join(" ")
    ))?;

    let output = ctx.guest.sh_within(
        &format!(
            "cd \"{root}\" && ./target/debug/vapor-e2e --repo-root \"{root}\" run --only R01 --full --skip-build --json '{report}' > '{}/{}/e2e-output.txt' 2>&1",
            guest_results(),
            ctx.slug
        ),
        ROUND_TRIP_TIMEOUT,
    )?;
    let text = std::fs::read_to_string(ctx.dir().join("e2e-report.json")).unwrap_or_default();
    let verdict = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|report| {
            report["scenarios"]
                .as_array()?
                .iter()
                .find(|scenario| scenario["id"] == "R01")
                .map(|scenario| scenario["verdict"].as_str().unwrap_or_default().to_string())
        })
        .unwrap_or_default();
    ensure!(
        output.status.success() && verdict == "pass",
        "R01 did not pass in the guest (exit {}, verdict `{verdict}`); see e2e-output.txt",
        output.status
    );
    ctx.note("R01 of Tier E2E passed inside the guest");
    Ok(())
}

/// Runs the contract of `ServiceInstaller` against the native
/// installer and the launchd of the guest, and reads the verdict of
/// each point. On a contributor's Mac the program refuses to run: its
/// jobs are real, and a fresh guest is the machine it needs.
fn service_contract(ctx: &mut Ctx) -> Result<(), Failure> {
    run_contract(ctx, "run --work \"$HOME/contract/work\"", &POINTS)?;
    ensure!(
        !ctx.guest
            .succeeds(&format!("launchctl list | grep -qF '{LABEL_PREFIX}'")),
        "launchd still has a job of the contract after the run"
    );
    Ok(())
}

/// Runs the contract program in the guest with `arguments`, and fails
/// unless every one of `points` passed and nothing was left behind.
pub(super) fn run_contract(
    ctx: &mut Ctx,
    arguments: &str,
    points: &[(&str, &str)],
) -> Result<(), Failure> {
    let staged = format!("{}/{PROGRAM}", guest_stage());
    ensure!(
        ctx.guest.succeeds(&format!("test -x '{staged}'")),
        "the stage has no {PROGRAM}; run the tier through ./scripts/vm.sh, which builds it"
    );
    let evidence = format!("{}/{}", guest_results(), ctx.slug);
    let home = "$HOME/contract";
    ctx.guest.sh_ok(&format!(
        "mkdir -p \"{home}\" && cp '{staged}' \"{home}/{PROGRAM}\""
    ))?;
    let output = ctx.guest.sh_within(
        &format!(
            "\"{home}/{PROGRAM}\" {arguments} --report '{evidence}/contract.json' \
             > '{evidence}/contract-output.txt' 2>&1"
        ),
        CONTRACT_TIMEOUT,
    )?;
    let text = std::fs::read_to_string(ctx.dir().join("contract.json")).map_err(|error| {
        Failure::new(format!(
            "the program wrote no report ({error}), and ended with {}; see contract-output.txt",
            output.status
        ))
    })?;
    let report: Report = serde_json::from_str(&text)?;
    for point in &report.points {
        ctx.note(point.line());
    }

    let reported: Vec<&str> = report
        .points
        .iter()
        .map(|point| point.point.as_str())
        .collect();
    let contract: Vec<&str> = points.iter().map(|(point, _)| *point).collect();
    ensure!(
        reported == contract,
        "the program reported the points {reported:?}, and the contract has {contract:?}"
    );
    let failed: Vec<String> = report
        .points
        .iter()
        .filter(|point| !point.passed)
        .map(PointResult::line)
        .collect();
    ensure!(
        failed.is_empty(),
        "{} of {} points failed: {}",
        failed.len(),
        report.points.len(),
        failed.join(" | ")
    );
    ensure!(
        report.leftovers.is_empty(),
        "the points left jobs behind: {}",
        report.leftovers.join("; ")
    );
    ensure!(
        output.status.success(),
        "the program ended with {}; see contract-output.txt",
        output.status
    );
    Ok(())
}

/// The runtime directory of a second install on the same account.
const OTHER_INSTALL: &str = "/tmp/vapor-other";
/// A runtime directory that is not the one of the install, as a test
/// sandbox has.
const SANDBOX_DIR: &str = "/tmp/vapor-sandbox";
/// A HOME that is not the home of the account, as a test harness sets.
const SANDBOX_HOME: &str = "/tmp/vapor-sandbox-home";

fn definition(label: &str) -> String {
    format!("~/Library/LaunchAgents/{label}.plist")
}

/// Whether launchd holds neither job, neither definition is on disk,
/// and no daemon runs.
fn service_gone(ctx: &Ctx) -> bool {
    [DAEMON_LABEL, SUPERVISOR_LABEL].iter().all(|label| {
        !ctx.job_loaded(label)
            && !ctx
                .guest
                .succeeds(&format!("test -e {}", definition(label)))
    }) && !ctx.process_runs("vapord")
}

/// The checksums of both definitions on disk.
fn definitions(ctx: &Ctx) -> Result<String, Failure> {
    ctx.guest.sh_ok(&format!(
        "shasum {} {}",
        definition(DAEMON_LABEL),
        definition(SUPERVISOR_LABEL)
    ))
}

fn auto_launch_key(ctx: &Ctx) -> Result<String, Failure> {
    Ok(ctx.vapor_ok("config get autoLaunch")?.trim().to_string())
}

fn switch_shows(ctx: &Ctx, on: bool) -> Result<Node, Failure> {
    ctx.app().wait(
        OVERVIEW_AUTO_LAUNCH,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!(
            "the auto-launch switch to show {}",
            if on { "on" } else { "off" }
        ),
        |node| node.is_on() == on,
    )
}

fn auto_launch_follows_the_key(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.set_profile()?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    wait_until(
        PROCESS_TIMEOUT,
        "the daemon to answer `vapor status`",
        || ctx.status().is_some(),
    )?;
    wait_until(
        PROCESS_TIMEOUT,
        "the first start to register the login item of the app",
        || ctx.login_item_registered(),
    )?;
    ctx.open_main_window()?;
    switch_shows(ctx, true)?;
    ctx.shot("switch-on")?;

    // Before, the command wrote the key only, and launchd started the
    // daemon again at the next login.
    ctx.vapor_ok("config set autoLaunch false")?;
    wait_until(
        PROCESS_TIMEOUT,
        "both jobs, their definitions, and the daemon to go",
        || service_gone(ctx),
    )?;
    ensure!(
        auto_launch_key(ctx)? == "false",
        "`vapor config set autoLaunch false` did not write the key"
    );
    ctx.restart_app()?;
    ctx.open_main_window()?;
    switch_shows(ctx, false)?;
    // Only the app can remove its own login item: it does at its start.
    wait_until(
        PROCESS_TIMEOUT,
        "the app to remove its login item while the key is off",
        || !ctx.login_item_registered(),
    )?;
    hold_for(
        Duration::from_secs(5),
        "no daemon starts while the key is off",
        || !ctx.process_runs("vapord"),
    )?;
    ctx.shot("switch-off")?;

    ctx.vapor_ok("config set autoLaunch true")?;
    ctx.wait_service_running()?;
    wait_until(
        PROCESS_TIMEOUT,
        "the daemon to answer `vapor status` again",
        || ctx.status().is_some(),
    )?;
    ensure!(
        auto_launch_key(ctx)? == "true",
        "`vapor config set autoLaunch true` did not write the key"
    );
    ctx.restart_app()?;
    wait_until(
        PROCESS_TIMEOUT,
        "the app to register its login item again while the key is on",
        || ctx.login_item_registered(),
    )?;
    ctx.open_main_window()?;
    switch_shows(ctx, true)?;

    // The jobs of another install refuse the toggle of the app. The
    // switch must then show the key, not the value that was asked for.
    ctx.vapor_ok("config set autoLaunch false")?;
    wait_until(
        PROCESS_TIMEOUT,
        "both jobs, their definitions, and the daemon to go again",
        || service_gone(ctx),
    )?;
    ctx.guest.sh_ok(&format!(
        "VAPOR_DIR={OTHER_INSTALL} '{CLI_PATH}' service install"
    ))?;
    ctx.wait_service_running()?;
    let before = definitions(ctx)?;
    ctx.restart_app()?;
    ctx.open_main_window()?;
    switch_shows(ctx, false)?;
    ctx.app().click(OVERVIEW_AUTO_LAUNCH, Some(MAIN_WINDOW))?;
    // The app says so under the switch, in the words of the CLI.
    let lead = ctx
        .copy
        .get("action_failed_start_at_login_format")?
        .replace("%@", "");
    let refusal = ctx.app().wait(
        NOTICE_ACTION_FAILURE,
        Some(MAIN_WINDOW),
        PROCESS_TIMEOUT,
        "the Overview to show why the toggle was refused",
        |node| {
            let text = node.text();
            text.starts_with(&lead)
                && text.contains("belongs to the install at")
                && text.contains(OTHER_INSTALL)
        },
    )?;
    ctx.note(format!("under the switch: {}", refusal.text()));
    switch_shows(ctx, false)?;
    ctx.shot("switch-after-refusal")?;
    ensure!(
        auto_launch_key(ctx)? == "false",
        "the refused toggle changed the key"
    );
    ensure!(
        definitions(ctx)? == before
            && ctx.guest.succeeds(&format!(
                "grep -q '{OTHER_INSTALL}' {}",
                definition(DAEMON_LABEL)
            )),
        "the refused toggle changed the jobs of the other install"
    );
    Ok(())
}

/// What a command of a sandbox must leave as it was: the jobs that
/// launchd holds, their definitions on disk, and the daemon process.
#[derive(PartialEq, Eq)]
struct RealService {
    definitions: String,
    daemon: String,
}

impl RealService {
    fn read(ctx: &Ctx) -> Result<Self, Failure> {
        Ok(Self {
            definitions: definitions(ctx)?,
            daemon: ctx.guest.sh_ok("pgrep -x vapord")?.trim().to_string(),
        })
    }

    fn unchanged(&self, ctx: &Ctx, command: &str) -> Result<(), Failure> {
        for label in [DAEMON_LABEL, SUPERVISOR_LABEL] {
            ensure!(
                ctx.guest
                    .succeeds(&format!("launchctl print gui/$(id -u)/{label} >/dev/null")),
                "after `{command}`, launchd no longer holds {label}"
            );
            ensure!(
                !ctx.guest.succeeds(&format!(
                    "launchctl print-disabled gui/$(id -u) | grep -Eq '\"{label}\" => (disabled|true)'"
                )),
                "after `{command}`, launchd has {label} as disabled"
            );
        }
        ensure!(
            Self::read(ctx)? == *self,
            "after `{command}`, the definitions or the daemon process of the real install changed"
        );
        Ok(())
    }
}

fn a_sandbox_never_changes_the_real_service(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.vapor_ok("service install")?;
    ctx.wait_service_running()?;
    wait_until(
        PROCESS_TIMEOUT,
        "the daemon to answer `vapor status`",
        || ctx.status().is_some(),
    )?;
    let real = RealService::read(ctx)?;
    ctx.guest.sh_ok(&format!("mkdir -p {SANDBOX_HOME}"))?;

    let other = "belongs to the install at";
    let unreached = "the service manager was not reached";
    // The commands that removed or replaced the real service before.
    // Each one runs against the service of the real install, and must
    // change nothing of it. The `false` that writes the key of a sandbox
    // comes before the refused `true`, so the last read of that key
    // shows what the `true` did.
    let steps = [
        (
            format!("VAPOR_DIR={SANDBOX_DIR}"),
            "service uninstall",
            false,
            other,
        ),
        (
            format!("VAPOR_DIR={SANDBOX_DIR}"),
            "service install",
            false,
            other,
        ),
        (
            format!("VAPOR_DIR={SANDBOX_DIR}"),
            "config set autoLaunch false",
            true,
            other,
        ),
        (
            format!("VAPOR_DIR={SANDBOX_DIR}"),
            "config set autoLaunch true",
            false,
            other,
        ),
        (
            format!("HOME={SANDBOX_HOME}"),
            "service uninstall",
            false,
            unreached,
        ),
        (
            format!("HOME={SANDBOX_HOME}"),
            "service install",
            false,
            unreached,
        ),
        (
            format!("HOME={SANDBOX_HOME}"),
            "config set autoLaunch false",
            true,
            unreached,
        ),
        (
            format!("HOME={SANDBOX_HOME}"),
            "config set autoLaunch true",
            false,
            unreached,
        ),
    ];
    for (environment, arguments, succeeds, says) in steps {
        let command = format!("{environment} vapor {arguments}");
        let output = ctx
            .guest
            .sh(&format!("{environment} '{CLI_PATH}' {arguments}"))?;
        // The real service first: on a build without the guards, the
        // first command already removes it.
        real.unchanged(ctx, &command)?;
        let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let code = output
            .status
            .code()
            .map_or_else(|| "on a signal".to_string(), |code| code.to_string());
        ctx.note(format!("`{command}` exits {code}: {said}"));
        ensure!(
            output.status.success() == succeeds,
            "`{command}` exits {code}, expected {}",
            if succeeds { "0" } else { "1" }
        );
        ensure!(
            said.contains(says),
            "`{command}` does not say \"{says}\": {said}"
        );
    }

    for environment in [
        format!("VAPOR_DIR={SANDBOX_DIR}"),
        format!("HOME={SANDBOX_HOME}"),
    ] {
        let key = ctx
            .guest
            .sh_ok(&format!("{environment} '{CLI_PATH}' config get autoLaunch"))?;
        ensure!(
            key.trim() == "false",
            "with {environment} the key is `{}`; the refused `true` changed it",
            key.trim()
        );
    }
    ensure!(
        auto_launch_key(ctx)? == "true",
        "a command of a sandbox changed the key of the real install"
    );
    Ok(())
}
