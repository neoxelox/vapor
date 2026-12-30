//! Trash: what Vapor removed for the selected profile, the way back, and
//! Empty. Sync makes each item: a file goes to the trash of
//! this Mac when it is deleted in the cloud folder, and to the trash of
//! the cloud folder when it is deleted on this Mac. The installed `vapor
//! trash list --json` gives every expected row, so a scenario compares
//! the screen with the answer that the app reads too.

use std::time::Duration;

use serde_json::Value;

use vapor_e2e::wait::{wait_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;

use crate::scenario::{
    CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, NOTICE_ACTION_FAILURE, PROCESS_TIMEOUT,
    READ_TIMEOUT, STATUS_TIMEOUT, Scenario, Start, as_paragraph,
};
use crate::scenarios::app::CLOSE_BUTTON;
use crate::scenarios::finder::FINDER;
use crate::scenarios::window::{select_profile, wait_a_profile};
use crate::ui::Ui;

const SIDEBAR_TRASH: &str = "id=sidebar.trash";
/// What the page says when it has no item to show.
const MESSAGE: &str = "id=trash.message";
const COUNT: &str = "id=trash.count";
const EMPTY: &str = "id=trash.empty";
const RESTORED_ELSEWHERE: &str = "id=trash.restored-elsewhere";
/// Why no item of a `pull-only` profile has a Restore.
const PULL_ONLY: &str = "id=trash.pull-only";
const UNREAD_CLOUD: &str = "id=trash.unread.cloud";
/// The question of Empty, which macOS puts over the window.
const QUESTION: &str = "role=AXSheet";
const CONFIRM_EMPTY: &str = "id=trash.confirm-empty";
const CANCEL_EMPTY: &str = "id=trash.cancel-empty";
/// The sheet with a deleted file, and its buttons.
const PREVIEW: &str = "id=trash.preview";
const PREVIEW_OPEN: &str = "id=trash.preview.open";
const PREVIEW_CLOSE: &str = "id=trash.preview.close";
const PREVIEW_RESTORE: &str = "id=trash.preview.restore";

/// How long a change of a folder gets to reach the other side.
const SYNC_TIMEOUT: Duration = Duration::from_secs(90);

/// The two places of `vapor trash list`.
const DEVICE: &str = "device";
const CLOUD: &str = "cloud";

/// A profile between two folders of the guest, under its home.
struct Folders {
    id: &'static str,
    name: &'static str,
    local: &'static str,
    cloud: &'static str,
}

/// The one profile of a guest that starts with one.
const DEFAULT: Folders = Folders {
    id: DEFAULT_PROFILE_ID,
    name: DEFAULT_PROFILE_ID,
    local: LOCAL_ROOT,
    cloud: CLOUD_ROOT,
};
const WORK: Folders = Folders {
    id: "work",
    name: "Work",
    local: "VaporTest/work",
    cloud: "VaporTest/work-cloud",
};
const HOME: Folders = Folders {
    id: "home",
    name: "Home",
    local: "VaporTest/home",
    cloud: "VaporTest/home-cloud",
};

/// The reason of an old version that a program had open.
const REPLACED: &str = "replaced";

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V84",
            name: "trash-restore",
            proves: "a file that sync removes on this Mac shows in Trash with its reason, and with its old path and its trash under the pointer; Restore puts it back, and puts it next to its old path, and says so, when that path is taken; the old version of a file that a program has open when a new one comes from the cloud is a row with its own reason",
            guest: GuestKind::Shared(Start::Profile),
            run: trash_restore,
        },
        Scenario {
            id: "V85",
            name: "trash-empty",
            proves: "Empty asks one time for the trash of this Mac and one time for the trash of the cloud folder, with the count and the place of each; a cancel and the Escape key delete nothing, and after both confirmations the list is empty and the files are gone",
            guest: GuestKind::Shared(Start::Profile),
            run: trash_empty,
        },
        Scenario {
            id: "V86",
            name: "trash-of-one-profile",
            proves: "with no profile Trash says so; with two it lists the items of the selected one, another selection changes the list, and Empty deletes the items of the selected one only",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: trash_of_one_profile,
        },
        Scenario {
            id: "V87",
            name: "trash-with-no-daemon",
            proves: "with the daemon stopped Trash lists the trash and says that it could not read the one of a cloud folder that is not there; a restore and an Empty that do not work each show the reason, and both work once nothing is in their way",
            guest: GuestKind::Shared(Start::Profile),
            run: trash_with_no_daemon,
        },
        Scenario {
            id: "V102",
            name: "trash-of-a-mirror",
            proves: "in push-only, Restore puts an item of the cloud folder in the local folder and says so, and the mirror sends it; in pull-only no row has a Restore, one line says why, and Empty asks about the trash of this Mac alone and leaves the one of the cloud folder",
            guest: GuestKind::Shared(Start::Profile),
            run: trash_of_a_mirror,
        },
        Scenario {
            id: "V206",
            name: "look-into-the-trash",
            proves: "a click on a deleted file shows its preview in a sheet; Open gives a copy to the program of the file, which can save nothing into it or in its place; Show in Finder opens the folder of the trash with the item; a script has no Open; after all of it a restore brings back the same bytes, and the copy is gone",
            guest: GuestKind::Shared(Start::Profile),
            run: look_into_the_trash,
        },
    ]
}

// -- Sync and the trash, as the installed CLI gives them --------------

fn wait_running(ctx: &Ctx, profile: &Folders) -> Result<(), Failure> {
    wait_until(
        PROCESS_TIMEOUT,
        &format!("the daemon to run the profile `{}`", profile.id),
        || {
            ctx.status().is_some_and(|status| {
                status["profiles"].as_array().is_some_and(|profiles| {
                    profiles
                        .iter()
                        .any(|row| row["id"] == profile.id && row["run"]["state"] == "running")
                })
            })
        },
    )
}

fn items(ctx: &Ctx, profile: &Folders) -> Result<Vec<Value>, Failure> {
    let list: Value = serde_json::from_str(&ctx.vapor_ok("trash list --json")?)?;
    let mut items = list["entries"].as_array().cloned().unwrap_or_default();
    items.retain(|item| item["profileId"] == profile.id);
    Ok(items)
}

fn text<'a>(item: &'a Value, field: &str) -> &'a str {
    item[field].as_str().unwrap_or_default()
}

/// Writes a file on this Mac and waits until the cloud folder has it.
fn sync_file(ctx: &Ctx, profile: &Folders, file: &str, content: &str) -> Result<(), Failure> {
    let (local, cloud) = (profile.local, profile.cloud);
    ctx.guest.sh_ok(&format!(
        "mkdir -p \"$(dirname ~/{local}/{file})\" && echo '{content}' > ~/{local}/{file}"
    ))?;
    wait_until(
        SYNC_TIMEOUT,
        &format!("`{file}` to reach the cloud folder"),
        || {
            ctx.guest
                .succeeds(&format!("cmp -s ~/{local}/{file} ~/{cloud}/{file}"))
        },
    )
}

/// Deletes a synced file so that sync puts the other copy in the trash
/// of `place`, and gives the item.
fn delete(ctx: &Ctx, profile: &Folders, file: &str, place: &str) -> Result<Value, Failure> {
    let side = if place == DEVICE {
        profile.cloud
    } else {
        profile.local
    };
    ctx.guest.sh_ok(&format!("rm ~/{side}/{file}"))?;
    let item = wait_for(
        SYNC_TIMEOUT,
        &format!("`{file}` to be in the trash of `{place}`"),
        || {
            items(ctx, profile).ok()?.into_iter().find(|item| {
                item["location"] == place && text(item, "originalPath").ends_with(file)
            })
        },
    )?;
    for root in [profile.local, profile.cloud] {
        ensure!(
            ctx.guest.succeeds(&format!("test ! -e ~/{root}/{file}")),
            "`{file}` is in the trash, and in ~/{root} too"
        );
    }
    Ok(item)
}

fn content(ctx: &Ctx, path: &str) -> Option<String> {
    let text = ctx.guest.sh_ok(&format!("cat {path} 2>/dev/null")).ok()?;
    Some(text.trim().to_string())
}

// -- The page ---------------------------------------------------------

fn open_trash(ctx: &Ctx) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.app().click(SIDEBAR_TRASH, Some(MAIN_WINDOW)).map(drop)
}

fn row(part: &str, item: &Value) -> String {
    format!("id=trash.{part}.{}", text(item, "id"))
}

/// Waits for the row of an item, and checks what it says.
fn wait_row(ctx: &Ctx, item: &Value) -> Result<(), Failure> {
    let path = text(item, "originalPath");
    let file = path.rsplit('/').next().unwrap_or_default();
    let shown = ctx.app().wait(
        &row("name", item),
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("the page to list `{file}`"),
        |node| node.text() == file,
    )?;

    let home = ctx.guest.sh_ok("printf %s \"$HOME\"")?;
    let expected = path.replacen(home.trim(), "~", 1);
    let place = ctx.copy.get(if item["location"] == DEVICE {
        "trash_place_device"
    } else {
        "trash_place_cloud"
    })?;
    let explained = shown.help.unwrap_or_default();
    ensure!(
        explained.starts_with(&format!("{expected} · ")) && explained.ends_with(place),
        "the row explains `{explained}`, the CLI gives `{expected}` in the trash \"{place}\""
    );

    let facts = ctx.app().wait_for(&row("facts", item), Some(MAIN_WINDOW))?;
    let reason = match text(item, "reason") {
        "" => place,
        REPLACED => ctx.copy.get("trash_reason_replaced")?,
        _ => ctx.copy.get("trash_reason_cloud_delete")?,
    };
    ensure!(
        facts.text().starts_with(reason),
        "the row says `{}`, not \"{reason}\" first",
        facts.text()
    );
    Ok(())
}

fn wait_message(ctx: &Ctx, key: &str) -> Result<(), Failure> {
    ctx.wait_text(MESSAGE, Some(MAIN_WINDOW), key, STATUS_TIMEOUT)
        .map(drop)
}

/// The width and the height of the main window.
fn window_size(ctx: &Ctx) -> Result<[i64; 2], Failure> {
    let window = ctx.app().wait_for(MAIN_WINDOW, None)?;
    match window.frame {
        Some([_, _, width, height]) => Ok([width, height]),
        None => Err(Failure::new("the main window has no size")),
    }
}

fn restore(ctx: &Ctx, item: &Value) -> Result<(), Failure> {
    ctx.app()
        .click(&row("restore", item), Some(MAIN_WINDOW))
        .map(drop)
}

/// Waits for the question about one place: it says how many items go, and
/// where they are.
fn wait_question(ctx: &Ctx, location: &str, count: usize) -> Result<(), Failure> {
    let title = match count {
        1 => ctx.copy.get("trash_confirm_one")?.to_string(),
        _ => ctx
            .copy
            .get("trash_confirm_format")?
            .replace("%lld", &count.to_string()),
    };
    let place = ctx.copy.get(match (location, count) {
        (DEVICE, 1) => "trash_confirm_device_one",
        (DEVICE, _) => "trash_confirm_device",
        (_, 1) => "trash_confirm_cloud_one",
        _ => "trash_confirm_cloud",
    })?;
    let text = as_paragraph(&[place, ctx.copy.get("cannot_undo")?], "\n");
    wait_until(
        READ_TIMEOUT,
        &format!("the question \"{title}\" \"{text}\""),
        || ctx.app().says(&title, Some(QUESTION)) && ctx.app().says(&text, Some(QUESTION)),
    )
}

/// Clicks a button of the question. Another question can follow it, so
/// the caller says what comes next.
fn answer(ctx: &Ctx, button: &str) -> Result<(), Failure> {
    ctx.app().click(button, Some(QUESTION)).map(drop)
}

fn wait_no_question(ctx: &Ctx) -> Result<(), Failure> {
    ctx.app().wait_gone(QUESTION, None)
}

// -- The scenarios ----------------------------------------------------

fn trash_restore(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILE: &str = "meeting-notes.txt";
    let path = format!("~/{LOCAL_ROOT}/{FILE}");
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_running(ctx, &DEFAULT)?;
    open_trash(ctx)?;
    wait_message(ctx, "trash_empty_title")?;
    ctx.shot("empty")?;

    sync_file(ctx, &DEFAULT, FILE, "first")?;
    let item = delete(ctx, &DEFAULT, FILE, DEVICE)?;
    wait_row(ctx, &item)?;
    ctx.shot("a-removed-file")?;
    restore(ctx, &item)?;
    wait_until(READ_TIMEOUT, "the file to be back", || {
        content(ctx, &path).as_deref() == Some("first")
    })?;
    wait_message(ctx, "trash_empty_title")?;
    ensure!(
        ctx.app().lacks(RESTORED_ELSEWHERE, Some(MAIN_WINDOW)),
        "the page says that the file is next to its old path, and it is at it"
    );
    wait_until(
        SYNC_TIMEOUT,
        "the restored file to sync as a new one",
        || {
            ctx.guest
                .succeeds(&format!("cmp -s {path} ~/{CLOUD_ROOT}/{FILE}"))
        },
    )?;

    let item = delete(ctx, &DEFAULT, FILE, DEVICE)?;
    ctx.guest.sh_ok(&format!("echo second > {path}"))?;
    wait_row(ctx, &item)?;
    let size = window_size(ctx)?;
    restore(ctx, &item)?;
    let beside = format!("meeting-notes~restored-{}.txt", text(&item, "id"));
    let notice = ctx.app().wait(
        RESTORED_ELSEWHERE,
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        &format!("the page to name `{beside}`"),
        |node| node.text().contains(&beside),
    )?;
    ctx.shot("restored-next-to-its-old-path")?;
    ctx.note(format!("the page says: {}", notice.text()));
    let with_the_message = window_size(ctx)?;
    ensure!(
        with_the_message == size,
        "the message changed the size of the window from {size:?} to {with_the_message:?}"
    );
    for (path, expected) in [
        (path, "second"),
        (format!("~/{LOCAL_ROOT}/{beside}"), "first"),
    ] {
        ensure!(
            content(ctx, &path).as_deref() == Some(expected),
            "{path} does not hold \"{expected}\""
        );
    }
    replace_a_file_that_is_open(ctx)
}

/// A program of the guest has a synced file open to write while the cloud
/// folder gets a new version of it.
fn replace_a_file_that_is_open(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILE: &str = "open-plan.txt";
    sync_file(ctx, &DEFAULT, FILE, "first plan")?;
    let program = ctx.guest.sh_ok(&format!(
        "nohup sh -c 'exec 3>>\"$HOME/{LOCAL_ROOT}/{FILE}\"; exec sleep 600' \
         > /dev/null 2>&1 < /dev/null & echo $!"
    ))?;
    let program = program.trim();
    ctx.guest
        .sh_ok(&format!("echo 'second plan' > ~/{CLOUD_ROOT}/{FILE}"))?;
    let item = wait_for(
        SYNC_TIMEOUT,
        "the version that was open to be in the trash",
        || {
            items(ctx, &DEFAULT).ok()?.into_iter().find(|item| {
                item["reason"] == REPLACED && text(item, "originalPath").ends_with(FILE)
            })
        },
    )?;
    wait_row(ctx, &item)?;
    ctx.shot("an-old-version-that-was-open")?;
    ensure!(
        content(ctx, &format!("~/{LOCAL_ROOT}/{FILE}")).as_deref() == Some("second plan"),
        "the new version does not have the name"
    );
    ctx.guest.sh_ok(&format!("kill {program}")).map(drop)
}

/// How many of the files of [`trash_empty`] are in a trash folder.
fn payloads(ctx: &Ctx) -> Result<usize, Failure> {
    let count = ctx.guest.sh_ok(&format!(
        "find ~/.vapor/trash ~/{CLOUD_ROOT}/.vapor/cloud-trash -name 'old-*' | wc -l"
    ))?;
    count
        .trim()
        .parse()
        .map_err(|error| Failure::new(format!("`{count}` is not a count: {error}")))
}

fn trash_empty(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILES: [(&str, &str); 3] = [
        ("old-plan.txt", DEVICE),
        ("old-list.txt", DEVICE),
        ("old-draft.txt", CLOUD),
    ];
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_running(ctx, &DEFAULT)?;
    let mut rows = Vec::new();
    for (file, place) in FILES {
        sync_file(ctx, &DEFAULT, file, file)?;
        rows.push(delete(ctx, &DEFAULT, file, place)?);
    }
    open_trash(ctx)?;
    for item in &rows {
        wait_row(ctx, item)?;
    }
    let count = ctx
        .copy
        .get("trash_count_format")?
        .replace("%lld", &FILES.len().to_string());
    let shown = ctx.app().wait_for(COUNT, Some(MAIN_WINDOW))?;
    ensure!(
        shown.text().starts_with(&count),
        "the page counts `{}`, not `{count}`",
        shown.text()
    );
    ctx.shot("both-places")?;

    ctx.app().click(EMPTY, Some(MAIN_WINDOW))?;
    wait_question(ctx, DEVICE, 2)?;
    ctx.shot("the-question-about-this-device")?;
    answer(ctx, CANCEL_EMPTY)?;
    wait_question(ctx, CLOUD, 1)?;
    ctx.shot("the-question-about-the-cloud-folder")?;
    // Escape answers a question as Cancel does.
    crate::ui::press_escape(ctx.guest)?;
    wait_no_question(ctx)?;
    ensure!(
        items(ctx, &DEFAULT)?.len() == FILES.len() && payloads(ctx)? == FILES.len(),
        "a cancel or Escape deleted something"
    );

    ctx.app().click(EMPTY, Some(MAIN_WINDOW))?;
    wait_question(ctx, DEVICE, 2)?;
    answer(ctx, CONFIRM_EMPTY)?;
    wait_question(ctx, CLOUD, 1)?;
    let left = items(ctx, &DEFAULT)?;
    ensure!(
        left.len() == 1 && left[0]["location"] == CLOUD,
        "the yes for this Mac left {left:?}"
    );
    answer(ctx, CONFIRM_EMPTY)?;
    wait_message(ctx, "trash_empty_title")?;
    wait_no_question(ctx)?;
    ctx.shot("emptied")?;
    ensure!(
        items(ctx, &DEFAULT)?.is_empty() && payloads(ctx)? == 0,
        "the page says that the trash is empty, and {} file(s) are in it",
        payloads(ctx)?
    );
    Ok(())
}

fn trash_of_one_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    open_trash(ctx)?;
    wait_message(ctx, "no_profile_title")?;
    ctx.shot("no-profile")?;

    for Folders {
        id,
        name,
        local,
        cloud,
    } in [WORK, HOME]
    {
        ctx.vapor_ok(&format!(
            "profiles add --id {id} --name {name} --provider filesystem \
             --local \"$HOME/{local}\" --cloud \"$HOME/{cloud}\""
        ))?;
    }
    ctx.restart_daemon_on_neutral_inputs()?;
    let mut rows = Vec::new();
    for (profile, file) in [(&WORK, "budget.txt"), (&HOME, "recipe.txt")] {
        wait_running(ctx, profile)?;
        sync_file(ctx, profile, file, file)?;
        rows.push((profile, delete(ctx, profile, file, DEVICE)?));
    }
    // The CLI added the profiles with the app open.
    wait_a_profile(ctx, &[WORK.name, HOME.name])?;
    for (shown, other) in [(1, 0), (0, 1)] {
        let (profile, item) = &rows[shown];
        select_profile(ctx, (profile.id, profile.name))?;
        wait_row(ctx, item)?;
        ensure!(
            ctx.app()
                .lacks(&row("name", &rows[other].1), Some(MAIN_WINDOW)),
            "the page of `{}` lists an item of `{}`",
            profile.id,
            rows[other].0.id
        );
        ctx.shot(&format!("the-trash-of-{}", profile.id))?;
    }

    ctx.app().click(EMPTY, Some(MAIN_WINDOW))?;
    wait_question(ctx, DEVICE, 1)?;
    answer(ctx, CONFIRM_EMPTY)?;
    wait_message(ctx, "trash_empty_title")?;
    ensure!(
        items(ctx, &WORK)?.is_empty() && items(ctx, &HOME)?.len() == 1,
        "Empty did not delete the items of the selected profile alone"
    );
    Ok(())
}

/// Waits until the page says that an action did not work, and why.
fn wait_failure(ctx: &mut Ctx, sentence: &str, reason: &str) -> Result<(), Failure> {
    let expected = ctx.copy.get(sentence)?.replace("%@", ctx.copy.get(reason)?);
    ctx.app().wait(
        NOTICE_ACTION_FAILURE,
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        &format!("the page to say \"{expected}\""),
        |node| node.text() == expected,
    )?;
    ctx.note(format!("the page says: {expected}"));
    Ok(())
}

/// Asks to empty the trash, which holds one item of this Mac, and
/// confirms it.
fn empty_the_trash_of_this_mac(ctx: &Ctx) -> Result<(), Failure> {
    ctx.app().click(EMPTY, Some(MAIN_WINDOW))?;
    wait_question(ctx, DEVICE, 1)?;
    answer(ctx, CONFIRM_EMPTY)
}

fn trash_with_no_daemon(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILE: &str = "ideas/boat.txt";
    const OTHER_FILE: &str = "old-errands.txt";
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_running(ctx, &DEFAULT)?;
    let mut rows = Vec::new();
    for file in [FILE, OTHER_FILE] {
        sync_file(ctx, &DEFAULT, file, "a boat")?;
        rows.push(delete(ctx, &DEFAULT, file, DEVICE)?);
    }
    let [item, other] = rows.as_slice() else {
        unreachable!("two files went to the trash")
    };
    ctx.vapor_ok("service stop")?;
    wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
        !ctx.process_runs("vapord")
    })?;

    open_trash(ctx)?;
    wait_row(ctx, item)?;
    wait_row(ctx, other)?;
    // The disk of the cloud folder is not connected.
    ctx.guest
        .sh_ok(&format!("mv ~/{CLOUD_ROOT} ~/{CLOUD_ROOT}-away"))?;
    ctx.wait_text(
        UNREAD_CLOUD,
        Some(MAIN_WINDOW),
        "trash_unread_cloud",
        STATUS_TIMEOUT,
    )?;
    wait_row(ctx, item)?;
    ctx.shot("a-cloud-folder-that-is-not-there")?;
    ctx.guest
        .sh_ok(&format!("mv ~/{CLOUD_ROOT}-away ~/{CLOUD_ROOT}"))?;

    // A file is in the place of the folder that the item was in.
    let folder = format!("~/{LOCAL_ROOT}/ideas");
    ctx.guest
        .sh_ok(&format!("rm -rf {folder} && echo a-note > {folder}"))?;
    restore(ctx, item)?;
    wait_failure(
        ctx,
        "action_failed_restore_item_format",
        "failure_reason_trash_blocked",
    )?;
    ctx.app().wait_for(&row("name", item), Some(MAIN_WINDOW))?;
    ensure!(
        ctx.app().lacks(UNREAD_CLOUD, Some(MAIN_WINDOW)),
        "the cloud folder is back, and the page says that it could not read its trash"
    );
    ctx.shot("a-restore-that-was-refused")?;

    ctx.guest.sh_ok(&format!("rm {folder}"))?;
    restore(ctx, item)?;
    wait_until(READ_TIMEOUT, "the file to be back", || {
        content(ctx, &format!("{folder}/boat.txt")).as_deref() == Some("a boat")
    })?;
    ctx.app().wait_gone(&row("name", item), Some(MAIN_WINDOW))?;
    ensure!(
        ctx.app().lacks(NOTICE_ACTION_FAILURE, Some(MAIN_WINDOW)),
        "the reason of the first restore is still on the screen"
    );

    // The trash folder of the profile takes no change. It takes one again
    // whatever the page says, so that the next scenario can remove it.
    let trash = format!("~/.vapor/trash/{}", DEFAULT.id);
    ctx.guest.sh_ok(&format!("chmod 500 {trash}"))?;
    let said = empty_the_trash_of_this_mac(ctx).and_then(|()| {
        wait_failure(
            ctx,
            "action_failed_empty_trash_format",
            "failure_reason_trash_item_left",
        )
    });
    ctx.guest.sh_ok(&format!("chmod 700 {trash}"))?;
    said?;
    wait_row(ctx, other)?;
    ctx.shot("an-empty-that-did-not-work")?;

    empty_the_trash_of_this_mac(ctx)?;
    wait_message(ctx, "trash_empty_title")?;
    ensure!(
        items(ctx, &DEFAULT)?.is_empty(),
        "the page says that the trash is empty, and the CLI lists an item"
    );
    ensure!(
        ctx.app().lacks(NOTICE_ACTION_FAILURE, Some(MAIN_WINDOW)),
        "the reason of the first Empty is still on the screen"
    );
    ensure!(!ctx.process_runs("vapord"), "a daemon ran meanwhile");
    Ok(())
}

/// Sets the sync mode of the one profile, which holds it behind a
/// question, and confirms the mode as the CLI does.
fn set_mode(ctx: &Ctx, mode: &str) -> Result<(), Failure> {
    ctx.vapor_ok(&format!("config set syncMode {mode}"))?;
    let question = super::decisions::wait_question(ctx, DEFAULT.id, "one-way-mode")?;
    ctx.vapor_ok(&format!(
        "decisions resolve {} --choose enable",
        question["id"]
    ))?;
    wait_running(ctx, &DEFAULT)
}

fn trash_of_a_mirror(ctx: &mut Ctx) -> Result<(), Failure> {
    const BACK: &str = "notes/back.txt";
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_running(ctx, &DEFAULT)?;
    // A mirror of a folder in which nothing syncs asks one more time.
    sync_file(ctx, &DEFAULT, "stays.txt", "stays.txt")?;
    let mut rows = Vec::new();
    for (file, place) in [
        (BACK, CLOUD),
        ("old-draft.txt", CLOUD),
        ("old-list.txt", DEVICE),
    ] {
        sync_file(ctx, &DEFAULT, file, file)?;
        rows.push(delete(ctx, &DEFAULT, file, place)?);
    }
    let [back, draft, list] = rows.as_slice() else {
        unreachable!("three files went to the trash")
    };

    // The local folder is the source of truth of a push-only mirror,
    // which would remove a file that came back in the cloud folder alone.
    set_mode(ctx, "push-only")?;
    open_trash(ctx)?;
    wait_row(ctx, back)?;
    restore(ctx, back)?;
    let local = format!("~/{LOCAL_ROOT}/{BACK}");
    let expected = ctx
        .copy
        .get("trash_restored_here_format")?
        .replacen("%@", "back.txt", 1)
        .replacen("%@", &local, 1);
    ctx.app().wait(
        RESTORED_ELSEWHERE,
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        &format!("the page to say \"{expected}\""),
        |node| node.text() == expected,
    )?;
    ctx.shot("restored-to-the-local-folder")?;
    wait_until(SYNC_TIMEOUT, "the mirror to send the restored file", || {
        ctx.guest
            .succeeds(&format!("cmp -s {local} ~/{CLOUD_ROOT}/{BACK}"))
    })?;
    ensure!(
        content(ctx, &local).as_deref() == Some(BACK),
        "the restored file does not hold what it held"
    );

    // The cloud decides what the device of a pull-only mirror has.
    set_mode(ctx, "pull-only")?;
    ctx.wait_text(
        PULL_ONLY,
        Some(MAIN_WINDOW),
        "trash_pull_only_cloud",
        STATUS_TIMEOUT,
    )?;
    for item in [draft, list] {
        wait_row(ctx, item)?;
        ensure!(
            ctx.app().lacks(&row("restore", item), Some(MAIN_WINDOW)),
            "the row of `{}` has a Restore in pull-only",
            text(item, "originalPath")
        );
    }
    ctx.shot("pull-only")?;

    empty_the_trash_of_this_mac(ctx)?;
    wait_no_question(ctx)?;
    ctx.app().wait_gone(&row("name", list), Some(MAIN_WINDOW))?;
    wait_row(ctx, draft)?;
    // Empty takes the row away and asks about the next place in one
    // step. A question that the window shows late still comes in this
    // look, and the app must answer at its end.
    let asked = wait_until(
        Duration::from_secs(3),
        "a question about the trash of the cloud folder",
        || ctx.app().exists(QUESTION, None),
    );
    ensure!(
        asked.is_err() && ctx.app().lacks(QUESTION, None),
        "Empty asked about the trash of the cloud folder in pull-only"
    );
    ensure!(
        ctx.app().lacks(EMPTY, Some(MAIN_WINDOW)),
        "the page offers Empty for the trash of the cloud folder alone"
    );
    ctx.shot("pull-only-after-empty")?;
    let left = items(ctx, &DEFAULT)?;
    ensure!(
        left.len() == 1 && left[0]["id"] == draft["id"] && left[0]["location"] == CLOUD,
        "Empty in pull-only left {left:?}"
    );
    Ok(())
}

/// Whether the Finder has a window on `folder`. Its menus name a folder that
/// was open too, so only the list of the windows says it.
fn shows_the_folder(ctx: &Ctx, folder: &str) -> Option<bool> {
    let windows = crate::ui::windows(ctx.guest).ok()?;
    let is_it = |window: &crate::ui::Window| window.owner == "Finder" && window.title == folder;
    Some(windows.iter().any(is_it))
}

/// The program of macOS for a text, by the name of its process.
const TEXT_PROGRAM: &str = "TextEdit";

fn look_into_the_trash(ctx: &mut Ctx) -> Result<(), Failure> {
    let window = Some(MAIN_WINDOW);
    let words = "Bread, milk, and a birthday cake for Saturday.";
    sync_file(ctx, &DEFAULT, "shopping.txt", words)?;
    sync_file(ctx, &DEFAULT, "backup.command", "exit 1")?;
    let sum = format!("shasum -a 256 < ~/{LOCAL_ROOT}/shopping.txt");
    let before = ctx.guest.sh_ok(&sum)?;
    let script = delete(ctx, &DEFAULT, "backup.command", DEVICE)?;
    let item = delete(ctx, &DEFAULT, "shopping.txt", DEVICE)?;

    open_trash(ctx)?;
    wait_row(ctx, &item)?;
    ctx.app().wait_for(&row("show", &script), window)?;
    ensure!(
        ctx.app().lacks(&row("open", &script), window),
        "a script can be opened from the trash"
    );
    ctx.shot("rows")?;
    ctx.app().click(&row("name", &item), window)?;
    ctx.app().wait_for(PREVIEW, window)?;
    // The view of macOS loads the text in a process of its own, and says to
    // nobody when it is there. Only the picture needs it.
    std::thread::sleep(Duration::from_secs(1));
    ctx.shot("preview")?;

    ctx.app().click(PREVIEW_OPEN, window)?;
    let copy = wait_for(PROCESS_TIMEOUT, "a copy in the runtime directory", || {
        let found = ctx
            .guest
            .sh_ok("find ~/.vapor/trash-copies -name shopping.txt 2>/dev/null")
            .ok()?;
        found.lines().next().map(str::to_string)
    })?;
    wait_until(
        PROCESS_TIMEOUT,
        "a window of the program of the text",
        || {
            crate::ui::windows(ctx.guest).is_ok_and(|windows| {
                windows
                    .iter()
                    .any(|window| window.owner == TEXT_PROGRAM && window.title.contains("shopping"))
            })
        },
    )?;
    ctx.shot("the-copy-in-its-program")?;
    // As a program saves: into the file, and as a new file in its place.
    for save in [
        format!("echo edited >> '{copy}'"),
        format!("echo edited > ~/edited.txt && mv -f ~/edited.txt '{copy}'"),
        format!("rm -f '{copy}'"),
    ] {
        ensure!(!ctx.guest.succeeds(&save), "this worked: {save}");
    }
    ctx.guest
        .sh_ok(&format!("kill $(pgrep -x {TEXT_PROGRAM})"))?;
    ctx.app().click(PREVIEW_CLOSE, window)?;
    ctx.app().wait_gone(PREVIEW, window)?;

    ctx.app().click(&row("show", &item), window)?;
    let folder = text(&item, "id").to_string();
    wait_until(
        PROCESS_TIMEOUT,
        "a Finder window on the folder of the item",
        || shows_the_folder(ctx, &folder) == Some(true),
    )?;
    ctx.shot("the-item-in-the-finder")?;
    Ui::new(ctx.guest, FINDER).press(CLOSE_BUTTON, Some(&format!("title={folder}")))?;
    wait_until(PROCESS_TIMEOUT, "the Finder to close it", || {
        shows_the_folder(ctx, &folder) == Some(false)
    })?;

    ctx.open_main_window()?;
    ctx.app().click(&row("name", &item), window)?;
    ctx.app().click(PREVIEW_RESTORE, window)?;
    let file = format!("~/{LOCAL_ROOT}/shopping.txt");
    wait_until(PROCESS_TIMEOUT, "the file to be back", || {
        ctx.guest.succeeds(&format!("test -f {file}"))
    })?;
    let after = ctx.guest.sh_ok(&sum)?;
    ensure!(after == before, "the file came back with other bytes");
    ensure!(
        content(ctx, &file).as_deref() == Some(words),
        "the file came back with another text"
    );
    wait_until(PROCESS_TIMEOUT, "the copy to be gone", || {
        ctx.guest.succeeds(&format!("test ! -e '{copy}'"))
    })?;
    ctx.note("a restore after the look brought back the same bytes");
    Ok(())
}
