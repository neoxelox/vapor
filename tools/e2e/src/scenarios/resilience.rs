//! Crash and recovery: the daemon dies mid-transfer, its durable state
//! disappears, the cloud root vanishes under it, and the shipped
//! `vapord` binary does the same job as `vapor run`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use vapor_shared::constants::{self, profile::DEFAULT_PROFILE_ID};

use crate::daemon::DaemonKind;
use crate::diskimage::{DiskImage, ImageFs};
use crate::host::Need;
use crate::logs;
use crate::oracle::sha256_of;
use crate::process::InTurn;
use crate::scenario::{
    CONVERGE_TIMEOUT, Ctx, Expect, SETTLE_QUIET, Scenario, conflict_copy_exists, read_string,
    write_file,
};
use crate::scenarios::cli::{answer_with_its_mark, refusal_code, write_throttle_inputs};
use crate::scenarios::sync::{set_mode, start_primary};
use crate::slow_disk::SlowDisk;
use crate::wait;
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S23",
            name: "sigkill-mid-upload",
            proves: "SIGKILL while a large upload is in flight, then restart: the upload completes, the trees match, nothing is duplicated",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: sigkill_mid_upload,
        },
        Scenario {
            id: "S24",
            name: "sigkill-mid-download",
            proves: "SIGKILL while a large download is in flight, then restart: the download completes and the local copy matches the cloud",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: sigkill_mid_download,
        },
        Scenario {
            id: "S59",
            name: "bandwidth-wait-is-quiet",
            proves: "an upload that waits for bandwidth leaves the daemon near idle: well under half a core while the transfer is held",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: bandwidth_wait_is_quiet,
        },
        Scenario {
            id: "S60",
            name: "conflict-with-slow-download",
            proves: "after a keep-both conflict whose download outlasts the debounce window, the version that won stays in the cloud and both versions end on both sides",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: conflict_with_slow_download,
        },
        Scenario {
            id: "S122",
            name: "slow-write-into-cloud-folder",
            proves: "a file that another program writes slowly into the cloud folder arrives on this device complete, with no conflict copy, a bounded time after the writer ends, and the daemon uses under a second of CPU while the writer writes",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: slow_write_into_cloud_folder,
        },
        Scenario {
            id: "S123",
            name: "file-grows-during-its-upload",
            proves: "a file on this device that grows while its upload runs reaches the cloud complete, with no conflict copy, a bounded time after the writer ends",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: file_grows_during_its_upload,
        },
        Scenario {
            id: "S132",
            name: "save-in-place-during-its-upload",
            proves: "a file that a program saves in place while its upload runs, with the size and the modification time that it had, reaches the cloud as the whole last save: no version that was never on this device lands, and no conflict copy is made",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: save_in_place_during_its_upload,
        },
        Scenario {
            id: "S84",
            name: "state-db-of-a-newer-build",
            proves: "a state database that a newer build wrote, as after the install of an older one, is set aside next to itself at the start, the index is built again from both folders, and a file that left this device while the daemon was down comes back from the cloud: with no index row nothing is deleted on either side",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: state_db_of_a_newer_build,
        },
        Scenario {
            id: "S116",
            name: "save-after-an-unrecorded-upload",
            proves: "an upload that reached the cloud in a daemon that stopped before it recorded the outcome, followed by one more save while the daemon is down, ends with the newest save under the name on both sides and no conflict copy (a state database put back from before the upload stands in for the kill)",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: save_after_an_unrecorded_upload,
        },
        Scenario {
            id: "S151",
            name: "same-bytes-from-another-device-during-an-upload",
            proves: "an edit of a synced file that another device puts in the cloud with the same bytes, while this device still sends it, ends with one file on both sides: no conflict copy, no warning, and nothing sent a second time",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: same_bytes_from_another_device_during_an_upload,
        },
        Scenario {
            id: "S32",
            name: "state-db-lost",
            proves: "with the state DB deleted, a restart rebuilds the index from both trees without losing a file or inventing a conflict copy for identical content",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: state_db_lost,
        },
        Scenario {
            id: "S39",
            name: "shutdown-flushes-debounce",
            proves: "a write reported moments before SIGTERM becomes a durable intent at shutdown and uploads right after the restart",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: shutdown_flushes_debounce,
        },
        Scenario {
            id: "S370",
            name: "a-stop-waits-for-no-disk",
            proves: "a daemon on a disk that takes 1.5 seconds for each write that somebody waits for ends with no such wait and inside its limit; the next daemon knows that the stop was in order, and an edit from right before it goes to the cloud",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: a_stop_waits_for_no_disk,
        },
        Scenario {
            id: "S34",
            name: "cloud-root-vanishes",
            proves: "when the cloud root disappears mid-run sync blocks with an Error state, and when it returns work resumes and converges",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_root_vanishes,
        },
        Scenario {
            id: "S290",
            name: "mount-point-before-the-disk",
            proves: "a sync folder that comes back in two steps, as a disk does (an empty folder at its path, and a few seconds later the folder itself), is asked about as missing only: in the seconds between, vapor status says that Vapor looks again, and no question asks which folder to sync; the same holds for the cloud folder, and what the user saved meanwhile syncs after that",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: mount_point_before_the_disk,
        },
        Scenario {
            id: "S75",
            name: "swapped-cloud-root-removes-nothing",
            proves: "an empty folder where the adopted cloud root was never becomes deletions on this device, also when a sync is asked for before the next check of the root: no local file goes to the trash, a root-replaced decision opens, and reattach sends the local files to the new folder",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: swapped_cloud_root_removes_nothing,
        },
        Scenario {
            id: "S272",
            name: "another-folder-at-the-path-of-the-cloud-folder",
            proves: "another folder takes the path of the cloud folder of a profile that runs, and a sync is asked for before the next check of the root: in two-way, pull-only, and push-only each file of that folder keeps its content and its name, no file on this device changes or goes to the trash, and nothing of either side reaches the other; when the cloud folder is back, an edit and a new file that the user made meanwhile sync with it as the mode says",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: another_folder_at_the_path_of_the_cloud_folder,
        },
        Scenario {
            id: "S43",
            name: "local-root-replaced",
            proves: "an empty folder appearing where the adopted local root was opens a root-replaced decision and syncs nothing; reattach merges the cloud into it with no deletion anywhere",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: local_root_replaced,
        },
        Scenario {
            id: "S44",
            name: "local-root-missing-at-start",
            proves: "a daemon started while the adopted local root is missing parks the profile with a root-missing decision, never re-creates the folder, and resumes on its own when the volume returns",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: local_root_missing_at_start,
        },
        Scenario {
            id: "S192",
            name: "first-local-root-refused",
            proves: "a first local folder that the system refuses to make holds the profile with no question: the status names the folder and the cause, the log gets one line, and the profile starts and syncs with no restart when the permission is there; when that folder goes away later and the system refuses the new one that recreate orders, the status gives the cause in place of the answered question, and the folder is made and filled when the permission is there",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: first_local_root_refused,
        },
        Scenario {
            id: "S225",
            name: "answer-tried-soon-after-repair",
            proves: "an answer to make the local root again that the system refuses is tried again at the pace of the root check: once the permission is there, the folder is made and the profile syncs within the check, not minutes later",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: answer_tried_soon_after_repair,
        },
        Scenario {
            id: "S226",
            name: "failed-row-ends-when-the-path-syncs",
            proves: "a file that the cloud folder refuses for good counts as failed in the status; when the user removes the cause and asks for a sync, the file syncs and the failure ends with it, with no restart",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: failed_row_ends_when_the_path_syncs,
        },
        Scenario {
            id: "S218",
            name: "adopted-local-root-refused",
            proves: "an adopted local folder that the system does not show, under a running daemon and at a start, holds the profile with no question: the status names the folder and the cause and never says that it is missing, no file is deleted on either side, and when the permission is back the profile syncs with no restart what changed on each side in the meantime",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: adopted_local_root_refused,
        },
        Scenario {
            id: "S45",
            name: "cloud-root-deleted-recreate",
            proves: "a deleted cloud root is never re-created on Vapor's own; the root-missing decision answered recreate re-creates it and re-uploads this device's files",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_root_deleted_recreate,
        },
        Scenario {
            id: "S138",
            name: "cloud-root-removed-file-by-file",
            proves: "a cloud root that is removed file by file, its marker and the folder last, removes nothing on this device: each deletion waits for the cloud to stop removing, the root counts as missing first, and the trash stays empty",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_root_removed_file_by_file,
        },
        Scenario {
            id: "S98",
            name: "scan-after-a-new-cloud-root",
            proves: "after recreate for the cloud root, a scan that runs while the uploads still wait for room in the cloud moves no file of this device to the trash: the sync index of the folder before is no evidence of a deletion in the new one",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: scan_after_a_new_cloud_root,
        },
        Scenario {
            id: "S119",
            name: "pull-only-cloud-root-missing-waits",
            proves: "in pull-only, a cloud folder that goes missing holds the profile behind a root-missing question with no answer to choose: vapor decisions says that Vapor waits and how to change the path or the mode, a recreate answer is refused and makes no folder, the device keeps every file, and the folder that is put back lifts the hold and the question",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: pull_only_cloud_root_missing_waits,
        },
        Scenario {
            id: "S120",
            name: "replaced-cloud-root-set-back",
            proves: "another folder at the path of the cloud root holds the profile behind a root-replaced question and deletes nothing; when the adopted folder is put back the hold lifts with no answer, the question goes, and the profile syncs again",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: replaced_cloud_root_set_back,
        },
        Scenario {
            id: "S219",
            name: "an-answer-reaches-the-root-it-names",
            proves: "a root-replaced question names the folder that is there: when a third folder takes the place of the second one, the question is written again under its number with another mark, and the answer with the old mark is refused with the code `versions-changed`; an answer that was taken, and that waits while the daemon is stopped and a fourth folder takes the place, is not applied: the timeline says why, and a new question is about that folder; no file of a folder that the user did not answer for reaches the cloud, and the answer for the folder that is there merges the two sides",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: an_answer_reaches_the_root_it_names,
        },
        Scenario {
            id: "S121",
            name: "push-only-local-root-missing-waits",
            proves: "in push-only, a device folder that goes missing holds the profile behind a root-missing question with no answer to choose: a recreate answer is refused and makes no folder, the cloud folder keeps every file, and the folder that is put back lifts the hold and the question",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: push_only_local_root_missing_waits,
        },
        Scenario {
            id: "S249",
            name: "push-only-mistyped-local-folder-waits",
            proves: "in push-only, a local path that leads to no folder at the first contact holds the profile behind a root-missing question with no answer to choose: Vapor makes no folder there, also after a restart, and the cloud folder keeps every file; when a folder is there, the mirror asks for its confirmation before it runs, and no question is left",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: push_only_mistyped_local_folder_waits,
        },
        Scenario {
            id: "S250",
            name: "pull-only-mistyped-cloud-folder-waits",
            proves: "in pull-only, a cloud path that leads to no folder at the first contact holds the profile the same way: Vapor makes no folder there, the device keeps every file, and the mirror asks for its confirmation when a folder is there",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: pull_only_mistyped_cloud_folder_waits,
        },
        Scenario {
            id: "S159",
            name: "missing-cloud-root-under-another-spelling-waits",
            proves: "a missing cloud root that the user writes another way (through a link to the folder above it) is the adopted root: the profile waits behind a root-missing question and makes no folder, the device keeps every file, and the folder that is put back lifts the hold",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: missing_cloud_root_under_another_spelling_waits,
        },
        Scenario {
            id: "S157",
            name: "local-root-link-gets-another-target",
            proves: "a local root that is a link, and that gets another target while Vapor runs, is a folder that the profile did not adopt: a root-replaced question opens, nothing of the new folder syncs and nothing is deleted, and reattach merges the two folders",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: local_root_link_gets_another_target,
        },
        Scenario {
            id: "S158",
            name: "local-root-respelled",
            proves: "a local root that gets other capitals while Vapor runs, on a volume that folds case, stays the adopted folder and is watched under its new spelling: after the one scan that the new spelling starts, a file written in it reaches the cloud through the watch, with no question, and nothing is copied twice",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: local_root_respelled,
        },
        Scenario {
            id: "S131",
            name: "one-way-reattach-asks-again",
            proves: "in pull-only, reattach of an empty folder at the path of the cloud root holds the profile behind the one-way question, also after a restart, and removes nothing on this device; a yes to that question, which does not say that the new folder is empty, is refused and only gives it the text that says so; the mirror runs over the new folder only after the user confirms pull-only with that text",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: one_way_reattach_asks_again,
        },
        Scenario {
            id: "S150",
            name: "scan-goes-on-past-a-cloud-folder",
            proves: "a cloud folder that cannot be listed (mode 000) is set aside: the scan of the start syncs the changes in the other folders, nothing in the folder changes, the log names it one time, `vapor status` names it with the reason, and it syncs again once it can be listed",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::Unix,
                Need::PosixMode,
            ],
            expect: Expect::Pass,
            run: scan_goes_on_past_a_cloud_folder,
        },
        Scenario {
            id: "S321",
            name: "uploads-go-on-behind-scans",
            proves: "with a user at the device, a long scan of everything runs and a hundred scans of single folders wait for it: each file that is saved meanwhile still goes up at once, and each scan ends once its folder can be listed",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::Unix,
                Need::PosixMode,
            ],
            expect: Expect::Pass,
            run: uploads_go_on_behind_scans,
        },
        Scenario {
            id: "S333",
            name: "numbers-of-a-first-sync",
            proves: "vapor status --json has the numbers of a first sync: the files that are done and all of them, which never go back, also not over a kill of the daemon in the middle, and the bytes that are left; they end when the profile rests, and a later change is no first sync",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: numbers_of_a_first_sync,
        },
        Scenario {
            id: "S353",
            name: "a-long-sync-keeps-the-device-awake",
            proves: "on a Mac, vapor status --json says that the device stays awake while files move; a pause and keepAwake off each end that at once while files are left, and so does the end of the sync; on another system it never says so",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_long_sync_keeps_the_device_awake,
        },
        Scenario {
            id: "S355",
            name: "first-sync-at-full-speed-next-to-a-person",
            proves: "with a user at the device a first sync runs at the ceilings of the idle boost, also after a kill of the daemon in the middle, with the memory ceiling as it was; the battery slows it down and it comes back; after it the usual limits hold, also for a later change, and also for the first sync of a second profile that was added with --fast-first-sync off, across a kill of the daemon",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: first_sync_at_full_speed_next_to_a_person,
        },
        Scenario {
            id: "S354",
            name: "a-file-that-is-always-written-lets-the-device-sleep",
            proves: "a program changes a large file during each of its uploads, so its bytes go up again and again and the file never arrives: the device stays awake for the other files of the first sync, and for that one only until a try found that it changed; it arrives once the program stops",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_file_that_is_always_written_lets_the_device_sleep,
        },
        Scenario {
            id: "S352",
            name: "many-ignore-files-cost-little-memory",
            proves: "300 projects, each with an ignore file of its own, sync while the daemon holds less than 150 MiB of memory, and the rules of each one hide its files",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: many_ignore_files_cost_little_memory,
        },
        Scenario {
            id: "S35",
            name: "vapord-binary",
            proves: "the shipped vapord binary starts, syncs, and shuts down cleanly like vapor run",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: vapord_binary,
        },
    ]
}

/// Bytes of the payload used to keep a transfer in flight long enough
/// to crash the daemon in the middle of it. With `bandwidthPercent: 5`
/// of the assumed link capacity the transfer takes several seconds.
const LARGE_PAYLOAD_BYTES: usize = 6 * 1024 * 1024;

pub(super) fn large_payload(seed: u8) -> Vec<u8> {
    (0..LARGE_PAYLOAD_BYTES)
        .map(|index| (index as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn temp_file_present(directory: &Path) -> bool {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(constants::provider::TEMP_FILE_PREFIX)
        })
}

/// The bytes that the upload in flight has staged in `directory`.
pub(super) fn staged_bytes(directory: &Path) -> u64 {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(constants::provider::TEMP_FILE_PREFIX)
        })
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| metadata.len())
        .max()
        .unwrap_or(0)
}

fn throttle_bandwidth(ctx: &Ctx) -> Result<(), Failure> {
    ctx.cli().slow_link(r#"{"bandwidthPercent": 5}"#)
}

/// CPU time the process has used so far, in seconds (`ps -o cputime`,
/// which prints `[[D-]HH:]MM:SS[.cc]`).
fn cpu_seconds(pid: u32) -> Result<f64, Failure> {
    let output = std::process::Command::new("ps")
        .args(["-o", "cputime=", "-p", &pid.to_string()])
        .output_in_turn()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<f64>().unwrap_or(0.0), clock),
        None => (0.0, text.as_str()),
    };
    let mut seconds = 0.0;
    for part in clock.split(':') {
        let value: f64 = part
            .parse()
            .map_err(|_| Failure::new(format!("cannot read the CPU time of {pid}: {text:?}")))?;
        seconds = seconds * 60.0 + value;
    }
    Ok(days * 86_400.0 + seconds)
}

/// Memory of the process that is in RAM now, in MiB: `ps -o rss`, which
/// counts in KiB on macOS and on Linux. On Linux that is the `VmRSS` of the
/// kernel. macOS leaves out the pages that it compressed, so a Mac that is
/// short of memory shows less than the process holds, and never more.
fn memory_mebibytes(pid: u32) -> Result<u64, Failure> {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output_in_turn()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let kibibytes: u64 = text
        .parse()
        .map_err(|_| Failure::new(format!("cannot read the memory of {pid}: {text:?}")))?;
    Ok(kibibytes / 1024)
}

fn many_ignore_files_cost_little_memory(ctx: &mut Ctx) -> Result<(), Failure> {
    const PROJECTS: usize = 300;
    const MOST: u64 = 150;
    const RULES: &str = "logs\n*.log\nnpm-debug.log*\nyarn-debug.log*\nreport.[0-9]*.json\npids\n\
        *.pid\n*.seed\ncoverage\n*.lcov\nbower_components\nbuild/Release\nnode_modules/\n\
        *.tsbuildinfo\n.eslintcache\n*.tgz\n.env\n.env.*\n!.env.example\n/dist\n__pycache__/\n\
        *.py[cod]\n*.egg-info/\n.coverage.*\n";
    let home = ctx.primary.clone();
    for project in 0..PROJECTS {
        let folder = home.local.join(format!("projects/p{project:03}"));
        let rules = format!("{RULES}own-{project}.txt\n");
        write_file(&folder.join(".gitignore"), rules)?;
        write_file(&folder.join(format!("own-{project}.txt")), "hidden\n")?;
        write_file(&folder.join("src/main.rs"), format!("// {project}\n"))?;
    }
    // The oracle reads no ignore file.
    ctx.oracle_ignore("own-*.txt");
    let daemon = start_primary(ctx)?;
    let pid = ctx.daemon(daemon).pid();
    let mut most = 0;
    ctx.wait_until(CONVERGE_TIMEOUT * 3, "each project in the cloud", || {
        most = most.max(memory_mebibytes(pid).unwrap_or(0));
        (0..PROJECTS).all(|project| {
            let folder = home.cloud.join(format!("projects/p{project:03}"));
            folder.join("src/main.rs").exists() && folder.join(".gitignore").exists()
        })
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    most = most.max(memory_mebibytes(pid)?);
    ctx.note(format!("the daemon held at most {most} MiB"));
    ensure!(most < MOST, "the daemon held {most} MiB");
    for project in 0..PROJECTS {
        let hidden = format!("projects/p{project:03}/own-{project}.txt");
        ensure!(!home.cloud.join(&hidden).exists(), "{hidden} went up");
    }
    Ok(())
}

fn bandwidth_wait_is_quiet(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    // 2% of the capacity the sandbox pins: about 250 KB each second,
    // so the 4 MiB upload below is held for most of its length.
    ctx.cli().slow_link(r#"{"bandwidthPercent": 2}"#)?;
    let daemon = ctx.start_daemon()?;
    let pid = ctx.daemon(daemon).pid();
    let payload: Vec<u8> = (0..4 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let target = home.local.join("held.bin");
    write_file(&target, &payload)?;
    wait::wait_until(
        Duration::from_secs(60),
        "the upload staging temp to appear in the cloud root",
        || temp_file_present(&home.cloud),
    )?;

    let used_before = cpu_seconds(pid)?;
    let started = std::time::Instant::now();
    std::thread::sleep(Duration::from_secs(6));
    let used = cpu_seconds(pid)? - used_before;
    let wall = started.elapsed().as_secs_f64();
    ensure!(
        !home.cloud.join("held.bin").exists(),
        "the upload ended inside the measured window, so the window proves nothing"
    );
    ctx.note(format!(
        "daemon CPU while the upload was held: {used:.2}s over {wall:.1}s"
    ));
    // Whole percent of one core, so the comparison is on integers.
    let core_percent = (used / wall * 100.0).round() as u64;
    ensure!(
        core_percent < 40,
        "the daemon used {core_percent}% of a core while a transfer waited for bandwidth"
    );

    // Full speed again so the upload ends quickly.
    ctx.cli()
        .config_set("resourceLimits", r#"{"bandwidthPercent": 80}"#)?;
    let cloud_copy = home.cloud.join("held.bin");
    wait::wait_until(Duration::from_secs(90), "the upload to complete", || {
        sha256_of(&cloud_copy).ok() == sha256_of(&target).ok()
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

/// Appends `pieces` pieces of `piece_bytes` to `path`, with `pause`
/// between two pieces, as a program does that writes a large file
/// slowly. Each piece has bytes of its own, so no part of the file
/// hashes as the whole.
fn write_slowly(
    path: &Path,
    pieces: usize,
    piece_bytes: usize,
    pause: Duration,
) -> Result<(), Failure> {
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    for index in 0..pieces {
        let byte = u8::try_from((index * 7 + 3) % 251).unwrap_or(0);
        file.write_all(&vec![byte; piece_bytes])?;
        if index + 1 < pieces {
            std::thread::sleep(pause);
        }
    }
    Ok(())
}

/// Bytes the slow writers of the scenarios below write: a piece of one
/// MiB at a time. A transfer that moved one byte a step once the file
/// grew past the size it began with needs minutes for this on any
/// host; whole steps take seconds.
const SLOW_PIECE_BYTES: usize = 1024 * 1024;

fn slow_write_into_cloud_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    // About ten seconds of writing, a piece each 0.15 s.
    const PIECES: usize = 64;
    const ARRIVES_WITHIN: Duration = Duration::from_secs(60);
    // CPU time of the daemon while the program writes. It watches and
    // does nothing else. A daemon that copies the file while it grows,
    // one byte a step, used 5 s of the 10 on a loaded host.
    const CPU_CENTISECONDS_WHILE_WRITTEN: u64 = 100;
    let home = ctx.primary.clone();
    let daemon = start_primary(ctx)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let pid = ctx.daemon(daemon).pid();

    let source = home.cloud.join("big.bin");
    let used_before = cpu_seconds(pid)?;
    let started = std::time::Instant::now();
    write_slowly(
        &source,
        PIECES,
        SLOW_PIECE_BYTES,
        Duration::from_millis(150),
    )?;
    let used = cpu_seconds(pid)? - used_before;
    let written = std::time::Instant::now();
    ctx.note(format!(
        "daemon CPU while the writer wrote: {used:.2}s over {:.1}s",
        written.duration_since(started).as_secs_f64()
    ));

    let target = home.local.join("big.bin");
    let size = (PIECES * SLOW_PIECE_BYTES) as u64;
    ctx.wait_until(ARRIVES_WITHIN, "the whole file on this device", || {
        fs::metadata(&target).is_ok_and(|metadata| metadata.len() == size)
    })?;
    ctx.note(format!(
        "the file arrived {:.1}s after the writer ended",
        written.elapsed().as_secs_f64()
    ));
    ensure!(
        sha256_of(&target)? == sha256_of(&source)?,
        "the file on this device is not the file the program wrote"
    );
    // Whole centiseconds, so the comparison is on integers.
    let centiseconds = (used * 100.0).round() as u64;
    ensure!(
        centiseconds < CPU_CENTISECONDS_WHILE_WRITTEN,
        "the daemon used {used:.2}s of CPU while a program wrote a file into the cloud folder"
    );
    ensure!(
        !conflict_copy_exists(&home.local, "big") && !conflict_copy_exists(&home.cloud, "big"),
        "a file that one program wrote made a conflict copy"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn same_bytes_from_another_device_during_an_upload(ctx: &mut Ctx) -> Result<(), Failure> {
    // The overwrite is on its way for about 10 seconds at the rate
    // that a sandbox pins: its guard reads the old object, then the
    // new bytes go.
    const BYTES: usize = 16 * 1024 * 1024;
    const SETTLES_WITHIN: Duration = Duration::from_secs(90);
    let home = ctx.primary.clone();
    let (file, object) = (home.local.join("big.bin"), home.cloud.join("big.bin"));
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&file, vec![1_u8; BYTES])?;
    ctx.converge_from(&mark, 1, SETTLES_WITHIN)?;
    ctx.wait_same_content(&file, &object, SETTLES_WITHIN)?;
    ctx.settle(SETTLES_WITHIN)?;

    // The same edit on two devices. The file of the other device is
    // written first, outside the two folders, so that only its rename
    // is in the seconds of the upload.
    let edit: Vec<u8> = (0..BYTES).map(|index| (index % 251) as u8).collect();
    let from_the_other_device = home.dir.join("big-from-another-device.bin");
    fs::write(&from_the_other_device, &edit)?;
    // This device saves the edit and starts to send it.
    write_file(&file, &edit)?;
    wait::wait_until(
        Duration::from_secs(60),
        "the upload of the edit to stage its file in the cloud folder",
        || temp_file_present(&home.cloud),
    )?;
    // The other device lands it first, in one step, as a provider puts
    // a file in place.
    fs::rename(&from_the_other_device, &object)?;
    let landed = fs::metadata(&object)?.modified()?;
    ctx.settle(SETTLES_WITHIN)?;

    ensure!(
        !conflict_copy_exists(&home.local, "big") && !conflict_copy_exists(&home.cloud, "big"),
        "the same bytes from two devices made a conflict copy"
    );
    ensure!(
        fs::read(&file)? == edit && fs::read(&object)? == edit,
        "a side does not hold the edit"
    );
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    ensure!(
        log.contains("The cloud object changed while this device sent its version"),
        "the upload of this device ended before the other device wrote, so the run proves \
         nothing"
    );
    ensure!(
        fs::metadata(&object)?.modified()? == landed,
        "the cloud object is not the file that the other device wrote: the edit was sent a \
         second time"
    );
    Ok(())
}

fn file_grows_during_its_upload(ctx: &mut Ctx) -> Result<(), Failure> {
    // 24 MiB at once, then 64 MiB more, a piece each 0.08 s, while the
    // upload of the first 24 MiB runs.
    const FIRST_BYTES: usize = 24 * 1024 * 1024;
    const PIECES: usize = 64;
    const ARRIVES_WITHIN: Duration = Duration::from_secs(90);
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let source = home.local.join("grows.bin");
    let target = home.cloud.join("grows.bin");
    write_file(&source, vec![1_u8; FIRST_BYTES])?;
    wait::wait_until(
        Duration::from_secs(60),
        "the upload staging temp to appear in the cloud root",
        || temp_file_present(&home.cloud),
    )?;
    ensure!(
        !target.exists(),
        "the upload ended before the file grew, so the run proves nothing"
    );
    write_slowly(&source, PIECES, SLOW_PIECE_BYTES, Duration::from_millis(80))?;
    let written = std::time::Instant::now();

    let size = (FIRST_BYTES + PIECES * SLOW_PIECE_BYTES) as u64;
    ctx.wait_until(ARRIVES_WITHIN, "the whole file in the cloud", || {
        fs::metadata(&target).is_ok_and(|metadata| metadata.len() == size)
    })?;
    ctx.note(format!(
        "the file reached the cloud {:.1}s after the writer ended",
        written.elapsed().as_secs_f64()
    ));
    ensure!(
        sha256_of(&target)? == sha256_of(&source)?,
        "the file in the cloud is not the file on this device"
    );
    ensure!(
        !conflict_copy_exists(&home.local, "grows") && !conflict_copy_exists(&home.cloud, "grows"),
        "a file that one program wrote made a conflict copy"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn save_in_place_during_its_upload(ctx: &mut Ctx) -> Result<(), Failure> {
    use std::io::{Seek, SeekFrom, Write};

    const FILE_BYTES: usize = 3 * 1024 * 1024;
    const PART_BYTES: usize = 64 * 1024;
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    // 2% of the capacity that the sandbox pins, about 250 KB each
    // second: an upload of the file takes over ten seconds, so the save
    // below is made while the upload reads the file.
    ctx.cli().slow_link(r#"{"bandwidthPercent": 2}"#)?;
    ctx.start_daemon()?;

    let source = home.local.join("ledger.bin");
    let target = home.cloud.join("ledger.bin");
    let first_save: Vec<u8> = (0..FILE_BYTES as u32).map(|i| (i % 251) as u8).collect();
    write_file(&source, &first_save)?;
    let saved_at = fs::metadata(&source)?.modified()?;
    wait::wait_until(
        Duration::from_secs(60),
        "the upload to have read the start of the file",
        || staged_bytes(&home.cloud) >= PART_BYTES as u64,
    )?;

    // A program saves two parts of the file in place, and puts the
    // time of the file back: the start, which the upload has read, and
    // the end, which it has not read yet. The size and the time of the
    // file say nothing after that. Only its bytes do.
    let mut file = fs::File::options().write(true).open(&source)?;
    file.write_all(&[0xA5; PART_BYTES])?;
    file.seek(SeekFrom::Start((FILE_BYTES - PART_BYTES) as u64))?;
    file.write_all(&[0x5A; PART_BYTES])?;
    file.sync_all()?;
    file.set_modified(saved_at)?;
    drop(file);
    ensure!(
        staged_bytes(&home.cloud) < (FILE_BYTES - PART_BYTES) as u64 && !target.exists(),
        "the upload read the end of the file before the save, so the run proves nothing"
    );

    // What the cloud holds when the file first gets its name there.
    ctx.wait_until(Duration::from_secs(150), "the file in the cloud", || {
        target.exists()
    })?;
    ensure!(
        sha256_of(&target)? == sha256_of(&source)?,
        "the cloud holds a version that was never on this device: the start of one save and the end of the next"
    );
    ctx.cli()
        .config_set("resourceLimits", r#"{"bandwidthPercent": 80}"#)?;
    ensure!(
        !conflict_copy_exists(&home.local, "ledger")
            && !conflict_copy_exists(&home.cloud, "ledger"),
        "a file that one program wrote made a conflict copy"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn conflict_with_slow_download(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let body = |seed: u8| -> Vec<u8> {
        (0..1_200_000u32)
            .map(|i| (i as u8).wrapping_mul(17).wrapping_add(seed))
            .collect()
    };
    let local = home.local.join("doc.bin");
    let cloud = home.cloud.join("doc.bin");
    let mark = ctx.mark();
    write_file(&local, body(1))?;
    ctx.converge_from(&mark, 1, Duration::from_secs(60))?;
    ctx.wait_exists(&cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // 1% of the pinned capacity: a 1.2 MB transfer takes about ten
    // seconds. The local edit starts to upload; the cloud changes under
    // it, so the upload loses the race and the daemon renames the local
    // edit to a conflict copy and queues the download of the cloud's
    // version. That download outlasts the debounce window in which the
    // daemon's own rename is reported.
    ctx.cli()
        .config_set("resourceLimits", r#"{"bandwidthPercent": 1}"#)?;
    std::thread::sleep(Duration::from_secs(3));
    write_file(&local, body(3))?;
    wait::wait_until(
        Duration::from_secs(60),
        "the upload of the local edit to be in flight",
        || temp_file_present(&home.cloud),
    )?;
    write_file(&cloud, body(2))?;
    std::thread::sleep(Duration::from_secs(30));
    ctx.cli()
        .config_set("resourceLimits", r#"{"bandwidthPercent": 80}"#)?;
    ctx.wait_until(
        Duration::from_secs(120),
        "a keep-both copy of the local edit on both sides",
        || {
            crate::scenario::conflict_copy_exists(&home.local, "doc")
                && crate::scenario::conflict_copy_exists(&home.cloud, "doc")
        },
    )?;
    ctx.settle(Duration::from_secs(120))?;

    ensure!(
        cloud.exists(),
        "the version that won the conflict is gone from the cloud"
    );
    ensure!(
        fs::read(&cloud)? == body(2),
        "the cloud keeps the cloud's version under the original name"
    );
    ensure!(
        fs::read(&local)? == body(2),
        "this device holds the cloud's version under the original name"
    );
    for root in [&home.local, &home.cloud] {
        let copy = crate::scenario::conflict_copies(root, "doc")
            .next()
            .ok_or_else(|| Failure::new("no conflict copy"))?;
        ensure!(
            fs::read(&copy)? == body(3),
            "the conflict copy under {} holds the local edit",
            root.display()
        );
    }
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    Ok(())
}

fn sigkill_mid_upload(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    throttle_bandwidth(ctx)?;
    let daemon = ctx.start_daemon()?;
    let payload = large_payload(1);
    let target = home.local.join("big.bin");
    write_file(&target, &payload)?;
    // The staging temp in the cloud root is the product's own signal
    // that the upload is in flight.
    wait::wait_until(
        Duration::from_secs(60),
        "the upload staging temp to appear in the cloud root",
        || temp_file_present(&home.cloud),
    )?;
    let mid_transfer = temp_file_present(&home.cloud) && !home.cloud.join("big.bin").exists();
    ctx.kill_daemon(daemon)?;
    ctx.note(format!("kill landed mid-transfer: {mid_transfer}"));
    // Restore full speed so the recovery upload finishes quickly.
    ctx.cli()
        .config_set("resourceLimits", r#"{"bandwidthPercent": 25}"#)?;
    ctx.start_daemon()?;
    let cloud_copy = home.cloud.join("big.bin");
    wait::wait_until(
        Duration::from_secs(90),
        "the upload to complete after the restart",
        || sha256_of(&cloud_copy).ok() == sha256_of(&target).ok(),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let uploads: Vec<_> = fs::read_dir(&home.cloud)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("big"))
        .collect();
    ensure!(
        uploads == ["big.bin"],
        "the cloud root holds something other than the one upload: {uploads:?}"
    );
    if temp_file_present(&home.cloud) {
        ctx.note(
            "an orphaned staging temp from the crash remains until the stale-temp reaper runs",
        );
    }
    Ok(())
}

fn sigkill_mid_download(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.cloud)?;
    let payload = large_payload(2);
    let source = home.cloud.join("big.bin");
    write_file(&source, &payload)?;
    ctx.configure_scope(&home)?;
    throttle_bandwidth(ctx)?;
    let daemon = ctx.start_daemon()?;
    // The startup reconcile finds the cloud-only file and downloads it.
    wait::wait_until(
        Duration::from_secs(60),
        "the download staging temp to appear in the local root",
        || temp_file_present(&home.local),
    )?;
    let mid_transfer = temp_file_present(&home.local) && !home.local.join("big.bin").exists();
    ctx.kill_daemon(daemon)?;
    ctx.note(format!("kill landed mid-transfer: {mid_transfer}"));
    ctx.cli()
        .config_set("resourceLimits", r#"{"bandwidthPercent": 25}"#)?;
    ctx.start_daemon()?;
    let local_copy = home.local.join("big.bin");
    wait::wait_until(
        Duration::from_secs(90),
        "the download to complete after the restart",
        || sha256_of(&local_copy).ok() == sha256_of(&source).ok(),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        fs::read(&source)? == payload,
        "the cloud original changed during the download recovery"
    );
    Ok(())
}

fn state_db_lost(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    for index in 1..=3 {
        write_file(
            &home.local.join(format!("doc-{index}.txt")),
            format!("payload {index}\n"),
        )?;
    }
    write_file(&home.local.join("nested/deep.txt"), "nested payload\n")?;
    ctx.converge_from(&mark, 4, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("nested/deep.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;

    // Every durable byte the daemon had is gone; both trees survive.
    let state_dir = home.dir.join(constants::runtime::STATE_DIRECTORY_NAME);
    for entry in fs::read_dir(&state_dir)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(constants::runtime::SQLITE_DATABASE_FILE_NAME) {
            fs::remove_file(entry.path())?;
        }
    }
    ensure!(
        !home.state_db().exists(),
        "state DB still present after deletion"
    );

    ctx.start_daemon()?;
    ctx.settle(Duration::from_secs(60))?;
    let db = ctx.db();
    ensure!(
        db.sync_index_count().unwrap_or(0) >= 4,
        "the rebuilt index does not cover the synced files: {:?}",
        db.sync_index_count()
    );
    let conflicts: Vec<_> = fs::read_dir(&home.local)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("~conflict-"))
        .collect();
    ensure!(
        conflicts.is_empty(),
        "identical content on both sides produced conflict copies: {conflicts:?}"
    );
    Ok(())
}

fn state_db_of_a_newer_build(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("keep.txt"), "stays on both sides\n")?;
    write_file(&home.local.join("comes-back.txt"), "removed while down\n")?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;

    // The database as a newer build left it: the same file, with a
    // schema number that this build does not know. The harness writes
    // it; the daemon only reads it.
    let database = home.state_db();
    {
        let connection = rusqlite::Connection::open(&database)
            .map_err(|error| Failure::new(format!("open the state DB: {error}")))?;
        connection
            .execute(
                "UPDATE schema_meta SET schema_version = schema_version + 1",
                [],
            )
            .map_err(|error| Failure::new(format!("rewrite the schema version: {error}")))?;
    }
    // While the daemon is down: one file leaves this device, one is
    // new. The index that could say "this was synced, so the removal
    // is a deletion" is the one that is set aside.
    fs::remove_file(home.local.join("comes-back.txt"))?;
    write_file(&home.local.join("new.txt"), "written while down\n")?;

    ctx.start_daemon()?;
    ctx.wait_exists(&home.cloud.join("new.txt"), Duration::from_secs(60))?;
    ctx.wait_exists(&home.local.join("comes-back.txt"), Duration::from_secs(60))?;
    ctx.settle(Duration::from_secs(60))?;
    ensure!(
        home.cloud.join("comes-back.txt").is_file() && home.cloud.join("keep.txt").is_file(),
        "a database that was set aside is no evidence for a deletion: nothing leaves the cloud"
    );

    let state_dir = home.dir.join(constants::runtime::STATE_DIRECTORY_NAME);
    let set_aside: Vec<String> = fs::read_dir(&state_dir)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".schema-v"))
        .collect();
    ensure!(
        set_aside.len() == 1,
        "the database of the newer build is kept next to the new one: {set_aside:?}"
    );
    let db = ctx.db();
    ensure!(
        db.sync_index_count().unwrap_or(0) >= 3,
        "the index was built again from both folders: {:?}",
        db.sync_index_count()
    );
    let conflicts: Vec<_> = fs::read_dir(&home.local)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("~conflict-"))
        .collect();
    ensure!(
        conflicts.is_empty(),
        "identical content on both sides produced conflict copies: {conflicts:?}"
    );
    Ok(())
}

fn save_after_an_unrecorded_upload(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let doc = home.local.join("doc.txt");
    let object = home.cloud.join("doc.txt");
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&doc, "the first save\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(&doc, &object, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;

    // The state database before the next upload. Put back after that
    // upload, with the record that the daemon writes when it sends an
    // upload, it is the database of a daemon that was killed after the
    // upload reached the cloud and before it recorded the outcome: a
    // kill in that moment is the same state, and it is not a moment a
    // scenario can hit for sure.
    let database = home.state_db();
    let state_dir = database.parent().unwrap_or(&home.dir).to_path_buf();
    let saved = home.dir.join("state-before-the-upload");
    copy_database_files(&state_dir, &saved, &database)?;

    let second = ctx.start_daemon()?;
    let mark = ctx.mark();
    write_file(&doc, "the second save\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(&doc, &object, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(second)?;
    // The op-id and the content hash of the second upload, as its
    // record held them before the outcome replaced the record.
    let (path, op_id, content_hash) = {
        let connection = rusqlite::Connection::open(&database)
            .map_err(|error| Failure::new(format!("open the state DB: {error}")))?;
        connection
            .query_row(
                "SELECT path_text, last_op_id, content_hash FROM sync_index
                 WHERE path_text LIKE '%/doc.txt'",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .map_err(|error| Failure::new(format!("read the row of doc.txt: {error}")))?
    };
    for entry in fs::read_dir(&state_dir)?.flatten() {
        if is_database_file(&entry.path(), &database) {
            fs::remove_file(entry.path())?;
        }
    }
    copy_database_files(&saved, &state_dir, &database)?;
    {
        let connection = rusqlite::Connection::open(&database)
            .map_err(|error| Failure::new(format!("open the state DB: {error}")))?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or_default();
        connection
            .execute(
                "INSERT INTO state_entries (key, value, updated_at_ms) VALUES (?1, ?2, ?3)",
                rusqlite::params![
                    constants::state::upload_record_key(&path),
                    constants::state::upload_record_value(&path, &[(op_id, content_hash, now_ms)]),
                    now_ms
                ],
            )
            .map_err(|error| Failure::new(format!("write the record of the upload: {error}")))?;
    }

    // The user saves once more while no daemon runs.
    write_file(&doc, "the third save\n")?;
    ctx.start_daemon()?;
    wait::wait_until(
        Duration::from_secs(60),
        "the third save to reach the cloud",
        || fs::read_to_string(&object).ok().as_deref() == Some("the third save\n"),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let copies: Vec<String> = [&home.local, &home.cloud]
        .into_iter()
        .flat_map(|root| fs::read_dir(root).into_iter().flatten().flatten())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("~conflict-"))
        .collect();
    ensure!(
        copies.is_empty(),
        "one writer must get no conflict copy: {copies:?}"
    );
    ensure!(
        read_string(&doc)? == "the third save\n",
        "the newest save must hold the name on this device"
    );
    Ok(())
}

/// Whether `path` is the state database or a file that SQLite keeps
/// next to it (the log and the index of its log).
fn is_database_file(path: &Path, database: &Path) -> bool {
    let (Some(name), Some(base)) = (path.file_name(), database.file_name()) else {
        return false;
    };
    name.to_string_lossy()
        .starts_with(base.to_string_lossy().as_ref())
}

fn copy_database_files(from: &Path, to: &Path, database: &Path) -> Result<(), Failure> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)?.flatten() {
        if is_database_file(&entry.path(), database) {
            fs::copy(entry.path(), to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

fn shutdown_flushes_debounce(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    // Let the startup reconcile finish so the queue is idle first.
    ctx.settle(CONVERGE_TIMEOUT)?;
    let db = ctx.db();
    let before = db.enqueue_high_water().unwrap_or(0);
    // A name without an extension debounces on the longest window
    // (several seconds). Give the watcher a moment to deliver the
    // event, then stop the daemon well inside that window.
    write_file(
        &home.local.join("late-note"),
        "written just before shutdown\n",
    )?;
    std::thread::sleep(Duration::from_millis(500));
    ctx.stop_daemon(first)?;
    let after = db.enqueue_high_water().unwrap_or(0);
    ensure!(
        after > before,
        "the shutdown flush did not enqueue the pending write (high water {before} -> {after})"
    );
    ensure!(
        logs::contains(&home.daemon_log(), "intents_flushed=1"),
        "the shutdown log line does not report one flushed intent"
    );
    // The intent is durable; the next daemon executes it before any
    // reconcile could have found the file.
    ctx.start_daemon()?;
    ctx.wait_same_content(
        &home.local.join("late-note"),
        &home.cloud.join("late-note"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle_home(&home, Duration::from_secs(6), CONVERGE_TIMEOUT)?;
    Ok(())
}

fn mount_point_before_the_disk(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    write_file(&home.local.join("before.txt"), "before\n")?;
    ctx.wait_exists(&home.cloud.join("before.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // No warning about a replaced root is allowed: the scan of the log is
    // the proof that nobody was asked.
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("Local root is missing");
    ctx.allow_warning("cloud root");
    let cli = ctx.cli();
    for (count, root) in [&home.local, &home.cloud].into_iter().enumerate() {
        let away = ctx.sandbox.root.join(format!("away-{count}"));
        fs::rename(root, &away)?;
        wait_open_decision(
            &cli,
            constants::decision::KIND_ROOT_MISSING,
            Duration::from_secs(60),
        )?;
        let saved = format!("saved-{count}.txt");
        write_file(&away.join(&saved), "saved on the disk\n")?;

        fs::create_dir(root)?;
        ctx.wait_until(
            Duration::from_secs(30),
            "the status to say that Vapor looks again",
            || {
                cli.status()
                    .is_some_and(|status| status.run.reason.contains("Vapor looks at it again"))
            },
        )?;
        vapor_platform::fs_ops::remove_empty_folder(root)?;
        fs::rename(&away, root)?;
        cli.wait_run_state("running", Duration::from_secs(60))?;
        for side in [&home.local, &home.cloud] {
            ctx.wait_exists(&side.join(&saved), CONVERGE_TIMEOUT)?;
        }
        ctx.settle(CONVERGE_TIMEOUT)?;
    }
    Ok(())
}

fn cloud_root_vanishes(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("before.txt"), "before the outage\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("before.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The cloud root goes away (an unmounted volume, a renamed folder).
    let parked = ctx.sandbox.root.join("parked-cloud");
    fs::rename(&home.cloud, &parked)?;
    write_file(
        &home.local.join("during.txt"),
        "written during the outage\n",
    )?;
    let cli = ctx.cli();
    cli.wait_run_state("error", Duration::from_secs(60))?;
    ensure!(
        !home.cloud.exists(),
        "the daemon recreated the cloud root while it was parked"
    );

    // The volume comes back with its content intact.
    fs::rename(&parked, &home.cloud)?;
    cli.wait_run_state("running", Duration::from_secs(60))?;
    ctx.wait_exists(&home.cloud.join("during.txt"), Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_warning("cloud root");
    Ok(())
}

/// The open decision of `kind`, once the daemon has opened it.
pub(crate) fn wait_open_decision(
    cli: &crate::cli::Cli,
    kind: &str,
    timeout: Duration,
) -> Result<serde_json::Value, Failure> {
    let mut found = None;
    wait::wait_until(timeout, &format!("a {kind} decision to open"), || {
        let Ok(report) = cli.json(&["decisions", "list", "--json"]) else {
            return false;
        };
        found = report["decisions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|decision| decision["kind"] == kind && decision["choice"].is_null())
            .cloned();
        found.is_some()
    })?;
    found.ok_or_else(|| Failure::new(format!("no open {kind} decision")))
}

fn local_root_replaced(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        home.local.join(".vapor-root").is_file() && home.cloud.join(".vapor-root").is_file(),
        "adoption writes a marker into both roots"
    );

    // The volume is swapped for an empty folder at the same path.
    let parked = ctx.sandbox.root.join("parked-local");
    fs::rename(&home.local, &parked)?;
    fs::create_dir_all(&home.local)?;
    let cli = ctx.cli();
    let decision = wait_open_decision(&cli, "root-replaced", Duration::from_secs(60))?;
    ensure!(
        decision["evidence"]["side"] == "local",
        "wrong side: {decision}"
    );
    cli.wait_run_state("error", Duration::from_secs(30))?;
    let status = cli
        .status()
        .ok_or_else(|| Failure::new("status did not answer"))?;
    ensure!(status.decisions == 1, "status must count the open decision");
    // Nothing moves while the question is open.
    std::thread::sleep(Duration::from_secs(5));
    ensure!(
        home.cloud.join("kept.txt").is_file(),
        "the empty folder must not be mirrored into the cloud"
    );
    ensure!(
        !home.local.join("kept.txt").exists(),
        "nothing is synced into a folder that was not adopted"
    );

    let id = decision["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "reattach"])?;
    cli.wait_run_state("running", Duration::from_secs(60))?;
    ctx.wait_exists(&home.local.join("kept.txt"), Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        home.local.join(".vapor-root").is_file(),
        "the reattached folder carries a marker"
    );
    ensure!(
        parked.join("kept.txt").is_file(),
        "the parked volume is untouched"
    );
    ctx.allow_warning("Sync root replaced");
    Ok(())
}

/// A folder with one file, ready to take the place of a root. With an
/// `identity` it is a sync folder of another profile.
fn another_folder(
    ctx: &Ctx,
    name: &str,
    identity: Option<&str>,
) -> Result<std::path::PathBuf, Failure> {
    let folder = ctx.sandbox.root.join(format!("folder-{name}"));
    write_file(&folder.join(format!("only-in-{name}.txt")), name)?;
    if let Some(identity) = identity {
        let marker = serde_json::json!({
            "rootId": identity,
            "createdAtMs": 1,
            "createdBy": "another-device",
        });
        write_file(&folder.join(".vapor-root"), marker.to_string())?;
    }
    Ok(folder)
}

/// The open root-replaced question, once it names the folder with
/// `identity`, or a folder that has none.
fn question_about(ctx: &Ctx, identity: Option<&str>) -> Result<serde_json::Value, Failure> {
    let cli = ctx.cli();
    let mut asked = None;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        &format!("a question about the folder {identity:?}"),
        || {
            asked = wait_open_decision(&cli, "root-replaced", Duration::from_secs(5))
                .ok()
                .filter(|asked| asked["evidence"]["found_identity"].as_str() == identity);
            asked.is_some()
        },
    )?;
    asked.ok_or_else(|| Failure::new(format!("no question about the folder {identity:?}")))
}

fn an_answer_reaches_the_root_it_names(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    let [second, third, fourth] = [
        another_folder(ctx, "second", Some("identity-two"))?,
        another_folder(ctx, "third", Some("identity-three"))?,
        another_folder(ctx, "fourth", None)?,
    ];
    let swap = |parked: &Path, next: &Path| -> Result<(), Failure> {
        fs::rename(&home.local, parked)?;
        fs::rename(next, &home.local)?;
        Ok(())
    };
    let only_the_kept_file_is_in_the_cloud = |when: &str| {
        let files: Vec<String> = fs::read_dir(&home.cloud)?
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with('.'))
            .collect();
        ensure!(files == ["kept.txt"], "{when}, the cloud holds {files:?}");
        Ok::<(), Failure>(())
    };

    // The user reads the question about the second folder, and then the
    // third one takes its place.
    swap(&ctx.sandbox.root.join("parked-first"), &second)?;
    let read = question_about(ctx, Some("identity-two"))?;
    swap(&ctx.sandbox.root.join("parked-second"), &third)?;
    let now = question_about(ctx, Some("identity-three"))?;
    ensure!(
        now["id"] == read["id"] && now["mark"] != read["mark"],
        "the number stays and the mark changes: {read}, then {now}"
    );
    let refused = answer_with_its_mark(&cli, &read, "reattach")?;
    let code = refusal_code(&refused)?;
    ensure!(code == "versions-changed", "the code is {code}");
    cli.wait_run_state("error", Duration::from_secs(30))?;
    only_the_kept_file_is_in_the_cloud("after the refused answer")?;

    // An answer about the third folder waits for the daemon, and the
    // fourth folder takes the place before it starts.
    ctx.stop_daemon(first)?;
    let taken = answer_with_its_mark(&cli, &now, "reattach")?;
    ensure!(
        taken.code == Some(0),
        "the answer with the mark of now is taken: {}",
        taken.combined()
    );
    swap(&ctx.sandbox.root.join("parked-third"), &fourth)?;
    ctx.start_daemon_in(&home, DaemonKind::CliRun, false)?;
    let last = question_about(ctx, None)?;
    ensure!(
        last["id"] != now["id"],
        "the answered question is closed, and another one asks: {last}"
    );
    let reason = format!("decision {} asks about it", last["id"]);
    ctx.wait_until(CONVERGE_TIMEOUT, "the timeline to say why", || {
        cli.json(&["timeline", "--json"])
            .is_ok_and(|timeline| timeline.to_string().contains(&reason))
    })?;
    cli.wait_run_state("error", Duration::from_secs(30))?;
    only_the_kept_file_is_in_the_cloud("after the answer that waited")?;

    let taken = answer_with_its_mark(&cli, &last, "reattach")?;
    ensure!(
        taken.code == Some(0),
        "the answer for the folder that is there is taken: {}",
        taken.combined()
    );
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("only-in-fourth.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.local.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for name in ["second", "third"] {
        ensure!(
            !home.cloud.join(format!("only-in-{name}.txt")).exists(),
            "a file of the {name} folder is in the cloud"
        );
    }
    ctx.allow_warning("Sync root replaced");
    ctx.allow_warning("Sync root changed while its question was open");
    Ok(())
}

fn one_way_reattach_asks_again(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.local)?;
    write_file(&home.cloud.join("kept.txt"), "kept\n")?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "pull-only")?;
    let first = ctx.start_daemon_confirming_one_way()?;
    ctx.wait_exists(&home.local.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // An empty folder takes the place of the cloud folder, the source
    // of truth of pull-only.
    let parked = ctx.sandbox.root.join("parked-cloud");
    fs::rename(&home.cloud, &parked)?;
    fs::create_dir_all(&home.cloud)?;
    let cli = ctx.cli();
    let decision = wait_open_decision(&cli, "root-replaced", Duration::from_secs(60))?;
    let question = decision["question"].as_str().unwrap_or_default();
    ensure!(
        question.contains("confirm pull-only again"),
        "the question must say that pull-only is confirmed again: {question}"
    );
    let id = decision["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "reattach"])?;

    // The answer adopts another folder: the mirror asks again, and the
    // device keeps its files until the user confirms, across a restart.
    let held = |ctx: &Ctx| {
        let cli = ctx.cli();
        ctx.wait_until(
            CONVERGE_TIMEOUT,
            "status to say that pull-only needs its confirmation again",
            || {
                cli.status().is_some_and(|status| {
                    status.run.state == "error"
                        && status
                            .run
                            .reason
                            .contains("pull-only needs your confirmation")
                })
            },
        )?;
        // Long enough for a scan and a mirror removal, if anything let
        // them run.
        std::thread::sleep(Duration::from_secs(6));
        ensure!(
            home.local.join("kept.txt").is_file(),
            "a reattach emptied this device with no confirmation"
        );
        let trash = cli.json(&["trash", "list", "--json"])?;
        ensure!(
            trash["entries"].as_array().is_some_and(Vec::is_empty),
            "a reattach put files in the trash with no confirmation: {trash}"
        );
        Ok::<(), Failure>(())
    };
    held(ctx)?;
    ctx.stop_daemon(first)?;
    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon_in(&home, kind, false)?;
    held(ctx)?;

    // The question does not say that the new folder is empty.
    ctx.confirm_one_way_too_early(&home)?;
    held(ctx)?;

    // The user confirms: the device becomes a copy of the new folder.
    ctx.confirm_one_way(&home)?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.local.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        parked.join("kept.txt").is_file(),
        "the parked cloud folder is untouched"
    );
    ctx.allow_warning("Sync root replaced");
    Ok(())
}

fn swapped_cloud_root_removes_nothing(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let names: Vec<String> = (0..5).map(|index| format!("kept-{index}.txt")).collect();
    let mark = ctx.mark();
    for name in &names {
        write_file(&home.local.join(name), format!("kept: {name}\n"))?;
    }
    ctx.converge_from(&mark, names.len() as i64, CONVERGE_TIMEOUT)?;
    for name in &names {
        ctx.wait_exists(&home.cloud.join(name), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The volume goes away, and an empty folder is at its mount point.
    // In that folder every file is "gone" from the cloud. The user
    // asks for a sync at once, before the next check of the root.
    let parked = ctx.sandbox.root.join("parked-cloud");
    fs::rename(&home.cloud, &parked)?;
    fs::create_dir_all(&home.cloud)?;
    let cli = ctx.cli();
    cli.reconcile()?;
    let decision = wait_open_decision(&cli, "root-replaced", Duration::from_secs(60))?;
    ensure!(
        decision["evidence"]["side"] == "cloud",
        "wrong side: {decision}"
    );
    // Nothing moves while the question is open.
    std::thread::sleep(Duration::from_secs(5));
    for name in &names {
        ensure!(
            home.local.join(name).is_file(),
            "{name} left this device because its cloud folder was swapped"
        );
    }
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "a swapped cloud folder put files in the trash: {trash}"
    );

    // The user says that the new folder is the cloud folder now.
    let id = decision["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "reattach"])?;
    cli.wait_run_state("running", Duration::from_secs(60))?;
    for name in &names {
        ctx.wait_exists(&home.cloud.join(name), Duration::from_secs(60))?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    for name in &names {
        ensure!(
            home.local.join(name).is_file() && parked.join(name).is_file(),
            "{name} is gone from this device or from the parked volume"
        );
    }
    ctx.allow_warning("Sync root replaced");
    Ok(())
}

/// Everything in `folder` by its name, with the content of each file.
fn everything_in(folder: &Path) -> Result<BTreeMap<String, String>, Failure> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let content = if path.is_dir() {
            "a folder".to_string()
        } else {
            read_string(&path)?
        };
        found.insert(name.into_owned(), content);
    }
    Ok(found)
}

fn another_folder_at_the_path_of_the_cloud_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    for mode in ["two-way", "pull-only", "push-only"] {
        let home = match mode {
            "two-way" => ctx.primary.clone(),
            other => ctx.new_home(other)?,
        };
        let synced = if mode == "pull-only" {
            &home.cloud
        } else {
            &home.local
        };
        for name in ["synced.txt", "edited.txt"] {
            write_file(&synced.join(name), "of the profile\n")?;
        }
        ctx.configure_scope(&home)?;
        let cli = ctx.cli_for(&home);
        cli.config_set("syncMode", mode)?;
        let kind = ctx.paths.daemon_kind;
        let daemon = ctx.start_daemon_in(&home, kind, mode == "two-way")?;
        if mode != "two-way" {
            ctx.confirm_one_way(&home)?;
            cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
        }
        for name in ["synced.txt", "edited.txt"] {
            ctx.wait_same_content(
                &home.local.join(name),
                &home.cloud.join(name),
                CONVERGE_TIMEOUT,
            )?;
        }
        ctx.settle_home(&home, SETTLE_QUIET, CONVERGE_TIMEOUT)?;

        // A disk with files of its own mounts where the cloud folder was.
        // The user works on, and asks for a sync at once.
        let other = ctx.sandbox.root.join(format!("other-{mode}"));
        let parked = ctx.sandbox.root.join(format!("parked-{mode}"));
        for name in ["synced.txt", "edited.txt", "theirs.txt"] {
            write_file(&other.join(name), "of another folder\n")?;
        }
        let theirs = everything_in(&other)?;
        fs::rename(&home.cloud, &parked)?;
        fs::rename(&other, &home.cloud)?;
        write_file(&home.local.join("edited.txt"), "an edit\n")?;
        write_file(&home.local.join("new.txt"), "a new file\n")?;
        let ours = everything_in(&home.local)?;
        cli.reconcile()?;
        let decision = wait_open_decision(&cli, "root-replaced", Duration::from_secs(60))?;
        ensure!(
            decision["evidence"]["side"] == "cloud",
            "{mode}: wrong side: {decision}"
        );
        std::thread::sleep(Duration::from_secs(5));
        let (there, here) = (everything_in(&home.cloud)?, everything_in(&home.local)?);
        ensure!(
            there == theirs,
            "{mode}: the other folder changed: {theirs:?} is now {there:?}"
        );
        ensure!(
            here == ours,
            "{mode}: this device took something of the other folder: {ours:?} is now {here:?}"
        );
        let trash = cli.json(&["trash", "list", "--json"])?;
        ensure!(
            trash["entries"].as_array().is_some_and(Vec::is_empty),
            "{mode}: the other folder put files in the trash: {trash}"
        );

        // The disk leaves, and the cloud folder is back.
        fs::rename(&home.cloud, &other)?;
        fs::rename(&parked, &home.cloud)?;
        cli.wait_run_state("running", Duration::from_secs(60))?;
        let (edited, new_file) = match mode {
            // The device has no rights over the content.
            "pull-only" => ("of the profile\n", None),
            _ => ("an edit\n", Some("a new file\n")),
        };
        let as_the_mode_says = |root: &Path| {
            read_string(&root.join("synced.txt")).is_ok_and(|text| text == "of the profile\n")
                && read_string(&root.join("edited.txt")).is_ok_and(|text| text == edited)
                && read_string(&root.join("new.txt")).ok().as_deref() == new_file
                && !root.join("theirs.txt").exists()
        };
        ctx.wait_until(
            Duration::from_secs(90),
            &format!("{mode}: what the user did meanwhile is on both sides"),
            || as_the_mode_says(&home.local) && as_the_mode_says(&home.cloud),
        )?;
        ctx.settle_home(&home, SETTLE_QUIET, CONVERGE_TIMEOUT)?;
        ensure!(
            everything_in(&other)? == theirs,
            "{mode}: the other folder changed after it left"
        );
        ctx.stop_daemon(daemon)?;
    }
    ctx.allow_warning("Sync root replaced");
    Ok(())
}

fn local_root_missing_at_start(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;

    // The volume is not plugged in when the daemon starts.
    let parked = ctx.sandbox.root.join("parked-local");
    fs::rename(&home.local, &parked)?;
    // The daemon comes up serving status with the profile parked, so
    // Running is not what to wait for here.
    ctx.start_daemon_in(&home, DaemonKind::CliRun, false)?;
    let cli = ctx.cli();
    cli.wait_run_state("error", Duration::from_secs(30))?;
    let decision = wait_open_decision(&cli, "root-missing", Duration::from_secs(60))?;
    ensure!(
        decision["evidence"]["side"] == "local",
        "wrong side: {decision}"
    );
    let status = cli
        .status()
        .ok_or_else(|| Failure::new("status did not answer"))?;
    let reason = status
        .profiles
        .first()
        .map(|profile| profile.run.reason.clone())
        .unwrap_or_default();
    ensure!(
        reason.contains("is missing"),
        "the profile must say why it is parked: {reason:?}"
    );
    std::thread::sleep(Duration::from_secs(3));
    ensure!(
        !home.local.exists(),
        "an adopted root is never re-created on Vapor's own"
    );
    ensure!(
        home.cloud.join("kept.txt").is_file(),
        "the cloud is untouched"
    );

    // The volume returns: the profile is composed again and syncs.
    fs::rename(&parked, &home.local)?;
    cli.wait_run_state("running", Duration::from_secs(60))?;
    let mark = ctx.mark();
    write_file(&home.local.join("after.txt"), "after the volume returned\n")?;
    ctx.converge_from(&mark, 1, Duration::from_secs(60))?;
    ctx.wait_exists(&home.cloud.join("after.txt"), Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let open = crate::scenarios::modes::open_decisions(&cli)?;
    ensure!(
        open.is_empty(),
        "the question is withdrawn once the root is back: {open:?}"
    );
    ctx.allow_warning("Local root is missing");
    Ok(())
}

fn first_local_root_refused(ctx: &mut Ctx) -> Result<(), Failure> {
    const HOLD_LINE: &str = "Cannot make the local root";
    let locked = ctx.sandbox.root.join("locked");
    fs::create_dir_all(&locked)?;
    let mut home = ctx.primary.clone();
    home.local = locked.join("sync");
    ctx.primary = home.clone();
    ctx.register_home(home.clone());
    write_file(&home.cloud.join("from-cloud.txt"), "from the cloud\n")?;
    ctx.configure_scope(&home)?;
    set_mode(&locked, 0o555)?;

    // The daemon comes up serving status with the profile on hold, so
    // Running is not what to wait for here.
    ctx.start_daemon_in(&home, DaemonKind::CliRun, false)?;
    let cli = ctx.cli();
    cli.wait_run_state("error", Duration::from_secs(30))?;
    let reason = || {
        cli.status()
            .and_then(|status| {
                status
                    .profiles
                    .first()
                    .map(|profile| profile.run.reason.clone())
            })
            .unwrap_or_default()
    };
    let says_why = |reason: &str| {
        reason.contains(&home.local.display().to_string()) && reason.contains("permission denied")
    };
    ensure!(
        says_why(&reason()),
        "the status must name the folder and why it is not made: {:?}",
        reason()
    );
    // Longer than the time between two tries.
    std::thread::sleep(Duration::from_secs(
        constants::engine::ROOT_CHECK_INTERVAL_SECONDS + 3,
    ));
    let open = crate::scenarios::modes::open_decisions(&cli)?;
    ensure!(
        open.is_empty(),
        "a folder that Vapor makes itself is no question: {open:?}"
    );
    let lines = fs::read_to_string(home.daemon_log())?
        .lines()
        .filter(|line| line.contains(HOLD_LINE))
        .count();
    ensure!(
        lines == 1,
        "the hold gets one line in the log, whatever the number of tries: {lines}"
    );

    set_mode(&locked, 0o755)?;
    cli.wait_run_state("running", Duration::from_secs(60))?;
    ctx.wait_exists(&home.local.join("from-cloud.txt"), CONVERGE_TIMEOUT)?;
    let mark = ctx.mark();
    write_file(&home.local.join("after.txt"), "after the permission\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("after.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The folder is adopted now. When it goes away, Vapor asks, and the
    // system refuses the new folder that the answer orders.
    fs::remove_dir_all(&home.local)?;
    set_mode(&locked, 0o555)?;
    let decision = wait_open_decision(&cli, "root-missing", Duration::from_secs(60))?;
    let id = decision["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "recreate"])?;
    wait::wait_until(
        Duration::from_secs(60),
        "the status to say why the folder is not made again",
        || says_why(&reason()),
    )?;
    ensure!(!home.local.exists(), "the system refused the folder");

    set_mode(&locked, 0o755)?;
    // Longer than the time between two tries of the answer.
    cli.wait_run_state(
        "running",
        Duration::from_secs(2 * constants::engine::ROOT_CHECK_INTERVAL_SECONDS),
    )?;
    for name in ["from-cloud.txt", "after.txt"] {
        ctx.wait_exists(&home.local.join(name), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_warning(HOLD_LINE);
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("Could not apply an answered decision");
    Ok(())
}

fn adopted_local_root_refused(ctx: &mut Ctx) -> Result<(), Failure> {
    const HOLD_LINE: &str = "Cannot read the local root";
    let above = ctx.sandbox.root.join("above");
    fs::create_dir_all(&above)?;
    let mut home = ctx.primary.clone();
    home.local = above.join("sync");
    ctx.primary = home.clone();
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    let running = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let cli = ctx.cli();
    let holds_with_its_cause = |when: &str| -> Result<(), Failure> {
        cli.wait_run_state("error", Duration::from_secs(60))?;
        // Longer than the time between two looks at the folder.
        std::thread::sleep(Duration::from_secs(
            constants::engine::ROOT_CHECK_INTERVAL_SECONDS + 3,
        ));
        let reason = cli
            .status()
            .and_then(|status| {
                status
                    .profiles
                    .first()
                    .map(|profile| profile.run.reason.clone())
            })
            .unwrap_or_default();
        ensure!(
            reason.contains(&format!("cannot read {}", home.local.display()))
                && reason.contains("permission denied"),
            "{when}: the status must name the folder and the cause: {reason:?}"
        );
        let open = crate::scenarios::modes::open_decisions(&cli)?;
        ensure!(
            open.is_empty(),
            "{when}: a folder that the system does not show is no question: {open:?}"
        );
        ensure!(
            home.cloud.join("kept.txt").is_file(),
            "{when}: the cloud copy was deleted"
        );
        Ok(())
    };

    // One line for each hold, whatever the number of looks.
    let hold_lines = || -> Result<usize, Failure> {
        Ok(fs::read_to_string(home.daemon_log())?
            .lines()
            .filter(|line| line.contains(HOLD_LINE))
            .count())
    };

    // Both sides change while the system refuses the folder. The local
    // file changes through a second name, so no event tells of it.
    let second_name = ctx.sandbox.root.join("second-name.txt");
    fs::hard_link(home.local.join("kept.txt"), &second_name)?;
    set_mode(&above, 0o000)?;
    write_file(&home.cloud.join("meanwhile.txt"), "meanwhile\n")?;
    fs::write(&second_name, "kept and changed\n")?;
    holds_with_its_cause("while the daemon runs")?;
    let lines = hold_lines()?;
    ensure!(
        lines == 1,
        "while the daemon runs: {lines} lines for a hold"
    );
    set_mode(&above, 0o755)?;
    cli.wait_run_state("running", Duration::from_secs(60))?;
    ctx.wait_exists(&home.local.join("meanwhile.txt"), CONVERGE_TIMEOUT)?;
    wait::wait_until(
        CONVERGE_TIMEOUT,
        "the cloud copy to have the change that was made during the hold",
        || {
            fs::read_to_string(home.cloud.join("kept.txt"))
                .is_ok_and(|text| text == "kept and changed\n")
        },
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    set_mode(&above, 0o000)?;
    ctx.stop_daemon(running)?;
    write_file(&home.cloud.join("later.txt"), "later\n")?;
    let before = hold_lines()?;
    // The daemon comes up serving status with the profile on hold, so
    // Running is not what to wait for here.
    ctx.start_daemon_in(&home, DaemonKind::CliRun, false)?;
    holds_with_its_cause("at a start")?;
    let lines = hold_lines()? - before;
    ensure!(lines == 1, "at a start: {lines} lines for a hold");
    set_mode(&above, 0o755)?;
    cli.wait_run_state("running", Duration::from_secs(60))?;
    ctx.wait_exists(&home.local.join("later.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        home.local.join("kept.txt").is_file() && home.cloud.join("kept.txt").is_file(),
        "a refused look was taken for a deletion"
    );
    ctx.allow_warning(HOLD_LINE);
    Ok(())
}

fn answer_tried_soon_after_repair(ctx: &mut Ctx) -> Result<(), Failure> {
    let above = ctx.sandbox.root.join("above");
    fs::create_dir_all(&above)?;
    let mut home = ctx.primary.clone();
    home.local = above.join("sync");
    ctx.primary = home.clone();
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The folder goes, and the system refuses the new one that the
    // answer orders.
    let cli = ctx.cli();
    fs::remove_dir_all(&home.local)?;
    set_mode(&above, 0o555)?;
    let decision = wait_open_decision(&cli, "root-missing", Duration::from_secs(60))?;
    let id = decision["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "recreate"])?;
    let says_why = || {
        cli.status()
            .and_then(|status| {
                status
                    .profiles
                    .first()
                    .map(|profile| profile.run.reason.clone())
            })
            .is_some_and(|reason| {
                reason.contains(&home.local.display().to_string())
                    && reason.contains("permission denied")
            })
    };
    wait::wait_until(
        Duration::from_secs(60),
        "the status to say why the folder is not made",
        says_why,
    )?;
    // Past the third try. On the waits of the other answers that try
    // comes 65 seconds after the first, and the fourth 10 minutes after
    // it: longer than the scaled deadline below.
    std::thread::sleep(Duration::from_secs(75));
    ensure!(!home.local.exists(), "the system refused the folder");

    // The user gives the permission, and does nothing else.
    set_mode(&above, 0o755)?;
    cli.wait_run_state(
        "running",
        Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS + 10),
    )?;
    ctx.wait_exists(&home.local.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("Could not apply an answered decision");
    Ok(())
}

#[cfg(unix)]
fn failed_row_ends_when_the_path_syncs(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    // The write below reaches the daemon as an event, after the first
    // scan.
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // A folder of the cloud folder that is a link out of it: the
    // provider refuses each write through it, for good. No ignore rule
    // covers the name.
    let outside = ctx.sandbox.root.join("outside");
    fs::create_dir_all(&outside)?;
    std::os::unix::fs::symlink(&outside, home.cloud.join("linked"))?;
    write_file(
        &home.local.join("linked").join("a.txt"),
        "refused for good\n",
    )?;
    let cli = ctx.cli();
    let failed = || cli.status().map_or(0, |status| status.failed);
    wait::wait_until(CONVERGE_TIMEOUT, "the upload to fail for good", || {
        failed() > 0
    })?;
    ensure!(
        fs::read_dir(&outside)?.next().is_none(),
        "a file was written out of the cloud folder"
    );

    // A scan of everything while the link is there: the cause stays, and
    // so does the failure. The request writes a `reconcile` entry too;
    // the end of the scan is the entry that says so.
    let last_scan = || {
        crate::scenarios::sync::timeline_of(&cli, constants::timeline::KIND_RECONCILE)
            .map(|entries| {
                entries.into_iter().rfind(|entry| {
                    entry["message"]
                        .as_str()
                        .is_some_and(|message| message.starts_with("reconcile completed"))
                })
            })
            .unwrap_or_default()
    };
    let scanned_before = last_scan();
    cli.ok(&["reconcile"])?;
    wait::wait_until(CONVERGE_TIMEOUT, "the scan to end", || {
        last_scan() != scanned_before
    })?;
    ensure!(
        failed() > 0,
        "a scan ended the failure while its cause stays"
    );
    // The scan cannot list the folder through the link, and sets it
    // aside.
    ctx.allow_warning("Cannot list a cloud folder");

    // The user removes the link and asks for a sync.
    fs::remove_file(home.cloud.join("linked"))?;
    cli.ok(&["reconcile"])?;
    ctx.wait_exists(&home.cloud.join("linked").join("a.txt"), CONVERGE_TIMEOUT)?;
    wait::wait_until(
        Duration::from_secs(30),
        "the failure to end with the file in sync",
        || failed() == 0,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_error("Intent failed terminally");
    Ok(())
}

#[cfg(not(unix))]
fn failed_row_ends_when_the_path_syncs(_ctx: &mut Ctx) -> Result<(), Failure> {
    Err(Failure::new("a link in the cloud folder needs a Unix host"))
}

fn cloud_root_deleted_recreate(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    fs::remove_dir_all(&home.cloud)?;
    let cli = ctx.cli();
    let decision = wait_open_decision(&cli, "root-missing", Duration::from_secs(60))?;
    ensure!(
        decision["evidence"]["side"] == "cloud",
        "wrong side: {decision}"
    );
    cli.wait_run_state("error", Duration::from_secs(30))?;
    std::thread::sleep(Duration::from_secs(3));
    ensure!(
        !home.cloud.exists(),
        "an adopted cloud root is never re-created on Vapor's own"
    );
    ensure!(
        home.local.join("kept.txt").is_file(),
        "this device is untouched"
    );

    let id = decision["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "recreate"])?;
    cli.wait_run_state("running", Duration::from_secs(60))?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        home.cloud.join(".vapor-root").is_file(),
        "the re-created root is adopted afresh"
    );
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("cloud root");
    Ok(())
}

fn cloud_root_removed_file_by_file(ctx: &mut Ctx) -> Result<(), Failure> {
    // Shorter than the quiet that a cloud deletion waits for, with
    // room for a slow host, and longer than the feed needs to report
    // one removal before the next one.
    const BETWEEN_TWO_REMOVALS: Duration = Duration::from_millis(500);

    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let names: Vec<String> = (0..12)
        .map(|index| format!("album/photo-{index:02}.jpg"))
        .collect();
    let mark = ctx.mark();
    for name in &names {
        write_file(&home.local.join(name), format!("{name}\n"))?;
    }
    ctx.converge_from(&mark, names.len() as i64, CONVERGE_TIMEOUT)?;
    for name in &names {
        ctx.wait_exists(&home.cloud.join(name), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    // What a removal of the whole folder looks like to a device that
    // watches it: the files go one after the other, then the marker,
    // then the folder.
    let all_here = || names.iter().all(|name| home.local.join(name).is_file());
    for name in &names {
        fs::remove_file(home.cloud.join(name))?;
        wait::hold_for(
            BETWEEN_TWO_REMOVALS,
            "every file stays on this device while the cloud folder loses its files",
            all_here,
        )?;
    }
    fs::remove_file(home.cloud.join(".vapor-root"))?;
    wait::hold_for(
        BETWEEN_TWO_REMOVALS,
        "every file stays on this device after the cloud folder lost its marker",
        all_here,
    )?;
    fs::remove_dir_all(&home.cloud)?;

    let cli = ctx.cli();
    let decision = wait_open_decision(&cli, "root-missing", Duration::from_secs(60))?;
    ensure!(
        decision["evidence"]["side"] == "cloud",
        "wrong side: {decision}"
    );
    cli.wait_run_state("error", Duration::from_secs(30))?;
    // Longer than the quiet: a deletion that only waited would go on
    // in this time.
    wait::hold_for(
        Duration::from_secs(5),
        "every file stays on this device while the cloud root is missing",
        all_here,
    )?;
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "the removal of the cloud root put files of this device in the trash: {trash}"
    );

    let id = decision["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "recreate"])?;
    cli.wait_run_state("running", Duration::from_secs(60))?;
    for name in &names {
        ctx.wait_exists(&home.cloud.join(name), Duration::from_secs(60))?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        all_here(),
        "the answer to the question removed files of this device"
    );
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("cloud root");
    Ok(())
}

fn scan_after_a_new_cloud_root(ctx: &mut Ctx) -> Result<(), Failure> {
    use std::io::Write;

    let mut home = ctx.primary.clone();
    // The cloud folder sits on a small volume of its own, so the test
    // can take its room away: an upload that finds no room waits for
    // 15 minutes, and that is how the files of a new cloud folder stay
    // in the queue while scans run.
    let image = DiskImage::create(&ctx.sandbox.root, "cloud-volume", 64, ImageFs::Apfs)?;
    home.cloud = image.mount_point.join("cloud");
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    let cli = ctx.cli();
    let names: Vec<String> = (0..3).map(|index| format!("kept-{index}.bin")).collect();
    let mark = ctx.mark();
    for (seed, name) in names.iter().enumerate() {
        write_file(
            &home.local.join(name),
            vec![0x40u8 + seed as u8; 2 * 1024 * 1024],
        )?;
    }
    ctx.converge_from(&mark, names.len() as i64, Duration::from_secs(120))?;
    for name in &names {
        ctx.wait_exists(&home.cloud.join(name), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    fs::remove_dir_all(&home.cloud)?;
    let decision = wait_open_decision(&cli, "root-missing", Duration::from_secs(60))?;
    // A paused daemon applies the answer and starts no transfer. The
    // folder is there before the volume fills up.
    cli.pause()?;
    cli.wait_run_state("paused", CONVERGE_TIMEOUT)?;
    let id = decision["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "recreate"])?;
    ctx.wait_exists(&home.cloud.join(".vapor-root"), CONVERGE_TIMEOUT)?;
    let filler = image.mount_point.join("filler.bin");
    let mut file = fs::File::create(&filler)?;
    let chunk = vec![0xA5u8; 1024 * 1024];
    let mut filled = 0usize;
    while file.write_all(&chunk).is_ok() {
        filled += 1;
        ensure!(filled < 128, "a 64 MiB volume took more than 128 MiB");
    }
    let _ = file.sync_all();
    drop(file);
    cli.resume()?;

    // The scan that the answer starts merges the two sides and deletes
    // nothing. Its flag covers that one scan, and it is gone from the
    // state database when the scan ends. Its uploads find no room.
    let database = ctx.db();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the scan of the answer to end with its uploads waiting for room",
        || {
            cli.status()
                .is_some_and(|status| status.run.reason.contains("uploads wait"))
                && database.scalar_i64(
                    "SELECT COUNT(*) FROM state_entries WHERE key = 'reconcile.merge_without_deletions';",
                ) == Some(0)
        },
    )?;
    ctx.allow_warning("The cloud has no room");

    // A scan that the user asks for, and one more, while the files
    // wait for their upload. Each of them is on this device and not in
    // the new cloud folder. That is no deletion made in the cloud. A
    // deletion that a scan queues waits a few seconds before it is
    // planned, so each scan gets more time than that.
    let nothing_left = || {
        names.iter().all(|name| home.local.join(name).is_file())
            && cli
                .json(&["trash", "list", "--json"])
                .is_ok_and(|trash| trash["entries"].as_array().is_some_and(Vec::is_empty))
    };
    let scans_in_the_queue = || {
        database.scalar_i64("SELECT COUNT(*) FROM queue_intents WHERE kind = 'reconcile_subtree';")
    };
    for _ in 0..2 {
        // The hold starts when the scan has ended: the scan is what
        // queues a deletion, and the window is for what follows it.
        // A read that finds the database busy gives no value, and no
        // value is no baseline.
        let mut queued_before = None;
        ctx.wait_until(CONVERGE_TIMEOUT, "a read of the queue", || {
            queued_before = database.enqueue_high_water();
            queued_before.is_some()
        })?;
        let queued_before = queued_before.unwrap_or_default();
        cli.reconcile()?;
        ctx.wait_until(
            CONVERGE_TIMEOUT,
            "the scan that was asked for to end",
            || {
                database
                    .enqueue_high_water()
                    .is_some_and(|queued| queued > queued_before)
                    && scans_in_the_queue() == Some(0)
            },
        )?;
        wait::hold_for(
            Duration::from_secs(15),
            "no file of this device goes to the trash while its upload waits",
            nothing_left,
        )?;
    }
    ensure!(
        names.iter().all(|name| !home.cloud.join(name).exists()),
        "an upload got through to a volume with no room, so the scans proved nothing"
    );

    // Room comes back, and the request brings the uploads forward.
    fs::remove_file(&filler)?;
    cli.reconcile()?;
    for name in &names {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(nothing_left(), "a file left this device after the uploads");
    ctx.allow_warning("Sync root is missing");
    ctx.keep_alive(Box::new(image));
    Ok(())
}

/// The root-missing question of a mode that makes no empty folder on
/// `side`: it offers no answer, `vapor decisions` says what the user can
/// do, and an answer is refused with the same words. Returns its id.
fn question_with_no_answer(ctx: &Ctx, side: &str) -> Result<String, Failure> {
    let cli = ctx.cli();
    let decision = wait_open_decision(&cli, "root-missing", Duration::from_secs(60))?;
    ensure!(
        decision["evidence"]["side"] == side,
        "wrong side: {decision}"
    );
    ensure!(
        decision["options"].as_array().is_some_and(Vec::is_empty),
        "the question offers an answer: {decision}"
    );
    let listed = cli.ok(&["decisions", "list"])?;
    let flag = if side == "local" {
        "--local"
    } else {
        "--cloud"
    };
    ensure!(
        listed.contains("Vapor waits for the folder")
            && listed.contains(&format!(
                "vapor profiles set {DEFAULT_PROFILE_ID} {flag} <PATH>"
            ))
            && listed.contains("--mode two-way")
            && !listed.contains("--choose"),
        "vapor decisions list does not say what to do: {listed}"
    );
    let id = decision["id"].as_i64().unwrap_or_default().to_string();
    let answer = cli.run(&["decisions", "resolve", &id, "--choose", "recreate"])?;
    ensure!(
        !answer.success() && answer.combined().contains("Vapor waits for the folder"),
        "recreate was not refused with what to do: {}",
        answer.combined()
    );
    let shown = cli.json(&["decisions", "show", &id, "--json"])?;
    ensure!(
        shown["choice"].is_null(),
        "the refused answer changed the question: {shown}"
    );
    Ok(id)
}

fn pull_only_cloud_root_missing_waits(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.cloud)?;
    fs::create_dir_all(&home.local)?;
    write_file(&home.cloud.join("kept.txt"), "kept\n")?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "pull-only")?;
    ctx.start_daemon_confirming_one_way()?;
    ctx.wait_exists(&home.local.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The cloud folder goes away (moved, deleted, a volume unplugged).
    let parked = ctx.sandbox.root.join("parked-cloud");
    fs::rename(&home.cloud, &parked)?;
    question_with_no_answer(ctx, "cloud")?;
    std::thread::sleep(Duration::from_secs(3));
    ensure!(
        !home.cloud.exists(),
        "a pull-only profile made a cloud folder"
    );
    ensure!(
        home.local.join("kept.txt").is_file(),
        "a file left this device while its source of truth was missing"
    );

    // The folder is put back: the profile goes on, and the question goes.
    fs::rename(&parked, &home.cloud)?;
    let cli = ctx.cli();
    cli.wait_run_state("running", Duration::from_secs(60))?;
    let open = crate::scenarios::modes::open_decisions(&cli)?;
    ensure!(
        open.is_empty(),
        "the question stays once the folder is back: {open:?}"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("cloud root");
    Ok(())
}

#[cfg(unix)]
fn missing_cloud_root_under_another_spelling_waits(ctx: &mut Ctx) -> Result<(), Failure> {
    // Longer than the first check of a profile that is composed again
    // for the new path, and than one check of the root after it.
    const NOTHING_IS_MADE: Duration =
        Duration::from_secs(2 * constants::engine::ROOT_CHECK_INTERVAL_SECONDS);

    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The folder goes away (a disk that is not plugged in).
    let parked = ctx.sandbox.root.join("parked-cloud");
    fs::rename(&home.cloud, &parked)?;
    let cli = ctx.cli();
    let decision = wait_open_decision(&cli, "root-missing", Duration::from_secs(60))?;
    ensure!(
        decision["evidence"]["side"] == "cloud",
        "wrong side: {decision}"
    );

    // The user writes the path of the root through a link to the
    // folder above it: the same folder, under another spelling.
    let parent = home
        .cloud
        .parent()
        .ok_or_else(|| Failure::new("the cloud folder has no parent"))?;
    let name = home
        .cloud
        .file_name()
        .ok_or_else(|| Failure::new("the cloud folder has no name"))?;
    let alias = ctx.sandbox.root.join("cloud-alias");
    std::os::unix::fs::symlink(parent, &alias)?;
    cli.config_set("cloudRoot", &alias.join(name).to_string_lossy())?;
    wait::hold_for(
        NOTHING_IS_MADE,
        "no folder is made where the adopted cloud root was",
        || !home.cloud.exists(),
    )?;
    let decision = wait_open_decision(&cli, "root-missing", Duration::from_secs(60))?;
    ensure!(
        decision["evidence"]["side"] == "cloud",
        "wrong side: {decision}"
    );
    cli.wait_run_state(constants::run_state::ERROR, Duration::from_secs(30))?;
    ensure!(
        home.local.join("kept.txt").is_file(),
        "a file left this device while the cloud root was missing"
    );

    // The folder is put back: the profile goes on, and the question goes.
    fs::rename(&parked, &home.cloud)?;
    cli.wait_run_state(constants::run_state::RUNNING, Duration::from_secs(60))?;
    let open = crate::scenarios::modes::open_decisions(&cli)?;
    ensure!(
        open.is_empty(),
        "the question stays once the folder is back: {open:?}"
    );
    ensure!(
        home.cloud.join("kept.txt").is_file(),
        "the cloud root came back without its file"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("cloud root");
    Ok(())
}

#[cfg(not(unix))]
fn missing_cloud_root_under_another_spelling_waits(_ctx: &mut Ctx) -> Result<(), Failure> {
    Err(Failure::new("a link to a folder needs a Unix host"))
}

#[cfg(unix)]
fn local_root_link_gets_another_target(ctx: &mut Ctx) -> Result<(), Failure> {
    // The question waits for a check of the root, and a few seconds
    // more show that nothing moves while it is open.
    const NOTHING_MOVES: Duration = Duration::from_secs(5);

    let home = ctx.primary.clone();
    let first = ctx.sandbox.root.join("first-local");
    let second = ctx.sandbox.root.join("second-local");
    fs::create_dir_all(&first)?;
    fs::create_dir_all(&second)?;
    write_file(&second.join("other.txt"), "in the other folder\n")?;
    if let Some(parent) = home.local.parent() {
        fs::create_dir_all(parent)?;
    }
    std::os::unix::fs::symlink(&first, &home.local)?;
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The link leads to another folder now.
    fs::remove_file(&home.local)?;
    std::os::unix::fs::symlink(&second, &home.local)?;
    let cli = ctx.cli();
    let decision = wait_open_decision(&cli, "root-replaced", Duration::from_secs(60))?;
    ensure!(
        decision["evidence"]["side"] == "local",
        "wrong side: {decision}"
    );
    cli.wait_run_state(constants::run_state::ERROR, Duration::from_secs(30))?;
    wait::hold_for(
        NOTHING_MOVES,
        "nothing syncs while the question is open",
        || {
            !home.cloud.join("other.txt").exists()
                && home.cloud.join("kept.txt").is_file()
                && first.join("kept.txt").is_file()
                && !second.join("kept.txt").exists()
        },
    )?;

    // The user takes the folder: the two folders merge, with no
    // deletion on either side.
    let id = decision["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "reattach"])?;
    cli.wait_run_state(constants::run_state::RUNNING, Duration::from_secs(60))?;
    ctx.wait_exists(&home.cloud.join("other.txt"), Duration::from_secs(60))?;
    ctx.wait_exists(&second.join("kept.txt"), Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        first.join("kept.txt").is_file(),
        "the folder that the link left is untouched"
    );
    ctx.allow_warning("Sync root replaced");
    Ok(())
}

#[cfg(not(unix))]
fn local_root_link_gets_another_target(_ctx: &mut Ctx) -> Result<(), Failure> {
    Err(Failure::new("a link to a folder needs a Unix host"))
}

fn local_root_respelled(ctx: &mut Ctx) -> Result<(), Failure> {
    const RECONCILE_QUEUED: &str = "Queued startup whole-scope reconcile";

    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The folder gets other capitals. The path of the configuration
    // still names it on this volume.
    let name = home
        .local
        .file_name()
        .ok_or_else(|| Failure::new("the local folder has no name"))?
        .to_string_lossy()
        .to_uppercase();
    let respelled = home.local.with_file_name(&name);
    // The rename reports the root itself, and the reconcile that it
    // starts finds what is in the folder at that moment. The file that
    // shows the watcher comes after it.
    let log = home.daemon_log();
    let reconciles = || {
        fs::read_to_string(&log)
            .map(|text| text.matches(RECONCILE_QUEUED).count())
            .unwrap_or_default()
    };
    let before = reconciles();
    fs::rename(&home.local, &respelled)?;
    ctx.wait_until(
        Duration::from_secs(60),
        "a reconcile after the new spelling",
        || reconciles() > before,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    write_file(&respelled.join("after.txt"), "after the new spelling\n")?;
    ctx.wait_exists(&home.cloud.join("after.txt"), Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    let open = crate::scenarios::modes::open_decisions(&cli)?;
    ensure!(open.is_empty(), "a question opened: {open:?}");
    let names: Vec<String> = fs::read_dir(&home.cloud)?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    ensure!(
        names.len() == 2,
        "the cloud holds a copy or a conflict: {names:?}"
    );
    Ok(())
}

fn replaced_cloud_root_set_back(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let names: Vec<String> = (0..3).map(|index| format!("kept-{index}.txt")).collect();
    let mark = ctx.mark();
    for name in &names {
        write_file(&home.local.join(name), format!("kept: {name}\n"))?;
    }
    ctx.converge_from(&mark, names.len() as i64, CONVERGE_TIMEOUT)?;
    for name in &names {
        ctx.wait_exists(&home.cloud.join(name), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    // Another folder takes the place of the cloud root.
    let parked = ctx.sandbox.root.join("parked-cloud");
    fs::rename(&home.cloud, &parked)?;
    fs::create_dir_all(&home.cloud)?;
    let cli = ctx.cli();
    let decision = wait_open_decision(&cli, "root-replaced", Duration::from_secs(60))?;
    ensure!(
        decision["evidence"]["side"] == "cloud",
        "wrong side: {decision}"
    );
    std::thread::sleep(Duration::from_secs(3));
    for name in &names {
        ensure!(
            home.local.join(name).is_file(),
            "{name} left this device because its cloud folder was replaced"
        );
    }

    // The adopted folder is put back. No answer is needed.
    vapor_platform::fs_ops::remove_empty_folder(&home.cloud)?;
    fs::rename(&parked, &home.cloud)?;
    cli.wait_run_state("running", Duration::from_secs(60))?;
    let open = crate::scenarios::modes::open_decisions(&cli)?;
    ensure!(
        open.is_empty(),
        "the question stays once the adopted folder is back: {open:?}"
    );
    let mark = ctx.mark();
    write_file(&home.local.join("after.txt"), "after the folder is back\n")?;
    ctx.converge_from(&mark, 1, Duration::from_secs(60))?;
    ctx.wait_exists(&home.cloud.join("after.txt"), Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for name in &names {
        ensure!(
            home.local.join(name).is_file() && home.cloud.join(name).is_file(),
            "{name} is gone from one side"
        );
    }
    ctx.allow_warning("Sync root replaced");
    Ok(())
}

fn push_only_local_root_missing_waits(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.cloud)?;
    fs::create_dir_all(&home.local)?;
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "push-only")?;
    ctx.start_daemon_confirming_one_way()?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The folder on this device goes away (a volume unplugged).
    let parked = ctx.sandbox.root.join("parked-local");
    fs::rename(&home.local, &parked)?;
    question_with_no_answer(ctx, "local")?;
    std::thread::sleep(Duration::from_secs(3));
    ensure!(
        !home.local.exists(),
        "a push-only profile made a device folder"
    );
    ensure!(
        home.cloud.join("kept.txt").is_file(),
        "a file left the cloud folder while its source of truth was missing"
    );

    // The folder is put back: the profile goes on, and the question goes.
    fs::rename(&parked, &home.local)?;
    let cli = ctx.cli();
    cli.wait_run_state("running", Duration::from_secs(60))?;
    let open = crate::scenarios::modes::open_decisions(&cli)?;
    ensure!(
        open.is_empty(),
        "the question stays once the folder is back: {open:?}"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("Local root is missing");
    ctx.allow_warning("local root");
    Ok(())
}

fn push_only_mistyped_local_folder_waits(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    a_mirror_waits_for_its_source(ctx, "push-only", "local", &home.local, &home.cloud)
}

fn pull_only_mistyped_cloud_folder_waits(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    a_mirror_waits_for_its_source(ctx, "pull-only", "cloud", &home.cloud, &home.local)
}

/// `source` is the path that the mirror copies from, with no folder at
/// it, and `target` holds files. The user says yes to the mirror each
/// time it asks.
fn a_mirror_waits_for_its_source(
    ctx: &mut Ctx,
    mode: &str,
    side: &str,
    source: &Path,
    target: &Path,
) -> Result<(), Failure> {
    // Longer than the first check of a profile, and than one check of
    // its roots after it.
    const NOTHING_IS_MADE: Duration =
        Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS + 8);

    let home = ctx.primary.clone();
    let files = ["one.txt", "two.txt", "three.txt"];
    for name in files {
        write_file(&target.join(name), "kept\n")?;
    }
    ctx.configure_scope(&home)?;
    if source.exists() {
        vapor_platform::fs_ops::remove_empty_folder(source)?;
    }
    ctx.cli().config_set("syncMode", mode)?;
    let kind = ctx.paths.daemon_kind;
    let daemon = ctx.start_daemon_in(&home, kind, false)?;

    let cli = ctx.cli();
    let every_file = || files.iter().all(|name| target.join(name).is_file());
    let open = |kind: &str| -> Option<serde_json::Value> {
        crate::scenarios::modes::open_decisions(&cli)
            .unwrap_or_default()
            .into_iter()
            .find(|decision| decision["kind"] == kind)
    };
    let confirm = |question: &serde_json::Value| {
        cli.run(&[
            "decisions",
            "resolve",
            &question["id"].to_string(),
            "--choose",
            constants::decision::OPTION_ENABLE,
        ])
    };
    ctx.wait_until(
        Duration::from_secs(60),
        "a root-missing question, or a file that is gone",
        || {
            if let Some(question) = open(constants::decision::KIND_ONE_WAY_MODE) {
                let _ = confirm(&question);
            }
            open(constants::decision::KIND_ROOT_MISSING).is_some() || !every_file()
        },
    )?;
    let nothing_is_made = |cause: &str| -> Result<(), Failure> {
        ensure!(
            every_file(),
            "{cause}: {mode} removed the files of the other side"
        );
        ensure!(
            !source.exists(),
            "{cause}: Vapor made the {side} folder that {mode} copies from"
        );
        Ok(())
    };
    nothing_is_made("after the start")?;
    let asked = question_with_no_answer(ctx, side)?;
    std::thread::sleep(NOTHING_IS_MADE);
    nothing_is_made("after a check of the roots")?;

    ctx.stop_daemon(daemon)?;
    ctx.start_daemon_in(&home, kind, false)?;
    std::thread::sleep(NOTHING_IS_MADE);
    nothing_is_made("after a restart")?;
    ensure!(
        question_with_no_answer(ctx, side)? == asked,
        "the restart asked a second question"
    );

    // A folder comes to the path. Nobody can tell whether it is the one
    // that the user meant, so the mirror asks before it runs.
    write_file(&source.join("theirs.txt"), "theirs\n")?;
    let mut question = None;
    ctx.wait_until(
        Duration::from_secs(60),
        "the mirror to ask for its confirmation",
        || {
            question = open(constants::decision::KIND_ONE_WAY_MODE);
            question.is_some()
        },
    )?;
    ensure!(
        every_file() && !target.join("theirs.txt").exists(),
        "{mode} ran before the user confirmed it"
    );
    let answer = confirm(&question.unwrap_or_default())?;
    ensure!(answer.success(), "{}", answer.combined());
    ctx.wait_until(CONVERGE_TIMEOUT, "the mirror to run", || {
        target.join("theirs.txt").is_file() && files.iter().all(|name| !target.join(name).exists())
    })?;
    cli.wait_run_state("running", Duration::from_secs(60))?;
    let left = crate::scenarios::modes::open_decisions(&cli)?;
    ensure!(left.is_empty(), "a question is left: {left:?}");
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_warning("A one-way mode needs the user's confirmation");
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("Local root is missing");
    ctx.allow_warning("local root");
    ctx.allow_warning("cloud root");
    Ok(())
}

/// A folder with every permission taken off, until the guard goes.
struct LockedFolder(std::path::PathBuf);

impl Drop for LockedFolder {
    fn drop(&mut self) {
        let _ = crate::scenarios::sync::set_mode(&self.0, 0o755);
    }
}

const SET_ASIDE_LINE: &str = "Cannot list a cloud folder";

fn scan_goes_on_past_a_cloud_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    // The folder that cannot be listed comes first in the walk.
    let locked_local = home.local.join("a-locked");
    let locked_cloud = home.cloud.join("a-locked");
    let other_local = home.local.join("b-other");
    let other_cloud = home.cloud.join("b-other");
    write_file(&locked_local.join("kept.txt"), "kept\n")?;
    write_file(&other_local.join("before.txt"), "before\n")?;
    let first = start_primary(ctx)?;
    ctx.wait_same_content(
        &locked_local.join("kept.txt"),
        &locked_cloud.join("kept.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.wait_same_content(
        &other_local.join("before.txt"),
        &other_cloud.join("before.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;

    // While the daemon is stopped: changes on both sides that only the
    // scan of the start finds, and the cloud folder loses its
    // permissions.
    write_file(&other_local.join("up.txt"), "made here\n")?;
    write_file(&other_cloud.join("down.txt"), "made in the cloud\n")?;
    write_file(&locked_local.join("here.txt"), "made here, in the folder\n")?;
    crate::scenarios::sync::set_mode(&locked_cloud, 0o000)?;
    let lock = LockedFolder(locked_cloud.clone());
    if fs::read_dir(&locked_cloud).is_ok() {
        ctx.note("permissions do not stop this user: the folder can be listed");
        drop(lock);
        ctx.start_daemon()?;
        ctx.settle(CONVERGE_TIMEOUT)?;
        return Ok(());
    }
    ctx.start_daemon()?;
    ctx.wait_same_content(
        &other_local.join("down.txt"),
        &other_cloud.join("down.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.wait_same_content(
        &other_local.join("up.txt"),
        &other_cloud.join("up.txt"),
        CONVERGE_TIMEOUT,
    )?;
    let cli = ctx.cli();
    wait::wait_until(
        Duration::from_secs(90),
        "`vapor status` to name the folder that cannot be listed",
        || {
            cli.status().is_some_and(|status| {
                status.blocked_files.iter().any(|blocked| {
                    blocked.path.ends_with("a-locked")
                        && blocked.reason.contains("Permission denied")
                })
            })
        },
    )?;
    ensure!(
        locked_local.join("kept.txt").is_file() && locked_local.join("here.txt").is_file(),
        "a file on this device under the folder that cannot be listed changed"
    );
    // A folder that cannot be read may be read later: the line is
    // INFO, and the run allows no warning.
    let lines = fs::read_to_string(home.daemon_log())?
        .lines()
        .filter(|line| line.contains(SET_ASIDE_LINE))
        .count();
    ensure!(
        lines == 1,
        "the log names the folder {lines} times, not one time"
    );

    // The folder can be listed again: a scan syncs it.
    drop(lock);
    cli.reconcile()?;
    ctx.wait_same_content(
        &locked_local.join("here.txt"),
        &locked_cloud.join("here.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        logs::contains(
            &home.daemon_log(),
            "A cloud folder that was set aside can be listed again"
        ),
        "the log does not say that the folder is back"
    );
    Ok(())
}

fn uploads_go_on_behind_scans(ctx: &mut Ctx) -> Result<(), Failure> {
    const LOCKED: usize = 100;
    const SCANS: &str = "SELECT COUNT(*) FROM queue_intents WHERE kind = 'reconcile_subtree'";
    let inputs_path = ctx.sandbox.root.join("throttle-inputs.json");
    ctx.primary.extra_env.insert(
        constants::env::VAPOR_THROTTLE_INPUTS.to_string(),
        format!(
            "{}{}",
            constants::engine::THROTTLE_INPUTS_FILE_PREFIX,
            inputs_path.display()
        ),
    );
    let home = ctx.primary.clone();
    ctx.register_home(home.clone());

    // The walk goes through the names in order. A folder that can be
    // listed follows each one that cannot: two faults in a row stop it.
    let locked: Vec<String> = (0..LOCKED).map(|n| format!("a{n:03}")).collect();
    let open = locked.iter().map(|name| format!("{name}-open"));
    let tree = (0..1_500).map(|n| format!("t/{:02}/{:02}", n / 50, n % 50));
    for folder in locked.iter().cloned().chain(open).chain(tree) {
        fs::create_dir_all(home.local.join(&folder))?;
        fs::create_dir_all(home.cloud.join(&folder))?;
    }
    start_primary(ctx)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let mut locks = Vec::new();
    for name in &locked {
        let folder = home.cloud.join(name);
        set_mode(&folder, 0o000)?;
        locks.push(LockedFolder(folder));
    }
    if fs::read_dir(&locks[0].0).is_ok() {
        ctx.note("permissions do not stop this user: each folder can be listed");
        drop(locks);
        ctx.cli().reconcile()?;
        return ctx.settle(CONVERGE_TIMEOUT);
    }

    let at_the_device = vapor_shared::ThrottleInputs {
        user_active: true,
        ..vapor_shared::ThrottleInputs::default()
    };
    write_throttle_inputs(&inputs_path, at_the_device)?;
    let cli = ctx.cli();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the state of a user at the device",
        || {
            cli.status()
                .is_some_and(|status| status.throttle.state == "throttled")
        },
    )?;
    cli.reconcile()?;
    let waiting = || ctx.db().scalar_i64(SCANS).unwrap_or(0);
    let many = LOCKED as i64 * 9 / 10;
    ctx.wait_until(CONVERGE_TIMEOUT, "the scans of the folders to wait", || {
        waiting() >= many
    })?;
    for number in 0..5 {
        let name = format!("saved-{number}.txt");
        write_file(&home.local.join(&name), "saved while scans wait\n")?;
        ctx.wait_same_content(
            &home.local.join(&name),
            &home.cloud.join(&name),
            Duration::from_secs(15),
        )?;
        let left = waiting();
        ensure!(left >= many, "only {left} scans still wait for {name}");
    }

    drop(locks);
    write_throttle_inputs(&inputs_path, vapor_shared::ThrottleInputs::default())?;
    cli.reconcile()?;
    ctx.wait_until(CONVERGE_TIMEOUT, "each scan to end", || waiting() == 0)?;
    ctx.settle(CONVERGE_TIMEOUT)
}

fn numbers_of_a_first_sync(ctx: &mut Ctx) -> Result<(), Failure> {
    const SMALL: u64 = 30;
    const LARGE: u64 = 8;
    const LARGE_BYTES: usize = 1024 * 1024;
    const ALL: u64 = SMALL + LARGE;
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    for number in 0..SMALL {
        let name = format!("small-{number:02}.txt");
        write_file(&home.local.join(name), format!("small file {number}\n"))?;
    }
    for number in 0..LARGE {
        let name = format!("large-{number:02}.bin");
        let payload = vec![number as u8 + 1; LARGE_BYTES];
        write_file(&home.local.join(name), payload)?;
    }
    // Slow enough that the large files take some seconds.
    throttle_bandwidth(ctx)?;
    let first_daemon = ctx.start_daemon()?;

    let cli = ctx.cli();
    let round = || {
        let status = cli.status()?;
        status.profiles.first()?.round.clone()
    };
    let mut seen = (0, 0);
    let mut went_back = None;
    // The bytes that were left at the last look, while one daemon runs.
    let bytes = std::cell::Cell::new(None);
    let mut look = || {
        let round = round()?;
        let now = (round.files, round.done);
        let left = (!round.counting && round.bytes_left > 0).then_some(round.bytes_left);
        let before = bytes.replace(left);
        let more_bytes = before.is_some_and(|before| round.bytes_left > before);
        if now.0 < seen.0 || now.1 < seen.1 || now.1 > now.0 || !round.first || more_bytes {
            went_back.get_or_insert_with(|| {
                format!("{round:?} after {seen:?} with {before:?} bytes left")
            });
        }
        seen = now;
        Some(round)
    };

    let mut middle = None;
    ctx.wait_until(CONVERGE_TIMEOUT, "the middle of the first sync", || {
        middle = look().filter(|round| {
            !round.counting && round.done > 0 && round.done < ALL && round.bytes_left > 0
        });
        middle.is_some()
    })?;
    let before = middle.expect("the wait ended with it");
    ensure!(
        before.files == ALL,
        "not all of the {ALL} files: {before:?}"
    );
    let most = LARGE * LARGE_BYTES as u64 + SMALL * 20;
    ensure!(before.bytes_left <= most, "too many bytes: {before:?}");
    ctx.kill_daemon(first_daemon)?;

    ctx.start_daemon()?;
    // The uploads that the kill cut off begin again.
    bytes.set(None);
    let mut after = None;
    ctx.wait_until(CONVERGE_TIMEOUT, "the numbers after the restart", || {
        after = look();
        after.is_some()
    })?;
    let after = after.expect("the wait ended with it");
    ctx.note(format!("before the kill {before:?}, after it {after:?}"));
    ensure!(
        after.files == ALL && after.done >= before.done,
        "the restart lost the numbers: {before:?}, then {after:?}"
    );

    ctx.cli()
        .config_set("resourceLimits", r#"{"bandwidthPercent": 80}"#)?;
    let mut last = None;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the end of the first sync",
        || match look() {
            Some(round) => {
                last = Some(round);
                false
            }
            None => last.is_some(),
        },
    )?;
    if let Some(wrong) = went_back {
        return Err(Failure::new(format!("the numbers went back: {wrong}")));
    }
    let last = last.expect("the wait ended with it");
    ensure!(
        last.files == ALL && last.done == ALL && last.bytes_left == 0,
        "the first sync ended with {last:?}"
    );

    write_file(&home.local.join("later.txt"), "a change after it\n")?;
    let mut later = None;
    ctx.wait_until(CONVERGE_TIMEOUT, "the numbers of a later change", || {
        later = round();
        later.is_some()
    })?;
    let later = later.expect("the wait ended with it");
    ensure!(
        !later.first && later.files == 1,
        "a later change is a round of its own: {later:?}"
    );
    ctx.settle(CONVERGE_TIMEOUT)
}

fn a_long_sync_keeps_the_device_awake(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILES: u64 = 24;
    const FILE_BYTES: usize = 1024 * 1024;
    const SOON: Duration = Duration::from_secs(10);
    let can_hold = cfg!(target_os = "macos");
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    for number in 0..FILES {
        let payload = vec![number as u8 + 1; FILE_BYTES];
        write_file(&home.local.join(format!("{number:02}.bin")), payload)?;
    }
    let cli = ctx.cli();
    // Slow enough for each step of the scenario.
    cli.slow_link(r#"{"bandwidthPercent": 1}"#)?;
    ctx.start_daemon()?;

    // The files that are left, and whether the device stays awake.
    let now = || {
        let status = cli.status()?;
        let round = status.profiles.first()?.round.as_ref()?;
        Some((round.files - round.done, status.keeps_awake))
    };
    let awake = |wanted: bool, why: &str| {
        let mut last = None;
        ctx.wait_until(SOON, why, || {
            last = now();
            last.is_some_and(|(_, awake)| awake == (wanted && can_hold))
        })?;
        let (left, _) = last.expect("the wait ended with it");
        ensure!(left > 0, "the sync ended too early for: {why}");
        Ok(())
    };
    ctx.wait_until(CONVERGE_TIMEOUT, "the first file to move", || {
        now().is_some_and(|(left, awake)| left > 0 && awake == can_hold)
    })?;
    cli.pause()?;
    awake(false, "sleep in a pause")?;
    cli.resume()?;
    awake(true, "awake after the pause")?;
    cli.config_set(constants::config::KEY_KEEP_AWAKE, "false")?;
    awake(false, "sleep with the setting off")?;
    cli.config_set(constants::config::KEY_KEEP_AWAKE, "true")?;
    awake(true, "awake with the setting on")?;

    cli.config_set("resourceLimits", r#"{"bandwidthPercent": 80}"#)?;
    ctx.wait_until(CONVERGE_TIMEOUT, "sleep after the last file", || {
        let status = cli.status();
        status.is_some_and(|status| status.profiles[0].round.is_none() && !status.keeps_awake)
    })?;
    ctx.settle(CONVERGE_TIMEOUT)
}

/// Until the first sync of the second profile runs and sent a file.
fn wait_for_the_second_first_sync(ctx: &Ctx) -> Result<(), Failure> {
    let cli = ctx.cli();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the first sync of a second profile",
        || {
            let status = cli.status();
            let profiles = status.map(|status| status.profiles).unwrap_or_default();
            let round = profiles.last().and_then(|second| second.round.as_ref());
            profiles.len() == 2 && round.is_some_and(|round| round.first && round.done > 0)
        },
    )
}

fn first_sync_at_full_speed_next_to_a_person(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILES: usize = 24;
    const FILE_BYTES: usize = 1024 * 1024;
    const LATER: &str = "later.bin";
    let inputs_path = ctx.sandbox.root.join("throttle-inputs.json");
    let at_the_device = vapor_shared::ThrottleInputs {
        user_active: true,
        link_speed_kbps: Some(constants::engine::STATIC_INPUTS_LINK_CAPACITY_KBPS),
        ..vapor_shared::ThrottleInputs::default()
    };
    write_throttle_inputs(&inputs_path, at_the_device)?;
    ctx.primary.extra_env.insert(
        constants::env::VAPOR_THROTTLE_INPUTS.to_string(),
        format!(
            "{}{}",
            constants::engine::THROTTLE_INPUTS_FILE_PREFIX,
            inputs_path.display()
        ),
    );
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    for number in 0..FILES {
        let payload = vec![number as u8 + 1; FILE_BYTES];
        write_file(&home.local.join(format!("{number:02}.bin")), payload)?;
    }
    let cli = ctx.cli();
    // Slow enough for each step of the scenario, at both paces.
    cli.config_set("resourceLimits", r#"{"bandwidthPercent": 1}"#)?;
    cli.config_set("idleBoost", r#"{"bandwidthPercent": 4}"#)?;

    // The state, the limits of the processor, the memory, and the network,
    // and whether the numbers say that the first sync runs at full speed.
    let pace = || {
        let status = cli.status()?;
        let resources = status.resources?;
        let round = status.profiles.last()?.round.as_ref();
        Some((
            status.throttle.state,
            [
                resources.cpu.limit_percent,
                resources.memory.limit_percent,
                resources.bandwidth.limit_percent,
            ],
            round.is_some_and(|round| round.first && round.full_speed),
        ))
    };
    let fast = Some(("idle".to_string(), [50, 10, 4], true));
    let slow = Some(("throttled".to_string(), [15, 10, 1], false));
    let on_battery = Some(("light".to_string(), [15, 10, 1], false));
    let wait_for = |wanted: &Option<(String, [u8; 3], bool)>, why: &str| {
        let mut last = None;
        wait::wait_until(CONVERGE_TIMEOUT, why, || {
            last = pace();
            last == *wanted
        })
        .map_err(|failure| Failure::new(format!("{failure}; the last pace is {last:?}")))
    };

    let daemon = ctx.start_daemon()?;
    wait_for(&fast, "a first sync at full speed")?;
    ctx.kill_daemon(daemon)?;
    let daemon = ctx.start_daemon()?;
    wait_for(&fast, "full speed after the restart")?;
    write_throttle_inputs(
        &inputs_path,
        vapor_shared::ThrottleInputs {
            on_battery: true,
            ..at_the_device
        },
    )?;
    wait_for(&on_battery, "the pace of the battery")?;
    write_throttle_inputs(&inputs_path, at_the_device)?;
    wait_for(&fast, "full speed on the charger again")?;

    cli.config_set("idleBoost", r#"{"bandwidthPercent": 80}"#)?;
    let last = home.cloud.join(format!("{:02}.bin", FILES - 1));
    ctx.wait_exists(&last, CONVERGE_TIMEOUT)?;
    wait_for(&slow, "the usual limits after the first sync")?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the first sync to be over", || {
        let status = cli.status();
        status.is_some_and(|status| status.profiles[0].round.is_none())
    })?;
    write_file(&home.local.join(LATER), vec![b'l'; FILE_BYTES])?;
    let mut paces = std::collections::BTreeSet::new();
    ctx.wait_until(CONVERGE_TIMEOUT, "the later file", || {
        paces.extend(pace());
        home.cloud.join(LATER).is_file()
    })?;
    ensure!(
        paces.iter().eq(slow.as_ref()),
        "a later change does not get the speed of a first sync: {paces:?}"
    );

    let second = |side: &str| ctx.sandbox.root.join("second").join(side);
    // One of these takes about 8 seconds at the usual pace.
    const SECOND_FILES: usize = 8;
    for number in 0..SECOND_FILES {
        let payload = vec![number as u8 + 101; FILE_BYTES];
        write_file(&second("local").join(format!("{number:02}.bin")), payload)?;
    }
    let (local, cloud) = (second("local"), second("cloud"));
    cli.json(&[
        "profiles",
        "add",
        "--id",
        "second",
        "--provider",
        "filesystem",
        "--local",
        &local.to_string_lossy(),
        "--cloud",
        &cloud.to_string_lossy(),
        "--fast-first-sync",
        "off",
        "--json",
    ])?;
    // At full speed all of them are there in about a second, and the usual
    // limits hold after that too.
    let last = cloud.join(format!("{:02}.bin", SECOND_FILES - 1));
    let goes_on = |when: &str| {
        ensure!(
            !last.exists(),
            "the first sync with a no was over {when}, so its pace proves nothing"
        );
        Ok(())
    };
    wait_for_the_second_first_sync(ctx)?;
    wait_for(&slow, "the usual pace of a first sync with a no")?;
    goes_on("before the kill")?;
    ctx.kill_daemon(daemon)?;
    ctx.start_daemon()?;
    wait_for_the_second_first_sync(ctx)?;
    wait_for(&slow, "the usual pace after the kill")?;
    goes_on("after the kill")?;
    cli.config_set("resourceLimits", r#"{"bandwidthPercent": 50}"#)?;
    let mut paces = std::collections::BTreeSet::new();
    ctx.wait_until(CONVERGE_TIMEOUT, "the files of the second profile", || {
        paces.extend(pace());
        last.is_file()
    })?;
    ensure!(
        !paces.iter().any(|(_, _, is_fast)| *is_fast),
        "a first sync with --fast-first-sync off ran at full speed: {paces:?}"
    );
    ctx.settle(CONVERGE_TIMEOUT)
}

fn a_file_that_is_always_written_lets_the_device_sleep(ctx: &mut Ctx) -> Result<(), Failure> {
    use std::io::Write;
    const FILES: usize = 10;
    const FILE_BYTES: usize = 1024 * 1024;
    /// Longer than the quiet window of a text, and much shorter than one
    /// upload of the database takes.
    const WRITES_EVERY: Duration = Duration::from_secs(5);
    let can_hold = cfg!(target_os = "macos");
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let file = home.local.join("database.txt");
    write_file(&file, vec![b'a'; 40 * FILE_BYTES])?;
    for number in 0..FILES {
        let payload = vec![number as u8 + 1; FILE_BYTES];
        write_file(&home.local.join(format!("{number:02}.bin")), payload)?;
    }
    throttle_bandwidth(ctx)?;
    let cli = ctx.cli();
    ctx.start_daemon()?;

    // The database is written for all that time. `looks` ends it.
    let mut writes = 0_u8;
    let mut write_while = |limit: Duration, looks: &mut dyn FnMut(bool, u64) -> bool| {
        let (begin, mut written_at) = (Instant::now(), None::<Instant>);
        while begin.elapsed() < limit {
            if written_at.is_none_or(|at| at.elapsed() >= WRITES_EVERY) {
                writes += 1;
                let mut database = fs::OpenOptions::new().write(true).open(&file)?;
                database.write_all(&[writes])?;
                written_at = Some(Instant::now());
            }
            // A status that does not come says nothing.
            if let Some(status) = cli.status() {
                let round = status.profiles.first().and_then(|row| row.round.as_ref());
                if looks(
                    status.keeps_awake,
                    round.map_or(0, |round| round.bytes_left),
                ) {
                    return Ok(true);
                }
            }
            std::thread::sleep(wait::POLL_INTERVAL);
        }
        Ok::<_, Failure>(false)
    };
    let mut held = false;
    let others_are_up = write_while(Duration::from_secs(120), &mut |awake, _| {
        held |= awake;
        (0..FILES).all(|number| home.cloud.join(format!("{number:02}.bin")).is_file())
    })?;
    ensure!(others_are_up, "the other files did not all arrive");
    ensure!(
        held == can_hold,
        "the hold for the other files: {held}, wanted {can_hold}"
    );
    // Until a try found that the database changed, it is work as any other.
    // When no write meets the first look at it, that takes one whole upload,
    // about 67 seconds, and never two.
    let marked = format!(
        "SELECT COUNT(*) FROM queue_intents WHERE path_text LIKE '%database.txt'
         AND last_error LIKE '{}%';",
        constants::engine::SOURCE_CHANGED_WAIT_PREFIX
    );
    let queue = ctx.db();
    let a_try_failed = write_while(Duration::from_secs(100), &mut |_, _| {
        queue.scalar_i64(&marked).is_some_and(|rows| rows > 0)
    })?;
    ensure!(a_try_failed, "no try of the database found that it changed");
    // The hold stays about 50 seconds after the last work.
    let ended = write_while(Duration::from_secs(75), &mut |awake, _| !awake)?;
    ensure!(ended, "the device stays awake for the database alone");
    // The bytes of the database go up again and again.
    let mut seen = std::collections::BTreeSet::new();
    let held_again = write_while(Duration::from_secs(20), &mut |awake, bytes| {
        seen.insert(bytes);
        awake
    })?;
    ensure!(!held_again, "the database took the hold again");
    ensure!(
        seen.len() > 5 && !home.cloud.join("database.txt").exists(),
        "the database did not go up again and again: {seen:?} bytes were left"
    );

    cli.config_set("resourceLimits", r#"{"bandwidthPercent": 80}"#)?;
    ctx.wait_same_content(&file, &home.cloud.join("database.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)
}

fn a_stop_waits_for_no_disk(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut home = ctx.primary.clone();
    let disk = SlowDisk::for_home(&ctx.sandbox.root, &mut home)?;
    ctx.primary = home.clone();
    ctx.configure_scope(&home)?;
    // A new state database waits for the disk, so this shows that it is slow.
    disk.begin()?;
    let first = ctx.start_daemon()?;
    let waits = disk.end()?;
    ensure!(
        waits.iter().any(|wait| wait.contains("vapor.sqlite")),
        "the disk of the daemon is not slow: {waits:?}"
    );
    write_file(&home.local.join("docs/a.txt"), "one\n")?;
    ctx.wait_exists(&home.cloud.join("docs/a.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // The first write of the statistics waits for the disk, on its own thread.
    // It writes more than two pages, into the file or into its log.
    let state = home.dir.join(constants::runtime::STATE_DIRECTORY_NAME);
    let file = state.join(constants::runtime::STATISTICS_DATABASE_FILE_NAME);
    let log = file.with_extension("sqlite-wal");
    ctx.wait_until(CONVERGE_TIMEOUT, "the first statistics", || {
        let size = |path: &Path| fs::metadata(path).map_or(0, |file| file.len());
        size(&file) + size(&log) > 2 * 4096
    })?;

    let cloud = home.cloud.display().to_string();
    let stop = |ctx: &mut Ctx, daemon: usize| -> Result<(), Failure> {
        disk.begin()?;
        ctx.stop_daemon(daemon)?;
        let mut waits = disk.end()?;
        // An upload that began before the stop waits for its own file.
        waits.retain(|wait| !wait.contains(&cloud));
        ensure!(waits.is_empty(), "the stop waited for the disk: {waits:?}");
        Ok(())
    };
    stop(ctx, first)?;
    let second = ctx.start_daemon()?;
    let log = fs::read_to_string(home.daemon_log())?;
    ensure!(
        log.contains("The last stop was in order"),
        "the next daemon does not know that the stop was in order"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The report of this edit can come at any point of the stop, so the next
    // daemon can have to scan first, and nothing is said about that here.
    write_file(&home.local.join("docs/a.txt"), "two\n")?;
    stop(ctx, second)?;
    ctx.start_daemon()?;
    ctx.wait_same_content(
        &home.local.join("docs/a.txt"),
        &home.cloud.join("docs/a.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)
}

fn vapord_binary(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let daemon = ctx.start_daemon_in(&home, DaemonKind::Vapord, true)?;
    let version = ctx.cli().ok(&["version"])?;
    ensure!(!version.trim().is_empty(), "vapor version printed nothing");
    let mark = ctx.mark();
    write_file(&home.local.join("via-vapord.txt"), "served by vapord\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("via-vapord.txt"), CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(daemon)?;
    Ok(())
}
