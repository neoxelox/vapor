//! A long sync: Home and the window of the menu bar item say how far it is,
//! also while a question waits, and nothing in that window moves under the
//! pointer.

use std::time::Duration;

use vapor_e2e::wait::{hold_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;

use crate::scenario::{
    CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, MAIN_WINDOW, MENU, MENU_QUIT, MENU_STATE_ACTION,
    MENU_STATUS, OVERVIEW_ACTION, OVERVIEW_STATUS, PAGE_TITLE, PROCESS_TIMEOUT, READ_TIMEOUT,
    STATUS_TIMEOUT, Scenario, Start,
};
use crate::scenarios::decisions::{make_conflicts, resize_and_save, window_size};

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
            id: "V205",
            name: "the-menu-keeps-its-place",
            proves: "the window of the menu bar item, opened when a sync begins, has its full height from the start: no button moves while the last files come into its list",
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
    ctx.guest
        .sh_ok(&format!(
            "mkdir -p ~/{LOCAL_ROOT}/photos && for n in $(seq 1 {FILES}); do \
             head -c {FILE_MEGABYTES}000000 /dev/urandom > ~/{LOCAL_ROOT}/photos/photo-$n.jpg; done"
        ))
        .map(drop)
}

fn synced(ctx: &Ctx) -> usize {
    ctx.guest
        .sh_ok(&format!(
            "ls ~/{CLOUD_ROOT}/photos 2>/dev/null | grep -c '^photo-.*jpg$' || true"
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

fn the_menu_keeps_its_place(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.restart_daemon_on_neutral_inputs()?;
    start_a_long_sync(ctx)?;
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
    let (first, mut moved) = (synced(ctx), None);
    let held = hold_for(
        Duration::from_secs(20),
        "each button of the window to keep its place",
        || {
            moved = place(ctx).ok().filter(|now| *now != last);
            moved.is_none()
        },
    );
    held.map_err(|failure| {
        Failure::new(format!(
            "{failure}; Quit was at {last:?} and is at {moved:?}"
        ))
    })?;
    let now = synced(ctx);
    ensure!(
        now > first + 4,
        "only {} files came while the window was open",
        now - first
    );
    ctx.shot("four-files-later")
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
