//! What the app makes of `vapor.json`: the box for a file that it cannot
//! use, the ignore rules that a user writes in Settings, and a language
//! with no catalog.

use serde_json::{Value, json};

use vapor_e2e::wait::{wait_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::config::{
    KEY_LANGUAGE, KEY_POST_IGNORE_RULES, KEY_PRE_IGNORE_RULES, KEY_USE_GITIGNORE,
    KEY_USE_VAPORIGNORE,
};
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;
use vapor_shared::constants::timeline::KIND_CONFIG;

use crate::scenario::{
    CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, MENU_QUIT, MENU_SETTINGS,
    NOTICE_ACTION_FAILURE, OVERVIEW_STATUS, PROCESS_TIMEOUT, READ_TIMEOUT, SETTINGS_UNINSTALL,
    SETTINGS_USE_GITIGNORE, STATUS_TIMEOUT, Scenario, SettingsTab, Start, UNINSTALL_CANCEL,
};
use crate::scenarios::menu::{daemon_process, expect_status};
use crate::scenarios::settings::choose;
use crate::scenarios::window::wait_profile_state;

const ISSUE: &str = "id=overview.configuration-issue";
const ISSUE_REASON: &str = "id=overview.configuration-issue-reason";
const GENERAL_TAB: &str = "id=settings.tab.general";
const IGNORE_RULES_TAB: &str = "id=settings.tab.ignore-rules";
const PRE_RULES: &str = "id=settings.pre-ignore-rules";
const POST_RULES: &str = "id=settings.post-ignore-rules";
const SAVE_RULES: &str = "id=settings.save-ignore-rules";
const USE_VAPORIGNORE: &str = "id=settings.use-vaporignore";
const LANGUAGE: &str = "id=settings.language";

/// A comma that an edit by hand leaves. The JSON reader of macOS takes it,
/// and the one of the daemon does not.
const LAST_COMMA: &str = r#"{ "useGitignore": true, }"#;

/// A write that stopped in the middle.
const CUT_OFF: &str = r#"{ "useGitignore": tru"#;

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V147",
            name: "configuration-issue",
            proves: "a vapor.json that stops parsing while the app runs, with a comma at its end that macOS takes and the daemon does not, and one that does not parse at its start, shows within one read of the daemon on the Overview and in Settings, with the file and the reason, as Error there and in the menu, and each profile still shows what the daemon does, also after a pause and a resume from a terminal; the app leaves the file as it is, and the last control of General stays in reach; when the user repairs the file by hand the box and the state go with no new start of the app, and the daemon that the broken file kept from its start runs, and Settings shows the rules of the file; a value of the wrong type is named, and a change of that setting ends the box too",
            guest: GuestKind::Shared(Start::Profile),
            run: configuration_issue,
        },
        Scenario {
            id: "V148",
            name: "ignore-rules",
            proves: "rules that the user writes in both editors of Ignore Rules reach vapor.json with Save and the daemon with no restart: a new file that a baseline rule names stays out of the cloud folder, and one that an override rule takes back syncs; with .vaporignore patterns off, a file that a .vaporignore kept out syncs; when the same list changed in the file since the edit began, the first Save writes nothing and says so, and the second one replaces it",
            guest: GuestKind::Shared(Start::Profile),
            run: ignore_rules,
        },
        Scenario {
            id: "V149",
            name: "language-with-no-catalog",
            proves: "with a language in vapor.json that Vapor has no catalog for, the app speaks English and the picker of Settings shows the language in use, and the file keeps its value until the user chooses a language",
            guest: GuestKind::Shared(Start::Profile),
            run: language_with_no_catalog,
        },
    ]
}

// -- The file ---------------------------------------------------------

fn file(ctx: &Ctx) -> Result<String, Failure> {
    ctx.guest.sh_ok("cat ~/.vapor/vapor.json")
}

fn setting(ctx: &Ctx, key: &str) -> Result<Value, Failure> {
    let file: Value = serde_json::from_str(&file(ctx)?)?;
    Ok(file[key].clone())
}

/// Waits until `vapor.json` holds `expected` for `key`.
fn wait_setting(ctx: &Ctx, key: &str, expected: &Value) -> Result<(), Failure> {
    wait_until(
        PROCESS_TIMEOUT,
        &format!("vapor.json to hold {expected} for `{key}`"),
        || setting(ctx, key).is_ok_and(|value| value == *expected),
    )
}

/// Writes `vapor.json` as an editor does: the same file, with another
/// text. The text has no `'`.
fn write_by_hand(ctx: &Ctx, text: &str) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!("printf %s '{text}' > ~/.vapor/vapor.json"))
        .map(drop)
}

fn open_settings(ctx: &Ctx, tab: SettingsTab) -> Result<(), Failure> {
    ctx.click_menu_item(MENU_SETTINGS)?;
    ctx.settings_tab(tab)
}

/// Waits until Save in Ignore Rules is on, as after a change, or off, as
/// with nothing to save.
fn wait_save(ctx: &Ctx, on: bool) -> Result<(), Failure> {
    ctx.app()
        .wait(
            SAVE_RULES,
            Some(IGNORE_RULES_TAB),
            READ_TIMEOUT,
            &format!("Save to be {}", if on { "on" } else { "off" }),
            |node| node.is_enabled() == on,
        )
        .map(drop)
}

// -- V147 -------------------------------------------------------------

/// The box is on the Overview and in the General tab, with the path of
/// the file and a reason that `accept` takes, and the state is Error.
fn expect_issue(
    ctx: &mut Ctx,
    what: &str,
    accept: impl Fn(&str) -> bool,
    step: &str,
) -> Result<(), Failure> {
    let home = ctx.guest.sh_ok("printf %s \"$HOME\"")?;
    let kept = ctx
        .copy
        .get("config_issue_preserved_file_format")?
        .replace("%@", &format!("{home}/.vapor/vapor.json"));
    ctx.open_main_window()?;
    for place in [MAIN_WINDOW, GENERAL_TAB] {
        if place == GENERAL_TAB {
            open_settings(ctx, SettingsTab::General)?;
        }
        ctx.app().wait(
            ISSUE,
            Some(place),
            STATUS_TIMEOUT,
            &format!("`{place}` to say \"{kept}\""),
            |node| node.text() == kept,
        )?;
        let reason = ctx.app().wait(
            ISSUE_REASON,
            Some(place),
            READ_TIMEOUT,
            &format!("`{place}` to give {what}"),
            |node| accept(node.text()),
        )?;
        ctx.note(format!("{step}: {}", reason.text()));
    }
    ctx.shot(&format!("{step}-settings"))?;
    reach_the_end_of_general(ctx)?;
    ctx.shot(&format!("{step}-settings-end"))?;
    ctx.open_main_window()?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "sync_state_error_label",
        STATUS_TIMEOUT,
    )?;
    ctx.shot(&format!("{step}-overview"))
}

/// Each notice makes General longer, and its last control must stay in
/// reach. The wheel brings it into the window, as a user does, and the
/// click takes it: the driver clicks no control that something covers,
/// such as the Dock, or that is off the screen.
fn reach_the_end_of_general(ctx: &Ctx) -> Result<(), Failure> {
    ctx.app().scroll(GENERAL_TAB, None, 60, true)?;
    ctx.app().click(SETTINGS_UNINSTALL, Some(GENERAL_TAB))?;
    ctx.app().click(UNINSTALL_CANCEL, None)?;
    ctx.app().wait_gone(UNINSTALL_CANCEL, None)
}

/// The box is gone from both places, and the state is the daemon's.
fn expect_no_issue(ctx: &mut Ctx, step: &str) -> Result<(), Failure> {
    wait_until(
        STATUS_TIMEOUT,
        "the box of the configuration issue to go",
        || ctx.app().lacks(ISSUE, None),
    )?;
    ctx.open_main_window()?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "sync_state_idle_label",
        STATUS_TIMEOUT,
    )?;
    ctx.shot(step)
}

/// The app says in General that its start of the daemon failed, and the
/// guest has no daemon. So one that runs later is of the repair.
fn expect_no_start(ctx: &mut Ctx) -> Result<(), Failure> {
    let failed = ctx.copy.get("action_failed_bootstrap_format")?;
    let failed = failed.split("%@").next().unwrap_or_default().to_string();
    open_settings(ctx, SettingsTab::General)?;
    ctx.app().wait(
        NOTICE_ACTION_FAILURE,
        Some(GENERAL_TAB),
        READ_TIMEOUT,
        &format!("General to say \"{failed}\" with a reason"),
        |node| {
            node.text()
                .strip_prefix(&failed)
                .is_some_and(|reason| !reason.trim().is_empty())
        },
    )?;
    ctx.shot("the-start-failed")?;
    let daemons = ctx.guest.sh_ok("pgrep -x vapord; true")?;
    ensure!(
        daemons.trim().is_empty() && ctx.status().is_none(),
        "a daemon runs before the repair: process {daemons}"
    );
    Ok(())
}

fn configuration_issue(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_profile_state(ctx, DEFAULT_PROFILE_ID, "running")?;
    let mut whole: Value = serde_json::from_str(&file(ctx)?)?;
    whole[KEY_PRE_IGNORE_RULES] = json!(["by-hand/"]);
    // The state that the broken file covers shows first.
    let profile = format!("id=overview.profile-state.{DEFAULT_PROFILE_ID}");
    ctx.open_main_window()?;
    for state in [OVERVIEW_STATUS, profile.as_str()] {
        ctx.wait_text(
            state,
            Some(MAIN_WINDOW),
            "sync_state_idle_label",
            STATUS_TIMEOUT,
        )?;
    }

    // The file breaks while the app runs. The daemon goes on with what it
    // applied, and the app follows it.
    write_by_hand(ctx, LAST_COMMA)?;
    let says_json = |reason: &str| reason.contains("not valid JSON");
    expect_issue(ctx, "what is wrong", says_json, "breaks-while-open")?;
    ctx.wait_text(
        &profile,
        Some(MAIN_WINDOW),
        "sync_state_idle_label",
        READ_TIMEOUT,
    )?;
    expect_status(ctx, "sync_state_error_label", "", "breaks-while-open-menu")?;
    for (command, label) in [
        ("pause", "sync_state_paused_label"),
        ("resume", "sync_state_idle_label"),
    ] {
        ctx.vapor_ok(command)?;
        ctx.wait_text(&profile, Some(MAIN_WINDOW), label, STATUS_TIMEOUT)?;
        ctx.wait_text(
            OVERVIEW_STATUS,
            Some(MAIN_WINDOW),
            "sync_state_error_label",
            READ_TIMEOUT,
        )?;
        ctx.shot(&format!("breaks-while-open-after-{command}"))?;
    }
    // Quit stops the daemon, and the CLI starts none for a broken file. So
    // the repair has to do the start that opening the app asked for.
    ctx.click_menu_item(MENU_QUIT)?;
    wait_until(PROCESS_TIMEOUT, "the app and the daemon to end", || {
        !ctx.process_runs("Vapor") && !ctx.process_runs("vapord")
    })?;
    write_by_hand(ctx, CUT_OFF)?;
    ctx.launch_app()?;
    expect_issue(ctx, "what is wrong", says_json, "cut-off")?;
    let kept = file(ctx)?;
    ensure!(
        kept == CUT_OFF,
        "the app changed a file that it cannot read: {kept}"
    );
    expect_no_start(ctx)?;

    write_by_hand(ctx, &whole.to_string())?;
    expect_no_issue(ctx, "repaired-by-hand")?;
    ctx.wait_service_running()?;
    ctx.app().wait_gone(NOTICE_ACTION_FAILURE, None)?;
    // The defaults were on the screen until now, and a Save would write
    // them over the rules of the file.
    open_settings(ctx, SettingsTab::IgnoreRules)?;
    ctx.app().wait(
        PRE_RULES,
        Some(IGNORE_RULES_TAB),
        READ_TIMEOUT,
        "Settings to show the rules of the repaired file",
        |node| node.text() == "by-hand/",
    )?;
    wait_save(ctx, false)?;
    ctx.shot("the-rules-of-the-file")?;

    whole[KEY_USE_GITIGNORE] = json!("yes");
    write_by_hand(ctx, &whole.to_string())?;
    let named = format!("`{KEY_USE_GITIGNORE}`");
    expect_issue(
        ctx,
        &format!("a reason that names {named}"),
        |reason| reason.contains(&named),
        "wrong-type",
    )?;
    open_settings(ctx, SettingsTab::IgnoreRules)?;
    let toggle = ctx
        .app()
        .wait_for(SETTINGS_USE_GITIGNORE, Some(IGNORE_RULES_TAB))?;
    ctx.app()
        .click(SETTINGS_USE_GITIGNORE, Some(IGNORE_RULES_TAB))?;
    let chosen = json!(!toggle.is_on());
    wait_setting(ctx, KEY_USE_GITIGNORE, &chosen)?;
    expect_no_issue(ctx, "repaired-in-settings")?;

    whole[KEY_USE_GITIGNORE] = chosen;
    let written: Value = serde_json::from_str(&file(ctx)?)?;
    ensure!(
        written == whole,
        "the change of one setting left {written}, expected {whole}"
    );
    Ok(())
}

// -- V148 -------------------------------------------------------------

/// Waits until the daemon applied a change of these keys alone, by the
/// event of its timeline.
fn wait_applied(ctx: &Ctx, keys: &[&str]) -> Result<(), Failure> {
    let end = format!(": {}", keys.join(", "));
    wait_until(
        PROCESS_TIMEOUT,
        &format!("the daemon to apply {keys:?} without a restart"),
        || {
            let answer = ctx
                .vapor_ok("timeline --json")
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .unwrap_or_default();
            answer["entries"].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry["kind"] == KIND_CONFIG
                        && entry["message"]
                            .as_str()
                            .is_some_and(|message| message.ends_with(&end))
                })
            })
        },
    )
}

/// Writes these files into the local folder, one after the other.
fn write_files(ctx: &Ctx, names: &[&str]) -> Result<(), Failure> {
    let writes: Vec<String> = names
        .iter()
        .map(|name| format!("echo {name} > {name}"))
        .collect();
    ctx.guest
        .sh_ok(&format!("cd ~/{LOCAL_ROOT} && {}", writes.join(" && ")))
        .map(drop)
}

fn in_cloud(ctx: &Ctx, name: &str) -> bool {
    ctx.guest
        .succeeds(&format!("test -e ~/{CLOUD_ROOT}/{name}"))
}

fn wait_in_cloud(ctx: &Ctx, name: &str) -> Result<(), Failure> {
    wait_until(
        STATUS_TIMEOUT,
        &format!("`{name}` to reach the cloud folder"),
        || in_cloud(ctx, name),
    )
}

/// Waits until the last full scan left out `count` paths.
fn wait_left_out(ctx: &Ctx, count: u64) -> Result<(), Failure> {
    wait_until(
        STATUS_TIMEOUT,
        &format!("a full scan to leave out {count} path(s)"),
        || {
            ctx.status().is_some_and(|status| {
                status["profiles"].as_array().is_some_and(|rows| {
                    rows.iter()
                        .any(|row| row["id"] == DEFAULT_PROFILE_ID && row["ignoredPaths"] == count)
                })
            })
        },
    )
}

/// The rule that keeps `name` out, as `vapor ignored` gives it.
fn rule_of(ctx: &Ctx, name: &str) -> Option<String> {
    let listed = ctx
        .vapor_ok(&format!("ignored --profile {DEFAULT_PROFILE_ID} --json"))
        .ok()?;
    let listed: Value = serde_json::from_str(&listed).ok()?;
    listed["entries"].as_array()?.iter().find(|entry| {
        entry["path"]
            .as_str()
            .is_some_and(|path| path.ends_with(&format!("/{name}")))
    })?["rule"]
        .as_str()
        .map(str::to_string)
}

fn ignore_rules(ctx: &mut Ctx) -> Result<(), Failure> {
    // A click is input, and the daemon then syncs at the pace of a Mac
    // that a person uses.
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_profile_state(ctx, DEFAULT_PROFILE_ID, "running")?;
    let daemon = daemon_process(ctx);
    ctx.guest
        .sh_ok(&format!("echo '*.skip' > ~/{LOCAL_ROOT}/.vaporignore"))?;
    wait_in_cloud(ctx, ".vaporignore")?;
    write_files(ctx, &["a.skip", "first.txt"])?;
    wait_in_cloud(ctx, "first.txt")?;

    open_settings(ctx, SettingsTab::IgnoreRules)?;
    wait_save(ctx, false)?;
    ctx.app()
        .set_text(PRE_RULES, Some(IGNORE_RULES_TAB), "*.draft")?;
    ctx.app()
        .set_text(POST_RULES, Some(IGNORE_RULES_TAB), "!kept.draft")?;
    wait_save(ctx, true)?;
    ctx.shot("rules-to-save")?;
    ctx.app().click(SAVE_RULES, Some(IGNORE_RULES_TAB))?;
    wait_setting(ctx, KEY_PRE_IGNORE_RULES, &json!(["*.draft"]))?;
    wait_setting(ctx, KEY_POST_IGNORE_RULES, &json!(["!kept.draft"]))?;
    wait_save(ctx, false)?;
    ctx.shot("rules-saved")?;
    wait_applied(ctx, &[KEY_PRE_IGNORE_RULES, KEY_POST_IGNORE_RULES])?;

    write_files(ctx, &["other.draft", "kept.draft", "second.txt"])?;
    wait_in_cloud(ctx, "kept.draft")?;
    wait_in_cloud(ctx, "second.txt")?;
    let rule = wait_for(
        READ_TIMEOUT,
        "`vapor ignored` to list `other.draft`",
        || rule_of(ctx, "other.draft"),
    )?;
    ensure!(
        rule == "*.draft",
        "`other.draft` is out for the rule `{rule}`"
    );
    // A full scan looks at every file again, so what it leaves out is
    // out, and not only late.
    ctx.vapor_ok("reconcile")?;
    wait_left_out(ctx, 2)?;
    for name in ["other.draft", "a.skip"] {
        ensure!(
            !in_cloud(ctx, name),
            "`{name}` is in the cloud folder, and a rule names it"
        );
    }

    ctx.app().click(USE_VAPORIGNORE, Some(IGNORE_RULES_TAB))?;
    wait_setting(ctx, KEY_USE_VAPORIGNORE, &json!(false))?;
    wait_in_cloud(ctx, "a.skip")?;
    wait_left_out(ctx, 1)?;
    ensure!(
        !in_cloud(ctx, "other.draft"),
        "`other.draft` is in the cloud folder, and the rule of the user still names it"
    );
    ctx.shot("vaporignore-off")?;
    save_over_a_hand_edit(ctx)?;
    ensure!(
        daemon.is_some() && daemon_process(ctx) == daemon,
        "the daemon was {daemon:?} before the changes and is {:?} now",
        daemon_process(ctx)
    );
    Ok(())
}

/// The user edits a list here, and the same list in the file. The first
/// Save writes nothing and says why, and the second one replaces it.
fn save_over_a_hand_edit(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.app()
        .set_text(PRE_RULES, Some(IGNORE_RULES_TAB), "*.mine")?;
    let mut edited: Value = serde_json::from_str(&file(ctx)?)?;
    let by_hand = json!(["*.draft", "*.hand"]);
    edited[KEY_PRE_IGNORE_RULES] = by_hand.clone();
    write_by_hand(ctx, &edited.to_string())?;

    wait_save(ctx, true)?;
    ctx.app().click(SAVE_RULES, Some(IGNORE_RULES_TAB))?;
    ctx.wait_text(
        NOTICE_ACTION_FAILURE,
        Some(IGNORE_RULES_TAB),
        "failure_reason_ignore_rules_changed",
        READ_TIMEOUT,
    )?;
    let kept = setting(ctx, KEY_PRE_IGNORE_RULES)?;
    ensure!(
        kept == by_hand,
        "the first Save wrote {kept} over the rules of the file"
    );
    ctx.shot("save-asks-once")?;

    wait_save(ctx, true)?;
    ctx.app().click(SAVE_RULES, Some(IGNORE_RULES_TAB))?;
    wait_setting(ctx, KEY_PRE_IGNORE_RULES, &json!(["*.mine"]))?;
    wait_save(ctx, false)?;
    ctx.app().wait_gone(NOTICE_ACTION_FAILURE, None)
}

// -- V149 -------------------------------------------------------------

/// The language that ships, and one that never gets a catalog.
const SHIPPED: &str = "en";
const NO_CATALOG: &str = "zz";

fn language_with_no_catalog(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.vapor_ok(&format!("config set {KEY_LANGUAGE} {NO_CATALOG}"))?;
    ctx.restart_app()?;
    // The tabs of the window are found by their names in English.
    open_settings(ctx, SettingsTab::General)?;
    ctx.shot("no-catalog")?;
    ctx.app().wait(
        LANGUAGE,
        Some(GENERAL_TAB),
        READ_TIMEOUT,
        "the picker to show the language in use",
        |node| node.text() == SHIPPED,
    )?;
    let kept = setting(ctx, KEY_LANGUAGE)?;
    ensure!(
        kept == NO_CATALOG,
        "nobody chose a language, and vapor.json holds {kept}"
    );

    choose(ctx, LANGUAGE, SHIPPED)?;
    wait_setting(ctx, KEY_LANGUAGE, &json!(SHIPPED))?;
    ctx.shot("chosen")
}
