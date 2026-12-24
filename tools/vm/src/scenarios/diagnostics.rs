//! The Diagnostics pane: the pace and the limits, each file that cannot
//! sync, the work that waits and why, and the paths that do not sync, of
//! the selected profile. The installed CLI gives what the pane must
//! show, as the app reads it too.

use std::time::Duration;

use serde_json::Value;

use vapor_e2e::wait::{wait_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::engine::IGNORE_RULES_RETRY_SECONDS;
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;

use crate::scenario::{
    CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, OVERVIEW_STATUS, PROCESS_TIMEOUT,
    SETTINGS_AUTO_LAUNCH, SIDEBAR_DIAGNOSTICS, SIDEBAR_OVERVIEW, STATUS_TIMEOUT, Scenario, Start,
};
use crate::scenarios::menu::expect_status;
use crate::scenarios::states::wait_run_state;
use crate::ui::{self, Node};

const PANE: &str = "id=diagnostics.pane";
const PACE: &str = "id=diagnostics.pace";
const PROCESSOR: &str = "id=diagnostics.processor";
const MEMORY: &str = "id=diagnostics.memory";
const NETWORK: &str = "id=diagnostics.network";
const UPLOAD_LINK: &str = "id=diagnostics.upload-link";
const IDLE_BOOST: &str = "id=diagnostics.idle-boost";
const LIMITS_SCOPE: &str = "id=diagnostics.limits-scope";
const CANNOT_SYNC_COUNT: &str = "id=diagnostics.cannot-sync-count";
const CANNOT_SYNC_HELD: &str = "id=diagnostics.cannot-sync-held";
const CANNOT_SYNC_NONE: &str = "id=diagnostics.cannot-sync-none";
const CANNOT_SYNC_PROFILE_HOLD: &str = "id=diagnostics.cannot-sync-profile-hold";
const TRY_AGAIN_NOW: &str = "id=diagnostics.try-again-now";
const WORK_SEARCH: &str = "id=diagnostics.work-search";
const WORK_DETAIL_PATH: &str = "id=diagnostics.work-detail-path";
const WORK_DETAIL_REASON: &str = "id=diagnostics.work-detail-reason";
const IGNORED_COUNT: &str = "id=diagnostics.ignored-count";
const IGNORED_NONE: &str = "id=diagnostics.ignored-none";
const EDIT_RULES: &str = "id=diagnostics.edit-rules";

/// The profile of a guest that starts with one.
const PROFILE: &str = DEFAULT_PROFILE_ID;

/// How long a file that cannot be read gets to count as one that
/// cannot sync: the daemon tries it several times first.
const BLOCKED_TIMEOUT: Duration = Duration::from_secs(180);

/// How long a new row of the pane gets: the app reads the daemon within
/// half a minute, and the wheel looks for the row down and up the pane.
const NEW_ROW_TIMEOUT: Duration = Duration::from_secs(120);

/// How long the daemon gets to find that it can read an ignore file
/// again: it looks once a minute when no event comes.
const RULES_READ_TIMEOUT: Duration = Duration::from_secs(IGNORE_RULES_RETRY_SECONDS + 30);

/// The reason of the daemon for work that waits under a pause.
const PAUSED_REASON: &str = "daemon is paused";

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V112",
            name: "diagnostics-pace-and-limits",
            proves: "the Diagnostics pane shows the pace of the profile and the limits of the processor, the memory, and the network that vapor status --json gives, in the texts of the catalog, and says that the limits are one budget for all profiles",
            guest: GuestKind::Shared(Start::Profile),
            run: pace_and_limits,
        },
        Scenario {
            id: "V113",
            name: "diagnostics-files-that-cannot-sync",
            proves: "the Diagnostics pane names each of twelve files that the daemon cannot read, more than the ten of the status, with the reason of the daemon; Show in Finder opens the folder of a file, and after one file can be read again, Try Again Now syncs it and it leaves the list",
            guest: GuestKind::Shared(Start::Profile),
            run: files_that_cannot_sync,
        },
        Scenario {
            id: "V114",
            name: "diagnostics-ignored-paths",
            proves: "the Diagnostics pane gives the count of the last full scan and lists each path that an ignore rule keeps out, with its rule, as vapor ignored gives them; Edit Rules opens Settings, and a file that a rule keeps out after the scan shows when the user opens the pane again, with no Refresh",
            guest: GuestKind::Shared(Start::Profile),
            run: ignored_paths,
        },
        Scenario {
            id: "V115",
            name: "diagnostics-work-that-waits",
            proves: "under a pause the Diagnostics pane lists each of twelve files that wait, in rows of the pane that the wheel scrolls with it, each read as one row that is closed; the search keeps one file, whose row is open, and its details give the whole path and the reason of the daemon",
            guest: GuestKind::Shared(Start::Profile),
            run: work_that_waits,
        },
        Scenario {
            id: "V159",
            name: "diagnostics-unread-ignore-file",
            proves: "a folder whose ignore file Vapor cannot read shows as Some files cannot sync, with no count, in a banner, the menu, and the Overview, while another file syncs; the Diagnostics pane names the folder with what helps and never says that nothing is ignored, and once the file can be read all of it goes with no Refresh; the ignore file at the top holds the whole profile, and no list says that every file can sync",
            guest: GuestKind::Shared(Start::Profile),
            run: unread_ignore_file,
        },
    ]
}

// -- The pane ---------------------------------------------------------

fn open_diagnostics(ctx: &Ctx) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.app().click(SIDEBAR_DIAGNOSTICS, Some(MAIN_WINDOW))?;
    ctx.app().wait_for(PANE, Some(MAIN_WINDOW)).map(drop)
}

/// The top and the bottom of the part of the main window that shows
/// the pane.
fn visible_band(ctx: &Ctx) -> Result<(i64, i64), Failure> {
    let window = ctx.app().wait_for(MAIN_WINDOW, None)?;
    let Some([_, y, _, height]) = window.frame else {
        return Err(Failure::new("the main window has no size"));
    };
    // The title bar and the toolbar are at the top.
    Ok((y + 60, y + height))
}

fn is_visible(node: &Node, band: (i64, i64)) -> bool {
    node.frame
        .is_some_and(|[_, y, _, height]| height > 0 && y >= band.0 && y + height <= band.1)
}

/// Turns the wheel at the left margin of the pane, outside any list,
/// until `selector` is in the window. A row that is far from the screen
/// may not be in the accessibility tree yet.
pub(super) fn reveal(ctx: &Ctx, selector: &str) -> Result<Node, Failure> {
    let band = visible_band(ctx)?;
    for _ in 0..30 {
        let found = ctx.app().find(selector, Some(MAIN_WINDOW))?;
        let lines = match &found {
            Some(node) if is_visible(node, band) => return Ok(node.clone()),
            Some(Node {
                frame: Some([_, y, _, _]),
                ..
            }) if *y < band.0 => -3,
            _ => 3,
        };
        ctx.app().scroll(PANE, Some(MAIN_WINDOW), lines, true)?;
    }
    // From the bottom, a control above it is found on the way up.
    for _ in 0..30 {
        if let Some(node) = ctx.app().find(selector, Some(MAIN_WINDOW))?
            && is_visible(&node, band)
        {
            return Ok(node);
        }
        ctx.app().scroll(PANE, Some(MAIN_WINDOW), -3, true)?;
    }
    Err(Failure::new(format!(
        "the wheel did not bring `{selector}` into the window"
    )))
}

/// Waits until `selector` is in the window and its text passes `check`.
fn wait_shown(
    ctx: &Ctx,
    selector: &str,
    what: &str,
    check: impl Fn(&str) -> bool,
) -> Result<Node, Failure> {
    reveal(ctx, selector)?;
    ctx.app()
        .wait(selector, Some(MAIN_WINDOW), STATUS_TIMEOUT, what, |node| {
            check(node.text())
        })
}

/// The text of a key of the catalog with the first `%lld` or `%@` set to
/// `value`, and `%%` as `%`.
fn filled(ctx: &Ctx, key: &str, values: &[&str]) -> Result<String, Failure> {
    let mut text = ctx.copy.get(key)?.to_string();
    for value in values {
        let at = [text.find("%lld"), text.find("%@")]
            .into_iter()
            .flatten()
            .min()
            .ok_or_else(|| Failure::new(format!("`{key}` has no place for `{value}`")))?;
        let width = if text[at..].starts_with("%lld") { 4 } else { 2 };
        text.replace_range(at..at + width, value);
    }
    Ok(text.replace("%%", "%"))
}

fn profile_row(status: &Value) -> Option<&Value> {
    status["profiles"]
        .as_array()?
        .iter()
        .find(|row| row["id"] == PROFILE)
}

// -- V112 -------------------------------------------------------------

fn pace_and_limits(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    let status = wait_for(
        STATUS_TIMEOUT,
        "the daemon to report its limits and the pace of the profile",
        || {
            let status = ctx.status()?;
            let measured = status["resources"]["cpu"]["limitPercent"].as_u64()? > 0;
            (measured && profile_row(&status)?["throttle"]["state"].is_string()).then_some(status)
        },
    )?;
    open_diagnostics(ctx)?;

    wait_shown(ctx, PACE, "the pace of the profile", |shown| {
        ctx.status()
            .and_then(|now| {
                let state = profile_row(&now)?["throttle"]["state"]
                    .as_str()?
                    .to_string();
                ctx.copy
                    .get(&format!("diagnostics_pace_{state}"))
                    .ok()
                    .map(str::to_string)
            })
            .is_some_and(|label| shown == label)
    })?;
    let resources = &status["resources"];
    for (selector, part) in [(PROCESSOR, "cpu"), (MEMORY, "memory")] {
        let limit = resources[part]["limitPercent"].as_u64().unwrap_or_default();
        // The use changes from one read to the next; the limit does not.
        let format = ctx.copy.get("diagnostics_percent_of_format")?;
        let suffix = format
            .split_once("%lld%%")
            .map(|(_, rest)| rest.replacen("%lld%%", &format!("{limit}%"), 1))
            .unwrap_or_default();
        wait_shown(ctx, selector, &format!("the limit of `{part}`"), |shown| {
            shown.ends_with(&suffix) && !suffix.is_empty()
        })?;
    }
    let share = resources["bandwidth"]["limitPercent"]
        .as_u64()
        .unwrap_or_default();
    let network = filled(ctx, "diagnostics_network_format", &["", &share.to_string()])?;
    wait_shown(ctx, NETWORK, "the share of the link", |shown| {
        shown.ends_with(&network)
    })?;
    let not_measured = ctx.copy.get("diagnostics_not_measured")?.to_string();
    let kbps = filled(ctx, "diagnostics_kbps_format", &[""])?;
    let mbps = filled(ctx, "diagnostics_mbps_format", &[""])?;
    wait_shown(ctx, UPLOAD_LINK, "the upload link", |shown| {
        shown == not_measured || shown.ends_with(&kbps) || shown.ends_with(&mbps)
    })?;
    wait_shown(ctx, IDLE_BOOST, "the state of idle boost", |shown| {
        ctx.status()
            .and_then(|now| {
                let state = now["resources"]["idleBoost"]["state"]
                    .as_str()?
                    .replace('-', "_");
                ctx.copy
                    .get(&format!("diagnostics_idle_boost_{state}"))
                    .ok()
                    .map(str::to_string)
            })
            .is_some_and(|label| shown == label)
    })?;
    let scope = ctx.copy.get("diagnostics_limits_scope")?.to_string();
    wait_shown(ctx, LIMITS_SCOPE, "the scope of the limits", |shown| {
        shown == scope
    })?;
    reveal(ctx, PACE)?;
    ctx.shot("pace-and-limits")
}

// -- V113 -------------------------------------------------------------

/// The twelve files that the daemon cannot read, as `vapor blocked
/// --json` lists them.
fn blocked_files(ctx: &Ctx) -> Option<Vec<Value>> {
    let list: Value = serde_json::from_str(
        &ctx.vapor_ok(&format!("blocked --profile {PROFILE} --json"))
            .ok()?,
    )
    .ok()?;
    let files: Vec<Value> = list["entries"]
        .as_array()?
        .iter()
        .filter(|entry| {
            entry["kind"] == "blocked"
                && entry["path"]
                    .as_str()
                    .is_some_and(|path| path.contains("/closed-"))
        })
        .cloned()
        .collect();
    Some(files)
}

fn row_id(entry: &Value) -> i64 {
    entry["id"].as_i64().unwrap_or_default()
}

fn file_name(entry: &Value) -> &str {
    entry["path"]
        .as_str()
        .and_then(|path| path.rsplit('/').next())
        .unwrap_or_default()
}

fn files_that_cannot_sync(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.guest.sh_ok(&format!(
        "cd ~/{LOCAL_ROOT} && for n in 01 02 03 04 05 06 07 08 09 10 11 12; do \
         echo closed > closed-$n.txt && chmod 000 closed-$n.txt; done && echo open > open.txt"
    ))?;
    let files = wait_for(
        BLOCKED_TIMEOUT,
        "vapor blocked to list the twelve files that cannot be read",
        || blocked_files(ctx).filter(|files| files.len() == 12),
    )?;
    open_diagnostics(ctx)?;
    let count = filled(ctx, "diagnostics_cannot_sync_count_format", &["12"])?;
    wait_shown(ctx, CANNOT_SYNC_COUNT, "the count of the files", |shown| {
        shown == count
    })?;
    ctx.shot("files-that-cannot-sync")?;
    for entry in &files {
        let id = row_id(entry);
        let name = file_name(entry);
        let row = reveal(ctx, &format!("id=diagnostics.cannot-sync.{id}"))?;
        ensure!(
            row.text() == name,
            "the row of `{name}` shows `{}`",
            row.text()
        );
        let reason = ctx.app().wait_for(
            &format!("id=diagnostics.cannot-sync-reason.{id}"),
            Some(MAIN_WINDOW),
        )?;
        let expected = entry["reason"].as_str().unwrap_or_default();
        ensure!(
            !expected.is_empty() && reason.text() == expected,
            "the row of `{name}` gives the reason `{}`, the CLI gives `{expected}`",
            reason.text()
        );
    }
    ctx.shot("the-last-file")?;

    // Show in Finder opens the folder of the file.
    let shown = &files[1];
    let finder = format!("id=diagnostics.show-in-finder.{}", row_id(shown));
    reveal(ctx, &finder)?;
    ctx.app().click(&finder, Some(MAIN_WINDOW))?;
    let folder = LOCAL_ROOT.rsplit('/').next().unwrap_or_default();
    wait_until(
        PROCESS_TIMEOUT,
        "the Finder to show the folder of the file",
        || {
            ui::windows(ctx.guest).is_ok_and(|windows| {
                windows
                    .iter()
                    .any(|window| window.owner == "Finder" && window.title == folder)
            })
        },
    )?;
    ctx.shot("show-in-finder")?;

    // One file can be read again: Try Again Now syncs it.
    let opened = &files[0];
    let opened_name = file_name(opened);
    ctx.guest
        .sh_ok(&format!("chmod 644 ~/{LOCAL_ROOT}/{opened_name}"))?;
    open_diagnostics(ctx)?;
    reveal(ctx, TRY_AGAIN_NOW)?;
    ctx.app().click(TRY_AGAIN_NOW, Some(MAIN_WINDOW))?;
    wait_until(
        STATUS_TIMEOUT,
        &format!("`{opened_name}` to reach the cloud folder"),
        || {
            ctx.guest.succeeds(&format!(
                "cmp -s ~/{LOCAL_ROOT}/{opened_name} ~/{CLOUD_ROOT}/{opened_name}"
            ))
        },
    )?;
    let count = filled(ctx, "diagnostics_cannot_sync_count_format", &["11"])?;
    wait_shown(ctx, CANNOT_SYNC_COUNT, "the count after the try", |shown| {
        shown == count
    })?;
    ctx.app().wait_gone(
        &format!("id=diagnostics.cannot-sync.{}", row_id(opened)),
        Some(MAIN_WINDOW),
    )?;
    ctx.shot("after-try-again-now")
}

// -- V114 -------------------------------------------------------------

fn ignored_paths(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.guest.sh_ok(&format!(
        "cd ~/{LOCAL_ROOT} && printf 'build/\\n*.log\\n' > .vaporignore && mkdir -p build \
         && echo out > build/out.bin && echo log > a.log && echo kept > kept.txt"
    ))?;
    wait_until(STATUS_TIMEOUT, "kept.txt to reach the cloud folder", || {
        ctx.guest
            .succeeds(&format!("test -e ~/{CLOUD_ROOT}/kept.txt"))
    })?;
    // A full scan counts what it left out.
    ctx.vapor_ok("reconcile")?;
    let count = wait_for(
        STATUS_TIMEOUT,
        "a full scan to count the paths that it left out",
        || {
            profile_row(&ctx.status()?)?["ignoredPaths"]
                .as_u64()
                .filter(|count| *count >= 2)
        },
    )?;
    let listed: Value =
        serde_json::from_str(&ctx.vapor_ok(&format!("ignored --profile {PROFILE} --json"))?)?;
    let entries = listed["entries"].as_array().cloned().unwrap_or_default();
    ensure!(
        entries.iter().any(|entry| entry["rule"] == "build/")
            && entries.iter().any(|entry| entry["rule"] == "*.log"),
        "vapor ignored does not list both paths: {listed}"
    );

    open_diagnostics(ctx)?;
    let text = filled(
        ctx,
        "diagnostics_ignored_count_format",
        &[&count.to_string()],
    )?;
    wait_shown(
        ctx,
        IGNORED_COUNT,
        "the count of the last full scan",
        |shown| shown == text,
    )?;
    let home = ctx.guest.sh_ok("printf %s \"$HOME\"")?;
    let root = format!("{}/{LOCAL_ROOT}/", home.trim());
    for entry in &entries {
        let path = entry["path"].as_str().unwrap_or_default();
        let shown_path = path.strip_prefix(&root).unwrap_or(path);
        let row = reveal(ctx, &format!("id=diagnostics.ignored.{shown_path}"))?;
        ensure!(
            row.text() == shown_path,
            "the row of `{shown_path}` shows `{}`",
            row.text()
        );
        let rule = entry["rule"].as_str().unwrap_or_default();
        let cause = ctx.app().wait_for(
            &format!("id=diagnostics.ignored-cause.{shown_path}"),
            Some(MAIN_WINDOW),
        )?;
        let expected = filled(ctx, "diagnostics_ignored_rule_format", &[rule])?;
        ensure!(
            cause.text() == expected,
            "the row of `{shown_path}` gives `{}`, not `{expected}`",
            cause.text()
        );
    }
    ctx.shot("ignored-paths")?;

    reveal(ctx, EDIT_RULES)?;
    ctx.app().click(EDIT_RULES, Some(MAIN_WINDOW))?;
    ctx.app().wait(
        SETTINGS_AUTO_LAUNCH,
        None,
        PROCESS_TIMEOUT,
        "Edit Rules to open Settings",
        Node::is_on_screen,
    )?;
    ctx.shot("edit-rules")?;

    // A file that a rule keeps out after the scan shows when the user
    // opens the pane again, with no Refresh and no new full scan.
    let name = "b.log";
    ctx.guest
        .sh_ok(&format!("cd ~/{LOCAL_ROOT} && echo log > {name}"))?;
    ctx.open_main_window()?;
    ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
    open_diagnostics(ctx)?;
    let new_row = format!("id=diagnostics.ignored.{name}");
    wait_for(STATUS_TIMEOUT, "the pane to list the new file", || {
        ctx.app().find(&new_row, Some(MAIN_WINDOW)).ok().flatten()
    })?;
    let row = reveal(ctx, &new_row)?;
    ensure!(row.text() == name, "the new row shows `{}`", row.text());
    let now = ctx
        .status()
        .and_then(|status| profile_row(&status)?["ignoredPaths"].as_u64());
    ensure!(
        now == Some(count),
        "a full scan counted {now:?} paths, not {count}, so the count and not the open walked"
    );
    ctx.shot("after-an-open")
}

// -- V115 -------------------------------------------------------------

/// Twelve names of letters only, which the driver can type.
const WAITING: [&str; 12] = [
    "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliet",
    "kilo", "lima",
];

/// The work of the twelve files, as `vapor diagnostics --json` lists it.
/// The queue can hold more work than these files.
fn waiting_items(ctx: &Ctx) -> Option<Vec<Value>> {
    let list: Value = serde_json::from_str(&ctx.vapor_ok("diagnostics --json").ok()?).ok()?;
    let items: Vec<Value> = list["items"]
        .as_array()?
        .iter()
        .filter(|item| {
            item["profileId"] == PROFILE
                && item["reason"] == PAUSED_REASON
                && WAITING
                    .iter()
                    .any(|name| file_name(item) == format!("{name}.txt"))
        })
        .cloned()
        .collect();
    Some(items)
}

fn work_that_waits(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.vapor_ok("pause")?;
    wait_run_state(ctx, "paused")?;
    let names = WAITING
        .iter()
        .map(|name| format!("{name}.txt"))
        .collect::<Vec<_>>()
        .join(" ");
    ctx.guest.sh_ok(&format!(
        "cd ~/{LOCAL_ROOT} && for f in {names}; do echo waits > $f; done"
    ))?;
    let items = wait_for(
        STATUS_TIMEOUT,
        "vapor diagnostics to list the twelve files that wait under the pause",
        || waiting_items(ctx).filter(|items| items.len() == WAITING.len()),
    )?;
    open_diagnostics(ctx)?;
    let first = format!("id=diagnostics.work-file.{}", row_id(&items[0]));
    let row = reveal(ctx, &first)?;
    ctx.shot("work-that-waits")?;

    // The wheel over the list scrolls the pane: no row is out of reach.
    ctx.app().scroll(&first, Some(MAIN_WINDOW), 3, false)?;
    let moved = ctx.app().wait_for(&first, Some(MAIN_WINDOW))?;
    ensure!(
        matches!((row.frame, moved.frame), (Some(before), Some(after)) if after[1] < before[1]),
        "the wheel over the list did not scroll the pane: the row was at {:?} and is at {:?}",
        row.frame,
        moved.frame
    );
    // A row of the form is its disclosure triangle: VoiceOver reads the
    // name and the work, and the native value of the triangle, "0" when
    // the row is closed.
    for item in &items {
        let name = file_name(item);
        let shown = reveal(ctx, &format!("id=diagnostics.work-file.{}", row_id(item)))?;
        let label = shown.desc.as_deref().unwrap_or_default();
        ensure!(
            label.starts_with(&format!("{name}, ")) && shown.value.as_deref() == Some("0"),
            "the row of `{name}` reads `{label}` with the value {:?}",
            shown.value
        );
    }
    ctx.shot("the-last-row")?;

    // The search keeps one file, whose details show.
    reveal(ctx, WORK_SEARCH)?;
    ctx.app().click(WORK_SEARCH, Some(MAIN_WINDOW))?;
    ui::type_text(ctx.guest, "kilo")?;
    let home = ctx.guest.sh_ok("printf %s \"$HOME\"")?;
    let path = format!("{}/{LOCAL_ROOT}/kilo.txt", home.trim());
    wait_shown(ctx, WORK_DETAIL_PATH, "the details of kilo.txt", |shown| {
        shown == path
    })?;
    let reason = filled(ctx, "diagnostics_detail_reason_format", &[PAUSED_REASON])?;
    wait_shown(ctx, WORK_DETAIL_REASON, "why kilo.txt waits", |shown| {
        shown == reason
    })?;
    let kilo = items
        .iter()
        .find(|item| file_name(item) == "kilo.txt")
        .ok_or_else(|| Failure::new("vapor diagnostics lists no kilo.txt"))?;
    let row = ctx.app().wait_for(
        &format!("id=diagnostics.work-file.{}", row_id(kilo)),
        Some(MAIN_WINDOW),
    )?;
    ensure!(
        row.value.as_deref() == Some("1"),
        "the one row that the search keeps has the value {:?}",
        row.value
    );
    ctx.shot("search-and-details")?;
    ctx.vapor_ok("resume").map(drop)
}

// -- V159 -------------------------------------------------------------

/// The reason of the daemon for the folder `private`, once it is the one
/// thing that cannot sync.
fn reason_of_the_held_folder(ctx: &Ctx) -> Option<String> {
    let status = ctx.status()?;
    let row = &status["blockedFiles"][0];
    let is_held = status["blocked"] == 1
        && row["path"].as_str()?.ends_with("/private")
        && row.get("nextAttemptMs").is_none();
    is_held.then(|| row["reason"].as_str().map(str::to_string))?
}

/// The row of an ignore file that cannot be read, by its path under the
/// local folder.
fn unread_rules_row(file: &str) -> String {
    format!("id=diagnostics.unread-rules.{file}")
}

/// Brings into the window a row that the pane shows after its next read
/// of the daemon.
fn wait_new_row(ctx: &Ctx, selector: &str) -> Result<Node, Failure> {
    wait_for(
        NEW_ROW_TIMEOUT,
        &format!("the pane to show `{selector}`"),
        || reveal(ctx, selector).ok(),
    )
}

/// Waits until the pane names `folder` as one whose ignore file cannot be
/// read, with what helps and with what stopped the read of `file`.
fn wait_unread_rules(ctx: &Ctx, folder: &str, file: &str) -> Result<(), Failure> {
    let row = wait_new_row(ctx, &unread_rules_row(file))?;
    ensure!(
        row.text() == folder,
        "the row of `{file}` names `{}`, not `{folder}`",
        row.text()
    );
    let help = ctx.copy.get("diagnostics_ignored_unread_file")?.to_string();
    let cause = filled(
        ctx,
        "diagnostics_ignored_unread_cause_format",
        &[file, "permission denied"],
    )?;
    for (part, expected) in [("help", help), ("cause", cause)] {
        wait_shown(
            ctx,
            &format!("id=diagnostics.unread-rules-{part}.{file}"),
            &format!("the {part} for `{file}`"),
            |shown| shown == expected,
        )?;
    }
    ensure!(
        ctx.app().lacks(IGNORED_NONE, Some(MAIN_WINDOW)),
        "the pane says that nothing is ignored next to a folder whose rules nobody knows"
    );
    Ok(())
}

fn unread_ignore_file(ctx: &mut Ctx) -> Result<(), Failure> {
    const RULES: &str = "private/.vaporignore";
    wait_run_state(ctx, "running")?;
    ctx.guest.sh_ok(&format!(
        "cd ~/{LOCAL_ROOT} && mkdir -p private && printf '*.secret\\n' > private/.vaporignore \
         && echo key > private/key.secret && echo plan > private/plan.txt"
    ))?;
    let is_in_the_cloud = |ctx: &Ctx, name: &str| {
        ctx.guest
            .succeeds(&format!("test -e ~/{CLOUD_ROOT}/{name}"))
    };
    // Work of the folder that is still in the queue would count as one
    // more thing that cannot sync.
    wait_until(
        STATUS_TIMEOUT,
        "the folder to be in the cloud, with nothing in the queue",
        || {
            is_in_the_cloud(ctx, "private/plan.txt")
                && is_in_the_cloud(ctx, RULES)
                && ctx
                    .status()
                    .is_some_and(|status| status["queued"] == 0 && status["blocked"] == 0)
        },
    )?;

    ctx.guest
        .sh_ok(&format!("chmod 000 ~/{LOCAL_ROOT}/{RULES}"))?;
    let reason = wait_for(
        STATUS_TIMEOUT,
        "the daemon to hold the folder whose ignore file it cannot read",
        || reason_of_the_held_folder(ctx),
    )?;
    // Written before the hold, the first file could be work in the queue
    // and one more thing that cannot sync. The second one shows that both
    // had the time to go to the cloud.
    ctx.guest.sh_ok(&format!(
        "cd ~/{LOCAL_ROOT} && echo later > private/later.txt && echo open > open.txt"
    ))?;
    let banner = ctx.wait_banner(ctx.copy.get("notification_blocked_title_uncounted")?)?;
    let body = filled(
        ctx,
        "notification_blocked_one_named_body_format",
        &["private"],
    )?;
    ensure!(
        banner.body == body,
        "the banner must say \"{body}\", not \"{}\"",
        banner.body
    );
    let label = "sync_state_files_cannot_sync_label_uncounted";
    expect_status(
        ctx,
        label,
        &format!("private: {reason}"),
        "the-menu-with-no-count",
    )?;
    ctx.close_menu()?;
    wait_until(STATUS_TIMEOUT, "open.txt to reach the cloud folder", || {
        is_in_the_cloud(ctx, "open.txt")
    })?;
    ensure!(
        !is_in_the_cloud(ctx, "private/later.txt") && !is_in_the_cloud(ctx, "private/key.secret"),
        "a file of the folder went to the cloud while its rules were not known"
    );

    ctx.open_main_window()?;
    ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
    ctx.wait_text(OVERVIEW_STATUS, Some(MAIN_WINDOW), label, STATUS_TIMEOUT)?;
    ctx.shot("the-overview")?;

    open_diagnostics(ctx)?;
    for (selector, key) in [
        (CANNOT_SYNC_COUNT, "diagnostics_cannot_sync_count_uncounted"),
        (CANNOT_SYNC_HELD, "diagnostics_cannot_sync_held"),
    ] {
        let expected = ctx.copy.get(key)?.to_string();
        wait_shown(ctx, selector, &format!("\"{expected}\""), |shown| {
            shown == expected
        })?;
    }
    ctx.shot("the-folder-that-cannot-sync")?;
    wait_unread_rules(ctx, "private", RULES)?;
    ctx.shot("the-unread-ignore-file")?;

    // The file can be read again. The pane stays as it is: no Refresh,
    // and no open of it.
    ctx.guest
        .sh_ok(&format!("chmod 644 ~/{LOCAL_ROOT}/{RULES}"))?;
    wait_until(
        RULES_READ_TIMEOUT,
        "private/later.txt to reach the cloud folder",
        || is_in_the_cloud(ctx, "private/later.txt"),
    )?;
    let hidden = "private/key.secret";
    wait_new_row(ctx, &format!("id=diagnostics.ignored.{hidden}"))?;
    ensure!(
        ctx.app().lacks(&unread_rules_row(RULES), Some(MAIN_WINDOW)),
        "the pane still says that it cannot read a file that it read"
    );
    ctx.shot("the-ignore-file-can-be-read")?;
    let every_file = ctx.copy.get("diagnostics_cannot_sync_none")?.to_string();
    wait_shown(ctx, CANNOT_SYNC_NONE, "that every file can sync", |shown| {
        shown == every_file
    })?;
    ensure!(
        !is_in_the_cloud(ctx, hidden),
        "the hidden file went to the cloud"
    );
    expect_status(ctx, "sync_state_idle_label", "", "all-in-sync-again")?;
    ctx.close_menu()?;

    // The ignore file at the top of the local folder holds the whole
    // profile, so no single file is the one that cannot sync.
    ctx.guest.sh_ok(&format!(
        "cd ~/{LOCAL_ROOT} && printf '*.tmp\\n' > .vaporignore && chmod 000 .vaporignore"
    ))?;
    let reason = wait_for(
        STATUS_TIMEOUT,
        "the daemon to hold the profile whose top ignore file it cannot read",
        || {
            let status = ctx.status()?;
            let run = &profile_row(&status)?["run"];
            (run["state"] == "error").then(|| run["reason"].as_str().map(str::to_string))?
        },
    )?;
    let problem = filled(
        ctx,
        "diagnostics_cannot_sync_profile_problem_format",
        &[&reason],
    )?;
    wait_new_row(ctx, CANNOT_SYNC_PROFILE_HOLD)?;
    wait_shown(
        ctx,
        CANNOT_SYNC_PROFILE_HOLD,
        "the problem of the profile",
        |shown| shown == problem,
    )?;
    let no_single_file = ctx
        .copy
        .get("diagnostics_cannot_sync_no_single_file")?
        .to_string();
    wait_shown(
        ctx,
        CANNOT_SYNC_NONE,
        "that no single file is held back",
        |shown| shown == no_single_file,
    )?;
    ctx.shot("the-whole-profile-waits")?;
    let home = ctx.guest.sh_ok("printf %s \"$HOME\"")?;
    wait_unread_rules(
        ctx,
        &format!("{}/{LOCAL_ROOT}", home.trim()),
        ".vaporignore",
    )?;
    ctx.shot("the-unread-ignore-file-at-the-top")?;
    expect_status(
        ctx,
        "sync_state_error_label",
        &reason,
        "the-menu-of-the-whole-profile",
    )?;
    ctx.close_menu()?;

    ctx.guest
        .sh_ok(&format!("chmod 644 ~/{LOCAL_ROOT}/.vaporignore"))?;
    wait_until(RULES_READ_TIMEOUT, "the profile to sync again", || {
        ctx.status()
            .is_some_and(|status| status["run"]["state"] == "running")
    })?;
    expect_status(ctx, "sync_state_idle_label", "", "the-profile-syncs-again")?;
    ctx.close_menu()?;
    wait_shown(ctx, CANNOT_SYNC_NONE, "that every file can sync", |shown| {
        shown == every_file
    })
    .map(drop)
}
