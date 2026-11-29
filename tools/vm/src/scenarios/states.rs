//! What the app shows for each state of the daemon. The daemon is put
//! into the state through the CLI and the two sync folders, and the
//! scenario reads the menu and the Dashboard. The app reads the daemon
//! on a timer, so each assertion waits for the next read.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use vapor_e2e::wait::{wait_for, wait_until};
use vapor_e2e::{Failure, ensure};

use crate::scenario::{
    CLOUD_ROOT, Ctx, DASHBOARD_STATUS, DASHBOARD_SYNC_DETAIL, GuestKind, LOCAL_ROOT, MAIN_WINDOW,
    NOTICE_DECISIONS, NOTICE_RESTART_REQUIRED, PROCESS_TIMEOUT, SIDEBAR_DASHBOARD, STATUS_TIMEOUT,
    Scenario, Start,
};
use crate::ui::Node;

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V20",
            name: "state-unconfigured",
            proves: "with no sync profile the app shows that nothing syncs yet and the daemon's reason for it",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: unconfigured,
        },
        Scenario {
            id: "V21",
            name: "state-idle",
            proves: "with a profile and nothing to do the app shows Idle in the menu and on the Dashboard",
            guest: GuestKind::Shared(Start::Profile),
            run: idle,
        },
        Scenario {
            id: "V22",
            name: "state-syncing",
            proves: "files that change in the local folder reach the cloud folder, and while the daemon works at the pace of an idle Mac the app shows the work as Syncing",
            guest: GuestKind::Shared(Start::Profile),
            run: syncing,
        },
        Scenario {
            id: "V23",
            name: "state-paused",
            proves: "after `vapor pause` the app shows Paused",
            guest: GuestKind::Shared(Start::Profile),
            run: paused,
        },
        Scenario {
            id: "V24",
            name: "state-needs-answer",
            proves: "a one-way mode that the user did not confirm shows Error, the daemon's reason, and that one question waits",
            guest: GuestKind::Shared(Start::Profile),
            run: needs_answer,
        },
        Scenario {
            id: "V25",
            name: "state-restart-required",
            proves: "a setting that needs a restart of the daemon shows the restart notice",
            guest: GuestKind::Shared(Start::Profile),
            run: restart_required,
        },
        Scenario {
            id: "V26",
            name: "state-throttled",
            proves: "while a person uses the Mac the app shows the same work as Throttled, and the files still reach the cloud folder",
            guest: GuestKind::Shared(Start::Profile),
            run: throttled,
        },
    ]
}

/// The status line of the menu and of the Dashboard both show `key`.
fn expect_state(ctx: &mut Ctx, key: &str, step: &str) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.wait_text(DASHBOARD_STATUS, Some(MAIN_WINDOW), key, STATUS_TIMEOUT)?;
    ctx.shot(step)?;
    // The menu is built when it opens, from the state the Dashboard
    // already shows.
    ctx.wait_menu_text(key)?;
    ctx.shot(&format!("{step}-menu"))?;
    ctx.close_menu()
}

fn run_state(ctx: &Ctx) -> String {
    ctx.status()
        .and_then(|status| status["run"]["state"].as_str().map(str::to_string))
        .unwrap_or_default()
}

fn wait_run_state(ctx: &Ctx, state: &str) -> Result<(), Failure> {
    wait_until(
        PROCESS_TIMEOUT,
        &format!("the daemon to report the run state `{state}`"),
        || run_state(ctx) == state,
    )
}

fn unconfigured(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "unconfigured")?;
    let reason = ctx
        .status()
        .and_then(|status| status["run"]["reason"].as_str().map(str::to_string))
        .unwrap_or_default();
    ensure!(
        !reason.is_empty(),
        "the daemon gives no reason for `unconfigured`"
    );

    expect_state(ctx, "sync_state_paused_label", "unconfigured")?;
    let detail = ctx.app().wait(
        DASHBOARD_SYNC_DETAIL,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        "the Dashboard to show the daemon's reason",
        |node| node.text() == reason,
    )?;
    ctx.note(format!("the Dashboard shows the reason: {}", detail.text()));
    Ok(())
}

fn idle(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.open_main_window()?;
    // Before its first read of the daemon the app already says Idle.
    // The line under the status comes from the daemon only, so its
    // text proves that the state on the screen is one the daemon gave.
    let detail = ctx.app().wait(
        DASHBOARD_SYNC_DETAIL,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        "the Dashboard to show the daemon's own line under the status",
        |node| !node.text().is_empty(),
    )?;
    ctx.note(format!(
        "under the status the Dashboard shows: {}",
        detail.text()
    ));
    expect_state(ctx, "sync_state_idle_label", "idle")
}

/// The size of the file that keeps a daemon on the real inputs of a
/// guest at work: measured there, it stays in the queue for 35 s to
/// 50 s, longer than the 30 s between two reads of the app. It is
/// sparse in the local folder and takes its full size in the cloud
/// folder, where a fresh guest has room for about twice as much.
const LARGE_FILE_MEGABYTES: u32 = 3200;

/// The size of the file for a daemon on neutral inputs. Such a daemon
/// moves 25% of a link of 100 Mbit each second, which is 3.1 MB, on
/// every host. So this file stays in the queue for about a minute:
/// two reads of the app.
const STEADY_FILE_MEGABYTES: u32 = 200;

/// How often the scenario of a person at the Mac clicks. Well inside
/// the time for which the daemon counts input, so the daemon sees a
/// user for the whole of the work.
const CLICK_EVERY: Duration = Duration::from_secs(5);

/// The reason that the daemon gives for its pace while it counts a
/// user at the device. It is the daemon's own text
/// (`core/daemon/src/throttle.rs`), which no catalog holds.
const USER_ACTIVITY_REASON: &str = "user activity is active";

/// A person who uses the Mac: a click every few seconds, and what the
/// daemon said of its pace meanwhile. A click on the sidebar item that
/// is already selected changes nothing in the app, and macOS counts it
/// as input like any other.
#[derive(Default)]
struct Person {
    clicked: Option<Instant>,
    reasons: BTreeSet<String>,
}

impl Person {
    /// Clicks when a click is due, and notes the daemon's reason.
    fn act(&mut self, ctx: &Ctx) -> Result<(), Failure> {
        if self.clicked.is_none_or(|at| at.elapsed() >= CLICK_EVERY) {
            ctx.app().click(SIDEBAR_DASHBOARD, Some(MAIN_WINDOW))?;
            self.clicked = Some(Instant::now());
        }
        if let Some((_, reason)) = ctx.throttle() {
            self.reasons.insert(reason);
        }
        Ok(())
    }

    /// Whether the daemon counted the clicks as a user at the device.
    fn was_counted(&self) -> bool {
        self.reasons.contains(USER_ACTIVITY_REASON)
    }
}

/// Puts a file of `megabytes` and a small one into the local folder,
/// and waits until the daemon has them queued.
fn make_work(ctx: &Ctx, megabytes: u32) -> Result<(), Failure> {
    ctx.guest.sh_ok(&format!(
        "mkfile -n {megabytes}m ~/{LOCAL_ROOT}/large.bin && echo small > ~/{LOCAL_ROOT}/small.txt"
    ))?;
    wait_until(PROCESS_TIMEOUT, "the daemon to queue the new files", || {
        ctx.status()
            .is_some_and(|status| status["queued"].as_u64().unwrap_or(0) > 0)
    })
}

/// A failure of a wait for a label of the work, with what the daemon
/// said of its pace: the app shows the pace that the daemon reports.
fn with_pace(ctx: &Ctx, failure: Failure) -> Failure {
    Failure::new(match ctx.throttle() {
        Some((state, reason)) => {
            format!("{failure}; the daemon's throttle state was `{state}`: {reason}")
        }
        None => failure.message,
    })
}

/// Both files reach the cloud folder, byte for byte, and the app shows
/// Idle again.
fn expect_converged(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_until(
        STATUS_TIMEOUT * 3,
        "the cloud folder to hold the same files as the local folder",
        || {
            ctx.guest.succeeds(&format!(
                "cmp -s ~/{LOCAL_ROOT}/small.txt ~/{CLOUD_ROOT}/small.txt && cmp -s ~/{LOCAL_ROOT}/large.bin ~/{CLOUD_ROOT}/large.bin"
            ))
        },
    )?;
    wait_until(PROCESS_TIMEOUT, "the daemon's queue to be empty", || {
        ctx.status()
            .is_some_and(|status| status["queued"].as_u64() == Some(0))
    })?;
    expect_state(ctx, "sync_state_idle_label", "idle-again")
}

fn syncing(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_run_state(ctx, "running")?;
    ctx.open_main_window()?;
    make_work(ctx, STEADY_FILE_MEGABYTES)?;

    let seen = ctx
        .wait_text(
            DASHBOARD_STATUS,
            Some(MAIN_WINDOW),
            "sync_state_syncing_label",
            STATUS_TIMEOUT,
        )
        .map_err(|failure| with_pace(ctx, failure))?;
    ctx.note(format!(
        "while the files synced the Dashboard showed: {}",
        seen.text()
    ));
    ctx.shot("syncing")?;

    expect_converged(ctx)
}

fn throttled(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.open_main_window()?;
    make_work(ctx, LARGE_FILE_MEGABYTES)?;

    let label = ctx.copy.get("sync_state_throttled_label")?.to_string();
    let mut person = Person::default();
    let mut last: Option<Node> = None;
    let seen = wait_for(
        STATUS_TIMEOUT,
        "the Dashboard to show the work as Throttled while clicks arrive",
        || {
            // A click that fails ends the wait with its own reason.
            if let Err(failure) = person.act(ctx) {
                return Some(Err(failure));
            }
            last = ctx
                .app()
                .find(DASHBOARD_STATUS, Some(MAIN_WINDOW))
                .ok()
                .flatten();
            last.clone()
                .filter(|node| node.text().contains(&label))
                .map(Ok)
        },
    )
    .map_err(|failure| {
        let read = last.as_ref().map(Node::text).unwrap_or_default();
        with_pace(
            ctx,
            Failure::new(format!("{failure}; the Dashboard last read \"{read}\"")),
        )
    })??;
    ctx.note(format!(
        "while the files synced and clicks arrived the Dashboard showed: {}",
        seen.text()
    ));
    ctx.shot("throttled")?;

    // A busy guest gives the same label with nobody at it. So the
    // daemon must also have named the user as the reason for its pace.
    wait_for(
        PROCESS_TIMEOUT,
        "the daemon to give a user at the device as the reason for its pace",
        || {
            if person.was_counted() {
                return Some(Ok(()));
            }
            match person.act(ctx) {
                Ok(()) => person.was_counted().then_some(Ok(())),
                Err(failure) => Some(Err(failure)),
            }
        },
    )
    .map_err(|failure| {
        Failure::new(format!(
            "{failure}; the reasons it gave were {:?}",
            person.reasons
        ))
    })??;
    ctx.note(format!(
        "the daemon's reasons for its pace while clicks arrived: {:?}",
        person.reasons
    ));

    expect_converged(ctx)
}

fn paused(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    ctx.vapor_ok("pause")?;
    wait_run_state(ctx, "paused")?;
    expect_state(ctx, "sync_state_paused_label", "paused")
}

fn needs_answer(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    // A one-way mode mirrors one side onto the other, so the daemon
    // holds the profile until the user confirms it. The daemon that
    // runs takes the new mode with no restart.
    ctx.vapor_ok("config set syncMode pull-only")?;
    wait_run_state(ctx, "error")?;
    wait_until(
        PROCESS_TIMEOUT,
        "the daemon to count one open question",
        || {
            ctx.status()
                .is_some_and(|status| status["decisions"].as_u64() == Some(1))
        },
    )?;

    expect_state(ctx, "sync_state_error_label", "needs-answer")?;
    ctx.open_main_window()?;
    // Under the status the Dashboard gives the daemon's reason, which
    // says what the user must confirm.
    let reason = ctx
        .status()
        .and_then(|status| status["run"]["reason"].as_str().map(str::to_string))
        .unwrap_or_default();
    ensure!(!reason.is_empty(), "the daemon gives no reason for `error`");
    ctx.app().wait(
        DASHBOARD_SYNC_DETAIL,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        "the Dashboard to show the daemon's reason",
        |node| node.text() == reason,
    )?;
    ctx.wait_text(
        NOTICE_DECISIONS,
        Some(MAIN_WINDOW),
        "attention_decision_one",
        STATUS_TIMEOUT,
    )?;
    ctx.shot("question-waits")
}

fn restart_required(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    // The name of the device is read at the start of the daemon only:
    // it is in the names of conflict copies and in operation ids.
    ctx.vapor_ok("config set deviceId vm-other-device")?;
    wait_until(
        PROCESS_TIMEOUT,
        "the daemon to report that a restart is needed",
        || {
            ctx.status()
                .is_some_and(|status| status["restartRequired"].is_string())
        },
    )?;
    ctx.open_main_window()?;
    let notice = ctx.app().wait(
        NOTICE_RESTART_REQUIRED,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        "the Dashboard to show the restart notice",
        |node| !node.text().is_empty(),
    )?;
    ctx.note(format!("the notice reads: {}", notice.text()));
    ctx.shot("restart-required")
}
