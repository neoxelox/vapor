//! Review: a question of the selected profile as a card, with what there is
//! to choose from, and what the app and the daemon do after a click. A card
//! has short words of the app. A click selects a version or a side, and only
//! a button answers. Each question is one that the daemon asks about the two
//! sync folders of the guest, and its answers are the CLI's own.

use std::time::Duration;

use serde_json::Value;

use vapor_e2e::wait::{wait_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::decision::{
    KIND_FOLDER_NAMES, KIND_FOLDER_TWINS, KIND_REPOSITORY, KIND_TYPE_MISMATCH, OPTION_KEEP_BOTH,
    OPTION_KEEP_ONE_PREFIX, OPTION_PREFER_CLOUD, OPTION_PREFER_LOCAL, OPTION_RENAME, OPTION_SKIP,
};
use vapor_shared::constants::engine::THROTTLE_INPUTS_STATIC;
use vapor_shared::constants::env::VAPOR_THROTTLE_INPUTS;
use vapor_shared::constants::install::MACOS_BUNDLE_ID;
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;

use crate::scenario::{
    CLI_PATH, CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, NOTICE_ACTION_FAILURE,
    OVERVIEW_ACTION, OVERVIEW_STATUS, OVERVIEW_STATUS_DETAIL, PROCESS_TIMEOUT, READ_TIMEOUT,
    SIDEBAR_DECISIONS, SIDEBAR_OVERVIEW, STATUS_TIMEOUT, Scenario, Start,
};
use crate::scenarios::window::{
    HOME, WORK, add_two_profiles, profile_state, select_profile, wait_a_profile,
    wait_profile_state, wait_switcher, wait_switcher_state,
};
use crate::ui::{self, APPEAR_TIMEOUT, Node};

/// What the pane says when it has no question to show.
const MESSAGE: &str = "id=decisions.message";
const TRY_AGAIN: &str = "id=decisions.try-again";
/// The confirmation, which macOS puts over the window.
const CONFIRMATION: &str = "role=AXSheet";
const CONFIRM_ANSWER: &str = "id=decisions.confirm-answer";
const CANCEL_ANSWER: &str = "id=decisions.cancel-answer";

/// The one profile of a guest that starts with one.
pub(super) const DEFAULT: &str = DEFAULT_PROFILE_ID;

const CONFLICT: &str = "conflict";
pub(super) const ONE_WAY_MODE: &str = "one-way-mode";
/// Why the question of a mirror is another one: the folder that it copies
/// from has no file that syncs.
const NOTHING_SYNCS: &str = "nothing-syncs";

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V76",
            name: "conflict-answer",
            proves: "a file with an accent in its name that changed on both sides is a card in Review, a click selects one version and changes no file, Keep This One keeps that version on both sides, the card goes, and the profile syncs on",
            guest: GuestKind::Shared(Start::Profile),
            run: conflict_answer,
        },
        Scenario {
            id: "V213",
            name: "the-newer-of-two-versions",
            proves: "two versions of a file meet with no sync before: the newer one, of this Mac, keeps the name, Review says which card is the newer version and which one is the older, and Keep This One at the older one gives that one the name on both sides",
            guest: GuestKind::Shared(Start::Profile),
            run: the_newer_of_two_versions,
        },
        Scenario {
            id: "V77",
            name: "decisions-count",
            proves: "the sidebar has Review with the count of the questions of the profile, one less right after an answer, with no count when none is left, and no Review once the user leaves it",
            guest: GuestKind::Shared(Start::Profile),
            run: decisions_count,
        },
        Scenario {
            id: "V78",
            name: "one-way-confirmation",
            proves: "the card of a one-way mode says that the other files are deleted and that nothing brings them back, the profile stays held with its files until a click on Replace, and that one click starts the mirror",
            guest: GuestKind::Shared(Start::Profile),
            run: one_way_confirmation,
        },
        Scenario {
            id: "V168",
            name: "one-way-from-an-empty-folder",
            proves: "a one-way mode whose source is empty says so in its title in Review and that every file of the other folder is deleted, its button is Replace Anyway, and no file goes before the answer; two-way in place of the answer ends the question and the file syncs",
            guest: GuestKind::Shared(Start::Profile),
            run: one_way_from_an_empty_folder,
        },
        Scenario {
            id: "V79",
            name: "decisions-of-one-profile",
            proves: "Review follows the selected profile: with two profiles the page and the count show the questions of the selected one only, with one that is switched off the page says so, and with no profile there is no Review",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: decisions_of_one_profile,
        },
        Scenario {
            id: "V80",
            name: "conflict-in-finder",
            proves: "Show in Finder at a conflict opens the folder of its files",
            guest: GuestKind::Shared(Start::Profile),
            run: conflict_in_finder,
        },
        Scenario {
            id: "V81",
            name: "home-leads-to-the-question",
            proves: "with a question of another profile the switcher says that another profile needs the user; Home of that profile says what the question is about, and its button opens the question in Review",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: home_leads_to_the_question,
        },
        Scenario {
            id: "V82",
            name: "questions-not-read",
            proves: "for a profile whose records do not open, and for a vapor.json that cannot be read, Review says that the questions could not be read, never that there is none, with the reason of the CLI for the file, and Try Again reads them once they can be",
            guest: GuestKind::Shared(Start::Profile),
            run: questions_not_read,
        },
        Scenario {
            id: "V83",
            name: "refused-answer",
            proves: "an answer about files that changed after the question is refused with the reason at its card and moves nothing, the card shows the versions there are now, the reason goes with a question that closes by itself, the next answer about the new versions works, an answer that loses more than the card shows is refused and asks first from then on, and the reason of an answer whose question is gone shows in a window that keeps its size, all with the daemon stopped",
            guest: GuestKind::Shared(Start::Profile),
            run: refused_answer,
        },
        Scenario {
            id: "V157",
            name: "type-mismatch-answers",
            proves: "a name that is a folder on this Mac and a file in the cloud asks in Review with a card for each side; both cards and both buttons are whole inside the window; Keep Both brings the file down and keeps the folder under a conflict name",
            guest: GuestKind::Shared(Start::Profile),
            run: type_mismatch_answers,
        },
        Scenario {
            id: "V217",
            name: "a-repository-of-two-devices",
            proves: "two devices commit on one branch of a git repository before they sync: Review shows one card with the last commit of each device, its button copies the command that joins their work, and with the trash off an answer asks first, says what is staged no longer, and gives this Mac the state of the other device while a ref leads to the commit that was here",
            guest: GuestKind::Shared(Start::Profile),
            run: a_repository_of_two_devices,
        },
        Scenario {
            id: "V199",
            name: "names-that-cannot-sync",
            proves: "the names in a cloud folder that no device can hold are one card in Review, each next to its new name: three of them, and forty, of which six show with how many more there are and with the answers in sight; one click on Rename gives all of them the new names on both sides and the card goes; a name of this Mac is a card that says so, and Skip leaves it as it is and ends the question",
            guest: GuestKind::Shared(Start::Profile),
            run: names_that_cannot_sync,
        },
        Scenario {
            id: "V164",
            name: "answers-in-the-smallest-window",
            proves: "in the smallest main window every card and every button of a question stays inside the window, also with three versions of which one names a device with a long name",
            guest: GuestKind::Shared(Start::Profile),
            run: answers_in_the_smallest_window,
        },
    ]
}

// -- The questions, as the installed CLI gives them -------------------

fn questions(ctx: &Ctx) -> Option<Vec<Value>> {
    let output = ctx.vapor("decisions list --json").ok()?;
    if !output.status.success() {
        return None;
    }
    let list: Value = serde_json::from_slice(&output.stdout).ok()?;
    list["decisions"].as_array().cloned()
}

/// Waits until the daemon asks `count` questions of this kind about the
/// profile.
pub(super) fn wait_questions(
    ctx: &Ctx,
    profile: &str,
    kind: &str,
    count: usize,
) -> Result<Vec<Value>, Failure> {
    wait_for(
        STATUS_TIMEOUT,
        &format!("the daemon to ask {count} question(s) of the kind `{kind}` about `{profile}`"),
        || {
            let mut open = questions(ctx)?;
            open.retain(|question| question["profileId"] == profile && question["kind"] == kind);
            (open.len() == count).then_some(open)
        },
    )
}

pub fn wait_question(ctx: &Ctx, profile: &str, kind: &str) -> Result<Value, Failure> {
    wait_questions(ctx, profile, kind, 1).map(|mut open| open.remove(0))
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str, Failure> {
    value[name]
        .as_str()
        .ok_or_else(|| Failure::new(format!("the CLI gives no `{name}`: {value}")))
}

/// The name of the file that a conflict is about.
fn file_of(question: &Value) -> Result<&str, Failure> {
    let path = field(question, "path")?;
    Ok(path.rsplit('/').next().unwrap_or(path))
}

/// The selector of one part of the row of a question.
pub(super) fn part(name: &str, question: &Value) -> String {
    format!("id=decisions.{name}.{}", question["id"])
}

fn option<'a>(question: &'a Value, key: &str) -> Result<&'a Value, Failure> {
    question["options"]
        .as_array()
        .and_then(|options| options.iter().find(|option| option["key"] == key))
        .ok_or_else(|| Failure::new(format!("the question has no answer `{key}`: {question}")))
}

// -- The daemon and its folders ---------------------------------------

/// Waits until a file has the same bytes in both folders.
fn wait_same(ctx: &Ctx, file: &str) -> Result<(), Failure> {
    wait_until(
        STATUS_TIMEOUT,
        &format!("`{file}` to be the same in both folders"),
        || {
            ctx.guest.succeeds(&format!(
                "cmp -s ~/{LOCAL_ROOT}/'{file}' ~/{CLOUD_ROOT}/'{file}'"
            ))
        },
    )
}

/// Each file syncs, then changes on both sides while the profile is
/// paused. Returns the questions about them.
pub(super) fn make_conflicts(ctx: &Ctx, files: &[&str]) -> Result<Vec<Value>, Failure> {
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    for file in files {
        ctx.guest
            .sh_ok(&format!("echo 'first draft' > ~/{LOCAL_ROOT}/{file}"))?;
    }
    for file in files {
        wait_same(ctx, file)?;
    }
    ctx.vapor_ok("pause")?;
    wait_profile_state(ctx, DEFAULT, "paused")?;
    for file in files {
        ctx.guest.sh_ok(&format!(
            "echo 'changed on this Mac' > ~/{LOCAL_ROOT}/{file} \
             && echo 'changed in the cloud folder' > ~/{CLOUD_ROOT}/{file}"
        ))?;
    }
    ctx.vapor_ok("resume")?;
    ctx.vapor_ok("reconcile")?;
    wait_questions(ctx, DEFAULT, CONFLICT, files.len())
}

/// Adds both profiles, and holds the second one behind a question: a
/// one-way mode that nobody confirmed.
fn two_profiles_with_a_question_of_home(ctx: &Ctx) -> Result<Value, Failure> {
    add_two_profiles(ctx)?;
    ctx.vapor_ok(&format!("profiles set {} --mode pull-only", HOME.0))?;
    wait_question(ctx, HOME.0, ONE_WAY_MODE)
}

// -- The page ---------------------------------------------------------

/// Opens Review. It is in the sidebar once the app knows of a question.
pub(super) fn open_decisions(ctx: &Ctx) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.app().wait(
        SIDEBAR_DECISIONS,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        "the sidebar to have Review",
        Node::is_on_screen,
    )?;
    ctx.app()
        .click(SIDEBAR_DECISIONS, Some(MAIN_WINDOW))
        .map(drop)
}

/// The key of the title that the card of a question has.
fn title_key(question: &Value) -> Option<&'static str> {
    match question["kind"].as_str()? {
        CONFLICT => Some("question_conflict"),
        KIND_TYPE_MISMATCH => Some("question_type"),
        ONE_WAY_MODE if question["evidence"]["asksAgain"] == NOTHING_SYNCS => {
            Some("mirror_pull_empty_title")
        }
        ONE_WAY_MODE => Some("mirror_pull_title"),
        _ => None,
    }
}

/// Waits for the card of a question, which can be under the ones that show,
/// with the title of its kind.
pub fn wait_row(ctx: &Ctx, question: &Value) -> Result<(), Failure> {
    let title = part("title", question);
    let shows = ctx.app().wait(
        &title,
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        "Review to show the question",
        Node::is_on_screen,
    );
    if shows.is_err() {
        ctx.reveal(&title)?;
    }
    match title_key(question) {
        Some(key) => ctx
            .wait_text(&title, Some(MAIN_WINDOW), key, READ_TIMEOUT)
            .map(drop),
        None => Ok(()),
    }
}

/// Waits until the card says the text of `key` in its sentences.
fn wait_words(ctx: &Ctx, question: &Value, key: &str) -> Result<(), Failure> {
    let words = ctx.copy.get(key)?;
    ctx.app()
        .wait(
            &part("question", question),
            Some(MAIN_WINDOW),
            READ_TIMEOUT,
            &format!("the card to say \"{words}\""),
            |node| node.text().contains(words),
        )
        .map(drop)
}

pub(super) fn wait_message(ctx: &Ctx, key: &str) -> Result<(), Failure> {
    ctx.wait_text(MESSAGE, Some(MAIN_WINDOW), key, READ_TIMEOUT)
        .map(drop)
}

/// Waits until Review in the sidebar has the count of `count` questions, or
/// none with 0. Its count follows its name.
pub fn wait_count(ctx: &Ctx, count: usize, limit: Duration) -> Result<(), Failure> {
    let name = ctx.copy.get("nav_review")?;
    let expected = match count {
        0 => name.to_string(),
        count => format!("{name}, {count}"),
    };
    ctx.app()
        .wait(
            SIDEBAR_DECISIONS,
            Some(MAIN_WINDOW),
            limit,
            &format!("the sidebar to say \"{expected}\""),
            |node| node.text() == expected,
        )
        .map(drop)
}

/// Whether an answer keeps one of the cards of the question.
fn is_on_a_card(question: &Value, key: &str) -> bool {
    let keeps_one = |key: &str| {
        let number = key.strip_prefix(OPTION_KEEP_ONE_PREFIX);
        number.is_some_and(|number| number.parse::<usize>().is_ok())
    };
    question["kind"] == CONFLICT
        || [OPTION_PREFER_LOCAL, OPTION_PREFER_CLOUD].contains(&key)
        || question["kind"] == KIND_FOLDER_TWINS && keeps_one(key)
}

pub(super) fn click(ctx: &Ctx, control: &str) -> Result<(), Failure> {
    ctx.reveal(control)?;
    ctx.app().click(control, Some(MAIN_WINDOW)).map(drop)
}

/// Clicks one answer of a question: its button, or its card and then the
/// button that keeps the selected one.
pub(super) fn click_answer(ctx: &Ctx, question: &Value, key: &str) -> Result<(), Failure> {
    click(ctx, &format!("{}.{key}", part("option", question)))?;
    if is_on_a_card(question, key) {
        click(ctx, &part("keep", question))?;
    }
    Ok(())
}

/// What the button of an answer says. The daemon words an answer for every
/// system and every provider. The app names this Mac, and these profiles sync
/// with a folder on a disk.
fn shown_label(option: &Value) -> Result<String, Failure> {
    Ok(field(option, "label")?
        .replace("This Device's", "This Mac\u{2019}s")
        .replace("the Cloud's", "the Disk\u{2019}s"))
}

/// Waits for the second look at an answer, which names it and says that it
/// has no undo.
fn wait_confirmation(ctx: &Ctx, question: &Value, key: &str) -> Result<(), Failure> {
    let title = ctx
        .copy
        .get("decisions_confirm_title_format")?
        .replace("%@", &shown_label(option(question, key)?)?);
    ctx.app().wait_says(&title, Some(CONFIRMATION))?;
    let for_good = ctx.copy.get("cannot_undo")?;
    ctx.app()
        .wait_for(&format!("value~={for_good}"), Some(CONFIRMATION))
        .map(drop)
}

/// Clicks a button of the confirmation, which then goes away.
fn close_confirmation(ctx: &Ctx, button: &str, text: &str) -> Result<(), Failure> {
    ctx.app().wait(
        button,
        Some(CONFIRMATION),
        APPEAR_TIMEOUT,
        &format!("the confirmation to have the button \"{text}\""),
        |node| node.text() == text,
    )?;
    ctx.app().click(button, Some(CONFIRMATION))?;
    ctx.app().wait_gone(CONFIRMATION, None)
}

/// The width and the height of the main window.
pub fn window_size(ctx: &Ctx) -> Result<[i64; 2], Failure> {
    match ctx.app().wait_for(MAIN_WINDOW, None)?.frame {
        Some([_, _, width, height]) => Ok([width, height]),
        None => Err(Failure::new("the main window has no size")),
    }
}

/// Gives the main window a size, and waits until macOS saved it. The next
/// start of the app takes the saved one.
pub fn resize_and_save(ctx: &Ctx, size: [i64; 2]) -> Result<(), Failure> {
    let [width, height] = size;
    ctx.app().resize_window(MAIN_WINDOW, size)?;
    wait_until(
        PROCESS_TIMEOUT,
        "macOS to save the frame of the window",
        || {
            ctx.guest.succeeds(&format!(
                "defaults read {MACOS_BUNDLE_ID} 'NSWindow Frame main-window' \
                 | grep -q ' {width} {height} '"
            ))
        },
    )
}

/// What the CLI says that an answer loses decides whether the app asks
/// first, so each scenario says which one it is about.
fn expect_loss(question: &Value, key: &str, loss: &str) -> Result<(), Failure> {
    let option = option(question, key)?;
    ensure!(
        option["loss"] == loss,
        "the CLI gives another loss than `{loss}`: {option}"
    );
    Ok(())
}

/// Answers a conflict with the button of one version. The versions that
/// go stay in the trash, so nothing asks first: a confirmation would
/// keep the card on the screen.
fn answer(ctx: &Ctx, question: &Value, key: &str) -> Result<(), Failure> {
    expect_loss(question, key, "trash")?;
    click_answer(ctx, question, key)?;
    // The app lists the questions again by itself: a wait for the next
    // read of the 30-second timer would take longer.
    ctx.app()
        .wait_gone(&part("title", question), Some(MAIN_WINDOW))
}

/// Waits until the window knows the two profiles, which the CLI added
/// with the app open.
fn wait_profiles(ctx: &Ctx) -> Result<(), Failure> {
    wait_a_profile(ctx, &[WORK.1, HOME.1])
}

// -- The scenarios ----------------------------------------------------

fn conflict_answer(ctx: &mut Ctx) -> Result<(), Failure> {
    // An accent in one character. macOS gives it to the processes that an
    // app starts as a letter and an accent.
    const FILE: &str = "caf\u{e9}.txt";
    let question = make_conflicts(ctx, &[FILE])?.remove(0);
    // The version that does not have the name of the file now, so the
    // answer has to move it there.
    let kept = question["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|option| option["key"].as_str())
        .find(|key| *key != FILE)
        .ok_or_else(|| Failure::new(format!("the conflict has one version: {question}")))?
        .to_string();
    let content = ctx.guest.sh_ok(&format!("cat ~/{LOCAL_ROOT}/'{kept}'"))?;

    open_decisions(ctx)?;
    wait_row(ctx, &question)?;
    wait_words(ctx, &question, "loss_other_trash_one")?;
    ctx.shot("a-conflict")?;
    // A click on a card is no answer.
    let files = format!("ls ~/{LOCAL_ROOT}");
    let before = ctx.guest.sh_ok(&files)?;
    click(ctx, &format!("{}.{kept}", part("option", &question)))?;
    ctx.shot("selected")?;
    ensure!(
        wait_question(ctx, DEFAULT, CONFLICT)?["id"] == question["id"]
            && ctx.guest.sh_ok(&files)? == before,
        "a click on the card of a version answered the question"
    );
    answer(ctx, &question, &kept)?;
    wait_message(ctx, "decisions_empty_title")?;
    ctx.shot("answered")?;

    for root in [LOCAL_ROOT, CLOUD_ROOT] {
        wait_until(
            STATUS_TIMEOUT,
            &format!("`{root}` to hold the kept version alone, under the name of the file"),
            || {
                ctx.guest
                    .sh_ok(&format!("ls ~/{root} && cat ~/{root}/{FILE}"))
                    .is_ok_and(|read| read == format!("{FILE}\n{content}"))
            },
        )?;
    }
    ctx.guest
        .sh_ok(&format!("echo next > ~/{LOCAL_ROOT}/after.txt"))?;
    wait_same(ctx, "after.txt")
}

fn the_newer_of_two_versions(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILE: &str = "budget.txt";
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.vapor_ok("pause")?;
    wait_profile_state(ctx, DEFAULT, "paused")?;
    for (root, text, time) in [
        (LOCAL_ROOT, "the new budget", "202606010900"),
        (CLOUD_ROOT, "the old budget", "202501010900"),
    ] {
        ctx.guest.sh_ok(&format!(
            "echo '{text}' > ~/{root}/{FILE} && touch -t {time} ~/{root}/{FILE}"
        ))?;
    }
    ctx.vapor_ok("resume")?;
    ctx.vapor_ok("reconcile")?;
    let question = wait_question(ctx, DEFAULT, CONFLICT)?;
    let options = question["options"].as_array().into_iter().flatten();
    let older = options
        .filter_map(|option| option["key"].as_str())
        .find(|key| *key != FILE)
        .ok_or_else(|| Failure::new(format!("the conflict has one version: {question}")))?
        .to_string();

    open_decisions(ctx)?;
    wait_row(ctx, &question)?;
    for (key, text, words) in [
        (FILE, "the new budget", "origin_newer"),
        (older.as_str(), "the old budget", "origin_older"),
    ] {
        let content = ctx.guest.sh_ok(&format!("cat ~/{LOCAL_ROOT}/'{key}'"))?;
        ensure!(content.trim() == text, "`{key}` holds: {content}");
        let words = ctx.copy.get(words)?;
        ctx.app().wait(
            &format!("{}.{key}", part("option", &question)),
            Some(MAIN_WINDOW),
            READ_TIMEOUT,
            &format!("the card of `{key}` to say \"{words}\""),
            |node| node.text().starts_with(words),
        )?;
    }
    ctx.shot("newer-and-older")?;
    answer(ctx, &question, &older)?;
    for root in [LOCAL_ROOT, CLOUD_ROOT] {
        wait_until(
            STATUS_TIMEOUT,
            &format!("`{root}` to hold the older version alone, under the name of the file"),
            || {
                ctx.guest
                    .sh_ok(&format!("ls ~/{root} && cat ~/{root}/{FILE}"))
                    .is_ok_and(|read| read.trim() == format!("{FILE}\nthe old budget"))
            },
        )?;
    }
    Ok(())
}

fn decisions_count(ctx: &mut Ctx) -> Result<(), Failure> {
    let open = make_conflicts(ctx, &["budget.txt", "plan.txt"])?;
    open_decisions(ctx)?;
    for question in &open {
        wait_row(ctx, question)?;
    }
    wait_count(ctx, 2, READ_TIMEOUT)?;
    ctx.shot("two-questions")?;
    for (question, left) in open.iter().zip([1, 0]) {
        answer(ctx, question, file_of(question)?)?;
        wait_count(ctx, left, READ_TIMEOUT)?;
    }
    wait_message(ctx, "decisions_empty_title")?;
    ctx.shot("no-question")?;
    ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
    ctx.app().wait_gone(SIDEBAR_DECISIONS, Some(MAIN_WINDOW))
}

fn one_way_confirmation(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.vapor_ok("pause")?;
    wait_profile_state(ctx, DEFAULT, "paused")?;
    // What the mirror removes, and what it brings.
    ctx.guest.sh_ok(&format!(
        "echo mine > ~/{LOCAL_ROOT}/only-here.txt && echo theirs > ~/{CLOUD_ROOT}/only-there.txt"
    ))?;
    ctx.vapor_ok("config set syncMode pull-only")?;
    ctx.vapor_ok("resume")?;
    let question = wait_for(
        STATUS_TIMEOUT,
        "the plain question about the mirror",
        || {
            let asked = wait_question(ctx, DEFAULT, ONE_WAY_MODE).ok()?;
            asked["evidence"]["asksAgain"].is_null().then_some(asked)
        },
    )?;
    expect_loss(&question, "enable", "permanent")?;
    wait_profile_state(ctx, DEFAULT, "error")?;

    open_decisions(ctx)?;
    wait_row(ctx, &question)?;
    wait_words(ctx, &question, "mirror_pull_detail")?;
    ctx.shot("the-question")?;
    ensure!(
        profile_state(ctx, DEFAULT).as_deref() == Some("error")
            && ctx.guest.succeeds(&format!(
                "test -f ~/{LOCAL_ROOT}/only-here.txt && test ! -e ~/{LOCAL_ROOT}/only-there.txt"
            )),
        "the mirror ran before the answer"
    );
    let replace = format!("{}.enable", part("option", &question));
    ctx.wait_text(&replace, Some(MAIN_WINDOW), "mirror_replace", READ_TIMEOUT)?;
    click_answer(ctx, &question, "enable")?;
    wait_message(ctx, "decisions_empty_title")?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    wait_until(
        STATUS_TIMEOUT,
        "the local folder to be a copy of the cloud folder",
        || {
            ctx.guest.succeeds(&format!(
                "test ! -e ~/{LOCAL_ROOT}/only-here.txt && test -f ~/{LOCAL_ROOT}/only-there.txt"
            ))
        },
    )?;
    ctx.shot("enabled")
}

fn one_way_from_an_empty_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILE: &str = "only-here.txt";
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.vapor_ok("pause")?;
    wait_profile_state(ctx, DEFAULT, "paused")?;
    ctx.guest
        .sh_ok(&format!("echo mine > ~/{LOCAL_ROOT}/{FILE}"))?;
    // As Settings asks: it looks into the folder first.
    ctx.vapor_ok(&format!("profiles set {DEFAULT} --mode pull-only --json"))?;
    ctx.vapor_ok("resume")?;
    let question = wait_for(
        STATUS_TIMEOUT,
        "the daemon to say that the cloud folder has nothing to copy",
        || {
            let asked = wait_question(ctx, DEFAULT, ONE_WAY_MODE).ok()?;
            (asked["evidence"]["asksAgain"] == NOTHING_SYNCS).then_some(asked)
        },
    )?;

    open_decisions(ctx)?;
    let title = part("title", &question);
    ctx.wait_text(
        &title,
        Some(MAIN_WINDOW),
        "mirror_pull_empty_title",
        STATUS_TIMEOUT,
    )?;
    wait_words(ctx, &question, "mirror_pull_empty_detail")?;
    let button = format!("{}.enable", part("option", &question));
    ctx.wait_text(
        &button,
        Some(MAIN_WINDOW),
        "mirror_replace_anyway",
        READ_TIMEOUT,
    )?;
    ctx.shot("the-source-is-empty")?;
    ensure!(
        ctx.guest
            .succeeds(&format!("test -f ~/{LOCAL_ROOT}/{FILE}")),
        "the mirror of an empty folder ran before the answer"
    );

    ctx.vapor_ok(&format!("profiles set {DEFAULT} --mode two-way"))?;
    // Nothing tells the app of a change in a terminal: it sees it with its
    // next look at the daemon.
    wait_until(
        STATUS_TIMEOUT,
        "the card of a mirror that is none any more to go away",
        || ctx.app().lacks(&title, Some(MAIN_WINDOW)),
    )?;
    wait_same(ctx, FILE)
}

fn decisions_of_one_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.app().wait_for(OVERVIEW_STATUS, Some(MAIN_WINDOW))?;
    ensure!(
        ctx.app().lacks(SIDEBAR_DECISIONS, Some(MAIN_WINDOW)),
        "with no profile nothing can ask, and the sidebar has Review"
    );

    let question = two_profiles_with_a_question_of_home(ctx)?;
    wait_profiles(ctx)?;
    select_profile(ctx, HOME)?;
    open_decisions(ctx)?;
    wait_row(ctx, &question)?;
    wait_count(ctx, 1, READ_TIMEOUT)?;
    ctx.shot("home-has-one")?;

    select_profile(ctx, WORK)?;
    ctx.app()
        .wait_gone(&part("title", &question), Some(MAIN_WINDOW))?;
    wait_message(ctx, "decisions_empty_title")?;
    wait_count(ctx, 0, READ_TIMEOUT)?;
    ctx.shot("work-has-none")?;

    select_profile(ctx, HOME)?;
    wait_row(ctx, &question)?;
    ctx.vapor_ok(&format!("profiles disable {}", HOME.0))?;
    ctx.wait_text(
        MESSAGE,
        Some(MAIN_WINDOW),
        "decisions_profile_off_title",
        STATUS_TIMEOUT,
    )?;
    wait_count(ctx, 0, READ_TIMEOUT)?;
    ctx.shot("home-is-off")
}

fn conflict_in_finder(ctx: &mut Ctx) -> Result<(), Failure> {
    let question = make_conflicts(ctx, &["plan.txt"])?.remove(0);
    let folder = LOCAL_ROOT.rsplit('/').next().unwrap_or(LOCAL_ROOT);
    let is_open = |ctx: &Ctx| {
        ui::windows(ctx.guest).is_ok_and(|windows| {
            windows
                .iter()
                .any(|window| window.owner == "Finder" && window.title == folder)
        })
    };
    ensure!(
        !is_open(ctx),
        "a Finder window on `{folder}` is open already"
    );

    open_decisions(ctx)?;
    wait_row(ctx, &question)?;
    ctx.reveal(&part("reveal", &question))?;
    ctx.app()
        .click(&part("reveal", &question), Some(MAIN_WINDOW))?;
    wait_until(
        APPEAR_TIMEOUT,
        &format!("Finder to open a window on `{folder}`"),
        || is_open(ctx),
    )?;
    ctx.shot("in-finder")
}

fn home_leads_to_the_question(ctx: &mut Ctx) -> Result<(), Failure> {
    let question = two_profiles_with_a_question_of_home(ctx)?;
    ctx.open_main_window()?;
    wait_profiles(ctx)?;
    select_profile(ctx, WORK)?;
    wait_switcher_state(ctx, "profile_switcher_another")?;
    ctx.shot("another-profile-needs-the-user")?;
    select_profile(ctx, HOME)?;
    for (selector, key) in [
        (OVERVIEW_STATUS, "headline_needs_you"),
        (OVERVIEW_STATUS_DETAIL, "headline_question_one_way"),
        (OVERVIEW_ACTION, "menubar_show_question"),
    ] {
        ctx.wait_text(selector, Some(MAIN_WINDOW), key, STATUS_TIMEOUT)?;
    }
    ctx.shot("home-says-so")?;
    ctx.app().click(OVERVIEW_ACTION, Some(MAIN_WINDOW))?;
    wait_row(ctx, &question)?;
    wait_switcher(ctx, HOME.1)?;
    ctx.shot("the-question")
}

/// Stops the daemon and its supervisor, so that nothing but the click
/// of the scenario acts on the questions.
fn stop_daemon(ctx: &Ctx) -> Result<(), Failure> {
    ctx.vapor_ok("service stop")?;
    wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
        !ctx.process_runs("vapord")
    })
}

fn questions_not_read(ctx: &mut Ctx) -> Result<(), Failure> {
    const RECORDS: &str = "~/.vapor/state/vapor.sqlite";
    const CONFIGURATION: &str = "~/.vapor/vapor.json";
    // Review is there while a question is.
    let question = make_conflicts(ctx, &["plan.txt"])?.remove(0);
    open_decisions(ctx)?;
    wait_row(ctx, &question)?;
    ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
    stop_daemon(ctx)?;
    // The CLI gives the file its mode back, so only another content
    // keeps the records from opening.
    ctx.guest.sh_ok(&format!(
        "mv {RECORDS} {RECORDS}.good && echo damaged > {RECORDS}"
    ))?;

    ctx.app().click(SIDEBAR_DECISIONS, Some(MAIN_WINDOW))?;
    wait_message(ctx, "decisions_unreadable_title")?;
    ctx.shot("not-read")?;

    ctx.guest.sh_ok(&format!("mv {RECORDS}.good {RECORDS}"))?;
    ctx.app().click(TRY_AGAIN, Some(MAIN_WINDOW))?;
    wait_row(ctx, &question)?;

    ctx.guest.sh_ok(&format!(
        "cp -p {CONFIGURATION} {CONFIGURATION}.good && echo '{{' > {CONFIGURATION}"
    ))?;
    let refused = ctx.vapor("decisions list --json")?;
    let refusal: Value = serde_json::from_slice(&refused.stdout).map_err(|error| {
        Failure::new(format!(
            "the CLI gives no reason for a broken file: {error}"
        ))
    })?;
    ctx.wait_text(
        MESSAGE,
        Some(MAIN_WINDOW),
        "decisions_unreadable_title",
        STATUS_TIMEOUT,
    )?;
    ctx.app()
        .wait_says(field(&refusal, "message")?, Some(MAIN_WINDOW))?;
    ctx.shot("broken-configuration")?;

    ctx.guest
        .sh_ok(&format!("mv {CONFIGURATION}.good {CONFIGURATION}"))?;
    ctx.app().click(TRY_AGAIN, Some(MAIN_WINDOW))?;
    wait_row(ctx, &question)
}

/// Changes a file after the question about it and answers, which the
/// CLI refuses: the card says why and no file moves.
fn refuse(ctx: &Ctx, question: &Value) -> Result<(), Failure> {
    let file = file_of(question)?;
    ctx.guest.sh_ok(&format!(
        "echo 'changed once more' >> ~/{LOCAL_ROOT}/{file}"
    ))?;
    let files = format!("cd ~/{LOCAL_ROOT} && cat -- *.txt && ls");
    let before = ctx.guest.sh_ok(&files)?;
    click_answer(ctx, question, file)?;
    ctx.wait_text(
        NOTICE_ACTION_FAILURE,
        Some(MAIN_WINDOW),
        "failure_reason_question_changed",
        READ_TIMEOUT,
    )?;
    // The card shows the question as it is now, and an answer is about
    // what the card shows.
    let size = ctx
        .guest
        .sh_ok(&format!("stat -f %z ~/{LOCAL_ROOT}/{file}"))?;
    let now = format!("{} bytes", size.trim());
    ctx.app().wait(
        &format!("{}.{file}", part("option", question)),
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        &format!("the card of {file} to say \"{now}\""),
        |node| node.label().contains(&now),
    )?;
    ensure!(
        ctx.guest.sh_ok(&files)? == before,
        "a refused answer moved a file"
    );
    Ok(())
}

/// Settles a conflict as a user does in the Finder: the copies go.
fn remove_copies(ctx: &Ctx, question: &Value) -> Result<(), Failure> {
    let copies = file_of(question)?.replace(".txt", "~conflict-*");
    ctx.guest
        .sh_ok(&format!("rm ~/{LOCAL_ROOT}/{copies}"))
        .map(drop)
}

fn refused_answer(ctx: &mut Ctx) -> Result<(), Failure> {
    let open = make_conflicts(ctx, &["budget.txt", "notes.txt", "plan.txt"])?;
    // The page has the order of the CLI, and each step closes the first
    // card, so the next one is in sight.
    let (first, second) = (&open[0], &open[1]);
    // Review is there while the daemon counts a question, and stays while it
    // is open.
    open_decisions(ctx)?;
    wait_row(ctx, first)?;
    stop_daemon(ctx)?;

    refuse(ctx, first)?;
    ctx.shot("refused")?;
    remove_copies(ctx, first)?;
    let row = part("title", first);
    wait_until(
        STATUS_TIMEOUT,
        "the card of a question that closed to go away",
        || ctx.app().lacks(&row, Some(MAIN_WINDOW)),
    )?;
    // The reason says nothing about the cards that are left.
    ctx.app()
        .wait_gone(NOTICE_ACTION_FAILURE, Some(MAIN_WINDOW))?;
    wait_row(ctx, second)?;

    refuse(ctx, second)?;
    answer(ctx, second, file_of(second)?)?;

    let third = refuse_after_the_trash_went_off(ctx)?;
    refuse_with_no_row(ctx, &third)?;
    let left = ctx.guest.sh_ok(&format!("ls ~/{LOCAL_ROOT}"))?;
    ensure!(
        left == "budget.txt\nnotes.txt\nplan.txt\n",
        "an answer left another version in the local folder, or took a file: {left}"
    );
    Ok(())
}

/// Answers a question that loses more than the card shows: the trash
/// went off after the page read the list. No file changed, so only the
/// mark of the question tells the CLI that the user read another one.
/// Returns the question as it is now.
fn refuse_after_the_trash_went_off(ctx: &mut Ctx) -> Result<Value, Failure> {
    let shown = wait_question(ctx, DEFAULT, CONFLICT)?;
    let file = file_of(&shown)?;
    expect_loss(&shown, file, "trash")?;
    wait_row(ctx, &shown)?;
    ctx.vapor_ok("config set trash.enabled false")?;
    let files = format!("ls ~/{LOCAL_ROOT}");
    let before = ctx.guest.sh_ok(&files)?;
    // The answer before this one started the 30-second timer again, so
    // the page still has the list of that moment.
    click_answer(ctx, &shown, file)?;
    ctx.wait_text(
        NOTICE_ACTION_FAILURE,
        Some(MAIN_WINDOW),
        "failure_reason_question_changed",
        READ_TIMEOUT,
    )?;
    ensure!(
        ctx.guest.sh_ok(&files)? == before,
        "an answer that loses more than the user read moved a file"
    );

    let now = wait_question(ctx, DEFAULT, CONFLICT)?;
    expect_loss(&now, file, "permanent")?;
    wait_words(ctx, &now, "loss_other_for_good_one")?;
    ctx.shot("loses-more-now")?;
    Ok(now)
}

/// Confirms an answer whose question closed while the confirmation was
/// open. With no card left, the reason is a text above the list.
fn refuse_with_no_row(ctx: &mut Ctx, question: &Value) -> Result<(), Failure> {
    let file = file_of(question)?;
    let size = window_size(ctx)?;
    let files = format!("ls ~/{LOCAL_ROOT}");
    let before = ctx.guest.sh_ok(&files)?;
    click_answer(ctx, question, file)?;
    wait_confirmation(ctx, question, file)?;
    ctx.shot("the-second-look")?;
    let cancel = ctx.copy.get("cancel")?.to_string();
    close_confirmation(ctx, CANCEL_ANSWER, &cancel)?;
    wait_row(ctx, question)?;
    ensure!(
        ctx.guest.sh_ok(&files)? == before,
        "Cancel in the second look answered the question"
    );

    click_answer(ctx, question, file)?;
    wait_confirmation(ctx, question, file)?;
    remove_copies(ctx, question)?;
    let keep = ctx.copy.get("answer_keep_selected")?.to_string();
    close_confirmation(ctx, CONFIRM_ANSWER, &keep)?;
    ctx.app()
        .wait_gone(&part("title", question), Some(MAIN_WINDOW))?;
    ctx.wait_text(
        NOTICE_ACTION_FAILURE,
        Some(MAIN_WINDOW),
        "failure_reason_question_closed",
        READ_TIMEOUT,
    )?;
    ctx.shot("refused-with-no-card")?;
    let with_the_reason = window_size(ctx)?;
    ensure!(
        with_the_reason == size,
        "the reason changed the size of the window from {size:?} to {with_the_reason:?}"
    );
    Ok(())
}

/// The name that is a folder on this Mac and a file in the cloud folder.
const MISMATCHED: &str = "plans";

/// Opens Review at a question with three answers.
fn open_a_type_mismatch(ctx: &Ctx) -> Result<Value, Failure> {
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.vapor_ok("pause")?;
    wait_profile_state(ctx, DEFAULT, "paused")?;
    ctx.guest.sh_ok(&format!(
        "mkdir ~/{LOCAL_ROOT}/{MISMATCHED} \
         && echo 'a page' > ~/{LOCAL_ROOT}/{MISMATCHED}/page.txt \
         && echo 'one file' > ~/{CLOUD_ROOT}/{MISMATCHED}"
    ))?;
    ctx.vapor_ok("resume")?;
    ctx.vapor_ok("reconcile")?;
    let question = wait_question(ctx, DEFAULT, KIND_TYPE_MISMATCH)?;

    open_decisions(ctx)?;
    wait_row(ctx, &question)?;
    Ok(question)
}

/// Fails when a control is not whole inside the window, where it stands now.
fn is_whole_inside(ctx: &Ctx, control: &str) -> Result<(), Failure> {
    let window = ctx.app().wait_for(MAIN_WINDOW, None)?.area()?;
    let area = ctx.app().wait_for(control, Some(MAIN_WINDOW))?.area()?;
    ensure!(
        (0..2).all(|side| {
            area[side] >= window[side]
                && area[side] + area[side + 2] <= window[side] + window[side + 2]
        }),
        "`{control}` runs out of the window: {area:?} in {window:?}"
    );
    Ok(())
}

/// Fails when a card or a button of the question runs out of the window.
fn everything_is_inside(ctx: &Ctx, question: &Value) -> Result<(), Failure> {
    let options = question["options"].as_array().cloned().unwrap_or_default();
    ensure!(
        options.len() == 3,
        "the question must have three answers: {question}"
    );
    let mut controls = vec![part("keep", question)];
    for option in &options {
        controls.push(format!(
            "{}.{}",
            part("option", question),
            field(option, "key")?
        ));
    }
    for control in &controls {
        ctx.reveal(control)?;
        is_whole_inside(ctx, control)?;
    }
    Ok(())
}

fn type_mismatch_answers(ctx: &mut Ctx) -> Result<(), Failure> {
    let question = open_a_type_mismatch(ctx)?;
    everything_is_inside(ctx, &question)?;
    ctx.shot("three-answers")?;

    expect_loss(&question, OPTION_KEEP_BOTH, "none")?;
    click_answer(ctx, &question, OPTION_KEEP_BOTH)?;
    wait_message(ctx, "decisions_empty_title")?;
    wait_until(
        STATUS_TIMEOUT,
        "the file at the name, and the folder under a conflict name",
        || {
            ctx.guest.succeeds(&format!(
                "test \"$(cat ~/{LOCAL_ROOT}/{MISMATCHED} ~/{CLOUD_ROOT}/{MISMATCHED})\" = \"$(printf 'one file\\none file')\" \
                 && test \"$(cat ~/{LOCAL_ROOT}/{MISMATCHED}~conflict-*/page.txt)\" = 'a page'"
            ))
        },
    )
}

/// How many names the card shows, and how many the large folder has.
const SHOWN_NAMES: usize = 6;
const MANY_NAMES: usize = 40;

/// Waits for the question about the names of a folder.
fn wait_names_of(ctx: &Ctx, open: usize, folder: &str) -> Result<Value, Failure> {
    wait_questions(ctx, DEFAULT, KIND_FOLDER_NAMES, open)?
        .into_iter()
        .find(|question| field(question, "path").is_ok_and(|path| path.ends_with(folder)))
        .ok_or_else(|| Failure::new(format!("no question is about the names in {folder}")))
}

/// A device of its own in the guest: its folder, its runtime directory, and its daemon.
struct SecondDevice {
    pid: String,
}

impl SecondDevice {
    const NAME: &str = "mac-studio";
    /// Under the folder that the reset before the next scenario removes.
    const FILES: &str = "VaporTest/second/files";
    const STATE: &str = "VaporTest/second/state";

    fn start(ctx: &Ctx) -> Result<Self, Failure> {
        let vapor = |arguments: &str| {
            let state = Self::STATE;
            format!(
                "VAPOR_DIR=\"$HOME/{state}\" {VAPOR_THROTTLE_INPUTS}={THROTTLE_INPUTS_STATIC} \
                 '{CLI_PATH}' {arguments}"
            )
        };
        ctx.guest.sh_ok(&format!("mkdir -p ~/{}", Self::STATE))?;
        for (key, value) in [
            ("deviceId", Self::NAME.to_string()),
            ("localRoot", format!("$HOME/{}", Self::FILES)),
            ("cloudRoot", format!("$HOME/{CLOUD_ROOT}")),
        ] {
            ctx.guest
                .sh_ok(&vapor(&format!("config set {key} \"{value}\"")))?;
        }
        // The variables stand before the program, so `env` starts it.
        let run = format!("nohup env {} >/dev/null 2>&1 </dev/null &", vapor("run"));
        let pid = ctx.guest.sh_ok(&format!("{run} echo $!"))?;
        Ok(Self {
            pid: pid.trim().to_string(),
        })
    }

    fn stop(self, ctx: &Ctx) -> Result<(), Failure> {
        let pid = &self.pid;
        ctx.guest.sh_ok(&format!("kill {pid}"))?;
        wait_until(PROCESS_TIMEOUT, "the second device to go off", || {
            !ctx.guest.succeeds(&format!("kill -0 {pid} 2>/dev/null"))
        })
    }
}

/// Runs git in the project `app` under `root`.
fn git_in(ctx: &Ctx, root: &str, arguments: &str) -> Result<String, Failure> {
    let read = ctx.guest.sh_ok(&format!(
        "git -C ~/{root}/app -c user.name=Sam -c user.email=sam@example.com {arguments}"
    ))?;
    Ok(read.trim().to_string())
}

/// Commits a new file, and gives the id of the commit.
fn commit_in(ctx: &Ctx, root: &str, file: &str, message: &str) -> Result<String, Failure> {
    ctx.guest
        .sh_ok(&format!("echo '{message}' > ~/{root}/app/{file}"))?;
    git_in(ctx, root, &format!("add {file}"))?;
    git_in(ctx, root, &format!("commit --quiet -m '{message}'"))?;
    git_in(ctx, root, "rev-parse main")
}

fn main_is_at(ctx: &Ctx, root: &str, commit: &str) -> bool {
    let read = ctx
        .guest
        .sh_ok(&format!("cat ~/{root}/app/.git/refs/heads/main"));
    read.is_ok_and(|read| read.trim() == commit)
}

fn a_repository_of_two_devices(ctx: &mut Ctx) -> Result<(), Failure> {
    const HERE: &str = "macbook-air";
    const THERE: &str = SecondDevice::NAME;

    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.vapor_ok(&format!("config set deviceId {HERE}"))?;
    ctx.vapor_ok("config set trash.enabled false")?;
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.guest
        .sh_ok(&format!("git init --quiet -b main ~/{LOCAL_ROOT}/app"))?;
    let first = commit_in(ctx, LOCAL_ROOT, "readme.txt", "Start")?;
    let second = SecondDevice::start(ctx)?;
    wait_until(
        STATUS_TIMEOUT,
        "the repository on the second device",
        || {
            main_is_at(ctx, SecondDevice::FILES, &first)
                && git_in(ctx, SecondDevice::FILES, "status --short").is_ok()
        },
    )?;

    ctx.vapor_ok("pause")?;
    wait_profile_state(ctx, DEFAULT, "paused")?;
    let here = commit_in(ctx, LOCAL_ROOT, "login.txt", "Fix the login")?;
    ctx.guest
        .sh_ok(&format!("echo draft > ~/{LOCAL_ROOT}/app/notes.txt"))?;
    git_in(ctx, LOCAL_ROOT, "add notes.txt")?;
    let there = commit_in(ctx, SecondDevice::FILES, "page.txt", "Add the new page")?;
    wait_until(STATUS_TIMEOUT, "the new commit in the cloud folder", || {
        main_is_at(ctx, CLOUD_ROOT, &there)
    })?;
    ctx.vapor_ok("resume")?;
    ctx.vapor_ok("reconcile")?;

    let question = wait_question(ctx, DEFAULT, KIND_REPOSITORY)?;
    open_decisions(ctx)?;
    wait_row(ctx, &question)?;
    let title = ctx
        .copy
        .get("question_repository_format")?
        .replace("%@", "app");
    ctx.app().wait_says(&title, Some(MAIN_WINDOW))?;
    for (device, subject) in [(HERE, "Fix the login"), (THERE, "Add the new page")] {
        ctx.app().wait(
            &format!("{}.{device}", part("commit", &question)),
            Some(MAIN_WINDOW),
            READ_TIMEOUT,
            &format!("the card of {device} to say \"{subject}\""),
            |node| node.text() == subject,
        )?;
    }
    ctx.shot("both-devices")?;
    click(ctx, &part("copy-merge", &question))?;
    let command = format!("git merge {THERE}/main");
    wait_until(APPEAR_TIMEOUT, "the command on the clipboard", || {
        ctx.guest.sh_ok("pbpaste").is_ok_and(|read| read == command)
    })?;

    expect_loss(&question, THERE, "permanent")?;
    click_answer(ctx, &question, THERE)?;
    wait_confirmation(ctx, &question, THERE)?;
    let staged = ctx.copy.get("loss_staged_mac")?;
    ctx.app()
        .wait_for(&format!("value~={staged}"), Some(CONFIRMATION))?;
    ctx.shot("confirmation")?;
    let label = shown_label(option(&question, THERE)?)?;
    close_confirmation(ctx, CONFIRM_ANSWER, &label)?;
    wait_message(ctx, "decisions_empty_title")?;
    ctx.shot("answered")?;
    second.stop(ctx)?;

    wait_until(STATUS_TIMEOUT, "the state of the second device", || {
        main_is_at(ctx, LOCAL_ROOT, &there)
    })?;
    let named = git_in(ctx, LOCAL_ROOT, &format!("for-each-ref --contains {here}"))?;
    ensure!(
        named.contains(&format!("refs/remotes/{HERE}/main")),
        "no ref leads to the commit of this Mac: {named}"
    );
    let staged = git_in(ctx, LOCAL_ROOT, "diff --cached --name-only")?;
    ensure!(staged.is_empty(), "still staged: {staged}");
    let draft = ctx
        .guest
        .sh_ok(&format!("cat ~/{LOCAL_ROOT}/app/notes.txt"))?;
    ensure!(draft == "draft\n", "the staged file changed: {draft}");
    git_in(ctx, LOCAL_ROOT, "fsck").map(drop)
}

fn names_that_cannot_sync(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.guest.sh_ok(&format!(
        "cd ~/{CLOUD_ROOT} && mkdir Plans Invoices \
         && for n in 'Garden 3\\4.pdf' 'Kitchen 1\\2.pdf' 'Roof\\Walls.key'; do \
              printf '%s' \"$n\" > \"Plans/$n\"; done \
         && for n in $(seq 1 {MANY_NAMES}); do echo $n > \"Invoices/Invoice 2026\\\\$n.pdf\"; done"
    ))?;
    ctx.vapor_ok("reconcile")?;
    let few = wait_names_of(ctx, 2, "/Plans")?;
    open_decisions(ctx)?;
    wait_row(ctx, &few)?;
    wait_words(ctx, &few, "question_names_rename_cloud")?;
    ctx.shot("three-names")?;
    click_answer(ctx, &few, OPTION_RENAME)?;

    let many = wait_names_of(ctx, 1, "/Invoices")?;
    wait_row(ctx, &many)?;
    let more = part("more-names", &many);
    let rest = MANY_NAMES - SHOWN_NAMES;
    ctx.app().wait(
        &more,
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        "the card to say how many more names there are",
        |node| node.text() == format!("and {rest} more"),
    )?;
    // In the window at its first size nobody has to scroll to the answers. The card
    // moves up when the one above it goes.
    for option in [OPTION_SKIP, OPTION_RENAME] {
        let answer = format!("{}.{option}", part("option", &many));
        wait_until(READ_TIMEOUT, "the answers inside the window", || {
            is_whole_inside(ctx, &answer).is_ok()
        })?;
    }
    ctx.shot("forty-names")?;
    click_answer(ctx, &many, OPTION_RENAME)?;
    wait_message(ctx, "decisions_empty_title")?;
    wait_until(STATUS_TIMEOUT, "both sides to have the new names", || {
        ctx.guest.succeeds(&format!(
            "for root in ~/{LOCAL_ROOT} ~/{CLOUD_ROOT}; do \
               test \"$(ls $root/Invoices | wc -l | tr -d ' ')\" = {MANY_NAMES} \
                 && test \"$(cat \"$root/Invoices/Invoice 2026-7.pdf\")\" = 7 \
                 && test \"$(cat \"$root/Plans/Garden 3-4.pdf\")\" = 'Garden 3\\4.pdf' || exit 1; \
             done"
        ))
    })?;

    ctx.guest.sh_ok(&format!(
        "echo 'as it is' > ~/{LOCAL_ROOT}/Plans/'April\\May.pdf'"
    ))?;
    ctx.vapor_ok("reconcile")?;
    let here = wait_names_of(ctx, 1, "/Plans")?;
    wait_row(ctx, &here)?;
    wait_words(ctx, &here, "question_names_rename_mac_one")?;
    ctx.shot("a-name-on-this-mac")?;
    click_answer(ctx, &here, OPTION_SKIP)?;
    wait_message(ctx, "decisions_empty_title")?;
    ctx.guest
        .sh_ok(&format!("test -f ~/{LOCAL_ROOT}/Plans/'April\\May.pdf'"))
        .map(drop)
}

fn answers_in_the_smallest_window(ctx: &mut Ctx) -> Result<(), Failure> {
    let question = open_a_type_mismatch(ctx)?;
    let size = window_size(ctx)?;
    // Smaller than any window: the main window takes its smallest size.
    let resized = ctx.app().resize_window(MAIN_WINDOW, [1, 1]);
    let shown = resized
        .and_then(|_| everything_is_inside(ctx, &question))
        .and_then(|()| three_versions_are_inside(ctx));
    let shot = ctx.shot("the-smallest-window");
    // The next scenario in this guest gets the window as it was, also
    // after a failure.
    let restored = resize_and_save(ctx, size);
    shown.and(shot).and(restored)
}

/// The id of a device that no line of the smallest window can hold.
const LONG_DEVICE: &str = "the-macbook-of-the-whole-family-in-the-living-room-on-the-first-floor";

fn three_versions_are_inside(ctx: &Ctx) -> Result<(), Failure> {
    make_conflicts(ctx, &["trip.txt"])?;
    let copy = format!("trip~conflict-{LONG_DEVICE}-1750000000456.txt");
    ctx.guest.sh_ok(&format!(
        "echo 'from another device' > ~/{LOCAL_ROOT}/{copy}"
    ))?;
    ctx.vapor_ok("reconcile")?;
    let question = wait_for(
        STATUS_TIMEOUT,
        "the question to have the version of the other device",
        || {
            let open = wait_question(ctx, DEFAULT, CONFLICT).ok()?;
            option(&open, &copy).is_ok().then_some(open)
        },
    )?;
    wait_row(ctx, &question)?;
    everything_is_inside(ctx, &question)
}
