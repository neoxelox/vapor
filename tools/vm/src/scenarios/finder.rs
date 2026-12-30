//! What Finder offers for a file that Vapor moved to the trash of
//! macOS. The scenario reads Finder's menus through accessibility and
//! compares their text with what an English macOS shows.

use std::time::{SystemTime, UNIX_EPOCH};

use vapor_e2e::wait::wait_until;
use vapor_e2e::{Failure, ensure};

use crate::scenario::{
    CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, PROCESS_TIMEOUT, STATUS_TIMEOUT, Scenario, Start,
};
use crate::ui::{self, APPEAR_TIMEOUT, Node, Ui};

pub const FINDER: &str = "com.apple.finder";
const CONTENT: &str = "a file that Vapor moved to the trash";
/// The title of the Trash window.
const TRASH: &str = "Trash";
const MENU_BAR: &str = "role=AXMenuBar";
const FILE_MENU: &str = "title=File";
/// The first item of the File menu: on the screen only while the menu
/// is open.
const NEW_FINDER_WINDOW: &str = "title=New Finder Window";
const PUT_BACK: &str = "title=Put Back";

pub fn scenarios() -> Vec<Scenario> {
    vec![Scenario {
        id: "V41",
        name: "finder-puts-back-a-trashed-file",
        proves: "with `trash.useSystem` on, a file that a deletion in the cloud folder sends to the trash of macOS has Put Back in Finder, and the file that Put Back returns reaches the cloud folder again, with nothing else changed",
        guest: GuestKind::Shared(Start::Profile),
        run: put_back,
    }]
}

fn finder<'b>(ctx: &'b Ctx) -> Ui<'b> {
    Ui::new(ctx.guest, FINDER)
}

/// The title of the window on the folder `path`.
pub fn title_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn put_back(ctx: &mut Ctx) -> Result<(), Failure> {
    // A name of its own, so that a file that an earlier run left in the
    // Trash is never taken for this one.
    let token = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let file = format!("put-back-{token}.txt");
    let result = trash_and_put_back(ctx, &file);
    if result.is_err() {
        // The cleanup closes the windows that show the failure.
        let _ = ctx.shot("at-the-failure");
    }
    let cleaned = leave_finder_clean(ctx, &file);
    verdict(ctx, result, cleaned)
}

/// What a scenario answers that cleaned up after `result`.
pub fn verdict(
    ctx: &mut Ctx,
    result: Result<(), Failure>,
    cleaned: Result<(), Failure>,
) -> Result<(), Failure> {
    match (result, cleaned) {
        (Err(failure), Err(cleanup)) => {
            // The scenario's failure is the verdict. The note says what
            // a later scenario of the shared guest may meet.
            ctx.note(format!("the cleanup failed too: {cleanup}"));
            Err(failure)
        }
        (result, cleaned) => result.and(cleaned),
    }
}

fn trash_and_put_back(ctx: &mut Ctx, file: &str) -> Result<(), Failure> {
    // The default trash is Vapor's own folder; the trash of macOS is
    // the setting that a user turns on.
    ctx.vapor_ok("config set trash.useSystem true")?;
    wait_until(
        PROCESS_TIMEOUT,
        "the daemon to apply `trash.useSystem`",
        || {
            ctx.guest.succeeds(
                "grep -q 'Applied a live configuration change.*trash' ~/.vapor/logs/vapord.log",
            )
        },
    )?;

    let local = format!("~/{LOCAL_ROOT}/{file}");
    let cloud = format!("~/{CLOUD_ROOT}/{file}");
    ctx.guest.sh_ok(&format!("printf '{CONTENT}' > {local}"))?;
    wait_until(STATUS_TIMEOUT, "the file to reach the cloud folder", || {
        ctx.guest.succeeds(&format!("cmp -s {local} {cloud}"))
    })?;
    // With an empty queue the sync index has the row that lets the
    // deletion come back to this device.
    wait_queue_empty(ctx)?;

    ctx.guest.sh_ok(&format!("rm {cloud}"))?;
    wait_until(
        STATUS_TIMEOUT,
        "the daemon to move the local file to the trash of macOS",
        || {
            ctx.guest
                .succeeds(&format!("test ! -e {local} && test -f ~/.Trash/{file}"))
        },
    )?;

    ctx.guest.sh_ok("open ~/.Trash")?;
    let trash_window = format!("title={TRASH}");
    finder(ctx).click(&format!("title={file}"), Some(&trash_window))?;
    // A closed menu reads every item as enabled, and an open one with
    // no selection does too. The item counts only with the file
    // selected and the menu open, when Finder has checked it.
    open_the_file_menu(ctx, &format!("Quick Look \u{201c}{file}\u{201d}"))?;
    let item = finder(ctx).wait(
        PUT_BACK,
        Some(MENU_BAR),
        APPEAR_TIMEOUT,
        "the File menu to show Put Back",
        Node::is_on_screen,
    )?;
    ensure!(
        item.is_enabled(),
        "Finder shows Put Back disabled for {file}: it does not know where the file came from"
    );
    ctx.shot("put-back-in-the-file-menu")?;

    finder(ctx).press(PUT_BACK, Some(MENU_BAR))?;
    wait_until(
        PROCESS_TIMEOUT,
        "Put Back to return the file to the local folder",
        || {
            ctx.guest.succeeds(&format!(
                "test \"$(cat {local})\" = '{CONTENT}' && test ! -e ~/.Trash/{file}"
            ))
        },
    )?;
    wait_until(
        STATUS_TIMEOUT,
        "the file that Put Back returned to reach the cloud folder",
        || ctx.guest.succeeds(&format!("cmp -s {local} {cloud}")),
    )?;
    wait_queue_empty(ctx)?;
    expect_nothing_else(ctx, file)?;
    ctx.shot("put-back-done")
}

/// Opens the File menu, and waits for `item`, which names the selection.
fn open_the_file_menu(ctx: &Ctx, item: &str) -> Result<(), Failure> {
    finder(ctx).press(FILE_MENU, Some(MENU_BAR))?;
    finder(ctx)
        .wait(
            &format!("title={item}"),
            Some(MENU_BAR),
            APPEAR_TIMEOUT,
            &format!("the File menu to show `{item}`"),
            Node::is_on_screen,
        )
        .map(drop)
}

/// Checks that `file` is the selection in the folder that is in front, and
/// leaves the File menu open. In a folder, and not in the Trash, this item
/// names the selection.
pub fn expect_selected(ctx: &Ctx, file: &str) -> Result<(), Failure> {
    open_the_file_menu(ctx, &format!("New Folder with \u{201c}{file}\u{201d}"))
}

fn wait_queue_empty(ctx: &Ctx) -> Result<(), Failure> {
    wait_until(PROCESS_TIMEOUT, "the daemon's queue to be empty", || {
        ctx.status()
            .is_some_and(|status| status["queued"].as_u64() == Some(0))
    })
}

/// Each tree holds the one file and no conflict copy, and the daemon
/// has no failed intent, no blocked file, and no question.
fn expect_nothing_else(ctx: &Ctx, file: &str) -> Result<(), Failure> {
    for root in [LOCAL_ROOT, CLOUD_ROOT] {
        // `ls` with no `-A` leaves out the marker of the root.
        let names = ctx.guest.sh_ok(&format!("ls ~/{root}"))?;
        ensure!(
            names.trim() == file,
            "~/{root} holds `{}`, expected {file} alone",
            names.trim().replace('\n', ", ")
        );
    }
    let status = ctx
        .status()
        .ok_or_else(|| Failure::new("`vapor status --json` gave no answer"))?;
    for key in ["failed", "blocked", "decisions"] {
        ensure!(
            status[key].as_u64() == Some(0),
            "`vapor status` reports {key} = {}",
            status[key]
        );
    }
    Ok(())
}

/// Closes what the scenario opened, the Trash and the local folder that
/// Put Back shows, and takes the file out of the trash after a failure.
fn leave_finder_clean(ctx: &Ctx, file: &str) -> Result<(), Failure> {
    let mut first = close(ctx, &[TRASH, title_of(LOCAL_ROOT)]);
    keep_first(
        &mut first,
        ctx.guest.sh_ok(&format!("rm -f ~/.Trash/{file}")).map(drop),
    );
    first
}

/// Whether Finder has a window with one of `titles`. Its menus name a
/// folder that was open too, so only the list of the windows says it.
pub fn has_a_window(ctx: &Ctx, titles: &[&str]) -> Option<bool> {
    let windows = ui::windows(ctx.guest).ok()?;
    Some(
        windows
            .iter()
            .any(|window| window.owner == "Finder" && titles.contains(&window.title.as_str())),
    )
}

/// Closes the File menu and the windows with `titles`. The windows that
/// the guest had before stay. Each step runs also after one failed, and
/// the first failure is the answer.
pub fn close(ctx: &Ctx, titles: &[&str]) -> Result<(), Failure> {
    let mut first = Ok(());
    if file_menu_open(ctx) {
        // An open menu closes at a click on its title, as for a user.
        keep_first(
            &mut first,
            finder(ctx).click(FILE_MENU, Some(MENU_BAR)).map(drop),
        );
        keep_first(
            &mut first,
            wait_until(APPEAR_TIMEOUT, "the File menu to close", || {
                !file_menu_open(ctx)
            }),
        );
    }
    for title in titles {
        let window = format!("title={title}");
        if let Ok(Some(_)) = finder(ctx).find("subrole=AXCloseButton", Some(&window)) {
            keep_first(
                &mut first,
                finder(ctx)
                    .press("subrole=AXCloseButton", Some(&window))
                    .map(drop),
            );
        }
    }
    keep_first(
        &mut first,
        wait_until(
            PROCESS_TIMEOUT,
            &format!("Finder to close `{}`", titles.join("` and `")),
            || has_a_window(ctx, titles) == Some(false),
        ),
    );
    first
}

fn file_menu_open(ctx: &Ctx) -> bool {
    finder(ctx)
        .find(NEW_FINDER_WINDOW, Some(MENU_BAR))
        .ok()
        .flatten()
        .is_some_and(|node| node.is_on_screen())
}

fn keep_first(first: &mut Result<(), Failure>, step: Result<(), Failure>) {
    if first.is_ok() {
        *first = step;
    }
}
