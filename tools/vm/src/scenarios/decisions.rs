//! The Decisions pane: a question of the selected profile as a row, its
//! answers as buttons, and what the app and the daemon do after a click.
//! Each question is one that the daemon asks about the two sync folders
//! of the guest, and each expected text is the CLI's own.

use serde_json::Value;

use vapor_e2e::wait::{wait_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::decision::{KIND_TYPE_MISMATCH, OPTION_KEEP_BOTH};
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;

use crate::scenario::{
    CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, NOTICE_ACTION_FAILURE, NOTICE_DECISIONS,
    PROCESS_TIMEOUT, READ_TIMEOUT, STATUS_TIMEOUT, Scenario, Start,
};
use crate::scenarios::window::{
    HOME, WORK, add_two_profiles, choose_profile, profile_state, wait_profile_state, wait_switcher,
};
use crate::ui::{self, APPEAR_TIMEOUT, Node};

const SIDEBAR_DECISIONS: &str = "id=sidebar.decisions";
const SWITCHER: &str = "id=sidebar.profile-switcher";
/// What the pane says when it has no question to show.
const MESSAGE: &str = "id=decisions.message";
const TRY_AGAIN: &str = "id=decisions.try-again";
const SHOW_DECISIONS: &str = "id=notice.show-decisions";
/// The confirmation, which macOS puts over the window.
const CONFIRMATION: &str = "role=AXSheet";
const CONFIRM_ANSWER: &str = "id=decisions.confirm-answer";
const CANCEL_ANSWER: &str = "id=decisions.cancel-answer";

/// The one profile of a guest that starts with one.
pub(super) const DEFAULT: &str = DEFAULT_PROFILE_ID;

const CONFLICT: &str = "conflict";
pub(super) const ONE_WAY_MODE: &str = "one-way-mode";

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V76",
            name: "conflict-answer",
            proves: "a file with an accent in its name that changed on both sides is a row of the Decisions pane, the button of one version keeps that version on both sides, the row goes, and the profile syncs on",
            guest: GuestKind::Shared(Start::Profile),
            run: conflict_answer,
        },
        Scenario {
            id: "V77",
            name: "decisions-count",
            proves: "the sidebar counts the questions of the profile, one less right after an answer, and shows no count when none is left",
            guest: GuestKind::Shared(Start::Profile),
            run: decisions_count,
        },
        Scenario {
            id: "V78",
            name: "one-way-confirmation",
            proves: "a one-way mode starts from the pane only after its confirmation, which shows the warning of the CLI; a cancel runs nothing and the profile stays held with its files",
            guest: GuestKind::Shared(Start::Profile),
            run: one_way_confirmation,
        },
        Scenario {
            id: "V79",
            name: "decisions-of-one-profile",
            proves: "the pane follows the selected profile: with two profiles the pane and the count show the questions of the selected one only, and with no profile, or with one that is switched off, the pane says so",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: decisions_of_one_profile,
        },
        Scenario {
            id: "V80",
            name: "conflict-in-finder",
            proves: "Reveal in Finder at a conflict opens the folder of its files",
            guest: GuestKind::Shared(Start::Profile),
            run: conflict_in_finder,
        },
        Scenario {
            id: "V81",
            name: "notice-leads-to-decisions",
            proves: "the notice about a waiting question opens the Decisions pane on the profile that has it",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: notice_leads_to_decisions,
        },
        Scenario {
            id: "V82",
            name: "questions-not-read",
            proves: "for a profile whose records do not open, and for a vapor.json that cannot be read, the pane says that the questions could not be read, never that there is none, with the reason of the CLI for the file, and Try Again reads them once they can be",
            guest: GuestKind::Shared(Start::Profile),
            run: questions_not_read,
        },
        Scenario {
            id: "V83",
            name: "refused-answer",
            proves: "an answer about files that changed after the question is refused with the reason at its row and moves nothing, the row shows the versions there are now, the reason goes with a question that closes by itself, the next answer about the new versions works, an answer that loses more than the pane shows is refused and asks first from then on, and the reason of an answer whose question is gone shows in a window that keeps its size, all with the daemon stopped",
            guest: GuestKind::Shared(Start::Profile),
            run: refused_answer,
        },
        Scenario {
            id: "V157",
            name: "type-mismatch-answers",
            proves: "a name that is a folder on this Mac and a file in the cloud asks in the Decisions pane; each of its three answers, which are among the longest that the daemon has, is a button with the words of the CLI and is whole inside the window; Keep Both brings the file down and keeps the folder under a conflict name",
            guest: GuestKind::Shared(Start::Profile),
            run: type_mismatch_answers,
        },
        Scenario {
            id: "V164",
            name: "answers-in-the-smallest-window",
            proves: "in the smallest main window each of three answers, one of them among the longest that the daemon has, shows its whole text: an answer with less width than its one line needs takes more lines, and stays inside the window",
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
fn wait_questions(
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
fn part(name: &str, question: &Value) -> String {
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

// -- The pane ---------------------------------------------------------

fn open_decisions(ctx: &Ctx) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.app()
        .click(SIDEBAR_DECISIONS, Some(MAIN_WINDOW))
        .map(drop)
}

/// The row shows the question in the words of the CLI.
pub fn wait_row(ctx: &Ctx, question: &Value) -> Result<(), Failure> {
    let text = field(question, "question")?;
    ctx.app()
        .wait(
            &part("question", question),
            Some(MAIN_WINDOW),
            READ_TIMEOUT,
            &format!("the pane to ask \"{text}\""),
            |node| node.text() == text,
        )
        .map(drop)
}

fn wait_message(ctx: &Ctx, key: &str) -> Result<(), Failure> {
    ctx.wait_text(MESSAGE, Some(MAIN_WINDOW), key, READ_TIMEOUT)
        .map(drop)
}

/// Waits until the sidebar counts `count` questions. The value of an
/// item is its count, and its name when it has none.
fn wait_count(ctx: &Ctx, count: usize) -> Result<Node, Failure> {
    let expected = match count {
        0 => ctx.copy.get("nav_decisions")?.to_string(),
        count => count.to_string(),
    };
    ctx.app().wait(
        SIDEBAR_DECISIONS,
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        &format!("the sidebar to count {count} question(s)"),
        |node| node.text() == expected,
    )
}

/// Clicks one answer of a question.
fn click_answer(ctx: &Ctx, question: &Value, key: &str) -> Result<(), Failure> {
    let button = format!("{}.{key}", part("option", question));
    ctx.app().click(&button, Some(MAIN_WINDOW)).map(drop)
}

/// Waits for the confirmation, which names the answer and shows the
/// question again.
fn wait_confirmation(ctx: &Ctx, question: &Value, key: &str) -> Result<(), Failure> {
    let title = format!("{}?", field(option(question, key)?, "label")?);
    for text in [title.as_str(), field(question, "question")?] {
        ctx.app()
            .wait_for(&format!("value~={text}"), Some(CONFIRMATION))?;
    }
    Ok(())
}

/// Clicks a button of the confirmation, which then goes away. A button
/// of an alert has its text as the description.
fn close_confirmation(ctx: &Ctx, button: &str, text: &str) -> Result<(), Failure> {
    ctx.app().wait(
        button,
        Some(CONFIRMATION),
        APPEAR_TIMEOUT,
        &format!("the confirmation to have the button \"{text}\""),
        |node| node.desc.as_deref() == Some(text),
    )?;
    ctx.app().click(button, Some(CONFIRMATION))?;
    ctx.app().wait_gone(CONFIRMATION, None)
}

/// The width and the height of the main window.
fn window_size(ctx: &Ctx) -> Result<[i64; 2], Failure> {
    match ctx.app().wait_for(MAIN_WINDOW, None)?.frame {
        Some([_, _, width, height]) => Ok([width, height]),
        None => Err(Failure::new("the main window has no size")),
    }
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
/// keep the row on the screen.
fn answer(ctx: &Ctx, question: &Value, key: &str) -> Result<(), Failure> {
    expect_loss(question, key, "trash")?;
    click_answer(ctx, question, key)?;
    // The app lists the questions again by itself: a wait for the next
    // read of the 30-second timer would take longer.
    ctx.app()
        .wait_gone(&part("question", question), Some(MAIN_WINDOW))
}

/// How the switcher names the second profile while a question holds it.
/// macOS joins the name and the mark.
fn home_with_a_question(ctx: &Ctx) -> Result<String, Failure> {
    let mark = ctx.copy.get("sync_state_needs_you_label")?;
    Ok(format!("{}, {mark}", HOME.1))
}

/// Waits until the window knows the two profiles, which the CLI added
/// with the app open.
fn wait_profiles(ctx: &Ctx) -> Result<(), Failure> {
    let marked = home_with_a_question(ctx)?;
    ctx.app()
        .wait(
            SWITCHER,
            Some(MAIN_WINDOW),
            STATUS_TIMEOUT,
            "the switcher to name a profile",
            |node| [WORK.1, HOME.1, &marked].contains(&node.text()),
        )
        .map(drop)
}

/// Selects a profile in the switcher.
fn select_profile(ctx: &Ctx, profile: (&str, &str)) -> Result<(), Failure> {
    ctx.app().open_menu(SWITCHER)?;
    choose_profile(ctx, profile)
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
    ctx.shot("a-conflict")?;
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

fn decisions_count(ctx: &mut Ctx) -> Result<(), Failure> {
    let open = make_conflicts(ctx, &["budget.txt", "plan.txt"])?;
    open_decisions(ctx)?;
    for question in &open {
        wait_row(ctx, question)?;
    }
    wait_count(ctx, 2)?;
    ctx.shot("two-questions")?;
    for (question, left) in open.iter().zip([1, 0]) {
        answer(ctx, question, file_of(question)?)?;
        wait_count(ctx, left)?;
    }
    ctx.shot("no-question")
}

fn one_way_confirmation(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_profile_state(ctx, DEFAULT, "running")?;
    ctx.vapor_ok("config set syncMode pull-only")?;
    let question = wait_question(ctx, DEFAULT, ONE_WAY_MODE)?;
    expect_loss(&question, "enable", "permanent")?;
    wait_profile_state(ctx, DEFAULT, "error")?;
    // What the mirror removes, and what it brings.
    ctx.guest.sh_ok(&format!(
        "echo mine > ~/{LOCAL_ROOT}/only-here.txt && echo theirs > ~/{CLOUD_ROOT}/only-there.txt"
    ))?;

    open_decisions(ctx)?;
    wait_row(ctx, &question)?;
    ctx.shot("the-question")?;
    click_answer(ctx, &question, "enable")?;
    wait_confirmation(ctx, &question, "enable")?;
    ctx.shot("the-confirmation")?;
    let cancel = ctx.copy.get("decisions_cancel")?.to_string();
    close_confirmation(ctx, CANCEL_ANSWER, &cancel)?;

    ensure!(
        wait_question(ctx, DEFAULT, ONE_WAY_MODE)?["id"] == question["id"],
        "a cancelled answer closed the question"
    );
    ensure!(
        profile_state(ctx, DEFAULT).as_deref() == Some("error"),
        "a cancelled answer started the profile"
    );
    ensure!(
        ctx.guest.succeeds(&format!(
            "test -f ~/{LOCAL_ROOT}/only-here.txt && test ! -e ~/{LOCAL_ROOT}/only-there.txt"
        )),
        "a cancelled answer changed the local folder"
    );
    wait_row(ctx, &question)?;
    ctx.shot("cancelled")?;

    click_answer(ctx, &question, "enable")?;
    wait_confirmation(ctx, &question, "enable")?;
    let enable = field(option(&question, "enable")?, "label")?;
    close_confirmation(ctx, CONFIRM_ANSWER, enable)?;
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

fn decisions_of_one_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    open_decisions(ctx)?;
    wait_message(ctx, "profile_switcher_empty")?;
    ctx.shot("no-profile")?;

    let question = two_profiles_with_a_question_of_home(ctx)?;
    let marked = home_with_a_question(ctx)?;
    wait_profiles(ctx)?;
    select_profile(ctx, WORK)?;
    wait_message(ctx, "decisions_empty_title")?;
    wait_count(ctx, 0)?;
    ctx.shot("work-has-none")?;

    select_profile(ctx, (HOME.0, &marked))?;
    wait_row(ctx, &question)?;
    wait_count(ctx, 1)?;
    ctx.shot("home-has-one")?;

    select_profile(ctx, WORK)?;
    ctx.app()
        .wait_gone(&part("question", &question), Some(MAIN_WINDOW))?;
    wait_message(ctx, "decisions_empty_title")?;

    select_profile(ctx, (HOME.0, &marked))?;
    wait_row(ctx, &question)?;
    ctx.vapor_ok(&format!("profiles disable {}", HOME.0))?;
    ctx.wait_text(
        MESSAGE,
        Some(MAIN_WINDOW),
        "decisions_profile_off_title",
        STATUS_TIMEOUT,
    )?;
    wait_count(ctx, 0)?;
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
    ctx.app()
        .click(&part("reveal", &question), Some(MAIN_WINDOW))?;
    wait_until(
        APPEAR_TIMEOUT,
        &format!("Finder to open a window on `{folder}`"),
        || is_open(ctx),
    )?;
    ctx.shot("in-finder")
}

fn notice_leads_to_decisions(ctx: &mut Ctx) -> Result<(), Failure> {
    let question = two_profiles_with_a_question_of_home(ctx)?;
    ctx.open_main_window()?;
    wait_profiles(ctx)?;
    select_profile(ctx, WORK)?;
    ctx.wait_text(
        NOTICE_DECISIONS,
        Some(MAIN_WINDOW),
        "attention_decision_one",
        STATUS_TIMEOUT,
    )?;
    ctx.shot("the-notice")?;
    ctx.app().click(SHOW_DECISIONS, Some(MAIN_WINDOW))?;
    wait_row(ctx, &question)?;
    wait_switcher(ctx, &home_with_a_question(ctx)?)?;
    ctx.shot("the-pane")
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
    wait_profile_state(ctx, DEFAULT, "running")?;
    stop_daemon(ctx)?;
    // The CLI gives the file its mode back, so only another content
    // keeps the records from opening.
    ctx.guest.sh_ok(&format!(
        "mv {RECORDS} {RECORDS}.good && echo damaged > {RECORDS}"
    ))?;

    open_decisions(ctx)?;
    wait_message(ctx, "decisions_unreadable_title")?;
    ctx.shot("not-read")?;

    ctx.guest.sh_ok(&format!("mv {RECORDS}.good {RECORDS}"))?;
    ctx.app().click(TRY_AGAIN, Some(MAIN_WINDOW))?;
    wait_message(ctx, "decisions_empty_title")?;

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
    ctx.app().wait_for(
        &format!("value={}", field(&refusal, "message")?),
        Some(MAIN_WINDOW),
    )?;
    ctx.shot("broken-configuration")?;

    ctx.guest
        .sh_ok(&format!("mv {CONFIGURATION}.good {CONFIGURATION}"))?;
    ctx.app().click(TRY_AGAIN, Some(MAIN_WINDOW))?;
    wait_message(ctx, "decisions_empty_title")
}

/// Changes a file after the question about it and answers, which the
/// CLI refuses: the row says why and no file moves.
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
    wait_row(ctx, question)?;
    // The pane shows the question as it is now, and an answer is about
    // what the pane shows.
    let size = ctx
        .guest
        .sh_ok(&format!("stat -f %z ~/{LOCAL_ROOT}/{file}"))?;
    ctx.app().wait_for(
        &format!("value~={file}, {} bytes", size.trim()),
        Some(MAIN_WINDOW),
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
    // The pane has the order of the CLI, and the third row is below the
    // edge of the window. Each step closes the first row, so the next
    // one is in sight.
    let (first, second) = (&open[0], &open[1]);
    stop_daemon(ctx)?;
    open_decisions(ctx)?;
    wait_row(ctx, first)?;

    refuse(ctx, first)?;
    ctx.shot("refused")?;
    remove_copies(ctx, first)?;
    let row = part("question", first);
    wait_until(
        STATUS_TIMEOUT,
        "the row of a question that closed to go away",
        || ctx.app().lacks(&row, Some(MAIN_WINDOW)),
    )?;
    // The reason says nothing about the rows that are left.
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

/// Answers a question that loses more than the pane shows: the trash
/// went off after the pane read the list. No file changed, so only the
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
    // the pane still has the list of that moment.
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
    let asks_first = ctx
        .copy
        .get("decisions_confirm_option_format")?
        .replace("%@", field(option(&now, file)?, "label")?);
    ctx.app().wait(
        &format!("{}.{file}", part("option", &now)),
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        &format!("the button to say \"{asks_first}\""),
        |node| node.text() == asks_first,
    )?;
    ctx.shot("loses-more-now")?;
    Ok(now)
}

/// Confirms an answer whose question closed while the confirmation was
/// open. With no row left, the reason is a text above the list.
fn refuse_with_no_row(ctx: &mut Ctx, question: &Value) -> Result<(), Failure> {
    let file = file_of(question)?;
    let size = window_size(ctx)?;
    click_answer(ctx, question, file)?;
    wait_confirmation(ctx, question, file)?;
    remove_copies(ctx, question)?;
    let keep = field(option(question, file)?, "label")?;
    close_confirmation(ctx, CONFIRM_ANSWER, keep)?;
    wait_message(ctx, "decisions_empty_title")?;
    ctx.wait_text(
        NOTICE_ACTION_FAILURE,
        Some(MAIN_WINDOW),
        "failure_reason_question_closed",
        READ_TIMEOUT,
    )?;
    ctx.shot("refused-with-no-row")?;
    let with_the_reason = window_size(ctx)?;
    ensure!(
        with_the_reason == size,
        "the reason changed the size of the window from {size:?} to {with_the_reason:?}"
    );
    Ok(())
}

/// The name that is a folder on this Mac and a file in the cloud folder.
const MISMATCHED: &str = "plans";

/// Opens the Decisions pane at a question whose answers are among the
/// longest that the daemon has.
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

/// The label and the size of the button of each answer to a type
/// mismatch. Each one has the words of the CLI and is inside the window.
fn answer_sizes(ctx: &Ctx, question: &Value) -> Result<Vec<(String, [i64; 2])>, Failure> {
    let options = question["options"].as_array().cloned().unwrap_or_default();
    ensure!(
        options.len() == 3,
        "the question must have three answers: {question}"
    );
    let window = ctx.app().wait_for(MAIN_WINDOW, None)?.area()?;
    let mut sizes = Vec::new();
    for option in &options {
        let (key, label) = (field(option, "key")?, field(option, "label")?);
        let button = ctx.app().wait(
            &format!("{}.{key}", part("option", question)),
            Some(MAIN_WINDOW),
            READ_TIMEOUT,
            &format!("the button to say \"{label}\""),
            |node| node.is_on_screen() && node.text() == label,
        )?;
        let answer = button.area()?;
        ensure!(
            (0..2).all(|side| {
                answer[side] >= window[side]
                    && answer[side] + answer[side + 2] <= window[side] + window[side + 2]
            }),
            "the answer \"{label}\" runs out of the window: {answer:?} in {window:?}"
        );
        sizes.push((label.to_string(), [answer[2], answer[3]]));
    }
    Ok(sizes)
}

fn type_mismatch_answers(ctx: &mut Ctx) -> Result<(), Failure> {
    let question = open_a_type_mismatch(ctx)?;
    answer_sizes(ctx, &question)?;
    ctx.shot("the-longest-answers")?;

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

fn answers_in_the_smallest_window(ctx: &mut Ctx) -> Result<(), Failure> {
    let question = open_a_type_mismatch(ctx)?;
    let in_one_line = answer_sizes(ctx, &question)?;
    let size = window_size(ctx)?;

    // Smaller than any window: the main window takes its smallest size.
    let resized = ctx.app().resize_window(MAIN_WINDOW, [1, 1]);
    let shown = resized.and_then(|_| answers_show_their_whole_text(ctx, &question, &in_one_line));
    let shot = ctx.shot("the-smallest-window");
    // The next scenario in this guest gets the window as it was, also
    // after a failure.
    let restored = ctx.app().resize_window(MAIN_WINDOW, size);
    shown.and(shot).and(restored.map(drop))
}

/// Fails for an answer that got narrower than its one line and did not
/// get higher. Its text proves nothing: macOS gives the whole text of a
/// button also when the button shows a part of it.
fn answers_show_their_whole_text(
    ctx: &mut Ctx,
    question: &Value,
    in_one_line: &[(String, [i64; 2])],
) -> Result<(), Failure> {
    let longest = in_one_line.iter().map(|(_, [width, _])| *width).max();
    ctx.app().wait(
        &format!("{}.{OPTION_KEEP_BOTH}", part("option", question)),
        Some(MAIN_WINDOW),
        APPEAR_TIMEOUT,
        "the longest answer to have less width than its one line needs",
        |node| node.is_on_screen() && node.frame.map(|[_, _, width, _]| width) < longest,
    )?;
    let narrowed = answer_sizes(ctx, question)?;
    let window = window_size(ctx)?;
    ctx.note(format!(
        "window {window:?}: {narrowed:?}; in one line: {in_one_line:?}"
    ));
    for ((label, [full, line]), (_, [width, height])) in in_one_line.iter().zip(&narrowed) {
        let lines = (full + width - 1) / width;
        // Each further line adds more than half of a button of one line.
        ensure!(
            *height >= line + (lines - 1) * line / 2,
            "the answer \"{label}\" is cut: it needs {full} points in one line, and has \
             {width} and a height of {height}"
        );
    }
    Ok(())
}
