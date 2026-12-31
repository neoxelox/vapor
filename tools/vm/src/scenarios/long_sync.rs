//! A long sync: Home and the window of the menu bar item say how far it is,
//! also while a question waits, and nothing in that window moves under the
//! pointer.

use std::ops::RangeInclusive;
use std::time::Duration;

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::config::{KEY_IDLE_BOOST, KEY_RESOURCE_LIMITS};
use vapor_shared::constants::decision;
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;

use crate::scenario::{
    CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, MENU, MENU_QUIT, MENU_STATE_ACTION,
    MENU_STATUS, OVERVIEW_ACTION, OVERVIEW_PAUSE, OVERVIEW_STATUS, OVERVIEW_STATUS_DETAIL,
    PAGE_TITLE, PROCESS_TIMEOUT, READ_TIMEOUT, STATUS_TIMEOUT, Scenario, Start,
};
use crate::scenarios::decisions::{make_conflicts, resize_and_save, wait_question, window_size};
use crate::scenarios::places::wait_theme;
use crate::scenarios::window::wait_profile_state;
use crate::ui;

const PROGRESS: &str = "id=overview.progress";
const WAITING: &str = "id=overview.waiting";
const MENU_WAITING: &str = "id=menu.waiting";

/// A daemon on neutral inputs moves 3.1 MB each second, so these files take
/// more than a minute: after the first one the daemon knows the time left.
const FILES: usize = 80;
const FILE_MEGABYTES: usize = 3;

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V204",
            name: "a-question-next-to-a-sync",
            proves: "while 80 files sync and two questions wait, Home and the window of the menu bar item say how many files are done and of how many, with a bar, and next to it that there are 2 questions, with a button that opens Review; all of it is inside the smallest window too; with the files there, the question has the large words again",
            guest: GuestKind::Shared(Start::Profile),
            run: a_question_next_to_a_sync,
        },
        Scenario {
            id: "V197",
            name: "a-first-sync-at-full-speed",
            proves: "while a first sync runs, Home and the window of the menu bar item say that it runs at full speed, also in the smallest window, in both themes, and with a question open; the status counts the bytes of all files that wait; a paused profile and one whose first sync is over do not say it",
            guest: GuestKind::Shared(Start::Profile),
            run: a_first_sync,
        },
        Scenario {
            id: "V205",
            name: "the-menu-keeps-its-place",
            proves: "the window of the menu bar item, opened when a sync begins, has its full height from the start: no button moves when the bar comes, while the last files come into its list, and when the sync ends",
            guest: GuestKind::Shared(Start::Profile),
            run: the_menu_keeps_its_place,
        },
        Scenario {
            id: "V207",
            name: "a-full-disk-says-so",
            proves: "when the disk of the cloud folder is full in the middle of a sync, Home and the window of the menu bar item keep the numbers and say under them that the disk is full, with a button that opens Help",
            guest: GuestKind::Shared(Start::Profile),
            run: a_full_disk,
        },
    ]
}

fn start_a_long_sync(ctx: &Ctx) -> Result<(), Failure> {
    add_photos(ctx, 1..=FILES)
}

fn add_photos(ctx: &Ctx, numbers: RangeInclusive<usize>) -> Result<(), Failure> {
    let (first, last) = numbers.into_inner();
    ctx.guest
        .sh_ok(&format!(
            "mkdir -p ~/{LOCAL_ROOT}/photos && for n in $(seq {first} {last}); do \
             head -c {FILE_MEGABYTES}000000 /dev/urandom > ~/{LOCAL_ROOT}/photos/photo-$n.jpg; done"
        ))
        .map(drop)
}

/// Lets the daemon take the whole link, so that a long sync ends soon.
fn hurry(ctx: &Ctx) -> Result<(), Failure> {
    ctx.vapor_ok(&format!(
        "config set {KEY_IDLE_BOOST} '{{\"bandwidthPercent\": 100}}'"
    ))
    .map(drop)
}

fn synced(ctx: &Ctx) -> usize {
    synced_to(ctx, CLOUD_ROOT)
}

fn synced_to(ctx: &Ctx, cloud: &str) -> usize {
    ctx.guest
        .sh_ok(&format!(
            "ls ~/{cloud}/photos 2>/dev/null | grep -c '^photo-.*jpg$' || true"
        ))
        .ok()
        .and_then(|count| count.trim().parse().ok())
        .unwrap_or(0)
}

/// The two numbers of a headline such as "12 of 80 files".
fn numbers(ctx: &Ctx, text: &str) -> Option<(usize, usize)> {
    let form = ctx.copy.get("round_title_format").ok()?;
    let [_, between, after] = form.split("%@").collect::<Vec<_>>()[..] else {
        return None;
    };
    let (done, rest) = text.split_once(between)?;
    let (files, _) = rest.split_once(after)?;
    Some((done.trim().parse().ok()?, files.trim().parse().ok()?))
}

/// The first file can be done before the daemon noticed the last one, so the
/// second number grows for a moment.
fn wait_numbers(ctx: &Ctx, more_than: usize) -> Result<(usize, usize), Failure> {
    let node = ctx.app().wait(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("Home to say that more than {more_than} of {FILES} files or more are done"),
        |node| {
            numbers(ctx, node.text())
                .is_some_and(|(done, files)| done > more_than && files >= FILES)
        },
    )?;
    numbers(ctx, node.text()).ok_or_else(|| Failure::new("the headline has no numbers"))
}

fn is_inside(ctx: &Ctx, selector: &str) -> Result<(), Failure> {
    let [left, top, wide, high] = ctx.app().wait_for(MAIN_WINDOW, None)?.area()?;
    let [x, y, width, height] = ctx.app().wait_for(selector, Some(MAIN_WINDOW))?.area()?;
    ensure!(
        x >= left && y >= top && x + width <= left + wide && y + height <= top + high,
        "`{selector}` is at {:?}, and the window at {:?}",
        [x, y, width, height],
        [left, top, wide, high]
    );
    Ok(())
}

fn a_question_next_to_a_sync(ctx: &mut Ctx) -> Result<(), Failure> {
    let window = Some(MAIN_WINDOW);
    make_conflicts(ctx, &["budget.txt", "plan.txt"])?;
    ctx.open_main_window()?;
    ctx.wait_text(
        OVERVIEW_ACTION,
        window,
        "menubar_show_question",
        READ_TIMEOUT,
    )?;
    start_a_long_sync(ctx)?;

    let (first, _) = wait_numbers(ctx, 0)?;
    let two = ctx.copy.get("questions_format")?.replace("%lld", "2");
    let questions = ctx
        .copy
        .get("waiting_questions_format")?
        .replace("%@", &two);
    ctx.app().wait(
        WAITING,
        window,
        READ_TIMEOUT,
        &format!("Home to say \"{questions}\" next to the numbers"),
        |node| node.text() == questions,
    )?;
    ctx.app().wait_for(PROGRESS, window)?;
    ctx.shot("home")?;
    let (second, files) = wait_numbers(ctx, first)?;
    ctx.note(format!(
        "Home said {first} and then {second} of {files} files"
    ));

    let size = window_size(ctx)?;
    let shown = ctx.app().resize_window(MAIN_WINDOW, [1, 1]).and_then(|_| {
        [OVERVIEW_STATUS, PROGRESS, WAITING, OVERVIEW_ACTION]
            .iter()
            .try_for_each(|part| is_inside(ctx, part))
    });
    let shot = ctx.shot("the-smallest-window");
    shown.and(shot).and(resize_and_save(ctx, size))?;

    ctx.open_menu()?;
    ctx.app().wait(
        MENU_STATUS,
        Some(MENU),
        READ_TIMEOUT,
        "the menu to say the numbers of the sync",
        |node| {
            node.desc
                .as_deref()
                .and_then(|text| numbers(ctx, text))
                .is_some_and(|(_, shown)| shown >= files)
        },
    )?;
    ctx.app().wait(
        MENU_WAITING,
        Some(MENU),
        READ_TIMEOUT,
        &format!("the menu to say \"{questions}\""),
        |node| node.text() == questions,
    )?;
    ctx.shot("menu")?;
    ensure!(
        synced(ctx) < FILES,
        "all files were there before the end of the look, so nothing is proved"
    );
    ctx.click_menu_item(MENU_STATE_ACTION)?;
    ctx.wait_page("nav_review")?;

    ctx.app().click(crate::scenario::SIDEBAR_OVERVIEW, window)?;
    wait_until(STATUS_TIMEOUT * 3, "all files to be there", || {
        synced(ctx) == FILES
    })?;
    // The daemon ends a sync after some seconds with nothing to do.
    let large = ctx.copy.get("headline_needs_you")?;
    ctx.app().wait(
        OVERVIEW_STATUS,
        window,
        STATUS_TIMEOUT,
        "Home to have the question in its large words",
        |node| node.text().starts_with(large),
    )?;
    ensure!(
        ctx.app().lacks(WAITING, window),
        "the line under the numbers stayed"
    );
    ctx.shot("after-the-sync")
}

/// A cloud folder that is not there yet: with it the profile begins a first
/// sync again.
const NEW_CLOUD_ROOT: &str = "VaporTest/new-cloud";

/// Waits until the line under the numbers says that the first sync runs at
/// full speed, or until it does not say so.
fn wait_full_speed(ctx: &Ctx, runs: bool) -> Result<(), Failure> {
    let words = ctx.copy.get("round_full_speed")?;
    let what = format!(
        "Home {} \"{words}\"",
        if runs { "to say" } else { "to stop saying" }
    );
    wait_until(READ_TIMEOUT, &what, || {
        let line = ctx.app().find(OVERVIEW_STATUS_DETAIL, Some(MAIN_WINDOW));
        line.is_ok_and(|line| line.is_some_and(|line| line.text().starts_with(words)) == runs)
    })
}

fn a_first_sync(ctx: &mut Ctx) -> Result<(), Failure> {
    let result = a_first_sync_steps(ctx);
    result.and(ui::set_dark(ctx.guest, false))
}

fn a_first_sync_steps(ctx: &mut Ctx) -> Result<(), Failure> {
    let window = Some(MAIN_WINDOW);
    wait_profile_state(ctx, DEFAULT_PROFILE_ID, "running")?;
    ctx.restart_daemon_on_neutral_inputs()?;
    // Full speed takes the ceiling of the idle boost. This one leaves
    // time to look.
    for (key, percent) in [(KEY_RESOURCE_LIMITS, 5), (KEY_IDLE_BOOST, 15)] {
        ctx.vapor_ok(&format!(
            "config set {key} '{{\"bandwidthPercent\": {percent}}}'"
        ))?;
    }
    ctx.vapor_ok("pause")?;
    wait_profile_state(ctx, DEFAULT_PROFILE_ID, "paused")?;
    start_a_long_sync(ctx)?;
    ctx.guest
        .sh_ok(&format!("echo 'first draft' > ~/{LOCAL_ROOT}/budget.txt"))?;
    ctx.vapor_ok(&format!(
        "profiles set {DEFAULT_PROFILE_ID} --cloud \"$HOME/{NEW_CLOUD_ROOT}\" --json"
    ))?;
    ctx.open_main_window()?;
    ctx.vapor_ok("resume")?;

    wait_full_speed(ctx, true)?;
    wait_numbers(ctx, 0)?;
    ctx.shot("home")?;
    ui::set_dark(ctx.guest, true)?;
    wait_theme(ctx, true)?;
    ctx.shot("home-dark")?;
    ui::set_dark(ctx.guest, false)?;
    wait_theme(ctx, false)?;
    ctx.open_menu()?;
    ctx.app().wait(
        MENU_STATUS,
        Some(MENU),
        READ_TIMEOUT,
        "the menu to say that the first sync runs at full speed",
        |node| node.label().to_lowercase().contains("full speed"),
    )?;
    ctx.shot("menu")?;
    ctx.close_menu()?;

    wait_until(PROCESS_TIMEOUT, "the small file to be there", || {
        ctx.guest
            .succeeds(&format!("test -f ~/{NEW_CLOUD_ROOT}/budget.txt"))
    })?;
    ctx.vapor_ok("pause")?;
    wait_profile_state(ctx, DEFAULT_PROFILE_ID, "paused")?;
    wait_full_speed(ctx, false)?;
    ctx.guest.sh_ok(&format!(
        "echo 'changed on this Mac' > ~/{LOCAL_ROOT}/budget.txt \
         && echo 'changed in the cloud folder' > ~/{NEW_CLOUD_ROOT}/budget.txt"
    ))?;
    ctx.vapor_ok("resume")?;
    ctx.vapor_ok("reconcile")?;
    wait_question(ctx, DEFAULT_PROFILE_ID, decision::KIND_CONFLICT)?;
    ctx.app().wait_for(WAITING, window)?;
    wait_full_speed(ctx, true)?;
    ctx.shot("with-a-question")?;

    let size = window_size(ctx)?;
    let shown = ctx.app().resize_window(MAIN_WINDOW, [1, 1]).and_then(|_| {
        [
            OVERVIEW_STATUS,
            OVERVIEW_STATUS_DETAIL,
            PROGRESS,
            OVERVIEW_PAUSE,
        ]
        .iter()
        .try_for_each(|part| is_inside(ctx, part))
    });
    let shot = ctx.shot("the-smallest-window");
    shown.and(shot).and(resize_and_save(ctx, size))?;

    // Files in the middle of their upload count with what they have left.
    let said = ctx
        .status()
        .and_then(|status| status["profiles"][0]["round"]["bytesLeft"].as_u64())
        .unwrap_or(0);
    let left = (FILES - synced_to(ctx, NEW_CLOUD_ROOT)) * FILE_MEGABYTES * 1_000_000;
    ensure!(
        said * 2 > left as u64,
        "the status says that {said} bytes are left, and the files that wait have {left}"
    );
    ensure!(
        synced_to(ctx, NEW_CLOUD_ROOT) < FILES,
        "all files were there before the end of the look, so nothing is proved"
    );

    hurry(ctx)?;
    wait_until(STATUS_TIMEOUT * 3, "all files to be there", || {
        synced_to(ctx, NEW_CLOUD_ROOT) == FILES
    })?;
    wait_full_speed(ctx, false)?;
    ctx.shot("after-the-sync")
}

/// So few files get no numbers and no bar in the window.
const FIRST_FILES: usize = 10;

fn the_menu_keeps_its_place(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.restart_daemon_on_neutral_inputs()?;
    add_photos(ctx, 1..=FIRST_FILES)?;
    wait_until(PROCESS_TIMEOUT, "the first file to be there", || {
        synced(ctx) > 0
    })?;
    ctx.open_menu()?;
    let place = |ctx: &Ctx| {
        ctx.app()
            .wait_for(MENU_QUIT, Some(MENU))
            .and_then(|button| button.area())
    };
    // The window comes in with a movement of its own.
    let mut last = place(ctx)?;
    wait_until(READ_TIMEOUT, "the window to stand still", || {
        let now = place(ctx).unwrap_or(last);
        std::mem::replace(&mut last, now) == now
    })?;
    ctx.shot("at-the-start")?;
    let has_numbers = |ctx: &Ctx| {
        ctx.app()
            .wait_for(MENU_STATUS, Some(MENU))
            .is_ok_and(|status| numbers(ctx, status.desc.as_deref().unwrap_or("")).is_some())
    };
    ensure!(
        !has_numbers(ctx),
        "the window has the numbers from the start, so this run proves nothing"
    );
    let holds = |ctx: &Ctx, seconds: u64| -> Result<(), Failure> {
        let mut moved = None;
        hold_for(
            Duration::from_secs(seconds),
            "each button of the window to keep its place",
            || {
                moved = place(ctx).ok().filter(|now| *now != last);
                moved.is_none()
            },
        )
        .map_err(|failure| {
            Failure::new(format!(
                "{failure}; Quit was at {last:?} and is at {moved:?}"
            ))
        })
    };
    let first = synced(ctx);
    add_photos(ctx, FIRST_FILES + 1..=FILES)?;
    // The bar comes with the numbers.
    wait_until(
        READ_TIMEOUT,
        "the window to say how many files are done",
        || has_numbers(ctx),
    )?;
    holds(ctx, 20)?;
    let now = synced(ctx);
    ensure!(
        now > first + 4,
        "only {} files came while the window was open",
        now - first
    );
    ctx.shot("four-files-later")?;

    hurry(ctx)?;
    wait_until(STATUS_TIMEOUT * 3, "all files to be there", || {
        synced(ctx) == FILES
    })?;
    wait_until(
        STATUS_TIMEOUT,
        "the window to say that the sync is over",
        || !has_numbers(ctx),
    )?;
    holds(ctx, 3)?;
    ctx.shot("after-the-sync")
}

/// The disk of the cloud folder in the scenario of a full disk.
const SMALL_DISK: &str = "VaporSmall";

fn a_full_disk(ctx: &mut Ctx) -> Result<(), Failure> {
    let outcome = a_full_disk_steps(ctx);
    // The reset before the next scenario does not know this disk.
    let detached = ctx.guest.sh_ok(&format!(
        "hdiutil detach -quiet -force /Volumes/{SMALL_DISK} 2>/dev/null; rm -f ~/{SMALL_DISK}.dmg"
    ));
    outcome.and(detached.map(drop))
}

fn a_full_disk_steps(ctx: &mut Ctx) -> Result<(), Failure> {
    let window = Some(MAIN_WINDOW);
    ctx.restart_daemon_on_neutral_inputs()?;
    ctx.guest.sh_ok(&format!(
        "hdiutil create -quiet -size 24m -fs HFS+ -volname {SMALL_DISK} ~/{SMALL_DISK}.dmg \
         && hdiutil attach -quiet -nobrowse -noautoopen ~/{SMALL_DISK}.dmg"
    ))?;
    ctx.vapor_ok(&format!(
        "profiles set {DEFAULT_PROFILE_ID} --cloud /Volumes/{SMALL_DISK}/Vapor --json"
    ))?;
    start_a_long_sync(ctx)?;
    ctx.open_main_window()?;
    let full = ctx.copy.get("headline_cloud_full")?;
    ctx.app().wait(
        WAITING,
        window,
        STATUS_TIMEOUT * 2,
        &format!("Home to say \"{full}\" under the numbers"),
        |node| node.text() == full,
    )?;
    let (done, files) = wait_numbers(ctx, 0)?;
    ensure!(
        done < files,
        "Home says {done} of {files} files on a disk that has no room for them"
    );
    ctx.app().wait_for(PROGRESS, window)?;
    ctx.shot("home")?;
    ctx.open_menu()?;
    ctx.app().wait(
        MENU_WAITING,
        Some(MENU),
        READ_TIMEOUT,
        "the menu to say it too",
        |node| node.text() == full,
    )?;
    ctx.shot("menu")?;
    ctx.click_menu_item(MENU_STATE_ACTION)?;
    ctx.wait_text(PAGE_TITLE, window, "settings_help", READ_TIMEOUT)?;
    ctx.shot("why")
}
