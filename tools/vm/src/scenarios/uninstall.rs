//! `vapor uninstall` on a Mac with the whole install: the app, the
//! command, the record of the installer, the jobs, the sign-ins, the
//! settings, and the preferences. No other tier may remove these, so
//! each scenario has a fresh guest.

use std::time::Duration;

use serde_json::Value;
use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_platform::app_install::contract::POINTS;
use vapor_shared::constants::secrets::STORE_NAMESPACE;
use vapor_shared::constants::service::{DAEMON_LABEL, SUPERVISOR_LABEL};
use vapor_shared::constants::{install as names, uninstall as words};

use super::app::CLOSE_BUTTON;
use super::install::run_contract;
use super::keychain::{GUEST_PASSWORD, LOGIN_KEYCHAIN};
use crate::guest::guest_stage;
use crate::scenario::{
    CLI_PATH, CLOUD_ROOT, Ctx, GuestKind, INSTALLER, LOCAL_ROOT, MENU_SETTINGS, PROCESS_TIMEOUT,
    SETTINGS_UNINSTALL, SETTINGS_UNINSTALLING, Scenario, SettingsTab, UNINSTALL_CONFIRM,
    UNINSTALL_EMPTY_TRASH, UNINSTALL_QUIT, UNINSTALL_REFUSED_OK,
};
use crate::ui::{self, Node, Ui};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V90",
            name: "uninstall-in-a-terminal",
            proves: "`vapor uninstall` in a terminal asks one question and one time for the password, and removes the jobs, the daemon, the sign-in, the settings, the preferences, the record of the installer, the command, the app, and the login item of the app; the synced folders and the trash stay as they were, and after a restart, once macOS saved that the login item is off, nothing of Vapor runs or is registered to start; a copy of the CLI, another HOME, and `sudo`, also with the HOME of root, are refused before that, with nothing changed",
            guest: GuestKind::Fresh,
            run: uninstall_in_a_terminal,
        },
        Scenario {
            id: "V91",
            name: "uninstall-with-the-dialog",
            proves: "`vapor uninstall --dialog` asks for the password in one dialog of macOS that names vapor; a locked login keychain stops it before the dialog, and Don’t Allow in the dialog ends it, each with a code of its own and nothing changed; with the password, and with --empty-trash, everything of Vapor goes, the login item of the app too, and the synced folders stay",
            guest: GuestKind::Fresh,
            run: uninstall_with_the_dialog,
        },
        Scenario {
            id: "V92",
            name: "jobs-name-the-app",
            proves: "both job files name the app as the owner of the job, launchd runs both jobs with that key, and the next start of the app writes it into job files of an older version",
            guest: GuestKind::Fresh,
            run: jobs_name_the_app,
        },
        Scenario {
            id: "V109",
            name: "uninstall-in-settings-changes-nothing-until-allowed",
            proves: "\"Uninstall Vapor…\" in Settings asks in one alert that lists what goes and what stays, with Cancel as the default button and the box for the trash off; Return in the alert, and Don’t Allow in the password dialog after Uninstall, each leave everything as it was, and the app has its login item again",
            guest: GuestKind::Fresh,
            run: uninstall_in_settings_changes_nothing_until_allowed,
        },
        Scenario {
            id: "V110",
            name: "uninstall-in-settings",
            proves: "Uninstall in the alert of Settings, with the box for the trash on and the password, removes everything of Vapor, the login item and the whole runtime directory too, and ends the app; the synced folders stay, and after a restart, once macOS saved that the login item is off, nothing of Vapor runs or is registered to start",
            guest: GuestKind::Fresh,
            run: uninstall_in_settings,
        },
        Scenario {
            id: "V111",
            name: "uninstall-in-settings-refused",
            proves: "when `vapor uninstall` refuses after Uninstall in Settings, as with a login keychain that was locked after the question, no password dialog comes, an alert says why, and everything stays as it was, the login item of the app too",
            guest: GuestKind::Fresh,
            run: uninstall_in_settings_refused,
        },
        Scenario {
            id: "V142",
            name: "uninstall-in-settings-partly",
            proves: "when a step of `vapor uninstall` fails after Uninstall and the password in Settings, an alert on Settings says that and why, also when the person closed Settings while the password dialog waited; Quit in it ends the app, and `vapor.json` and the synced folders stay",
            guest: GuestKind::Fresh,
            run: uninstall_in_settings_partly,
        },
        Scenario {
            id: "V97",
            name: "app-install-contract",
            proves: "the native `AppInstall` keeps every point of its contract against the real app, the real installer, and the package database of a Mac",
            guest: GuestKind::Fresh,
            run: app_install_contract,
        },
    ]
}

/// How long the command gets: it ends the app and the daemon, and
/// removes an app of some 50 MB.
const UNINSTALL_TIMEOUT: Duration = Duration::from_secs(90);

/// A token document with plainly fake values. The guest has no route to
/// the Internet, so nothing can use it.
const TOKEN: &str =
    r#"{"accessToken":"ya29.test","refreshToken":"1//vapor-vm-test","expiresAtMs":4102444800000}"#;

/// Where V90 puts another copy of the app, and a HOME of no account.
const COPY_DIR: &str = "/tmp/vapor-vm-copy";
const OTHER_HOME: &str = "/tmp/vapor-vm-home";

/// Answers the question of the command with yes and each question for a
/// password with the second argument. The last line says how often it
/// was asked for, and how the command ended.
const TERMINAL: &str = r#"
set timeout 60
spawn -noecho [lindex $argv 0] uninstall
set questions 0
set passwords 0
expect {
  -exact "\[y/N\]: " { incr questions; send "y\r"; exp_continue }
  -nocase "password:" { incr passwords; send "[lindex $argv 1]\r"; exp_continue }
  timeout { puts "\nno end"; exit 1 }
  eof
}
puts "\nquestions $questions, passwords $passwords, exit [lindex [wait] 3]"
"#;

/// Installs Vapor, with a profile between two folders, a sign-in, a
/// file that synced, one item in the trash, and the preferences that
/// the app writes when its window opens.
fn install_in_use(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.guest.sh_ok(&format!(
        "mkdir -p ~/{LOCAL_ROOT} ~/{CLOUD_ROOT} && echo kept > ~/{LOCAL_ROOT}/kept.txt \
         && echo removed > ~/{LOCAL_ROOT}/removed.txt"
    ))?;
    ctx.vapor_ok(&format!("config set localRoot \"$HOME/{LOCAL_ROOT}\""))?;
    ctx.vapor_ok(&format!("config set cloudRoot \"$HOME/{CLOUD_ROOT}\""))?;
    // A profile that had Google Drive, and has a folder now.
    ctx.vapor_ok("config set provider gdrive")?;
    ctx.guest.sh_ok(&format!(
        "printf '%s\\n' '{TOKEN}' | '{CLI_PATH}' auth login --token -"
    ))?;
    ctx.vapor_ok("config set provider filesystem")?;

    ctx.launch_app()?;
    ctx.wait_service_running()?;
    let there = |file: &str| ctx.guest.succeeds(&format!("test -f ~/{file}"));
    wait_until(
        Duration::from_secs(120),
        "both files to reach the cloud folder",
        || there(&format!("{CLOUD_ROOT}/kept.txt")) && there(&format!("{CLOUD_ROOT}/removed.txt")),
    )?;
    ctx.vapor_ok("reconcile")?;
    ctx.guest.sh_ok(&format!("rm ~/{CLOUD_ROOT}/removed.txt"))?;
    wait_until(
        Duration::from_secs(120),
        "the file that was removed in the cloud folder to go to the trash",
        || !there(&format!("{LOCAL_ROOT}/removed.txt")),
    )?;
    ctx.open_main_window()?;
    wait_until(
        PROCESS_TIMEOUT,
        "macOS to save the preferences of the app and its login item",
        || preferences_there(ctx) && ctx.login_item_saved(),
    )?;
    everything_is_there(ctx, "after the install")
}

fn preferences_there(ctx: &Ctx) -> bool {
    ctx.guest.succeeds(&format!(
        "defaults read {} >/dev/null 2>&1",
        names::MACOS_BUNDLE_ID
    ))
}

fn sign_in_there(ctx: &Ctx) -> bool {
    ctx.guest.succeeds(&format!(
        "security find-generic-password -s {STORE_NAMESPACE} >/dev/null 2>&1"
    ))
}

/// What an install leaves outside the runtime directory, each with
/// whether it is there.
fn install_of(ctx: &Ctx) -> [(&'static str, bool); 9] {
    let there = |script: String| ctx.guest.succeeds(&script);
    [
        (
            "the app",
            there(format!("test -e '{}'", names::MACOS_APP_PATH)),
        ),
        ("the command", there(format!("test -L '{CLI_PATH}'"))),
        (
            "the record of the installer",
            there(format!(
                "pkgutil --pkg-info {} >/dev/null 2>&1",
                names::MACOS_PACKAGE_ID
            )),
        ),
        ("the preferences", preferences_there(ctx)),
        ("the sign-in", sign_in_there(ctx)),
        (
            "a job file",
            there(format!(
                "ls ~/Library/LaunchAgents/{DAEMON_LABEL}.plist >/dev/null 2>&1 \
                 || ls ~/Library/LaunchAgents/{SUPERVISOR_LABEL}.plist >/dev/null 2>&1"
            )),
        ),
        (
            "a job of launchd",
            ctx.job_loaded(DAEMON_LABEL) || ctx.job_loaded(SUPERVISOR_LABEL),
        ),
        (
            "a process",
            ctx.process_runs("Vapor") || ctx.process_runs("vapord"),
        ),
        ("the login item of the app", ctx.login_item_registered()),
    ]
}

fn everything_is_there(ctx: &Ctx, when: &str) -> Result<(), Failure> {
    let gone: Vec<&str> = install_of(ctx)
        .into_iter()
        .filter(|(_, there)| !there)
        .map(|(what, _)| what)
        .collect();
    ensure!(gone.is_empty(), "{when}, this is missing: {gone:?}");
    ensure!(
        ctx.job_runs(DAEMON_LABEL)
            && ctx.job_runs(SUPERVISOR_LABEL)
            && ctx.process_runs("Vapor")
            && ctx.guest.succeeds("test -f ~/.vapor/vapor.json"),
        "{when}, the app and both jobs must run, and vapor.json must be there"
    );
    Ok(())
}

fn nothing_is_left(ctx: &Ctx, when: &str) -> Result<(), Failure> {
    let left: Vec<&str> = install_of(ctx)
        .into_iter()
        .filter(|(_, there)| *there)
        .map(|(what, _)| what)
        .collect();
    ensure!(left.is_empty(), "{when}, this is still there: {left:?}");
    Ok(())
}

/// The names and the checksums of the synced files.
fn synced_files(ctx: &Ctx) -> Result<String, Failure> {
    ctx.guest
        .sh_ok("cd ~/VaporTest && find . -type f -print0 | sort -z | xargs -0 shasum")
}

/// Runs `command`, which prints a report, and gives the report with the
/// exit code.
fn report_of(ctx: &Ctx, command: &str) -> Result<(Option<i32>, Value), Failure> {
    let output = ctx.guest.sh_within(command, UNINSTALL_TIMEOUT)?;
    let report = serde_json::from_slice(&output.stdout).map_err(|error| {
        Failure::new(format!(
            "`{command}` printed no report ({error}): {} {}",
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    })?;
    Ok((output.status.code(), report))
}

/// macOS writes a few seconds after the removal that the login item is off.
/// A restart before that brings the item back.
fn restart_after_the_removal(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_until(
        PROCESS_TIMEOUT,
        "macOS to save that the login item of the app is off",
        || ctx.login_item_saved_as_off(),
    )?;
    ctx.restart_guest()
}

fn uninstall_in_a_terminal(ctx: &mut Ctx) -> Result<(), Failure> {
    install_in_use(ctx)?;
    let files = synced_files(ctx)?;
    ctx.shot("before")?;

    // None of these is the command of the installed app, run by the
    // account of the install. Each one is asked to remove everything.
    ctx.guest.sh_ok(&format!(
        "mkdir -p {COPY_DIR} {OTHER_HOME} && cp -R '{}' {COPY_DIR}/",
        names::MACOS_APP_PATH
    ))?;
    for command in [
        format!("{COPY_DIR}/{} uninstall", names::MACOS_CLI_IN_AN_APP),
        format!("HOME={OTHER_HOME} '{CLI_PATH}' uninstall"),
        format!("sudo '{CLI_PATH}' uninstall"),
        format!("sudo -H '{CLI_PATH}' uninstall"),
    ] {
        let (code, refused) = report_of(ctx, &format!("{command} --yes --empty-trash --json"))?;
        ensure!(
            code == Some(1) && refused["code"] == words::REFUSED_NOT_THE_APP,
            "`{command}` must be refused: {refused}"
        );
        everything_is_there(ctx, &format!("after `{command}`"))?;
        ensure!(
            synced_files(ctx)? == files,
            "`{command}` changed a synced folder"
        );
    }
    ctx.guest
        .sh_ok(&format!("rm -rf {COPY_DIR} {OTHER_HOME}"))?;

    // The account of a guest gets administrator rights with no
    // password. Here it needs the password, as a user's does.
    ctx.guest.sh_ok(
        "echo 'admin ALL=(ALL) PASSWD: ALL' > /tmp/rule \
         && sudo install -m 440 -o root -g wheel /tmp/rule /etc/sudoers.d/zz-vapor-vm && sudo -k",
    )?;
    let said = ctx
        .guest
        .sh_within(
            &format!(
                "cat > /tmp/terminal.exp <<'EOF'\n{TERMINAL}\nEOF\n\
                 expect /tmp/terminal.exp '{CLI_PATH}' {GUEST_PASSWORD}"
            ),
            UNINSTALL_TIMEOUT,
        )
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
    ctx.guest.sh_ok(&format!(
        "echo {GUEST_PASSWORD} | sudo -S rm /etc/sudoers.d/zz-vapor-vm"
    ))?;
    let said = said?;
    for line in said.lines() {
        ctx.note(line.trim_end());
    }
    ensure!(
        said.contains("questions 1, passwords 1, exit 0")
            && said.contains("Vapor is removed from this device."),
        "the command must ask one question and for one password: {said}"
    );

    let as_the_user_left_it = |ctx: &Ctx, when: &str| -> Result<(), Failure> {
        nothing_is_left(ctx, when)?;
        ensure!(
            synced_files(ctx)? == files,
            "{when}, a file of the synced folders is missing or changed"
        );
        let left = ctx.guest.sh_ok("ls -A ~/.vapor")?;
        ensure!(
            left.trim() == "trash" && ctx.guest.succeeds("grep -rqx removed ~/.vapor/trash"),
            "{when}, the runtime directory must hold the trash alone: {left}"
        );
        Ok(())
    };
    as_the_user_left_it(ctx, "after the removal")?;
    ctx.shot("after")?;

    restart_after_the_removal(ctx)?;
    hold_for(
        Duration::from_secs(20),
        "nothing of Vapor starts after a restart of the Mac",
        || !ctx.process_runs("Vapor") && !ctx.process_runs("vapord"),
    )?;
    as_the_user_left_it(ctx, "after a restart of the Mac")?;
    ctx.shot("after-restart")
}

/// The process that shows the dialog for an administrator password.
const DIALOG: &str = "com.apple.SecurityAgent";
const DIALOG_PASSWORD: &str = "subrole=AXSecureTextField";
const DIALOG_ALLOW: &str = "desc=Allow Access";
/// "Don’t Allow", whatever the apostrophe.
const DIALOG_REFUSE: &str = "desc~=t Allow";
/// What `vapor uninstall` says when its first step fails, and after
/// each step that fails (`fail` and `label` in the command).
const JOBS_NOT_REMOVED: &str = "could not remove the background jobs";
const NOT_FULLY_REMOVED: &str = "Vapor is not fully removed";

/// Starts the command with the dialog, in the background: it ends only
/// once the dialog has an answer.
fn start_with_the_dialog(ctx: &Ctx) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!(
            "rm -f /tmp/uninstall.*; nohup /bin/sh -c \"'{CLI_PATH}' uninstall --dialog --yes \
             --empty-trash --json > /tmp/uninstall.json 2>/tmp/uninstall.err; \
             echo \\$? > /tmp/uninstall.exit\" >/dev/null 2>&1 &"
        ))
        .map(drop)
}

fn end_of_the_command(ctx: &Ctx) -> Result<(String, Value), Failure> {
    wait_until(UNINSTALL_TIMEOUT, "the command to end", || {
        ctx.guest.succeeds("test -s /tmp/uninstall.exit")
    })?;
    let code = ctx.guest.sh_ok("cat /tmp/uninstall.exit")?;
    let text = ctx.guest.sh_ok("cat /tmp/uninstall.json")?;
    let report = serde_json::from_str(&text).map_err(|error| {
        Failure::new(format!("the command printed no report ({error}): {text}"))
    })?;
    Ok((code.trim().to_string(), report))
}

/// Waits for the dialog, and says what is in it.
fn dialog(ctx: &Ctx) -> Result<Vec<String>, Failure> {
    let dialog = Ui::new(ctx.guest, DIALOG);
    dialog.wait_for(DIALOG_PASSWORD, None)?;
    let nodes = dialog.tree()?;
    let fields = nodes
        .iter()
        .filter(|node| node.subrole.as_deref() == Some("AXSecureTextField"))
        .count();
    ensure!(
        fields == 1,
        "one dialog must be on the screen, and there are {fields}"
    );
    Ok(nodes.iter().map(|node| node.text().to_string()).collect())
}

fn no_dialog(ctx: &Ctx) -> bool {
    ui::windows(ctx.guest).is_ok_and(|windows| {
        !windows
            .iter()
            .any(|window| ["SecurityAgent", "coreautha"].contains(&window.owner.as_str()))
    })
}

fn uninstall_with_the_dialog(ctx: &mut Ctx) -> Result<(), Failure> {
    install_in_use(ctx)?;
    let files = synced_files(ctx)?;

    // The sign-in cannot be removed from a locked keychain. The command
    // finds that before it asks for anything.
    ctx.guest
        .sh_ok(&format!("security lock-keychain {LOGIN_KEYCHAIN}"))?;
    start_with_the_dialog(ctx)?;
    let ended = end_of_the_command(ctx);
    let quiet = no_dialog(ctx);
    ctx.guest.sh_ok(&format!(
        "security unlock-keychain -p {GUEST_PASSWORD} {LOGIN_KEYCHAIN}"
    ))?;
    let (code, refused) = ended?;
    ensure!(
        code == "1" && refused["code"] == words::REFUSED_LOOK && quiet,
        "a locked keychain must stop the command with no dialog: {refused}"
    );
    everything_is_there(ctx, "after a run on a locked keychain")?;

    start_with_the_dialog(ctx)?;
    let texts = dialog(ctx)?;
    ensure!(
        texts.iter().any(|text| text.contains("“vapor”")),
        "the dialog must name the command: {texts:?}"
    );
    ctx.shot("dialog")?;
    Ui::new(ctx.guest, DIALOG).press(DIALOG_REFUSE, None)?;
    let (code, refused) = end_of_the_command(ctx)?;
    ensure!(
        code == "1" && refused["code"] == words::REFUSED_CANCELLED,
        "Don’t Allow must end the command: {refused}"
    );
    everything_is_there(ctx, "after Don’t Allow")?;
    ensure!(
        synced_files(ctx)? == files && ctx.guest.succeeds("grep -rqx removed ~/.vapor/trash"),
        "a command that was not allowed changed a synced folder or the trash"
    );

    start_with_the_dialog(ctx)?;
    dialog(ctx)?;
    ui::type_text(ctx.guest, GUEST_PASSWORD)?;
    Ui::new(ctx.guest, DIALOG).press(DIALOG_ALLOW, None)?;
    let (code, report) = end_of_the_command(ctx)?;
    ensure!(
        code == "0" && report["uninstalled"] == true && report["scope"] == "install",
        "the command must remove everything: {report}"
    );
    ctx.note(format!("the steps: {}", report["steps"]));
    ensure!(no_dialog(ctx), "a dialog is still on the screen");
    nothing_is_left(ctx, "after the removal")?;
    ensure!(
        !ctx.guest.succeeds("test -e ~/.vapor"),
        "with --empty-trash the whole runtime directory must go"
    );
    ensure!(
        synced_files(ctx)? == files,
        "a file of the synced folders is missing or changed"
    );
    ctx.shot("after")
}

/// Opens the General tab of Settings, when it is not on the screen, and
/// the question of "Uninstall Vapor…".
fn ask_in_settings(ctx: &Ctx) -> Result<(), Failure> {
    if ctx.app().lacks(SETTINGS_UNINSTALL, None) {
        ctx.click_menu_item(MENU_SETTINGS)?;
        ctx.settings_tab(SettingsTab::General)?;
    }
    ctx.app().wait(
        SETTINGS_UNINSTALL,
        None,
        UNINSTALL_TIMEOUT,
        "Settings to offer the removal",
        |node: &Node| node.is_on_screen() && node.is_enabled(),
    )?;
    ctx.app().click(SETTINGS_UNINSTALL, None)?;
    ctx.app().wait_for(UNINSTALL_CONFIRM, None).map(drop)
}

/// The texts of the alert that is a sheet on Settings.
fn sheet_texts(ctx: &Ctx) -> Result<String, Failure> {
    let nodes = ctx.app().tree()?;
    let Some(at) = nodes.iter().position(|node| node.role == "AXSheet") else {
        return Err(Failure::new("the alert must be a sheet on Settings"));
    };
    let depth = nodes[at].depth;
    Ok(nodes[at + 1..]
        .iter()
        .take_while(|node| node.depth > depth)
        .map(|node| node.text().to_string())
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Waits until the app has its login item again, as the app does after
/// a removal that changed nothing.
fn login_item_back(ctx: &Ctx) -> Result<(), Failure> {
    wait_until(
        PROCESS_TIMEOUT,
        "the app to register its login item again",
        || ctx.login_item_registered(),
    )
}

fn uninstall_in_settings_changes_nothing_until_allowed(ctx: &mut Ctx) -> Result<(), Failure> {
    install_in_use(ctx)?;
    let files = synced_files(ctx)?;

    ask_in_settings(ctx)?;
    let said = sheet_texts(ctx)?;
    for key in [
        "uninstall_confirm_title",
        "uninstall_step_login_item",
        "uninstall_step_app",
        "uninstall_confirm_stays_folders",
        "uninstall_confirm_password",
    ] {
        let text = ctx.copy.get(key)?;
        ensure!(said.contains(text), "the alert must say \"{text}\": {said}");
    }
    ensure!(
        said.contains(&format!("~/{LOCAL_ROOT}")) && said.contains(&format!("~/{CLOUD_ROOT}")),
        "the alert must name both synced folders: {said}"
    );
    ensure!(
        !ctx.app().wait_for(UNINSTALL_EMPTY_TRASH, None)?.is_on(),
        "the box for the trash must be off when the alert opens"
    );
    ctx.shot("question")?;

    // Return goes to the default button.
    ui::press_return(ctx.guest)?;
    ctx.app().wait_gone(UNINSTALL_CONFIRM, None)?;
    hold_for(
        Duration::from_secs(5),
        "no password dialog comes after Return",
        || no_dialog(ctx),
    )?;
    everything_is_there(ctx, "after Return in the alert")?;

    // Escape goes to Cancel too.
    ask_in_settings(ctx)?;
    ui::press_escape(ctx.guest)?;
    ctx.app().wait_gone(UNINSTALL_CONFIRM, None)?;
    hold_for(
        Duration::from_secs(5),
        "no password dialog comes after Escape",
        || no_dialog(ctx),
    )?;
    everything_is_there(ctx, "after Escape in the alert")?;

    ask_in_settings(ctx)?;
    ctx.app().click(UNINSTALL_CONFIRM, None)?;
    dialog(ctx)?;
    // Only the app can remove its login item, so it goes first.
    wait_until(
        PROCESS_TIMEOUT,
        "the app to remove its login item before the command",
        || !ctx.login_item_registered(),
    )?;
    ctx.app().wait_for(SETTINGS_UNINSTALLING, None)?;
    ctx.shot("password")?;
    Ui::new(ctx.guest, DIALOG).press(DIALOG_REFUSE, None)?;
    ctx.app().wait(
        SETTINGS_UNINSTALL,
        None,
        UNINSTALL_TIMEOUT,
        "Settings to offer the removal again",
        |node: &Node| node.is_enabled(),
    )?;
    ensure!(
        ctx.app().lacks(SETTINGS_UNINSTALLING, None),
        "Settings still says that Vapor is being removed"
    );
    login_item_back(ctx)?;
    everything_is_there(ctx, "after Don’t Allow")?;
    ensure!(
        synced_files(ctx)? == files && ctx.guest.succeeds("grep -rqx removed ~/.vapor/trash"),
        "a removal that was not allowed changed a synced folder or the trash"
    );
    ctx.shot("after")
}

fn uninstall_in_settings(ctx: &mut Ctx) -> Result<(), Failure> {
    install_in_use(ctx)?;
    let files = synced_files(ctx)?;

    ask_in_settings(ctx)?;
    ctx.app().click(UNINSTALL_EMPTY_TRASH, None)?;
    ctx.app().wait(
        UNINSTALL_EMPTY_TRASH,
        None,
        PROCESS_TIMEOUT,
        "the box for the trash to be on",
        |node: &Node| node.is_on(),
    )?;
    ctx.shot("question")?;
    ctx.app().click(UNINSTALL_CONFIRM, None)?;
    dialog(ctx)?;
    ui::type_text(ctx.guest, GUEST_PASSWORD)?;
    Ui::new(ctx.guest, DIALOG).press(DIALOG_ALLOW, None)?;
    wait_until(
        UNINSTALL_TIMEOUT,
        "the app to end after the removal",
        || !ctx.process_runs("Vapor"),
    )?;
    ensure!(no_dialog(ctx), "a dialog is still on the screen");

    let as_the_user_left_it = |ctx: &Ctx, when: &str| -> Result<(), Failure> {
        nothing_is_left(ctx, when)?;
        ensure!(
            !ctx.guest.succeeds("test -e ~/.vapor"),
            "{when}, with the box on the whole runtime directory must go"
        );
        ensure!(
            synced_files(ctx)? == files,
            "{when}, a file of the synced folders is missing or changed"
        );
        Ok(())
    };
    as_the_user_left_it(ctx, "after the removal")?;
    ctx.shot("after")?;

    restart_after_the_removal(ctx)?;
    hold_for(
        Duration::from_secs(20),
        "nothing of Vapor starts after a restart of the Mac",
        || !ctx.process_runs("Vapor") && !ctx.process_runs("vapord"),
    )?;
    as_the_user_left_it(ctx, "after a restart of the Mac")?;
    ctx.shot("after-restart")
}

fn uninstall_in_settings_refused(ctx: &mut Ctx) -> Result<(), Failure> {
    install_in_use(ctx)?;
    let files = synced_files(ctx)?;

    ask_in_settings(ctx)?;
    // The keychain locks while the alert is open. The command looks
    // again before it asks for a password, and refuses.
    ctx.guest
        .sh_ok(&format!("security lock-keychain {LOGIN_KEYCHAIN}"))?;
    let refused = ctx.app().click(UNINSTALL_CONFIRM, None).and_then(|_| {
        ctx.app().wait(
            UNINSTALL_REFUSED_OK,
            None,
            UNINSTALL_TIMEOUT,
            "an alert that says why nothing was removed",
            |_| true,
        )
    });
    let quiet = no_dialog(ctx);
    ctx.guest.sh_ok(&format!(
        "security unlock-keychain -p {GUEST_PASSWORD} {LOGIN_KEYCHAIN}"
    ))?;
    refused?;
    ensure!(quiet, "the command must refuse before a password dialog");
    let said = sheet_texts(ctx)?;
    let title = ctx.copy.get("uninstall_refused_title")?;
    ensure!(
        said.contains(title),
        "the alert must say \"{title}\": {said}"
    );
    ctx.note(format!("the alert: {}", said.replace('\n', " | ")));
    ctx.shot("refused")?;

    ctx.app().click(UNINSTALL_REFUSED_OK, None)?;
    ctx.app().wait_gone(UNINSTALL_REFUSED_OK, None)?;
    login_item_back(ctx)?;
    everything_is_there(ctx, "after the refusal")?;
    ensure!(
        synced_files(ctx)? == files,
        "a refused removal changed a synced folder"
    );
    ctx.shot("after")
}

fn uninstall_in_settings_partly(ctx: &mut Ctx) -> Result<(), Failure> {
    install_in_use(ctx)?;
    let files = synced_files(ctx)?;

    ask_in_settings(ctx)?;
    let settings = settings_with(ctx, SETTINGS_UNINSTALL)?;
    ctx.app().click(UNINSTALL_CONFIRM, None)?;
    dialog(ctx)?;
    // A `vapor.json` that nobody can change makes a step fail: the
    // first one writes the start-at-login setting into it.
    ctx.guest.sh_ok("chflags uchg ~/.vapor/vapor.json")?;
    ui::type_text(ctx.guest, GUEST_PASSWORD)?;
    // The person closes Settings while macOS asks for the password.
    ctx.app().press(CLOSE_BUTTON, Some(&settings))?;
    ctx.app().wait_gone(SETTINGS_UNINSTALLING, None)?;
    Ui::new(ctx.guest, DIALOG).press(DIALOG_ALLOW, None)?;

    ctx.app().wait(
        UNINSTALL_QUIT,
        None,
        UNINSTALL_TIMEOUT,
        "an alert that says what stopped the removal",
        |_| true,
    )?;
    let said = sheet_texts(ctx)?;
    let title = ctx.copy.get("uninstall_partly_title")?;
    ensure!(
        said.contains(title) && said.contains(JOBS_NOT_REMOVED) && said.contains(NOT_FULLY_REMOVED),
        "the alert must say \"{title}\" and why the removal stopped: {said}"
    );
    ctx.note(format!("the alert: {}", said.replace('\n', " | ")));
    ctx.shot("partly")?;

    ctx.app().click(UNINSTALL_QUIT, None)?;
    wait_until(UNINSTALL_TIMEOUT, "the app to end after Quit", || {
        !ctx.process_runs("Vapor")
    })?;
    ensure!(
        ctx.guest.succeeds("test -e ~/.vapor/vapor.json"),
        "`vapor.json` must stay after a removal that stopped"
    );
    ensure!(
        synced_files(ctx)? == files,
        "a removal that stopped changed a synced folder"
    );
    ctx.shot("after")
}

/// The window that shows `control`, a control of Settings with an
/// identifier, as a selector of its title, which macOS gives it.
pub(super) fn settings_with(ctx: &Ctx, control: &str) -> Result<String, Failure> {
    let nodes = ctx.app().tree()?;
    let id = control.trim_start_matches("id=");
    let title = nodes
        .iter()
        .position(|node| node.id.as_deref() == Some(id))
        .and_then(|at| {
            nodes[..at]
                .iter()
                .rev()
                .find(|node| node.role == "AXWindow")
        })
        .and_then(|window| window.title.clone())
        .filter(|title| !title.is_empty())
        .ok_or_else(|| Failure::new("Settings must be a window with a title"))?;
    Ok(format!("title={title}"))
}

fn job_file(label: &str) -> String {
    format!("~/Library/LaunchAgents/{label}.plist")
}

/// Whether both job files name the app, and launchd runs both jobs.
fn both_name_the_app(ctx: &Ctx) -> bool {
    [DAEMON_LABEL, SUPERVISOR_LABEL].iter().all(|label| {
        ctx.job_runs(label)
            && ctx
                .guest
                .sh_ok(&format!(
                    "plutil -extract AssociatedBundleIdentifiers raw {}",
                    job_file(label)
                ))
                .is_ok_and(|named| named.trim() == names::MACOS_BUNDLE_ID)
    })
}

fn jobs_name_the_app(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install()?;
    ctx.set_profile()?;
    ctx.launch_app()?;
    wait_until(
        PROCESS_TIMEOUT,
        "both jobs to run from files that name the app",
        || both_name_the_app(ctx),
    )?;

    // The files of an older version: launchd runs both jobs from files
    // with no such key.
    for label in [SUPERVISOR_LABEL, DAEMON_LABEL] {
        ctx.guest.sh_ok(&format!(
            "launchctl bootout gui/$(id -u)/{label}; \
             plutil -remove AssociatedBundleIdentifiers {}",
            job_file(label)
        ))?;
    }
    for label in [DAEMON_LABEL, SUPERVISOR_LABEL] {
        // launchd refuses a job until the end of the one before it.
        wait_until(PROCESS_TIMEOUT, "launchd to take the old job file", || {
            ctx.job_loaded(label)
                || ctx.guest.succeeds(&format!(
                    "launchctl bootstrap gui/$(id -u) {}",
                    job_file(label)
                ))
        })?;
    }
    ctx.wait_service_running()?;
    ensure!(
        !both_name_the_app(ctx),
        "the files of the older version must not name the app"
    );
    ctx.restart_app()?;
    wait_until(
        PROCESS_TIMEOUT,
        "the next start of the app to write the key into both files, and both jobs to run",
        || both_name_the_app(ctx),
    )
}

/// Runs the contract of `AppInstall` with the installer of the build.
fn app_install_contract(ctx: &mut Ctx) -> Result<(), Failure> {
    run_contract(
        ctx,
        &format!("app --installer '{}/{INSTALLER}'", guest_stage()),
        &POINTS,
    )
}
