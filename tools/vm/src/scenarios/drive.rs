//! The installed app against the real Google Drive, with the dedicated
//! test account. Only a run with `--drive` has these scenarios. They
//! prove what needs Google: the other scenarios of the setup, the
//! sign-in, and Settings run with no Internet. The sign-in comes from
//! the CLI in the guest, and the page of Google in a browser is for a
//! person.

use std::time::Duration;

use serde_json::Value;

use vapor_e2e::cloud::CloudSide;
use vapor_e2e::drive_quota;
use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::timeline::{ACTION_ADDED, DIRECTION_DOWN, DIRECTION_UP};
use vapor_shared::constants::{auth, provider};

use super::activity::{
    fresh_timeline, open_activity, wait_file_within, wait_list, what_happened, words,
};
use super::diagnostics::expect_link_speed;
use super::menu::{expect_item, expect_state, expect_status};
use super::settings::{ACCOUNT, CANCEL, CONFIRM, DEFAULT, QUESTION, profile_row, sign_in_state};
use super::setup::{
    CLOUD_PATH, CLOUD_RESULT, LOCAL_PATH, LOCAL_RESULT, exists, expect_go_on, go_on, home, is_new,
    open_from_the_menu, profiles, set_folder, start, text, wait_shows, wait_step,
    wait_step_of_drive,
};
use super::sign_in::{SAFARI, wait_for_the_front};
use super::window::wait_profile_state;
use crate::account::TestAccount;
use crate::scenario::{
    CLI_PATH, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, MENU_STATE_ACTION, NOTICE_SIGN_IN_BUTTON,
    READ_TIMEOUT, SETUP_WINDOW, STATUS_TIMEOUT, Scenario, SettingsPage,
};
use crate::ui::Node;

const FOLDERS_UP: &str = "id=folders.up";
const FOLDERS_PATH: &str = "id=folders.path";
const USE_THIS_FOLDER: &str = "id=folders.use-this-folder";
const SIGN_OUT: &str = "id=settings.profile.sign-out";

/// The name of Google Drive in the app.
const GOOGLE_DRIVE: &str = "Google Drive";

/// How long a file takes at most from one side to the other, and the
/// daemon to hear from Google that a sign-in is refused.
const DRIVE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the way to a folder far down in the list of the account takes at
/// most.
const LONG_LIST_TIMEOUT: Duration = Duration::from_secs(300);

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V160",
            name: "drive-setup",
            proves: "with a sign-in to Google Drive for no profile yet, Set Up Vapor… goes on at the folders; the cloud step lists the folders of the account one level at a time with no file, also one that is below what the list shows, Use This Folder takes the open one, and Start gives a profile that brings the file of that folder to this Mac",
            guest: GuestKind::Drive,
            run: setup,
        },
        Scenario {
            id: "V161",
            name: "drive-both-ways",
            proves: "a file of this Mac reaches Google Drive, a file that another device puts there reaches this Mac, each with its bytes, Activity names both, one as added to Google Drive and one as added to this Mac, and Help gives the speed of the link",
            guest: GuestKind::Drive,
            run: both_ways,
        },
        Scenario {
            id: "V162",
            name: "drive-sign-out",
            proves: "Settings names the account that Google gives, and Cancel of Sign Out… keeps it; Sign Out holds the profile at once, the list of profiles says Needs you and the menu Sign in to Google Drive, a new file waits, and no file goes on either side; the same sign-in, stored again with an access token that is over, sends the file, so a sign-out ends nothing at Google",
            guest: GuestKind::Drive,
            run: sign_out,
        },
        Scenario {
            id: "V163",
            name: "drive-sign-in-refused",
            proves: "a sign-in that Google refuses comes as a banner and shows as Sign in to Google Drive in the menu and with the button for it in the window, with no file gone on either side; a good sign-in ends all of that with no restart, and sends the file that waited",
            guest: GuestKind::Drive,
            run: sign_in_refused,
        },
        Scenario {
            id: "V200",
            name: "drive-names-and-twins",
            proves: "in Review, two files of one name in Google Drive are two cards with their dates and sizes, the second one says the name that Keep Both gives it, and that it goes to Trash once the first one is selected, and a click on the second one and on Keep This One leaves only that one on both sides; the menu window names their folder; several names are a list, and Keep the Newer of Each asks one more time with the number of files that go; names that are too long for this Mac say so, and Rename brings the files down",
            guest: GuestKind::Drive,
            run: names_and_twins,
        },
        Scenario {
            id: "V201",
            name: "drive-names-that-differ-only-in-capitals",
            proves: "in Review, a file in Google Drive whose name differs from the one of a file of this Mac only in capitals is a card with both names, and Rename gives it a number on both sides; when the first file is gone and the second one has the name of a conflict copy, the card asks for its real name, and Rename gives it",
            guest: GuestKind::Drive,
            run: names_that_differ_only_in_capitals,
        },
        Scenario {
            id: "V188",
            name: "drive-open-in-browser",
            proves: "a click on the Google Drive card of Home opens a page in the browser, and `vapor profiles link` gives the page of the folder that the profile syncs, by its id",
            guest: GuestKind::Drive,
            run: open_in_browser,
        },
    ]
}

// -- The account ------------------------------------------------------

pub(super) fn account<'a>(ctx: &Ctx<'a>) -> Result<&'a TestAccount, Failure> {
    ctx.account
        .ok_or_else(|| Failure::new("this scenario needs a run with --drive"))
}

/// The command that stores the sign-in on its standard input.
fn store_sign_in() -> String {
    format!(
        "'{CLI_PATH}' auth login --profile {DEFAULT} --provider {} --token -",
        provider::GDRIVE
    )
}

/// Gives the guest the one profile of a scenario, between the local
/// folder of every scenario and a new folder of the run in Google Drive,
/// and gives the other device for that folder. The daemon runs at the
/// pace of an idle Mac, which looks at the changes of Google Drive every
/// few seconds.
pub(super) fn drive_profile(ctx: &Ctx, scenario: &str) -> Result<CloudSide, Failure> {
    let account = account(ctx)?;
    let root = account.cloud_root(scenario);
    let cloud = other_device(ctx, &root)?;
    account.sign_in(
        ctx.guest,
        &format!(
            "'{CLI_PATH}' init --provider {} --local \"$HOME/{LOCAL_ROOT}\" --cloud '{root}' \
             --token - --auto-launch on --json",
            provider::GDRIVE
        ),
    )?;
    // An app that started with no profile registers the daemon when it
    // sees the first one. That would take the inputs below away again.
    ctx.restart_app()?;
    fresh_timeline(ctx)?;
    Ok(cloud)
}

fn other_device(ctx: &Ctx, root: &str) -> Result<CloudSide, Failure> {
    account(ctx)?.other_device(root, &ctx.dir().join("other-device"))
}

/// Writes `file` in the local folder and waits until Google Drive has
/// it. The timeline of the daemon says when, so the account is asked one
/// time.
pub(super) fn reaches_drive(ctx: &Ctx, cloud: &CloudSide, file: &str) -> Result<Value, Failure> {
    write_here(ctx, file)?;
    is_in_drive(ctx, cloud, file)
}

pub(super) fn write_here(ctx: &Ctx, file: &str) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!("printf %s '{file}' > ~/{LOCAL_ROOT}/{file}"))
        .map(drop)
}

/// Waits for the row of the upload of `file`, and reads the file in
/// Google Drive. Each file of a scenario holds its own name.
pub(super) fn is_in_drive(ctx: &Ctx, cloud: &CloudSide, file: &str) -> Result<Value, Failure> {
    let row = wait_file_within(ctx, DRIVE_TIMEOUT, DEFAULT, file, ACTION_ADDED)?;
    ensure!(
        row["direction"] == DIRECTION_UP,
        "the row of {file} has the direction {}",
        row["direction"]
    );
    ensure!(
        cloud.read(file)?.as_deref() == Some(file.as_bytes()),
        "Google Drive has other bytes for {file} than this Mac"
    );
    Ok(row)
}

/// Waits until `file`, which another device put in Google Drive, is in
/// the local folder.
pub(super) fn reaches_this_mac(ctx: &Ctx, file: &str) -> Result<(), Failure> {
    wait_until(
        DRIVE_TIMEOUT,
        &format!("{file} to come from Google Drive"),
        || {
            ctx.guest.succeeds(&format!(
                "test \"$(cat ~/{LOCAL_ROOT}/{file} 2>/dev/null)\" = '{file}'"
            ))
        },
    )
}

/// Fails unless `file` is on both sides.
fn is_on_both_sides(ctx: &Ctx, cloud: &CloudSide, file: &str) -> Result<(), Failure> {
    ensure!(
        ctx.guest
            .succeeds(&format!("test -f ~/{LOCAL_ROOT}/{file}")),
        "{file} is gone on this Mac"
    );
    ensure!(
        cloud.entry(file)?.is_some(),
        "{file} is gone in Google Drive"
    );
    Ok(())
}

pub(super) fn asks_for_a_sign_in(ctx: &Ctx) -> bool {
    ctx.status()
        .is_some_and(|status| status["profiles"][0]["signInRequired"] == true)
}

/// Stores the sign-in of the account and waits until the daemon, which
/// runs on, takes it. The daemon has to get a new access token first, so
/// Google still takes the refresh token.
pub(super) fn signs_in_again(ctx: &Ctx) -> Result<(), Failure> {
    account(ctx)?.sign_in_that_needs_a_refresh(ctx.guest, &store_sign_in())?;
    wait_until(DRIVE_TIMEOUT, "the daemon to take the new sign-in", || {
        ctx.status()
            .is_some_and(|status| status["profiles"][0]["signInRequired"] == false)
    })
}

/// Writes a file while the profile has no sign-in, and proves that it
/// waits: Google Drive does not have it.
pub(super) fn waits_here(ctx: &Ctx, cloud: &CloudSide, file: &str) -> Result<(), Failure> {
    write_here(ctx, file)?;
    hold_for(
        Duration::from_secs(10),
        "the profile to wait for a sign-in",
        || asks_for_a_sign_in(ctx),
    )?;
    ensure!(
        cloud.entry(file)?.is_none(),
        "{file} reached Google Drive with no sign-in"
    );
    Ok(())
}

/// Notes what the daemon asked of Google Drive since its last start.
pub(super) fn note_requests(ctx: &mut Ctx) {
    let Some(status) = ctx.status() else {
        return;
    };
    let (mut sent, mut units) = (0, 0);
    for count in status["profiles"][0]["requests"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let requests = count["sent"].as_u64().unwrap_or_default();
        sent += requests;
        units += count["kind"]
            .as_str()
            .and_then(drive_quota::kind_named)
            .map_or(0, |kind| requests * drive_quota::cost(kind));
    }
    ctx.note(format!(
        "the daemon sent {sent} requests to Google Drive since its last start, {units} quota units"
    ));
}

// -- The scenarios ----------------------------------------------------

/// How the identifier of a row in the list of the cloud step starts. The
/// name of the folder follows.
const FOLDER_ROW: &str = "folders.folder.";

/// How many rows the list moves with one turn of the wheel. It shows about
/// six of them whole, so no row passes unseen.
const ROWS_OF_A_TURN: i64 = 4;

/// The rows of the list that a person sees whole, each with its top: under
/// the head of the list, and over the field with the path. macOS gives the
/// rows behind these two as well, and a wheel over the field moves nothing.
fn rows_in_sight(ctx: &Ctx) -> Option<Vec<(String, i64)>> {
    let app = ctx.app();
    let [_, head, _, height] = app.find(FOLDERS_UP, Some(SETUP_WINDOW)).ok()??.frame?;
    let [_, end, _, _] = app.find(CLOUD_PATH, Some(SETUP_WINDOW)).ok()??.frame?;
    Some(
        app.tree()
            .ok()?
            .into_iter()
            .filter_map(|node| Some((node.id?, node.frame?)))
            .filter(|(id, [_, y, _, row])| {
                id.starts_with(FOLDER_ROW) && *row > 0 && *y >= head + height && y + row <= end
            })
            .map(|(id, [_, y, _, _])| (id, y))
            .collect(),
    )
}

/// The lines of the next turn, from what the last one did: a turn of `lines`
/// moved the rows from `before` to `now`. The system decides how far a line
/// goes.
fn next_turn(before: &[(String, i64)], now: &[(String, i64)], lines: i32) -> i32 {
    let moved = now.iter().find_map(|(id, y)| {
        let (_, old) = before.iter().find(|(other, _)| other == id)?;
        Some(old - y)
    });
    let row = match now {
        [(_, first), (_, second), ..] => second - first,
        _ => 0,
    };
    match moved {
        Some(moved) if moved > 0 && row > 0 => {
            let wanted = i64::from(lines) * ROWS_OF_A_TURN * row / moved;
            i32::try_from(wanted.clamp(1, 60)).unwrap_or(lines)
        }
        _ => lines,
    }
}

/// Brings the row of a folder into the list, and gives its selector. The
/// wheel turns on the last row in sight until the folder is there. The
/// account can hold hundreds of folders of other runs.
fn reveal_folder(ctx: &Ctx, name: &str) -> Result<String, Failure> {
    let wanted = format!("{FOLDER_ROW}{name}");
    let mut before = Vec::new();
    let mut lines = 2;
    wait_until(
        LONG_LIST_TIMEOUT,
        &format!("the list to have the folder {name}"),
        || {
            let rows = rows_in_sight(ctx).unwrap_or_default();
            if rows.iter().any(|(id, _)| *id == wanted) {
                return true;
            }
            if let Some((last, _)) = rows.last() {
                lines = next_turn(&before, &rows, lines);
                let last = format!("id={last}");
                let _ = ctx.app().scroll(&last, Some(SETUP_WINDOW), lines, false);
                before = rows;
            }
            false
        },
    )?;
    Ok(format!("id={wanted}"))
}

/// Opens a folder of the list and waits until the list shows `path`.
fn open_folder(ctx: &Ctx, name: &str, path: &str) -> Result<(), Failure> {
    let row = reveal_folder(ctx, name)?;
    ctx.app().click(&row, Some(SETUP_WINDOW))?;
    ctx.app()
        .wait(
            FOLDERS_PATH,
            Some(SETUP_WINDOW),
            DRIVE_TIMEOUT,
            &format!("the list to show {path}"),
            |node| node.text() == path,
        )
        .map(drop)
}

fn setup(ctx: &mut Ctx) -> Result<(), Failure> {
    const ID: &str = "V160";
    const CHOSEN: &str = "Chosen";
    /// With these before it, the chosen folder is below what the list
    /// shows.
    const OTHERS: u32 = 9;
    const FILE: &str = "from-the-cloud.txt";
    let account = account(ctx)?;
    let root = account.cloud_root(ID);
    let cloud = other_device(ctx, &root)?;
    cloud.write(&format!("{CHOSEN}/{FILE}"), FILE.as_bytes())?;
    cloud.write("a-file.txt", b"a file")?;
    for number in 1..=OTHERS {
        account.make_folder(&format!("{root}/Another {number}"))?;
    }
    account.sign_in(ctx.guest, &store_sign_in())?;

    open_from_the_menu(ctx)?;
    wait_step(ctx, "setup_local_title", &[])?;
    ctx.shot("goes-on-at-the-folders")?;
    let local = format!("{}/{LOCAL_ROOT}", home(ctx)?);
    set_folder(ctx, LOCAL_PATH, &local, LOCAL_RESULT, &is_new(ctx)?)?;
    go_on(ctx)?;

    wait_step_of_drive(ctx, "setup_cloud_title")?;
    open_folder(ctx, account.folder(), &format!("/{}", account.folder()))?;
    open_folder(ctx, ID, &root)?;
    // A file named so would be the first row.
    reveal_folder(ctx, "Another 1")?;
    ensure!(
        ctx.app()
            .lacks(&format!("id={FOLDER_ROW}a-file.txt"), Some(SETUP_WINDOW)),
        "the list of the folders has a file"
    );
    ctx.shot("the-folders-in-google-drive")?;
    let chosen = format!("{root}/{CHOSEN}");
    open_folder(ctx, CHOSEN, &chosen)?;
    // It is off while the list reads the level.
    ctx.app().wait(
        USE_THIS_FOLDER,
        Some(SETUP_WINDOW),
        DRIVE_TIMEOUT,
        "the open folder to be one that can be used",
        Node::is_enabled,
    )?;
    ctx.app().click(USE_THIS_FOLDER, Some(SETUP_WINDOW))?;
    wait_shows(ctx, CLOUD_PATH, &chosen)?;
    ctx.app().wait(
        CLOUD_RESULT,
        Some(SETUP_WINDOW),
        DRIVE_TIMEOUT,
        "the step to say that the folder exists",
        |node| exists(ctx).is_ok_and(|exists| node.text() == exists),
    )?;
    expect_go_on(ctx, true)?;
    ctx.shot("the-chosen-folder")?;
    go_on(ctx)?;

    wait_step(ctx, "setup_start_title", &[])?;
    start(ctx)?;
    let written = profiles(ctx)?;
    ensure!(
        written.len() == 1
            && written[0]["provider"] == provider::GDRIVE
            && written[0]["cloudRoot"] == chosen,
        "Start wrote these profiles: {written:?}"
    );
    reaches_this_mac(ctx, FILE)?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    note_requests(ctx);
    ctx.shot("after-start")
}

fn both_ways(ctx: &mut Ctx) -> Result<(), Failure> {
    const UP: &str = "from-this-mac.txt";
    const DOWN: &str = "from-the-cloud.txt";
    let cloud = drive_profile(ctx, "V161")?;
    let up = reaches_drive(ctx, &cloud, UP)?;
    cloud.write(DOWN, DOWN.as_bytes())?;
    reaches_this_mac(ctx, DOWN)?;
    let down = wait_file_within(ctx, DRIVE_TIMEOUT, DEFAULT, DOWN, ACTION_ADDED)?;
    ensure!(
        down["direction"] == DIRECTION_DOWN,
        "the row of {DOWN} has the direction {}",
        down["direction"]
    );

    open_activity(ctx)?;
    let shown = wait_list(ctx, DEFAULT)?;
    for row in [&up, &down] {
        ensure!(
            shown.contains(&words(row)),
            "the pane does not show \"{}\": {shown:?}",
            words(row)
        );
    }
    let rows = what_happened(ctx).unwrap_or_default();
    let copy = ctx.copy.of_drive();
    for key in ["file_added_cloud", "file_added_mac"] {
        let expected = copy.get(key)?;
        ensure!(
            rows.iter().filter(|row| row.starts_with(expected)).count() == 1,
            "the pane must say \"{expected}\" of one file: {rows:?}"
        );
    }
    note_requests(ctx);
    ctx.shot("both-files-in-the-activity")?;

    ctx.settings_page(SettingsPage::Help)?;
    expect_link_speed(ctx)?;
    ctx.shot("help")
}

/// Whether the file at `path` in the local folder holds `text`.
fn holds(ctx: &Ctx, path: &str, text: &str) -> bool {
    ctx.guest.succeeds(&format!(
        "test \"$(cat ~/{LOCAL_ROOT}/'{path}' 2>/dev/null)\" = '{text}'"
    ))
}

fn names_and_twins(ctx: &mut Ctx) -> Result<(), Failure> {
    use super::decisions::{
        click, click_answer, open_decisions, part, wait_message, wait_questions,
    };
    use vapor_shared::constants::decision::{
        KIND_FOLDER_NAMES, KIND_FOLDER_TWINS, OPTION_KEEP_NEWEST, OPTION_RENAME,
    };

    drive_profile(ctx, "V200")?;
    let account = account(ctx)?;
    let root = account.cloud_root("V200");
    let folder = |name: &str| format!("{root}/{name}");
    for name in ["Plans", "Invoices", "Letters"] {
        account.make_folder(&folder(name))?;
    }
    for text in ["the first plan", "the second plan, which is longer"] {
        account.make_file(&folder("Plans"), "Garden.txt", text.as_bytes())?;
    }
    for name in ["January.txt", "February.txt", "March.txt"] {
        for text in ["older", "the newer one"] {
            account.make_file(
                &folder("Invoices"),
                name,
                format!("{name}: {text}").as_bytes(),
            )?;
        }
    }
    for count in 1..=3 {
        let name = format!("{count} {}.txt", "a very long letter ".repeat(16));
        account.make_file(&folder("Letters"), &name, name.as_bytes())?;
    }
    ctx.vapor_ok("reconcile")?;
    let twins = wait_questions(ctx, DEFAULT, KIND_FOLDER_TWINS, 2)?;
    let about = |folder: &str| {
        let is_it = |question: &&Value| {
            question["path"]
                .as_str()
                .is_some_and(|path| path.ends_with(folder))
        };
        let found = twins.iter().find(is_it).cloned();
        found.ok_or_else(|| Failure::new(format!("no question is about {folder}: {twins:?}")))
    };
    let (plans, invoices) = (about("/Plans")?, about("/Invoices")?);

    open_decisions(ctx)?;
    ctx.reveal(&format!("{}.keep-both", part("option", &invoices)))?;
    ctx.shot("three-names-twice")?;
    click_answer(ctx, &invoices, OPTION_KEEP_NEWEST)?;
    let words = ctx
        .copy
        .of_drive()
        .get("loss_twins_format")?
        .replace("%lld", "3");
    ctx.app().wait(
        "id=question.text",
        None,
        READ_TIMEOUT,
        "the second look to say how many files go",
        |node| node.text().contains(&words),
    )?;
    ctx.shot("the-second-look")?;
    ctx.app().click("id=decisions.confirm-answer", None)?;
    wait_until(DRIVE_TIMEOUT, "the newer invoices on this Mac", || {
        ["January.txt", "February.txt", "March.txt"]
            .iter()
            .all(|name| {
                holds(
                    ctx,
                    &format!("Invoices/{name}"),
                    &format!("{name}: the newer one"),
                )
            })
    })?;

    let letters = wait_questions(ctx, DEFAULT, KIND_FOLDER_NAMES, 1)?.remove(0);
    ctx.reveal(&part("title", &letters))?;
    ctx.shot("too-long-for-this-mac")?;
    click_answer(ctx, &letters, OPTION_RENAME)?;
    wait_until(DRIVE_TIMEOUT, "the letters on this Mac", || {
        ctx.guest.succeeds(&format!(
            "test \"$(ls ~/{LOCAL_ROOT}/Letters | wc -l | tr -d ' ')\" = 3"
        ))
    })?;

    let what = text(ctx, "headline_question_twins_format", &["Plans"])?;
    ctx.open_menu()?;
    let needs_you = ctx.copy.get("headline_needs_you")?.to_string();
    expect_state(ctx, &needs_you, &what, "the-menu-window")?;
    ctx.close_menu()?;
    let second = format!("{}.keep-2", part("option", &plans));
    let copy = ctx.copy.of_drive();
    let says = |ctx: &Ctx, key: &str| -> Result<(), Failure> {
        let words = copy.get(key)?.replace("%@", "Garden (2).txt");
        let what = format!("the second file to say \"{words}\"");
        ctx.app()
            .wait(&second, Some(MAIN_WINDOW), READ_TIMEOUT, &what, |node| {
                node.text().ends_with(&words)
            })
            .map(drop)
    };
    ctx.reveal(&format!("{}.keep-both", part("option", &plans)))?;
    says(ctx, "twin_new_name_format")?;
    ctx.shot("two-files-of-one-name")?;
    click(ctx, &format!("{}.keep-1", part("option", &plans)))?;
    says(ctx, "twin_goes")?;
    ctx.shot("the-first-one-selected")?;
    click(ctx, &second)?;
    ctx.reveal(&part("keep", &plans))?;
    ctx.shot("the-second-one-selected")?;
    click(ctx, &part("keep", &plans))?;
    wait_message(ctx, "decisions_empty_title")?;
    wait_until(DRIVE_TIMEOUT, "the second plan on this Mac", || {
        holds(ctx, "Plans/Garden.txt", "the second plan, which is longer")
    })?;
    note_requests(ctx);
    Ok(())
}

fn names_that_differ_only_in_capitals(ctx: &mut Ctx) -> Result<(), Failure> {
    use super::decisions::{click_answer, open_decisions, part, wait_message, wait_questions};
    use vapor_shared::constants::decision::{KIND_FOLDER_NAMES, OPTION_RENAME};

    drive_profile(ctx, "V201")?;
    let account = account(ctx)?;
    let root = account.cloud_root("V201");
    // Waits for the one card, which asks for the reason `why` and has `key` as its title, and
    // takes a picture of it.
    let card = |ctx: &mut Ctx, why: &str, key: &str, values: &[&str], step: &str| {
        let title = text(ctx, key, values)?;
        let mut asked = Value::Null;
        wait_until(DRIVE_TIMEOUT, &format!("a question for `{why}`"), || {
            let mut open = wait_questions(ctx, DEFAULT, KIND_FOLDER_NAMES, 1).unwrap_or_default();
            asked = open.pop().unwrap_or_default();
            asked["evidence"]["names"][0]["why"] == why
        })?;
        ensure!(
            asked["options"][0]["label"] == "Rename",
            "the first answer gives a new name: {asked}"
        );
        open_decisions(ctx)?;
        ctx.app().wait(
            &part("title", &asked),
            Some(MAIN_WINDOW),
            READ_TIMEOUT,
            &format!("the card to say \"{title}\""),
            |node| node.text() == title,
        )?;
        ctx.reveal(&part("title", &asked))?;
        ctx.shot(step)?;
        Ok::<Value, Failure>(asked)
    };
    let makes = |ctx: &Ctx, folder: &str, names: &[&str]| {
        let folder = format!("{root}/{folder}");
        account.make_folder(&folder)?;
        for name in names {
            account.make_file(&folder, name, name.as_bytes())?;
        }
        ctx.vapor_ok("reconcile").map(drop)
    };

    let names = ["start.S", "start.s"];
    makes(ctx, "Code", &names)?;
    let asked = card(ctx, "spelling", "question_pair_format", &names, "two-names")?;
    click_answer(ctx, &asked, OPTION_RENAME)?;
    wait_message(ctx, "decisions_empty_title")?;
    wait_until(DRIVE_TIMEOUT, "both files with a name of their own", || {
        holds(ctx, "Code/start.S", "start.S") && holds(ctx, "Code/start (2).s", "start.s")
    })?;

    let names = ["Garden.txt", "garden.txt", "Plan.txt", "plan.txt"];
    makes(ctx, "Notes", &names)?;
    let (title, names) = ("question_pairs_format", ["2", "Notes"]);
    let asked = card(ctx, "spelling", title, &names, "two-pairs")?;
    click_answer(ctx, &asked, OPTION_RENAME)?;
    wait_message(ctx, "decisions_empty_title")?;

    let names = ["Sam.txt", "sam.txt"];
    makes(ctx, "Letters", &names)?;
    card(
        ctx,
        "spelling",
        "question_pair_format",
        &names,
        "the-other-one-is-here",
    )?;
    (ctx.guest).sh_ok(&format!("rm ~/{LOCAL_ROOT}/Letters/Sam.txt"))?;
    let title = "question_real_name_format";
    let asked = card(ctx, "real-name", title, &["Letters"], "its-real-name")?;
    click_answer(ctx, &asked, OPTION_RENAME)?;
    wait_message(ctx, "decisions_empty_title")?;
    wait_until(DRIVE_TIMEOUT, "the one file with its real name", || {
        holds(ctx, "Letters/sam.txt", "sam.txt")
            && (ctx.guest).succeeds(&format!("test \"$(ls ~/{LOCAL_ROOT}/Letters)\" = sam.txt"))
    })?;
    note_requests(ctx);
    Ok(())
}

/// Waits until the page of the profile shows `expected` as the account. `what`
/// has no address. The last text that the harness read can have one, and
/// loses it before the failure prints.
fn wait_account(ctx: &Ctx, expected: &str, what: &str) -> Result<(), Failure> {
    ctx.app()
        .wait(ACCOUNT, None, DRIVE_TIMEOUT, what, |node| {
            node.text() == expected
        })
        .map(drop)
}

fn sign_out(ctx: &mut Ctx) -> Result<(), Failure> {
    const SYNCED: &str = "synced.txt";
    const WAITS: &str = "waits.txt";
    let account = account(ctx)?;
    let cloud = drive_profile(ctx, "V162")?;
    reaches_drive(ctx, &cloud, SYNCED)?;

    ctx.profile_page(DEFAULT)?;
    wait_account(
        ctx,
        account.address(),
        "the page to name the account that Google gives",
    )?;
    ctx.shot("the-account")?;
    ctx.app().click(SIGN_OUT, None)?;
    ctx.app().wait_for(QUESTION, None)?;
    ctx.shot("the-question")?;
    ctx.app().click(CANCEL, Some(QUESTION))?;
    ctx.app().wait_gone(QUESTION, None)?;
    ensure!(
        sign_in_state(ctx, DEFAULT)? == auth::STATE_SIGNED_IN,
        "Cancel signed the profile out"
    );

    ctx.app().click(SIGN_OUT, None)?;
    ctx.app().wait_for(QUESTION, None)?;
    ctx.app().click(CONFIRM, Some(QUESTION))?;
    let signed_out = ctx.copy.get("profiles_settings_signed_out")?.to_string();
    wait_account(ctx, &signed_out, "the page to say that nobody is signed in")?;
    ensure!(
        asks_for_a_sign_in(ctx),
        "the daemon still runs the profile after the sign-out"
    );
    // The app reads the daemon right after the command.
    ctx.settings_page(SettingsPage::First)?;
    let needs_you = ctx.copy.get("sync_state_needs_you_label")?.to_string();
    ctx.app().wait(
        &profile_row(DEFAULT),
        None,
        READ_TIMEOUT,
        &format!("the list of profiles to say \"{needs_you}\""),
        |node| {
            [&node.title, &node.desc, &node.value]
                .into_iter()
                .flatten()
                .any(|text| text.contains(&needs_you))
        },
    )?;
    ctx.shot("signed-out")?;
    let state = text(ctx, "headline_sign_in_format", &[GOOGLE_DRIVE])?;
    expect_state(ctx, &state, "", "needs-you")?;
    ctx.close_menu()?;
    waits_here(ctx, &cloud, WAITS)?;
    is_on_both_sides(ctx, &cloud, SYNCED)?;

    signs_in_again(ctx)?;
    is_in_drive(ctx, &cloud, WAITS)?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    note_requests(ctx);
    Ok(())
}

fn sign_in_refused(ctx: &mut Ctx) -> Result<(), Failure> {
    const SYNCED: &str = "synced.txt";
    const WAITS: &str = "waits.txt";
    let account = account(ctx)?;
    let cloud = drive_profile(ctx, "V163")?;
    reaches_drive(ctx, &cloud, SYNCED)?;

    account.sign_in_that_google_refuses(ctx.guest, &store_sign_in())?;
    wait_until(
        DRIVE_TIMEOUT,
        "the daemon to hear that Google refuses the sign-in",
        || asks_for_a_sign_in(ctx),
    )?;
    // The daemon asks for a sign-in for other reasons too, such as a
    // client that Google does not know.
    ensure!(
        ctx.guest
            .succeeds("grep -q 'error_code=invalid_grant' ~/.vapor/logs/vapord.log"),
        "the daemon log does not say that Google refused the refresh token"
    );
    let daemon = ctx.guest.sh_ok("pgrep -x vapord")?;
    let banner = text(ctx, "notification_sign_in_title_format", &[GOOGLE_DRIVE])?;
    ctx.wait_banner(&banner)?;
    ctx.shot_with_notifications("the-banner")?;
    let state = text(ctx, "headline_sign_in_format", &[GOOGLE_DRIVE])?;
    expect_state(ctx, &state, "", "needs-you")?;
    let item = ctx.copy.get("sign_in_with_google")?.to_string();
    expect_item(ctx, MENU_STATE_ACTION, &item)?;
    ctx.close_menu()?;
    ctx.open_main_window()?;
    ctx.app().wait(
        NOTICE_SIGN_IN_BUTTON,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        "the window to offer Sign In",
        |node| node.is_on_screen() && node.is_enabled(),
    )?;
    ctx.shot("the-window-asks")?;
    waits_here(ctx, &cloud, WAITS)?;
    is_on_both_sides(ctx, &cloud, SYNCED)?;

    signs_in_again(ctx)?;
    is_in_drive(ctx, &cloud, WAITS)?;
    wait_until(
        STATUS_TIMEOUT + READ_TIMEOUT,
        "the window to ask for no sign-in",
        || ctx.app().lacks(NOTICE_SIGN_IN_BUTTON, Some(MAIN_WINDOW)),
    )?;
    note_requests(ctx);
    ctx.shot("after-a-good-sign-in")?;
    expect_status(ctx, "sync_state_idle_label", "", "the-menu-is-idle")?;
    ctx.close_menu()?;
    ensure!(
        ctx.guest.sh_ok("pgrep -x vapord")? == daemon,
        "the daemon is another process than before the good sign-in"
    );
    Ok(())
}

/// The page itself asks for a sign-in, because nobody is signed in to Google
/// in the browser of a guest. No message has the link, which holds the id of
/// a folder of the account.
fn open_in_browser(ctx: &mut Ctx) -> Result<(), Failure> {
    const SCENARIO: &str = "V188";
    let account = account(ctx)?;
    let cloud = drive_profile(ctx, SCENARIO)?;
    reaches_drive(ctx, &cloud, "synced.txt")?;
    let id = account.folder_id(&account.cloud_root(SCENARIO))?;
    let link = ctx.vapor_ok(&format!("profiles link {DEFAULT}"))?;
    ensure!(
        link.trim() == format!("https://drive.google.com/drive/folders/{id}"),
        "the link is not the page of the folder that the profile syncs"
    );

    ctx.open_main_window()?;
    ctx.shot("home")?;
    ctx.app().click(
        &format!("id=overview.profile-cloud-folder.{DEFAULT}"),
        Some(MAIN_WINDOW),
    )?;
    wait_for_the_front(ctx, SAFARI)?;
    ctx.shot("the-browser")
}

#[cfg(test)]
mod tests {
    use super::next_turn;

    fn rows(tops: &[(&str, i64)]) -> Vec<(String, i64)> {
        tops.iter().map(|(id, y)| (id.to_string(), *y)).collect()
    }

    #[test]
    fn a_turn_of_the_wheel_leaves_no_row_out() {
        let before = rows(&[("a", 340), ("b", 378), ("c", 416)]);
        // Two lines moved the rows by 20 points, so 4 rows of 38 points need
        // 15 lines.
        let now = rows(&[("b", 358), ("c", 396), ("d", 434)]);
        assert_eq!(next_turn(&before, &now, 2), 15);
        // At its end the list moves no more.
        assert_eq!(next_turn(&now, &now, 15), 15);
        // A list that was just read has nothing to compare with.
        assert_eq!(next_turn(&[], &before, 2), 2);
    }
}
