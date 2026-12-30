//! What a sign-in does with the keychain of macOS. The product never
//! opens a keychain dialog: with no login keychain a sign-in fails at
//! once with the reason, and with one a sign-in, a restart of the
//! daemon, and a sign-out work with no dialog, while an item that
//! another program made gets a reason. A dialog is a window of
//! SecurityAgent or of coreautha on the screen of the guest.

use std::time::Duration;

use vapor_e2e::wait::wait_until;
use vapor_e2e::{Failure, ensure};
use vapor_platform::secrets::LOCKED_LOGIN_KEYCHAIN;
use vapor_shared::constants::{
    self, auth, env, profile::DEFAULT_PROFILE_ID, service::DAEMON_LABEL,
};

use crate::scenario::{
    APP_PATH, CLI_PATH, Ctx, DIAGNOSTICS_STATUS_DETAIL, GuestKind, MAIN_WINDOW, MENU,
    MENU_STATE_ACTION, NOTICE_ACTION_FAILURE, NOTICE_SIGN_IN_BUTTON, OVERVIEW_ACTION,
    PROCESS_TIMEOUT, STATUS_TIMEOUT, Scenario, Start,
};
use crate::scenarios::activity::as_sentence;
use crate::scenarios::app::CLOSE_BUTTON;
use crate::scenarios::menu::{
    MENU_FAILURE, daemon_reason, expect_item, expect_reason, expect_state,
};
use crate::ui::{self, Node, Ui};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V39",
            name: "no-keychain-sign-in",
            proves: "with no login keychain in its home directory, a write of the secret store ends at once with the reason, `vapor auth login` gives the reason before it reads a token or opens the browser, and no keychain dialog opens",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: no_keychain_sign_in,
        },
        Scenario {
            id: "V40",
            name: "keychain-sign-in",
            proves: "with the login keychain of the user, a sign-in, a restart of the daemon that reads it, and a sign-out work with no keychain dialog, and the access list of the sign-in names the daemon and the CLI of the app; another copy of the app replaces the sign-in, after which this install asks for one sign-in and reads it again; over an item that another program made, a sign-in fails with what to do and keeps the item; on a locked keychain a sign-in says how to unlock before it reads a token or opens the browser and removes nothing, and the daemon waits with that reason, which Help shows at one click on Home, and reads the sign-in once the keychain is unlocked",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: keychain_sign_in,
        },
        Scenario {
            id: "V44",
            name: "failed-sign-in-says-why",
            proves: "a Sign In of the app that fails shows the reason of the CLI under its button, the menu says Sign in to Google Drive, tries again with a button of its own, and shows the reason under it too, and a sign-in that works takes the button and the reason away",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: failed_sign_in_says_why,
        },
    ]
}

/// A home directory where nobody logged in, so macOS has no login
/// keychain for it: a test or a tool with a home of its own.
const BARE_HOME: &str = "/tmp/vapor-vm-bare-home";

/// How long a sign-in that stores one value may take. A sign-in that
/// waits on a dialog never ends.
const SIGN_IN_LIMIT: Duration = Duration::from_secs(20);

/// A token document with plainly fake values. The guest has no route to
/// the Internet, so nothing can use it.
pub(super) const TOKEN: &str =
    r#"{"accessToken":"ya29.test","refreshToken":"1//vapor-vm-test","expiresAtMs":4102444800000}"#;

/// The processes that show a keychain dialog: the dialogs of the
/// keychain itself, and the password prompts of macOS.
const DIALOG_OWNERS: [&str; 2] = ["SecurityAgent", "coreautha"];

/// Where V40 puts another copy of the app.
const COPY_DIR: &str = "/tmp/vapor-vm-copy";

/// The keychain item of the sign-in of the first profile.
fn item() -> String {
    format!("auth.{DEFAULT_PROFILE_ID}.gdrive.token")
}

/// The login keychain of the user of the guest, and the password of
/// that user in the guest image.
pub(super) const LOGIN_KEYCHAIN: &str = "$HOME/Library/Keychains/login.keychain-db";
pub(super) const GUEST_PASSWORD: &str = "admin";

/// A Google Drive client with plainly fake values.
pub(super) const FAKE_CLIENT_ID: &str = "vapor-vm-test.apps.googleusercontent.com";
pub(super) const FAKE_CLIENT_SECRET: &str = "vapor-vm-test-secret";

/// What the browser sign-in prints before it opens the browser.
const BROWSER_PROMPT: &str = "Open this URL in your browser";

/// The Google Drive folder of both profiles, under the folder that the
/// reset before a scenario removes.
const DRIVE_ROOT: &str = "VaporTest/drive";

fn no_keychain_sign_in(ctx: &mut Ctx) -> Result<(), Failure> {
    let result = sign_in_with_no_keychain(ctx);
    // The guest is shared: a build that opens the dialog leaves it on
    // the screen, and the next scenario must not find it.
    let cleared = clear_bare_home(ctx);
    result.and(cleared)
}

fn sign_in_with_no_keychain(ctx: &mut Ctx) -> Result<(), Failure> {
    // The default runtime directory of a process is in its home, so the
    // profile goes there too.
    ctx.guest.sh_ok(&format!(
        "rm -rf {BARE_HOME} && mkdir -p {BARE_HOME}/drive && printf '%s\\n' '{TOKEN}' > {BARE_HOME}/token \
         && HOME={BARE_HOME} '{CLI_PATH}' profiles add --provider gdrive --local {BARE_HOME}/drive --cloud /VaporTest"
    ))?;
    ensure!(
        !ctx.guest
            .succeeds(&format!("test -e {BARE_HOME}/Library/Keychains")),
        "the home of the scenario has a keychain folder before the sign-in"
    );
    let reason = vapor_platform::secrets::no_login_keychain();

    // The write itself, by the daemon binary that `vapor auth login`
    // hands the token to, under a service name of its own. macOS answers
    // it with a dialog unless the store refuses it first.
    let (status, output) = run_bare(
        ctx,
        "write",
        &format!(
            "{APP_PATH}/Contents/MacOS/vapord secret set vapor-vm-test sh.arn.vapor.vm-test < {BARE_HOME}/token"
        ),
    )?;
    ensure!(
        status == constants::secrets::HELPER_EXIT_UNAVAILABLE.to_string()
            && output.contains(&reason),
        "`vapord secret set` ended with {status}, not {}, or without the reason \"{reason}\": {output}",
        constants::secrets::HELPER_EXIT_UNAVAILABLE
    );

    // The sign-in asks the store before it reads a token: it ends with
    // the reason while its standard input stays open and sends nothing.
    // A pipe would keep the step running until its writer ends, so the
    // input is a FIFO that a writer holds open and never writes to.
    let (status, output) = run_bare(
        ctx,
        "sign-in",
        &format!(
            "mkfifo {BARE_HOME}/stdin; sleep 600 > {BARE_HOME}/stdin & echo $! > {BARE_HOME}/writer.pid; \
             {CLI_PATH} auth login --token - < {BARE_HOME}/stdin"
        ),
    )?;
    let refused =
        format!("the sign-in of profile '{DEFAULT_PROFILE_ID}' cannot be stored now: {reason}");
    ensure!(
        status == "1" && output.contains(&refused),
        "`vapor auth login` ended with {status}, not 1, or without \"{refused}\": {output}"
    );
    ctx.note(format!("vapor auth login: {}", output.trim()));

    // And before the browser opens: the reason comes before the
    // browser sign-in looks for its client.
    let (status, output) = run_bare(
        ctx,
        "browser-sign-in",
        &format!("{CLI_PATH} auth login --browser"),
    )?;
    ensure!(
        status == "1" && output.contains(&refused),
        "`vapor auth login --browser` ended with {status}, not 1, or without \"{refused}\": {output}"
    );

    // A read needs no dialog: with no keychain there is no sign-in, and
    // the state says so.
    let state: serde_json::Value = serde_json::from_str(
        &ctx.guest
            .sh_ok(&format!("HOME={BARE_HOME} '{CLI_PATH}' auth status --json"))?,
    )?;
    ensure!(
        state["profiles"][0]["state"] == auth::STATE_SIGNED_OUT,
        "`vapor auth status` with no keychain does not say signed-out: {state}"
    );
    ensure!(
        !ctx.guest
            .succeeds(&format!("test -e {BARE_HOME}/Library/Keychains")),
        "a step made a keychain in the home of the scenario"
    );
    Ok(())
}

/// Runs `command` in the background with the home of the scenario, so
/// a command that waits on a dialog is seen waiting. Gives its exit
/// status and its output once it ends within the limit, with no
/// keychain dialog on the screen.
fn run_bare(ctx: &mut Ctx, step: &str, command: &str) -> Result<(String, String), Failure> {
    ctx.guest.sh_ok(&format!(
        "nohup /bin/sh -c 'export HOME={BARE_HOME}; {command} > {BARE_HOME}/{step}.out 2>&1; \
         echo $? > {BARE_HOME}/{step}.status' >/dev/null 2>&1 &"
    ))?;
    let ended = wait_until(SIGN_IN_LIMIT, &format!("the {step} step to end"), || {
        ctx.guest
            .succeeds(&format!("test -s {BARE_HOME}/{step}.status"))
    });
    let dialogs = keychain_dialogs(ctx)?;
    ctx.shot(&format!("no-keychain-{step}"))?;
    ended?;
    ensure!(
        dialogs.is_empty(),
        "a keychain dialog is on the screen after the {step} step: {}",
        dialogs.join(", ")
    );
    let status = ctx
        .guest
        .sh_ok(&format!("cat {BARE_HOME}/{step}.status"))?
        .trim()
        .to_string();
    let output = ctx.guest.sh_ok(&format!("cat {BARE_HOME}/{step}.out"))?;
    Ok((status, output))
}

/// Ends the stdin of a sign-in that still waits, then its processes
/// and dialogs, and removes the home of the scenario.
fn clear_bare_home(ctx: &Ctx) -> Result<(), Failure> {
    let _ = ctx.guest.sh(&format!(
        "[ -f {BARE_HOME}/writer.pid ] && kill $(cat {BARE_HOME}/writer.pid); true"
    ));
    let closed = close_keychain_dialogs(ctx);
    let _ = ctx.guest.sh(&format!("rm -rf {BARE_HOME}"));
    closed
}

/// Ends every sign-in and every write of a daemon binary that still
/// waits, of the app or of its copy, and closes the keychain dialogs
/// with Cancel, so the shared guest goes on with none. Cancel leaves
/// the keychains as they are; the other button of the dialog for a
/// missing keychain resets them. The brackets keep each pattern from
/// matching the shell that runs it.
fn close_keychain_dialogs(ctx: &Ctx) -> Result<(), Failure> {
    let _ = ctx
        .guest
        .sh("pkill -f '[v]apor auth login'; pkill -f '[v]apord secret'; true");
    wait_until(
        Duration::from_secs(15),
        "the keychain dialogs to close",
        || {
            for owner in DIALOG_OWNERS {
                let dialog = Ui::new(ctx.guest, &format!("name:{owner}"));
                let _ = dialog.press("title=Cancel", None);
                let _ = dialog.press("desc=Cancel", None);
            }
            keychain_dialogs(ctx).is_ok_and(|dialogs| dialogs.is_empty())
        },
    )
}

/// The windows of keychain dialogs on the screen, by their titles.
fn keychain_dialogs(ctx: &Ctx) -> Result<Vec<String>, Failure> {
    Ok(ui::windows(ctx.guest)?
        .into_iter()
        .filter(|window| DIALOG_OWNERS.contains(&window.owner.as_str()))
        .map(|window| format!("{} \"{}\"", window.owner, window.title))
        .collect())
}

fn keychain_sign_in(ctx: &mut Ctx) -> Result<(), Failure> {
    let result = sign_in_restart_sign_out(ctx);
    let restored = restore_keychain(ctx);
    result.and(restored)
}

/// Leaves the shared guest as the sign-ins found it.
pub(super) fn restore_keychain(ctx: &Ctx) -> Result<(), Failure> {
    let item = item();
    // The guest is shared: no sign-in waits and no dialog stays, the
    // keychain is unlocked again, the sign-in is removed from it, the
    // copy from its disk, and the client from the environment of the
    // jobs.
    let closed = close_keychain_dialogs(ctx);
    let _ = ctx.guest.sh(&format!(
        "security unlock-keychain -p {GUEST_PASSWORD} {LOGIN_KEYCHAIN}"
    ));
    let _ = ctx.vapor("auth logout");
    let _ = ctx.guest.sh(&format!(
        "security delete-generic-password -s {} -a {item} >/dev/null 2>&1; \
         rm -rf {COPY_DIR}; launchctl unsetenv {}; launchctl unsetenv {}",
        constants::secrets::STORE_NAMESPACE,
        env::VAPOR_GDRIVE_CLIENT_ID,
        env::VAPOR_GDRIVE_CLIENT_SECRET
    ));
    closed
}

/// Adds the Google Drive profile of both scenarios, with no sign-in.
pub(super) fn add_drive_profile(ctx: &Ctx) -> Result<(), Failure> {
    // A package built with no client of Google Drive takes one from the
    // environment.
    ctx.guest.sh_ok(&format!(
        "launchctl setenv {} {FAKE_CLIENT_ID} && launchctl setenv {} {FAKE_CLIENT_SECRET} \
         && mkdir -p \"$HOME/{DRIVE_ROOT}\"",
        env::VAPOR_GDRIVE_CLIENT_ID,
        env::VAPOR_GDRIVE_CLIENT_SECRET
    ))?;
    ctx.vapor_ok(&format!(
        "profiles add --provider gdrive --local \"$HOME/{DRIVE_ROOT}\" --cloud /VaporTest"
    ))
    .map(drop)
}

/// How many sign-ins of the app failed, as its log says.
fn failed_sign_ins(ctx: &Ctx) -> Result<usize, Failure> {
    let count = ctx
        .guest
        .sh_ok("grep -c 'A sign-in did not finish' ~/.vapor/logs/vapor.log; true")?;
    count
        .trim()
        .parse()
        .map_err(|error| Failure::new(format!("`{count}` is not a count: {error}")))
}

fn failed_sign_in_says_why(ctx: &mut Ctx) -> Result<(), Failure> {
    let result = sign_in_from_the_app_on_a_locked_keychain(ctx);
    let restored = restore_keychain(ctx);
    result.and(restored)
}

fn sign_in_from_the_app_on_a_locked_keychain(ctx: &mut Ctx) -> Result<(), Failure> {
    add_drive_profile(ctx)?;
    restart_daemon(ctx)?;
    let asks = wait_until(
        Duration::from_secs(120),
        "the daemon to ask for a sign-in",
        || first_profile(ctx).is_some_and(|profile| profile["signInRequired"] == true),
    );
    note_profile_on_failure(ctx, &asks);
    asks?;
    ctx.open_main_window()?;
    ctx.app().wait(
        NOTICE_SIGN_IN_BUTTON,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        "Home to offer the sign-in",
        Node::is_enabled,
    )?;
    shot_with_no_dialog(ctx, "sign-in-required")?;

    // The CLI looks at the store before it opens the browser, so a
    // locked keychain ends the sign-in at once, with no Internet.
    ctx.guest
        .sh_ok(&format!("security lock-keychain {LOGIN_KEYCHAIN}"))?;
    ctx.app().click(NOTICE_SIGN_IN_BUTTON, Some(MAIN_WINDOW))?;
    let expected = ctx.copy.get("action_failed_sign_in_format")?.replace(
        "%@",
        &format!(
            "the sign-in of profile '{DEFAULT_PROFILE_ID}' cannot be stored now: {LOCKED_LOGIN_KEYCHAIN}, then sign in again"
        ),
    );
    let shown = ctx.app().wait(
        NOTICE_ACTION_FAILURE,
        Some(MAIN_WINDOW),
        PROCESS_TIMEOUT,
        &format!("Home to show \"{expected}\""),
        |node| node.text() == expected,
    )?;
    ctx.note(format!("under the button: {}", shown.text()));
    ctx.app().wait(
        NOTICE_SIGN_IN_BUTTON,
        Some(MAIN_WINDOW),
        PROCESS_TIMEOUT,
        "Home to offer the sign-in again",
        Node::is_enabled,
    )?;
    shot_with_no_dialog(ctx, "sign-in-failed")?;
    // The menu says what is missing, starts the sign-in too, and says why it
    // failed.
    let state = ctx
        .copy
        .get("headline_sign_in_format")?
        .replace("%@", "Google Drive");
    let detail = ctx.copy.get("sign_in_required_detail")?.to_string();
    expect_state(ctx, &state, &detail, "sign-in-failed-menu")?;
    expect_reason(ctx, &daemon_reason(ctx)?)?;
    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    ctx.app().wait_gone(MAIN_WINDOW, None)?;
    let title = ctx.copy.get("sign_in_with_google")?.to_string();
    expect_item(ctx, MENU_STATE_ACTION, &title)?;
    let failed = failed_sign_ins(ctx)?;
    // No browser comes, so the menu stays open and says why.
    ctx.app().click(MENU_STATE_ACTION, Some(MENU))?;
    wait_until(
        PROCESS_TIMEOUT,
        "the button of the menu to try the sign-in again",
        || failed_sign_ins(ctx).is_ok_and(|now| now == failed + 1),
    )?;
    ctx.app().wait(
        MENU_FAILURE,
        Some(MENU),
        PROCESS_TIMEOUT,
        &format!("the open menu to say \"{expected}\""),
        |node| node.text() == expected,
    )?;
    shot_with_no_dialog(ctx, "sign-in-from-the-menu")?;
    ctx.close_menu()?;
    ctx.open_main_window()?;

    // A sign-in from a terminal is as good as one from the app: the
    // daemon notices it, and then nothing is left to say.
    ctx.guest.sh_ok(&format!(
        "security unlock-keychain -p {GUEST_PASSWORD} {LOGIN_KEYCHAIN}"
    ))?;
    let (code, output) = sign_in(ctx, CLI_PATH)?;
    ensure!(code == Some(0), "`vapor auth login` failed: {output}");
    let noticed = wait_until(
        Duration::from_secs(150),
        "the daemon to read the sign-in",
        || first_profile(ctx).is_some_and(|profile| reads_the_sign_in(&profile)),
    );
    note_profile_on_failure(ctx, &noticed);
    noticed?;
    wait_until(
        STATUS_TIMEOUT,
        "the notice of the sign-in and its reason to go",
        || {
            ctx.app().lacks(NOTICE_SIGN_IN_BUTTON, Some(MAIN_WINDOW))
                && ctx.app().lacks(NOTICE_ACTION_FAILURE, Some(MAIN_WINDOW))
        },
    )?;
    shot_with_no_dialog(ctx, "signed-in-from-a-terminal")
}

fn sign_in_restart_sign_out(ctx: &mut Ctx) -> Result<(), Failure> {
    let item = item();
    add_drive_profile(ctx)?;
    let (code, output) = sign_in(ctx, CLI_PATH)?;
    shot_with_no_dialog(ctx, "signed-in")?;
    ensure!(code == Some(0), "`vapor auth login` failed: {output}");
    ensure!(
        sign_in_state(ctx)? == auth::STATE_SIGNED_IN,
        "`vapor auth status` does not say signed-in after the sign-in"
    );

    // The programs that read the sign-in, and no other: the daemon and
    // the CLI of the app.
    let readers = access_list(ctx)?;
    ensure!(
        readers
            == [
                format!("{APP_PATH}/Contents/MacOS/vapord"),
                format!("{APP_PATH}/Contents/Helpers/vapor"),
            ],
        "the access list of the sign-in names {readers:?}"
    );
    ctx.note(format!("access list: {}", readers.join(", ")));

    // Another copy of Vapor, another build at another path, replaces the
    // item, which then opens to that copy only. This install asks for
    // one sign-in, and that sign-in replaces the item again.
    ctx.guest.sh_ok(&format!(
        "rm -rf {COPY_DIR} && mkdir -p {COPY_DIR} && cp -R {APP_PATH} {COPY_DIR}/ \
         && codesign -f -s - -i sh.arn.vapor.vm-copy {COPY_DIR}/Vapor.app/Contents/MacOS/vapord \
            {COPY_DIR}/Vapor.app/Contents/Helpers/vapor"
    ))?;
    let (code, output) = sign_in(ctx, &format!("{COPY_DIR}/Vapor.app/Contents/Helpers/vapor"))?;
    shot_with_no_dialog(ctx, "another-copy-signs-in")?;
    ensure!(
        code == Some(0),
        "the sign-in of another copy ended with {code:?}: {output}"
    );
    restart_daemon(ctx)?;
    let asks = wait_until(
        Duration::from_secs(120),
        "the daemon of this install to ask for a sign-in",
        || first_profile(ctx).is_some_and(|profile| profile["signInRequired"] == true),
    );
    shot_with_no_dialog(ctx, "this-install-asks-for-a-sign-in")?;
    note_profile_on_failure(ctx, &asks);
    asks?;
    let (code, output) = sign_in(ctx, CLI_PATH)?;
    shot_with_no_dialog(ctx, "signed-in-after-the-copy")?;
    ensure!(
        code == Some(0),
        "the sign-in after the copy failed: {output}"
    );
    let read = wait_until(
        Duration::from_secs(150),
        "the daemon to read the sign-in after the copy",
        || first_profile(ctx).is_some_and(|profile| reads_the_sign_in(&profile)),
    );
    note_profile_on_failure(ctx, &read);
    read?;

    // An item that another program made has an owner, and macOS lets
    // only that owner remove it. A sign-in says what to do, never says
    // that it signed in, and the item stays.
    ctx.vapor_ok("auth logout")?;
    let service = constants::secrets::STORE_NAMESPACE;
    ctx.guest.sh_ok(&format!(
        "security add-generic-password -s {service} -a {item} -l 'Vapor {item}' -w ya29.other"
    ))?;
    let (code, output) = sign_in(ctx, CLI_PATH)?;
    shot_with_no_dialog(ctx, "an-item-of-another-program")?;
    let refused = format!(
        "the sign-in of profile '{DEFAULT_PROFILE_ID}' cannot be stored: macOS does not let Vapor replace \
         the keychain item 'Vapor {item}'; remove the item in Keychain Access, then sign in again"
    );
    ensure!(
        code == Some(1) && output.contains(&refused) && !output.contains("Signed"),
        "the sign-in over an item of another program ended with {code:?}: {output}"
    );
    ctx.note(format!("an item of another program: {}", output.trim()));
    ensure!(
        ctx.guest.succeeds(&format!(
            "security find-generic-password -s {service} -a {item} >/dev/null"
        )),
        "the refused sign-in removed the item of the other program"
    );
    ctx.guest.sh_ok(&format!(
        "security delete-generic-password -s {service} -a {item} >/dev/null"
    ))?;
    let (code, output) = sign_in(ctx, CLI_PATH)?;
    ensure!(
        code == Some(0),
        "the sign-in after the item of another program was removed failed: {output}"
    );

    // A locked login keychain. A sign-in says how to unlock it before it
    // reads a token or opens the browser, and removes nothing.
    ctx.guest
        .sh_ok(&format!("security lock-keychain {LOGIN_KEYCHAIN}"))?;
    let refused = format!(
        "the sign-in of profile '{DEFAULT_PROFILE_ID}' cannot be stored now: {LOCKED_LOGIN_KEYCHAIN}"
    );
    let (code, output) = sign_in(ctx, CLI_PATH)?;
    shot_with_no_dialog(ctx, "sign-in-on-a-locked-keychain")?;
    ensure!(
        code == Some(1) && output.contains(&refused),
        "`vapor auth login` on a locked keychain ended with {code:?}: {output}"
    );
    ctx.note(format!("locked keychain: {}", output.trim()));
    let browser = ctx.guest.sh_within(
        &format!(
            "{}={FAKE_CLIENT_ID} {}={FAKE_CLIENT_SECRET} '{CLI_PATH}' auth login --browser 2>&1",
            env::VAPOR_GDRIVE_CLIENT_ID,
            env::VAPOR_GDRIVE_CLIENT_SECRET
        ),
        SIGN_IN_LIMIT,
    )?;
    let output = String::from_utf8_lossy(&browser.stdout).into_owned();
    shot_with_no_dialog(ctx, "browser-sign-in-on-a-locked-keychain")?;
    ensure!(
        browser.status.code() == Some(1)
            && output.contains(&refused)
            && !output.contains(BROWSER_PROMPT),
        "`vapor auth login --browser` on a locked keychain ended with {:?}: {output}",
        browser.status.code()
    );
    ensure!(
        !ctx.guest.succeeds("pgrep -xq Safari"),
        "a browser opened for a sign-in on a locked keychain"
    );
    ensure!(
        sign_in_state(ctx)? == auth::STATE_SIGNED_IN,
        "a refused sign-in removed the sign-in that was stored"
    );

    // A daemon that starts while the keychain is locked asks for no
    // sign-in: it waits, and its reason says how to unlock.
    restart_daemon(ctx)?;
    let waits = wait_until(
        STATUS_TIMEOUT,
        "the daemon to wait for the locked keychain",
        || {
            first_profile(ctx).is_some_and(|profile| {
                profile["signInRequired"] == false
                    && run_reason(&profile).contains(LOCKED_LOGIN_KEYCHAIN)
            })
        },
    );
    shot_with_no_dialog(ctx, "daemon-waits-for-the-keychain")?;
    note_profile_on_failure(ctx, &waits);
    waits?;
    ctx.open_main_window()?;
    ctx.wait_text(
        OVERVIEW_ACTION,
        Some(MAIN_WINDOW),
        "home_see_why",
        STATUS_TIMEOUT,
    )?;
    ctx.app().click(OVERVIEW_ACTION, Some(MAIN_WINDOW))?;
    ctx.wait_page("settings_help")?;
    let detail = ctx.app().wait(
        DIAGNOSTICS_STATUS_DETAIL,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        "Help to say how to unlock the keychain",
        |node| {
            let text = node.text();
            text.contains(LOCKED_LOGIN_KEYCHAIN)
                || text.starts_with(&as_sentence(LOCKED_LOGIN_KEYCHAIN))
        },
    )?;
    ctx.note(format!("Help says: {}", detail.text()));
    shot_with_no_dialog(ctx, "app-waits-for-the-keychain")?;

    // The user unlocks it. At its next check of the cloud folder the
    // daemon reads the sign-in that was kept, and tries the cloud
    // folder, which the guest cannot reach.
    ctx.guest.sh_ok(&format!(
        "security unlock-keychain -p {GUEST_PASSWORD} {LOGIN_KEYCHAIN}"
    ))?;
    let read = wait_until(
        Duration::from_secs(150),
        "the daemon to read the sign-in once the keychain is unlocked",
        || first_profile(ctx).is_some_and(|profile| reads_the_sign_in(&profile)),
    );
    shot_with_no_dialog(ctx, "keychain-unlocked")?;
    note_profile_on_failure(ctx, &read);
    read?;

    // The daemon that starts now reads the sign-in from the keychain,
    // as after a restart of the Mac.
    restart_daemon(ctx)?;
    let reached = wait_until(
        STATUS_TIMEOUT,
        "the restarted daemon to read the sign-in and try the cloud folder",
        || first_profile(ctx).is_some_and(|profile| reads_the_sign_in(&profile)),
    );
    shot_with_no_dialog(ctx, "daemon-restarted")?;
    note_profile_on_failure(ctx, &reached);
    reached?;

    let signed_out = ctx.vapor_ok("auth logout")?;
    ensure!(
        sign_in_state(ctx)? == auth::STATE_SIGNED_OUT,
        "`vapor auth status` does not say signed-out after `vapor auth logout`: {signed_out}"
    );
    // The daemon looks at the store when it calls the cloud, and holds
    // after two looks that find no sign-in. The guest cannot reach the
    // cloud, so the calls are the tries of the cloud folder, one in
    // each interval of retry.
    let held = wait_until(
        Duration::from_secs(2 * constants::engine::CLOUD_ROOT_ENSURE_RETRY_SECONDS + 30),
        "the daemon to hold for a sign-in after the sign-out",
        || first_profile(ctx).is_some_and(|profile| profile["signInRequired"] == true),
    );
    shot_with_no_dialog(ctx, "signed-out")?;
    held
}

/// Signs in with the CLI at `cli`, the token on standard input. Gives
/// the exit code and the output.
fn sign_in(ctx: &Ctx, cli: &str) -> Result<(Option<i32>, String), Failure> {
    let output = ctx.guest.sh_within(
        &format!("printf '%s\\n' '{TOKEN}' | '{cli}' auth login --token - 2>&1"),
        SIGN_IN_LIMIT,
    )?;
    Ok((
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

/// The programs on the access list that reads the sign-in, from the
/// attributes of the item: no secret is read.
fn access_list(ctx: &Ctx) -> Result<Vec<String>, Failure> {
    let item = item();
    let dump = ctx
        .guest
        .sh_ok(&format!("security dump-keychain -a {LOGIN_KEYCHAIN}"))?;
    let label = format!("=\"Vapor {item}\"");
    let Some(record) = dump
        .split("keychain: ")
        .find(|record| record.contains(&label))
    else {
        return Err(Failure::new(format!(
            "no keychain item has the label \"Vapor {item}\""
        )));
    };
    let mut readers = Vec::new();
    let mut in_decrypt = false;
    for line in record.lines() {
        let line = line.trim();
        if line.starts_with("authorizations") {
            in_decrypt = line.split_whitespace().any(|word| word == "decrypt");
        } else if in_decrypt
            && let Some((index, rest)) = line.split_once(": ")
            && index.parse::<u32>().is_ok()
        {
            let path = rest.rsplit_once(" (").map_or(rest, |(path, _)| path);
            readers.push(path.to_string());
        }
    }
    Ok(readers)
}

pub(super) fn restart_daemon(ctx: &Ctx) -> Result<(), Failure> {
    ctx.guest.sh_ok(&format!(
        "launchctl kickstart -k gui/$(id -u)/{DAEMON_LABEL}"
    ))?;
    ctx.wait_service_running()
}

/// Whether the profile has read its sign-in: it asks for none, and it
/// tried the cloud folder, which a guest cannot reach.
fn reads_the_sign_in(profile: &serde_json::Value) -> bool {
    profile["signInRequired"] == false
        && run_reason(profile).starts_with(
            "checking the cloud folder /VaporTest: it cannot be reached now (Drive API unreachable",
        )
}

fn run_reason(profile: &serde_json::Value) -> &str {
    profile["run"]["reason"].as_str().unwrap_or_default()
}

/// Takes the screenshot of a step, and fails when a keychain dialog is
/// on the screen.
fn shot_with_no_dialog(ctx: &mut Ctx, step: &str) -> Result<(), Failure> {
    let dialogs = keychain_dialogs(ctx)?;
    ctx.shot(step)?;
    ensure!(
        dialogs.is_empty(),
        "a keychain dialog is on the screen at the step {step}: {}",
        dialogs.join(", ")
    );
    Ok(())
}

fn note_profile_on_failure(ctx: &mut Ctx, waited: &Result<(), Failure>) {
    if waited.is_err()
        && let Some(profile) = first_profile(ctx)
    {
        ctx.note(format!("the profile: {profile}"));
    }
}

/// The state that `vapor auth status --json` gives the only profile.
fn sign_in_state(ctx: &Ctx) -> Result<String, Failure> {
    let report: serde_json::Value = serde_json::from_str(&ctx.vapor_ok("auth status --json")?)?;
    Ok(report["profiles"][0]["state"]
        .as_str()
        .unwrap_or_default()
        .to_string())
}

/// The first profile of `vapor status --json`, while the daemon answers.
fn first_profile(ctx: &Ctx) -> Option<serde_json::Value> {
    ctx.status()?["profiles"].get(0).cloned()
}
