//! An update from each published version, with what a person has in Vapor:
//! some thousand synced files, a trash, open questions, settings, and work in
//! hand. `update.rs` tests what an install does with the app and the jobs;
//! this file tests that it loses nothing.
//!
//! `update_state.py` makes the state in the guest and compares it. A file
//! that synced before the update keeps its number and its operation id, so a
//! second transfer of it shows.

use std::fs;
use std::time::Duration;

use serde_json::Value;
use vapor_e2e::cloud::CloudSide;
use vapor_e2e::wait::wait_until;
use vapor_e2e::{Failure, ensure};

use super::drive::{
    asks_for_a_sign_in, drive_profile, is_in_drive, note_requests, reaches_drive, reaches_this_mac,
    signs_in_again, waits_here, write_here,
};
use super::settings::DEFAULT;
use super::update::{set_aside_lines, state_dir, wait_daemon_build};
use super::window::wait_profile_state;
use crate::guest::guest_results;
use crate::scenario::{Ctx, GuestKind, LOCAL_ROOT, PROCESS_TIMEOUT, Scenario};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V169",
            name: "update-in-a-sync",
            proves: "an install of this build over a published version in the middle of a sync, with transfers in hand when its daemon starts, ends that sync with both folders the same, no new conflict copy, no deletion, no file that was synced sent or fetched again, and no database set aside; the settings, the open questions with their numbers, and the trash are as before; an answer then does what it says, and a file of the trash comes back",
            guest: GuestKind::Published,
            run: update_in_a_sync,
        },
        Scenario {
            id: "V170",
            name: "update-at-rest",
            proves: "an install of this build over a published version with nothing to do changes no file on either side, and keeps the same things",
            guest: GuestKind::Published,
            run: update_at_rest,
        },
        Scenario {
            id: "V171",
            name: "update-and-restart",
            proves: "an install of this build over a published version in the middle of a sync, with a restart of the Mac right after it, ends that sync with the same things kept",
            guest: GuestKind::Published,
            run: update_and_restart,
        },
        Scenario {
            id: "V172",
            name: "drive-update",
            proves: "with Google Drive, an install of this build over a published version, whose sign-in macOS can keep from the new build, keeps the sync index with the ids of the files, the place in the feed of changes, and the open question; a file that is saved while the profile waits for the sign-in waits here; after the sign-in it goes up, and no file from before is sent again, gets another id, or gets a conflict copy",
            guest: GuestKind::DrivePublished,
            run: drive_update,
        },
        Scenario {
            id: "V173",
            name: "record-a-version",
            proves: "a published version whose daemon is killed in the middle of its work leaves a state with transfers in hand, a failed one, five open questions, a trash, and a removal that is not over; the evidence holds it as `recorded`, for the tests of an update in Tier 1 and Tier E2E",
            guest: GuestKind::Recorded,
            run: record_a_version,
        },
    ]
}

const SCRIPT: &str = include_str!("update_state.py");
/// The longest step of the script waits three times for the end of a sync, 10
/// minutes at most each time.
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(1_800);
/// How long the daemon of this build has to go on with a sync. It reads the
/// ignore files first, and after a start of the Mac it is one of many.
const GOES_ON_WITHIN: Duration = Duration::from_secs(120);

/// Runs one step of the script in the guest and gives what it prints.
fn state(ctx: &Ctx, step: &str) -> Result<String, Failure> {
    let script = ctx.dir().join("update_state.py");
    if !script.is_file() {
        fs::write(&script, SCRIPT)?;
    }
    let command = format!(
        "python3 '{}/{}/update_state.py' {step}",
        guest_results(),
        ctx.slug
    );
    let output = ctx.guest.sh_within(&command, SCRIPT_TIMEOUT)?;
    ensure!(
        output.status.success(),
        "`update_state.py {step}` failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The published version with its state, and its app open, as a person has
/// it. The daemon moves bytes at one rate, whatever the guest does.
fn the_published_version_runs(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install_previous()?;
    state(ctx, "make")?;
    // The first start of the app writes the job files again.
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    ctx.restart_daemon_on_neutral_inputs()?;
    state(ctx, "settle")?;
    state(ctx, "look before")?;
    ctx.shot("before-the-update")
}

fn this_build_answers(ctx: &Ctx) -> Result<(), Failure> {
    wait_daemon_build(ctx, &ctx.build.version)
}

/// Waits until the daemon of this build has transfers in hand, which it has
/// only when the sync of the version before was not over. It takes them after
/// it read the ignore files.
fn goes_on_with_the_sync(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut held = 0;
    wait_until(
        GOES_ON_WITHIN,
        "transfers in hand: the sync was over before the daemon of this build ran",
        || {
            held = (state(ctx, "in-hand").ok())
                .and_then(|printed| printed.trim().parse().ok())
                .unwrap_or(0);
            held > 0
        },
    )?;
    ctx.note(format!(
        "the daemon of this build went on with {held} transfers in hand"
    ));
    Ok(())
}

/// Compares what there is now with what there was, and then uses it.
fn nothing_is_lost(ctx: &mut Ctx) -> Result<(), Failure> {
    state(ctx, "settle")?;
    state(ctx, "look after")?;
    let found: Value = serde_json::from_str(&state(ctx, "compare before after")?)?;
    for note in found["notes"].as_array().into_iter().flatten() {
        ctx.note(note.as_str().unwrap_or_default());
    }
    let faults: Vec<&str> = (found["faults"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect();
    ensure!(faults.is_empty(), "{}", faults.join("; "));
    ctx.shot("after-the-update")?;
    state(ctx, "use").map(drop)
}

fn update_in_a_sync(ctx: &mut Ctx) -> Result<(), Failure> {
    the_published_version_runs(ctx)?;
    state(ctx, "burst")?;
    ctx.install()?;
    this_build_answers(ctx)?;
    goes_on_with_the_sync(ctx)?;
    nothing_is_lost(ctx)
}

fn update_at_rest(ctx: &mut Ctx) -> Result<(), Failure> {
    the_published_version_runs(ctx)?;
    ctx.install()?;
    this_build_answers(ctx)?;
    nothing_is_lost(ctx)
}

fn update_and_restart(ctx: &mut Ctx) -> Result<(), Failure> {
    the_published_version_runs(ctx)?;
    wait_until(
        PROCESS_TIMEOUT,
        "macOS to save the login item of the app",
        || ctx.login_item_saved(),
    )?;
    state(ctx, "burst")?;
    ctx.install()?;
    ctx.restart_guest()?;
    this_build_answers(ctx)?;
    goes_on_with_the_sync(ctx)?;
    nothing_is_lost(ctx)
}

fn record_a_version(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install_previous()?;
    state(ctx, "make 24")?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    ctx.restart_daemon_on_neutral_inputs()?;
    state(ctx, "record")?;
    for file in ["folders.json", "vapor-dir/vapor.json"] {
        ensure!(
            ctx.dir().join("recorded").join(file).is_file(),
            "the recording has no {file}"
        );
    }
    Ok(())
}

// -- Google Drive -------------------------------------------------------

/// How long the profile takes at most to end its work with Google Drive.
const DRIVE_WORK: Duration = Duration::from_secs(240);
/// What the daemon logs when it lost its place in the feed of changes.
const LOST_THE_FEED: &str = "Remote changes cursor did not survive the restart";

/// What the profile with Google Drive knows, and what is in its folder there.
#[derive(Debug, PartialEq)]
struct DriveState {
    /// Each synced file: its path, its hash, its operation id, and its id in
    /// Google Drive.
    index: Vec<String>,
    questions: Vec<String>,
    /// Each file there: its name, its id, and when it was written.
    files: Vec<String>,
    /// How many names there cannot sync, such as one of two files with one name.
    unsyncable: usize,
    /// Each file here: its name, its number, and when it was written.
    here: Vec<String>,
    lost_the_feed: usize,
}

/// Stands for an id of Google Drive in a failure, which can get into a report.
fn in_short(id: &str) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    id.hash(&mut hasher);
    format!("id-{:08x}", hasher.finish() as u32)
}

impl DriveState {
    fn of(ctx: &Ctx, cloud: &CloudSide) -> Result<Self, Failure> {
        let database = format!("{}/vapor.sqlite", state_dir(ctx)?);
        let read = |query: &str| -> Result<Vec<String>, Failure> {
            let rows = (ctx.guest).sh_ok(&format!("sqlite3 -readonly '{database}' \"{query}\""))?;
            Ok(rows.lines().map(str::to_string).collect())
        };
        let there = cloud.listing()?;
        let here = ctx.guest.sh_ok(&format!(
            "cd ~/{LOCAL_ROOT} && find . -type f -exec stat -f '%N %i %m' {{}} +"
        ))?;
        let mut here: Vec<String> = here.lines().map(str::to_string).collect();
        here.sort();
        let lost = ctx.guest.sh_ok(&format!(
            "cat ~/.vapor/logs/vapord.log* | grep -c '{LOST_THE_FEED}' || true"
        ))?;
        Ok(Self {
            index: read(
                "SELECT path_text, content_hash, last_op_id, remote_id FROM sync_index ORDER BY 1",
            )?
            .iter()
            .map(|row| match row.rsplit_once('|') {
                Some((rest, id)) => format!("{rest}|{}", in_short(id)),
                None => row.clone(),
            })
            .collect(),
            questions: read(
                "SELECT id, kind, path_text, question FROM pending_decisions \
                 WHERE resolved_at_ms IS NULL ORDER BY 1",
            )?,
            files: (there.files.iter())
                .map(|(name, file)| {
                    let id = file.id.as_deref().map(in_short);
                    format!("{name} {id:?} {:?}", file.modified)
                })
                .collect(),
            unsyncable: there.unsyncable.len(),
            here,
            lost_the_feed: lost.trim().parse().unwrap_or(usize::MAX),
        })
    }
}

impl DriveState {
    /// Takes a new file out of the state. It has to be this many times in the
    /// sync index, in Google Drive, and here.
    fn takes_out(&mut self, name: &str, wanted: [usize; 3]) -> Result<(), Failure> {
        let mut found = [0; 3];
        let rows = [&mut self.index, &mut self.files, &mut self.here];
        for (rows, found) in rows.into_iter().zip(&mut found) {
            let all = rows.len();
            rows.retain(|row| !row.contains(name));
            *found = all - rows.len();
        }
        ensure!(
            found == wanted,
            "{name} is {found:?} times in the sync index, in Google Drive, and here, expected \
             {wanted:?}"
        );
        Ok(())
    }
}

/// Waits until the profile has no scan and nothing in its queue.
fn drive_is_quiet(ctx: &Ctx) -> Result<(), Failure> {
    wait_until(DRIVE_WORK, "the profile to end its work", || {
        ctx.status()
            .is_some_and(|status| status["reconcile"]["state"] == "idle" && status["queued"] == 0)
    })
}

fn drive_update(ctx: &mut Ctx) -> Result<(), Failure> {
    const FROM_HERE: &str = "from-this-mac.txt";
    const FROM_THERE: &str = "from-another-device.txt";
    const BOTH: &str = "changed-on-both-sides.txt";
    const WAITS: &str = "saved-while-it-waits.txt";
    const AFTER: &str = "from-another-device-after-the-update.txt";
    // The app of this build runs, and starts itself again as the older one.
    ctx.install_previous()?;
    ctx.restart_app()?;
    // Before there is a profile: a daemon of this build would make its state.
    let from = ctx.from.map_or(String::new(), |from| from.version.clone());
    wait_daemon_build(ctx, &from)?;
    let cloud = drive_profile(ctx, &format!("V172 from {from}"))?;
    reaches_drive(ctx, &cloud, FROM_HERE)?;
    cloud.write(FROM_THERE, FROM_THERE.as_bytes())?;
    reaches_this_mac(ctx, FROM_THERE)?;
    reaches_drive(ctx, &cloud, BOTH)?;
    ctx.guest.sh_ok(&format!(
        "mkdir -p ~/{LOCAL_ROOT}/folder && for n in 1 2 3 4 5 6 7 8 9 10; do \
         echo \"file $n\" > ~/{LOCAL_ROOT}/folder/file-$n.txt; done"
    ))?;
    drive_is_quiet(ctx)?;
    // An open question: one file changes on both sides.
    ctx.vapor_ok("pause")?;
    wait_profile_state(ctx, DEFAULT, "paused")?;
    ctx.guest.sh_ok(&format!(
        "echo 'changed on this Mac' > ~/{LOCAL_ROOT}/{BOTH}"
    ))?;
    cloud.write(BOTH, b"changed on another device\n")?;
    ctx.vapor_ok("resume")?;
    ctx.vapor_ok("reconcile")?;
    wait_until(DRIVE_WORK, "the question about the file", || {
        DriveState::of(ctx, &cloud).is_ok_and(|state| state.questions.len() == 1)
    })?;
    drive_is_quiet(ctx)?;
    let before = DriveState::of(ctx, &cloud)?;
    ensure!(
        before.index.len() > 12,
        "the sync index holds {:?} before the update",
        before.index
    );
    let aside = set_aside_lines(ctx)?;
    ctx.shot("before-the-update")?;

    ctx.install()?;
    wait_daemon_build(ctx, &ctx.build.version)?;
    wait_until(DRIVE_WORK, "the profile to run or to ask", || {
        asks_for_a_sign_in(ctx)
            || ctx
                .status()
                .is_some_and(|status| status["profiles"][0]["run"]["state"] == "running")
    })?;
    if asks_for_a_sign_in(ctx) {
        ctx.note("macOS kept the sign-in from this build, so the profile asked for a new one");
        waits_here(ctx, &cloud, WAITS)?;
        ctx.shot("asks-for-the-sign-in")?;
        let mut waiting = DriveState::of(ctx, &cloud)?;
        waiting.takes_out(WAITS, [0, 0, 1])?;
        ensure!(
            waiting == before,
            "the wait for the sign-in changed the state: {waiting:?}, before {before:?}"
        );
        signs_in_again(ctx)?;
    } else {
        ctx.note("this build reads the sign-in of the version before");
        write_here(ctx, WAITS)?;
    }
    is_in_drive(ctx, &cloud, WAITS)?;
    ctx.vapor_ok("reconcile")?;
    drive_is_quiet(ctx)?;

    let mut after = DriveState::of(ctx, &cloud)?;
    after.takes_out(WAITS, [1, 1, 1])?;
    ensure!(
        after == before,
        "after the update the profile has {after:?}, before it had {before:?}"
    );
    ensure!(
        set_aside_lines(ctx)? == aside,
        "the update set the state database aside"
    );
    // The place in the feed still gives what comes next.
    cloud.write(AFTER, AFTER.as_bytes())?;
    reaches_this_mac(ctx, AFTER)?;
    note_requests(ctx);
    ctx.shot("after-the-update")
}
