//! What the app shows for each state of the daemon. The daemon is put
//! into the state through the CLI and the two sync folders, and the
//! scenario reads the menu and Home.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use vapor_e2e::wait::{wait_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::service::HEALTH_TICK_INTERVAL_SECONDS;

use crate::scenario::{
    CLOUD_ROOT, Ctx, DIAGNOSTICS_RESTART, DIAGNOSTICS_STATUS_DETAIL, GuestKind, LOCAL_ROOT,
    MAIN_WINDOW, MENU_QUIT, MENU_STATE_ACTION, NOTICE_ACTION_FAILURE, NOTICE_RESTART_REQUIRED,
    OVERVIEW_ACTION, OVERVIEW_OTHER_VOLUME, OVERVIEW_STATUS, OVERVIEW_STATUS_DETAIL,
    OVERVIEW_STILL_WRITTEN, PROCESS_TIMEOUT, READ_TIMEOUT, SETTINGS_AUTO_LAUNCH, SIDEBAR_OVERVIEW,
    STATUS_TIMEOUT, Scenario, SettingsPage, Start, as_paragraph,
};
use crate::scenarios::activity::as_sentence;
use crate::scenarios::app::CLOSE_BUTTON;
use crate::scenarios::decisions::wait_count;
use crate::scenarios::icon;
use crate::scenarios::menu::{daemon_reason, expect_reason, expect_status, open_question};
use crate::ui::Node;

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V20",
            name: "state-unconfigured",
            proves: "with no sync profile Home and the menu say Welcome to Vapor, and Help has the daemon's reason in its tooltip",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: unconfigured,
        },
        Scenario {
            id: "V21",
            name: "state-idle",
            proves: "with a profile and nothing to do the app says Up to date in the menu and on Home, and Help has the daemon's own words for it in its tooltip",
            guest: GuestKind::Shared(Start::Profile),
            run: idle,
        },
        Scenario {
            id: "V22",
            name: "state-syncing",
            proves: "files that change in the local folder reach the cloud folder; while the daemon works at the pace of an idle Mac the menu bar item, with no window open, says Vapor, Syncing, and Home says that it syncs, and nothing of its pace; with the files there the item and Home say Up to date again",
            guest: GuestKind::Shared(Start::Profile),
            run: syncing,
        },
        Scenario {
            id: "V23",
            name: "state-paused",
            proves: "after `vapor pause` the menu and Home say Paused",
            guest: GuestKind::Shared(Start::Profile),
            run: paused,
        },
        Scenario {
            id: "V24",
            name: "state-needs-answer",
            proves: "a one-way mode that the user did not confirm shows as Vapor needs you with what it is about, the menu has the whole question under the pointer, and the sidebar counts one question",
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
            proves: "while a person uses the Mac Home says of the same work that Vapor goes easy on this Mac, and the files still reach the cloud folder",
            guest: GuestKind::Shared(Start::Profile),
            run: throttled,
        },
        Scenario {
            id: "V37",
            name: "state-folder-on-another-disk",
            proves: "a disk mounted inside the local folder does not sync, and Home names its folder and says why",
            guest: GuestKind::Shared(Start::Profile),
            run: folder_on_another_disk,
        },
        Scenario {
            id: "V38",
            name: "state-file-still-written",
            proves: "a file whose writes never pause waits for its writer, Home says so while it waits, and the file syncs once its writes stop",
            guest: GuestKind::Shared(Start::Profile),
            run: file_still_written,
        },
        Scenario {
            id: "V42",
            name: "state-checking",
            proves: "until the daemon answers, an app that starts says Checking in the menu and on Home, and no more; with a daemon that is up it shows the daemon's state right after its start and not at the next 30-second read",
            guest: GuestKind::Shared(Start::Unconfigured),
            run: checking,
        },
        Scenario {
            id: "V43",
            name: "state-after-an-action",
            proves: "a click that switches the background service off and one that switches it on each show the new state of the daemon at once: both inside the time between two reads of the 30-second timer",
            guest: GuestKind::Shared(Start::Profile),
            run: after_an_action,
        },
        Scenario {
            id: "V46",
            name: "state-crash-loop-pause",
            proves: "a daemon that crashes again and again ends in the crash-loop pause, which comes as a banner and which the app still shows after Quit Vapor and a new start, with no restart on offer; Start Again ends the pause and starts the daemon",
            guest: GuestKind::Shared(Start::Profile),
            run: crash_loop_pause,
        },
    ]
}

/// The state in the menu and the headline of Home both show `key`.
fn expect_state(ctx: &mut Ctx, key: &str, step: &str) -> Result<(), Failure> {
    ctx.open_main_window()?;
    ctx.wait_text(OVERVIEW_STATUS, Some(MAIN_WINDOW), key, STATUS_TIMEOUT)?;
    ctx.shot(step)?;
    expect_status(ctx, key, "", &format!("{step}-menu"))?;
    ctx.close_menu()
}

fn run_state(ctx: &Ctx) -> String {
    ctx.status()
        .and_then(|status| status["run"]["state"].as_str().map(str::to_string))
        .unwrap_or_default()
}

pub(super) fn wait_run_state(ctx: &Ctx, state: &str) -> Result<(), Failure> {
    wait_until(
        PROCESS_TIMEOUT,
        &format!("the daemon to report the run state `{state}`"),
        || run_state(ctx) == state,
    )
}

fn unconfigured(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "unconfigured")?;
    expect_state(ctx, "headline_welcome", "unconfigured")?;
    expect_reason_on_help(ctx)
}

/// Help has the state in the words of the daemon: in the tooltip while all
/// is well, else in the line itself. They come from the daemon only, so they
/// prove that the state on the screen is one the daemon gave.
fn expect_reason_on_help(ctx: &mut Ctx) -> Result<(), Failure> {
    let reason = as_sentence(&daemon_reason(ctx)?);
    ctx.open_settings(SettingsPage::Help)?;
    ctx.app().wait(
        DIAGNOSTICS_STATUS_DETAIL,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("Help to have \"{reason}\" in its tooltip"),
        |node| node.help.as_deref() == Some(&reason),
    )?;
    ctx.note(format!("Help has: {reason}"));
    ctx.shot("help")
}

fn idle(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    expect_state(ctx, "sync_state_idle_label", "idle")?;
    expect_reason_on_help(ctx)
}

/// Whether the headline of Home says that work goes on, and with `is_gentle`
/// also that Vapor goes easy on this Mac.
fn says_work(ctx: &Ctx, node: &Node, is_gentle: bool) -> Result<bool, Failure> {
    let work = ctx.copy.get("sync_state_syncing_label")?;
    let pace = ctx.copy.get("headline_going_easy")?;
    Ok(node.text().starts_with(work) && node.text().ends_with(pace) == is_gentle)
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
            ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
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

/// Both files reach the cloud folder, byte for byte, and the queue of
/// the daemon is empty.
fn wait_converged(ctx: &Ctx) -> Result<(), Failure> {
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
    })
}

/// The same, and the app says Up to date again.
fn expect_converged(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_converged(ctx)?;
    expect_state(ctx, "sync_state_idle_label", "idle-again")
}

fn syncing(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    // A read of the app while the daemon starts again can write a WARNING
    // line. So the log is read here, with the start of the app in it.
    icon::expect_no_fault_in_app_log(ctx)?;
    // On neutral inputs the daemon works at one pace on every host, so
    // the state is Syncing and never Throttled.
    ctx.restart_daemon_on_neutral_inputs()?;
    wait_run_state(ctx, "running")?;
    make_work(ctx, STEADY_FILE_MEGABYTES)?;

    // First with no window: a window that opens makes the app read.
    icon::expect_item(ctx, "sync_state_syncing_label", "syncing-item")
        .map_err(|failure| with_pace(ctx, failure))?;
    ctx.open_main_window()?;
    let seen = ctx
        .app()
        .wait(
            OVERVIEW_STATUS,
            Some(MAIN_WINDOW),
            STATUS_TIMEOUT,
            "Home to say that it syncs, and nothing of its pace",
            |node| says_work(ctx, node, false).unwrap_or(false),
        )
        .map_err(|failure| with_pace(ctx, failure))?;
    ctx.note(format!("while the files synced Home said: {}", seen.text()));
    ctx.shot("syncing")?;

    // An open Home says the end of the work by itself.
    wait_converged(ctx)?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "sync_state_idle_label",
        STATUS_TIMEOUT,
    )?;
    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    ctx.app().wait_gone(MAIN_WINDOW, None)?;
    icon::expect_item(ctx, "sync_state_idle_label", "idle-again-item")?;
    expect_state(ctx, "sync_state_idle_label", "idle-again")
}

fn throttled(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    // The profile is some seconds old, and a first sync does not go easy.
    wait_until(STATUS_TIMEOUT, "the first sync to be over", || {
        let status = ctx.status();
        status.is_some_and(|status| status["profiles"][0]["round"].is_null())
    })?;
    ctx.open_main_window()?;
    make_work(ctx, LARGE_FILE_MEGABYTES)?;

    let mut person = Person::default();
    let mut last: Option<Node> = None;
    let seen = wait_for(
        STATUS_TIMEOUT,
        "Home to say that Vapor goes easy while clicks arrive",
        || {
            // A click that fails ends the wait with its own reason.
            if let Err(failure) = person.act(ctx) {
                return Some(Err(failure));
            }
            last = ctx
                .app()
                .find(OVERVIEW_STATUS, Some(MAIN_WINDOW))
                .ok()
                .flatten();
            last.clone()
                .filter(|node| says_work(ctx, node, true).unwrap_or(false))
                .map(Ok)
        },
    )
    .map_err(|failure| {
        let read = last.as_ref().map(Node::text).unwrap_or_default();
        with_pace(
            ctx,
            Failure::new(format!("{failure}; Home last said \"{read}\"")),
        )
    })??;
    ctx.note(format!(
        "while the files synced and clicks arrived Home said: {}",
        seen.text()
    ));
    ctx.shot("throttled")?;

    // A busy guest gives the same words with nobody at it. So the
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

    expect_state(ctx, "headline_needs_you", "needs-answer")?;
    let question =
        open_question(ctx).ok_or_else(|| Failure::new("the CLI lists no question".to_string()))?;
    expect_reason(ctx, &question)?;
    ctx.close_menu()?;
    ctx.wait_text(
        OVERVIEW_STATUS_DETAIL,
        Some(MAIN_WINDOW),
        "headline_question_one_way",
        READ_TIMEOUT,
    )?;
    wait_count(ctx, 1, STATUS_TIMEOUT)?;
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
        "Home to show the restart notice",
        |node| !node.text().is_empty(),
    )?;
    ctx.note(format!("the notice reads: {}", notice.text()));
    ctx.shot("restart-required")
}

/// The disk image that the scenario of another disk mounts, in the home
/// folder of the guest, and the folder of the local folder that it is
/// mounted at.
const OTHER_DISK_IMAGE: &str = "vapor-vm-other-disk.dmg";
const OTHER_DISK_FOLDER: &str = "Backup";

fn folder_on_another_disk(ctx: &mut Ctx) -> Result<(), Failure> {
    let outcome = folder_on_another_disk_steps(ctx);
    // The reset before the next scenario removes the sync folders. A
    // disk still mounted there would stay mounted under a folder that
    // is gone.
    let detached = ctx.guest.sh_ok(&format!(
        "hdiutil detach -quiet -force ~/{LOCAL_ROOT}/{OTHER_DISK_FOLDER} 2>/dev/null; \
         rm -f ~/{OTHER_DISK_IMAGE}"
    ));
    outcome.and(detached.map(drop))
}

fn folder_on_another_disk_steps(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    let folder = format!("{LOCAL_ROOT}/{OTHER_DISK_FOLDER}");
    ctx.guest.sh_ok(&format!(
        "hdiutil create -quiet -size 16m -fs APFS -volname VaporOther ~/{OTHER_DISK_IMAGE} \
         && mkdir -p ~/{folder} \
         && hdiutil attach -quiet -nobrowse -noautoopen -mountpoint ~/{folder} ~/{OTHER_DISK_IMAGE} \
         && echo on-the-disk > ~/{folder}/kept.txt"
    ))?;
    // A scan finds the folders on another disk.
    ctx.vapor_ok("reconcile")?;
    let named = format!("/{folder}");
    wait_until(
        STATUS_TIMEOUT,
        "the daemon to name the folder on another disk",
        || {
            ctx.status().is_some_and(|status| {
                let profile = &status["profiles"][0];
                profile["otherVolumeFolderCount"].as_u64() == Some(1)
                    && profile["otherVolumeFolders"][0]
                        .as_str()
                        .is_some_and(|path| path.ends_with(&named))
            })
        },
    )?;
    ensure!(
        !ctx.guest.succeeds(&format!(
            "test -e ~/{CLOUD_ROOT}/{OTHER_DISK_FOLDER}/kept.txt"
        )),
        "a file of the other disk reached the cloud folder"
    );

    ctx.open_main_window()?;
    let expected = ctx
        .copy
        .get("other_volume_one_format")?
        .replace("%@", OTHER_DISK_FOLDER);
    let line = ctx.app().wait(
        OVERVIEW_OTHER_VOLUME,
        Some(MAIN_WINDOW),
        STATUS_TIMEOUT,
        &format!("Home to say \"{expected}\""),
        |node| node.text() == expected,
    )?;
    ctx.note(format!("Home says: {}", line.text()));
    ctx.shot("folder-on-another-disk")?;

    let ignored = ctx.vapor_ok("ignored --json")?;
    let report: serde_json::Value = serde_json::from_str(&ignored)
        .map_err(|error| Failure::new(format!("`vapor ignored --json` is not JSON: {error}")))?;
    ensure!(
        report["entries"].as_array().is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry["cause"] == "other-volume"
                    && entry["path"]
                        .as_str()
                        .is_some_and(|path| path.ends_with(&named))
            })
        }),
        "`vapor ignored --json` does not list the folder on another disk: {ignored}"
    );
    Ok(())
}

/// The file that the scenario of a writer appends to, and the file whose
/// presence stops the writer. The writer also stops by itself after ten
/// minutes, so a run that ends early leaves no writer behind for long.
const STILL_WRITTEN_FILE: &str = "growing.csv";
const STOP_WRITING: &str = "vapor-vm-stop-writing";
/// How long the daemon shows no scan and an empty queue before the
/// writes start.
const SCANS_QUIET: Duration = Duration::from_secs(5);

fn file_still_written(ctx: &mut Ctx) -> Result<(), Failure> {
    let outcome = file_still_written_steps(ctx);
    // The writer reads the stop file twice a second.
    let stopped = ctx.guest.sh_ok(&format!(
        "touch ~/{STOP_WRITING}; sleep 1; rm -f ~/{STOP_WRITING}"
    ));
    outcome.and(stopped.map(drop))
}

fn file_still_written_steps(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    // A scan sends a file as the scan finds it, so the writes start
    // once no scan runs or waits in the queue. A start can queue a
    // second scan of everything a moment after the first one ends.
    let mut quiet_since: Option<Instant> = None;
    wait_until(PROCESS_TIMEOUT, "the scans of the start to end", || {
        let quiet = ctx.status().is_some_and(|status| {
            status["reconcile"]["state"] == "idle" && status["queued"].as_u64() == Some(0)
        });
        let since = *quiet_since.get_or_insert_with(Instant::now);
        if !quiet {
            quiet_since = None;
        }
        quiet && since.elapsed() >= SCANS_QUIET
    })?;
    let file = format!("{LOCAL_ROOT}/{STILL_WRITTEN_FILE}");
    // A line twice a second: never a pause as long as the quiet window
    // that the daemon waits for before it takes a file.
    ctx.guest.sh_ok(&format!(
        "rm -f ~/{STOP_WRITING}; \
         nohup sh -c 'i=0; while [ ! -e ~/{STOP_WRITING} ] && [ $i -lt 1200 ]; do \
         echo line-$i >> ~/{file}; i=$((i+1)); sleep 0.5; done' \
         >/dev/null 2>&1 </dev/null &"
    ))?;
    wait_until(
        STATUS_TIMEOUT,
        "the daemon to count a file that waits for its writer",
        || {
            ctx.status().is_some_and(|status| {
                status["waitingForWriter"]["local"].as_u64() == Some(1)
                    && status["profiles"][0]["waitingForWriter"]["local"].as_u64() == Some(1)
            })
        },
    )?;
    ensure!(
        !ctx.guest
            .succeeds(&format!("test -e ~/{CLOUD_ROOT}/{STILL_WRITTEN_FILE}")),
        "the file reached the cloud folder while its writes went on"
    );
    ctx.open_main_window()?;
    let line = ctx.wait_text(
        OVERVIEW_STILL_WRITTEN,
        Some(MAIN_WINDOW),
        "still_written_one",
        STATUS_TIMEOUT,
    )?;
    ctx.note(format!(
        "while the writes went on Home said: {}",
        line.text()
    ));
    ctx.shot("file-still-written")?;

    // The writer stops. The file syncs whole, and the line goes.
    ctx.guest.sh_ok(&format!("touch ~/{STOP_WRITING}"))?;
    wait_until(
        STATUS_TIMEOUT,
        "the cloud folder to hold the whole file once its writes stopped",
        || {
            ctx.guest.succeeds(&format!(
                "cmp -s ~/{file} ~/{CLOUD_ROOT}/{STILL_WRITTEN_FILE}"
            ))
        },
    )?;
    wait_until(
        PROCESS_TIMEOUT,
        "the daemon to count no file that waits for its writer",
        || {
            ctx.status()
                .is_some_and(|status| status["waitingForWriter"]["local"].as_u64() == Some(0))
        },
    )?;
    wait_until(
        STATUS_TIMEOUT,
        "Home to stop saying that a file is still being written",
        || ctx.app().lacks(OVERVIEW_STILL_WRITTEN, Some(MAIN_WINDOW)),
    )?;
    ctx.shot("file-written")
}

fn checking(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "unconfigured")?;
    let outcome = checking_steps(ctx);
    // A process that is stopped does not take the signal that ends it,
    // so the reset before the next scenario needs it to run.
    let resumed = ctx.guest.sh_ok("pkill -CONT -x vapord");
    outcome.and(resumed.map(drop))
}

fn checking_steps(ctx: &mut Ctx) -> Result<(), Failure> {
    // A daemon that is stopped in its tracks keeps its socket and gives
    // no answer, as one that has just started does for a moment.
    ctx.guest.sh_ok("pkill -STOP -x vapord")?;
    ctx.restart_app()?;

    let label = ctx.copy.get("sync_state_checking_label")?.to_string();
    let detail = ctx.copy.get("sync_state_checking_detail")?.to_string();
    expect_status(ctx, "sync_state_checking_label", &detail, "checking-menu")?;
    ctx.open_main_window()?;
    let line = ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "sync_state_checking_label",
        READ_TIMEOUT,
    )?;
    ensure!(
        line.text() == as_paragraph(&[&label, &detail], " "),
        "before the daemon answers, Home must say \"{label}\" and no more: \"{}\"",
        line.text()
    );
    ctx.shot("checking")?;

    // The daemon answers again, and the app starts next to a daemon
    // that is up. Only the daemon can say that no profile is set up, so
    // the app has that state from its first read.
    ctx.guest.sh_ok("pkill -CONT -x vapord")?;
    wait_run_state(ctx, "unconfigured")?;
    ctx.restart_app()?;
    let started = Instant::now();
    ctx.open_main_window()?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "headline_welcome",
        READ_TIMEOUT,
    )?;
    ctx.note(format!(
        "the state of the daemon was on Home {:.1} s after the menu bar item appeared",
        started.elapsed().as_secs_f64()
    ));
    ctx.shot("first-answer")
}

fn after_an_action(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    expect_state(ctx, "sync_state_idle_label", "before")?;

    // Two states that only two reads can show. The timer needs a whole
    // interval between two of its reads, so both within one interval
    // come from the reads that follow the clicks.
    let interval = Duration::from_secs(HEALTH_TICK_INTERVAL_SECONDS);
    ctx.settings_page(SettingsPage::First)?;
    let started = Instant::now();
    ctx.app().click(SETTINGS_AUTO_LAUNCH, Some(MAIN_WINDOW))?;
    ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "sync_state_stopped_label",
        READ_TIMEOUT,
    )?;
    let off = started.elapsed();
    ctx.shot("service-off")?;
    ctx.app().click(OVERVIEW_ACTION, Some(MAIN_WINDOW))?;
    let shown = wait_started_daemon_shown(ctx)?;
    let both = started.elapsed();
    ensure!(
        both < interval,
        "the two states took {:.1} s, so the timer can have shown one of them",
        both.as_secs_f64()
    );
    ctx.note(format!(
        "Home said that sync is off {:.1} s after the first click, and \"{}\" {:.1} s after it",
        off.as_secs_f64(),
        shown.text(),
        both.as_secs_f64()
    ));
    ctx.shot("service-on-again")?;
    wait_run_state(ctx, "running")
}

/// Waits for Home to show the state of a daemon that a click started: it
/// scans the folders first, or has done so.
fn wait_started_daemon_shown(ctx: &Ctx) -> Result<Node, Failure> {
    let up = [
        ctx.copy.get("sync_state_idle_label")?,
        ctx.copy.get("headline_looking")?,
        ctx.copy.get("sync_state_syncing_label")?,
    ];
    ctx.app().wait(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        READ_TIMEOUT,
        "Home to show the state of the daemon that started",
        |node| up.iter().any(|label| node.text().starts_with(label)),
    )
}

/// How long the kills take that end in the pause. The guard lets the
/// first restart through at once and waits longer before each later one,
/// and the supervisor takes a few seconds to see each exit.
const CRASH_LOOP_TIMEOUT: Duration = Duration::from_secs(180);

fn service_status(ctx: &Ctx) -> Result<serde_json::Value, Failure> {
    Ok(serde_json::from_str(
        &ctx.vapor_ok("service status --json")?,
    )?)
}

fn crash_loop_pause(ctx: &mut Ctx) -> Result<(), Failure> {
    wait_run_state(ctx, "running")?;
    let mut kills = 0;
    wait_until(
        CRASH_LOOP_TIMEOUT,
        "the crash-loop guard to pause the daemon that crashes",
        || {
            if ctx.guest.succeeds("pkill -KILL -x vapord") {
                kills += 1;
            }
            service_status(ctx).is_ok_and(|status| status["crashLoop"]["paused"] == true)
        },
    )?;
    ctx.note(format!("the pause came after {kills} kills of the daemon"));
    let title = ctx.copy.get("notification_crash_pause_title")?;
    ctx.wait_banner(title)?;
    ctx.shot_with_notifications("the-pause-banner")?;
    ctx.open_main_window()?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "headline_stopped_by_itself",
        STATUS_TIMEOUT,
    )?;
    let detail = ctx
        .copy
        .get("headline_stopped_by_itself_detail")?
        .to_string();
    expect_status(ctx, "headline_stopped_by_itself", &detail, "paused")?;
    expect_reason(ctx, ctx.copy.get("crash_loop_paused_detail")?)?;

    // Quit Vapor stops the daemon on purpose. The pause outlives that,
    // and no start works before the user ends it.
    ctx.click_menu_item(MENU_QUIT)?;
    wait_until(PROCESS_TIMEOUT, "the app to end", || {
        !ctx.process_runs("Vapor")
    })?;
    ctx.launch_app()?;
    ctx.open_main_window()?;
    ctx.wait_text(
        OVERVIEW_STATUS,
        Some(MAIN_WINDOW),
        "headline_stopped_by_itself",
        READ_TIMEOUT,
    )?;
    let reason = ctx.wait_text(
        NOTICE_ACTION_FAILURE,
        Some(MAIN_WINDOW),
        "menubar_acknowledge_crash_loop_pause",
        READ_TIMEOUT,
    )?;
    ctx.note(format!("Home says why: {}", reason.text()));
    ctx.shot("paused-after-a-new-start")?;
    ctx.settings_page(SettingsPage::Help)?;
    let restart = ctx.app().wait_for(DIAGNOSTICS_RESTART, Some(MAIN_WINDOW))?;
    ensure!(
        !restart.is_enabled(),
        "in the pause no restart works, and Help offers one"
    );
    ctx.app().click(SIDEBAR_OVERVIEW, Some(MAIN_WINDOW))?;

    ctx.click_menu_item(MENU_STATE_ACTION)?;
    let shown = wait_started_daemon_shown(ctx)?;
    ctx.note(format!("after Start Again Home shows: {}", shown.text()));
    wait_run_state(ctx, "running")?;
    let status = service_status(ctx)?;
    ensure!(
        status["crashLoop"]["paused"] == false && status["health"] == "running",
        "the service did not leave the pause: {status}"
    );
    ctx.shot("resumed")
}
