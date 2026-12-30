//! Bidirectional replication through the real filesystem provider:
//! bytes in both directions, keep-both conflicts, ignore symmetry,
//! deletions, special files, and the offline edit the watcher cannot
//! see.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use vapor_shared::constants;

use crate::daemon::Signal;
use crate::host::Need;
use crate::sandbox::Home;
use crate::scenario::{
    CONVERGE_TIMEOUT, Ctx, Expect, Scenario, conflict_copy_exists, read_string,
    tree_contains_content, write_file,
};
use crate::scenarios::modes::{RULES_NOT_KNOWN, make_unreadable, wait_for_the_held_folder};
use crate::scenarios::structure::inode_of;
use crate::wait;
use crate::{Failure, ensure, fail};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S10",
            name: "bidirectional-round-trip",
            proves: "uploads land in the cloud root byte for byte, a cloud-born file downloads through reconcile, POSIX modes survive both ways",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::PosixMode],
            expect: Expect::Pass,
            run: bidirectional_round_trip,
        },
        Scenario {
            id: "S11",
            name: "keep-both-conflict",
            proves: "a path that diverged on both sides while the daemon was down keeps both payloads via a ~conflict copy, and the timeline names the file",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: keep_both_conflict,
        },
        Scenario {
            id: "S12",
            name: "pull-only-mirror",
            proves: "pull-only materializes cloud content locally and removes a local-only file without ever uploading it; a link that the user makes stays, one that has the name of a cloud folder gives way to the folder, and the folder that it leads to is not touched",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: pull_only_mirror,
        },
        Scenario {
            id: "S53",
            name: "pull-only-folder-removed-here",
            proves: "pull-only restores a synced folder removed on this device without leaving the folder's own event as a download that never completes, and removes a local-only folder file by file",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: pull_only_folder_removed_here,
        },
        Scenario {
            id: "S54",
            name: "cloud-in-place-append",
            proves: "an append made in place on the cloud object, which keeps Vapor's op-id tag, reaches this device as the canonical file and is neither dropped as an echo nor turned into a conflict copy",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_in_place_append,
        },
        Scenario {
            id: "S14",
            name: "symmetric-ignore",
            proves: "ignored names never sync in either direction and never manufacture a conflict copy",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: symmetric_ignore,
        },
        Scenario {
            id: "S64",
            name: "ignore-rules-decide-one-way",
            proves: "a folder rule hides a folder and not a file of that name; a negation under an excluded folder stays excluded for the watcher as it does for the walk; a file that a rule change frees syncs with no restart and no reconcile request",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: ignore_rules_decide_one_way,
        },
        Scenario {
            id: "S262",
            name: "ignore-file-in-a-folder-that-a-rule-shows",
            proves: "with the rule `!build/`, a folder build syncs by the ignore file in it: a file that it hides stays on this device, at the start and for a live write, and so do a log that a built-in rule hides and a file under a folder whose name has braces, which a rule names; while the ignore file cannot be read the folder waits; when the rule goes, both copies stay as they are, and when it is back an edit made meanwhile goes up",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: ignore_file_in_a_folder_that_a_rule_shows,
        },
        Scenario {
            id: "S270",
            name: "ignore-rules-take-capitals-as-the-volume-does",
            proves: "on a disk that ignores capitals, the rule `*.KEY` hides `id.key`, a rule with an accent hides the file in the other Unicode form, and the ignore file can be named `.GitIgnore`; in the three sync modes, synced folders `Build` and `Target` that the built-in rules hide from now on stay on both sides, with no removal and no trash, and `!Build/` brings `Build` back with the edit made in between",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: ignore_rules_take_capitals_as_the_volume_does,
        },
        Scenario {
            id: "S144",
            name: "ignore-file-with-a-line-that-is-not-text",
            proves: "an ignore file with a byte that is not UTF-8 still hides what its rules name, at the start and for a live write, and the daemon log names the file",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: ignore_file_with_a_line_that_is_not_text,
        },
        Scenario {
            id: "S147",
            name: "many-ignore-files-keep-every-rule",
            proves: "160 folders that each hold the common Node .gitignore keep every rule: a .env in the first and in the last folder stays on this device, and a plain file in each folder syncs",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: many_ignore_files_keep_every_rule,
        },
        Scenario {
            id: "S16",
            name: "local-delete-propagates",
            proves: "a plain local rm removes the cloud copy",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: local_delete_propagates,
        },
        Scenario {
            id: "S17",
            name: "special-files-inert",
            proves: "a FIFO in the watched root never becomes a remote object and never wedges the queue",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Fifo],
            expect: Expect::Pass,
            run: special_files_inert,
        },
        Scenario {
            id: "S19",
            name: "feed-driven-cloud-delete",
            proves: "a cloud-side delete of an uploaded file propagates through the live changes feed with no reconcile",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: feed_driven_cloud_delete,
        },
        Scenario {
            id: "S20",
            name: "offline-same-size-edit",
            proves: "an edit made while the daemon was down that keeps the byte count is found by the startup reconcile and uploaded",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: offline_same_size_edit,
        },
        Scenario {
            id: "S297",
            name: "another-file-of-the-same-size-and-time",
            proves: "a package folder that a tool replaced while the daemon was down, and a file that tar put over the old one, sync although each file has the size and the time of the one before; a new copy with the same content is not sent again",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: another_file_of_the_same_size_and_time,
        },
        Scenario {
            id: "S305",
            name: "put-back-within-seconds",
            proves: "with no scan: a folder that just came down, that the user removes, and that comes back from the trash with its old dates goes up again; a file that just came down keeps its place in the cloud when the user gives it another name and takes the old one back; and a file that this device just sent comes down again when another device removes it in the cloud and puts it back",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: put_back_within_seconds,
        },
        Scenario {
            id: "S307",
            name: "folder-that-the-cloud-left",
            proves: "a cloud folder gets a name that a folder of the user has here in other capitals, so Vapor works file by file; the user makes a new file in the old folder, and the cloud folder gets one more name while Vapor does not run; the new file stays in the old folder on both sides",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: folder_that_the_cloud_left,
        },
        Scenario {
            id: "S357",
            name: "a-late-report-of-an-own-removal",
            proves: "a daemon that stands still, as on a device that sleeps, right after it removed a folder that left the cloud leaves an empty folder of that name alone that another device makes in the meantime; and a folder that the user removes after that still leaves the cloud",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: a_late_report_of_an_own_removal,
        },
        Scenario {
            id: "S309",
            name: "removal-after-two-folders-changed-names",
            proves: "the user lets two folders change names, and the cloud follows with moves; then another device removes a file in each of them; the files go here too and do not come back in the cloud, and the other files stay",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: removal_after_two_folders_changed_names,
        },
        Scenario {
            id: "S302",
            name: "write-with-the-old-date-while-stopped",
            proves: "while Vapor does not run, a tool writes into two synced files and gives them their old size and date, and the folder of one of them gets another name; the next start sends both, and the renamed folder is still one move",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: write_with_the_old_date_while_stopped,
        },
        Scenario {
            id: "S299",
            name: "write-with-the-old-date-before-a-move",
            proves: "a tool writes into a synced file and gives it its old size and date while sync is paused, and the folder of the file moves into another one while Vapor does not run; after the next start the cloud has the new content at the new place, and the folder is still one move",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: write_with_the_old_date_before_a_move,
        },
        Scenario {
            id: "S41",
            name: "offline-same-size-cloud-edit",
            proves: "a cloud edit made while the daemon was down that keeps the byte count is found by the startup reconcile and downloaded, with no conflict copy",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: offline_same_size_cloud_edit,
        },
        Scenario {
            id: "S76",
            name: "cloud-event-without-new-bytes",
            proves: "a chmod, a touch, or a rewrite with the same bytes of a cloud object never turns a local edit that waits for its upload into a conflict copy; the edit reaches the cloud under its name",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::PosixMode],
            expect: Expect::Pass,
            run: cloud_event_without_new_bytes,
        },
        Scenario {
            id: "S77",
            name: "cloud-copy-keeps-the-original",
            proves: "a copy made in the cloud that keeps the modification time (cp -p, a Finder duplicate) arrives as a second file; the original stays on this device",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_copy_keeps_the_original,
        },
        Scenario {
            id: "S189",
            name: "cloud-renames-among-files-of-one-size",
            proves: "eight files of one size and one modification time that get other names in the cloud folder, one at a time, are each renamed on this device (same inode): none comes down again, and none goes to the trash",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: cloud_renames_among_files_of_one_size,
        },
        Scenario {
            id: "S78",
            name: "edit-under-an-ignore-rule",
            proves: "a synced file that changes on this device while an ignore rule hides it uploads when the rule goes, with no conflict copy: the cloud copy never changed",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: edit_under_an_ignore_rule,
        },
        Scenario {
            id: "S289",
            name: "conflict-copies-under-an-ignore-rule",
            proves: "an ignore rule that names a file hides its conflict copies too: a copy that is on both sides when the rule comes and changes on this device stays as it is in the cloud, a copy that is made after the rule never goes to the cloud, vapor ignored names the rule for both, and both sync when the rule goes",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: conflict_copies_under_an_ignore_rule,
        },
        Scenario {
            id: "S292",
            name: "recovered-file-waits-for-a-name",
            proves: "a file that a crash left under a temporary name with no room for its own name comes back as recovered-file~conflict-..., stays out of the cloud over a scan and a restart, is in vapor ignored with the reason, and syncs when the user gives it a name",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: recovered_file_waits_for_a_name,
        },
        Scenario {
            id: "S260",
            name: "cloud-removal-under-an-ignore-rule",
            proves: "a synced file and a synced folder that another device removes from the cloud while an ignore rule hides them here stay on this device, and go up again when the rule goes: the row from before the rule is no evidence of a deletion",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_removal_under_an_ignore_rule,
        },
        Scenario {
            id: "S273",
            name: "removal-right-after-an-ignore-rule",
            proves: "a synced folder that the user hides and removes on this device in the same moment, before any scan saw the rule, stays in the cloud, also when it left with the folder above it, whose other files leave the cloud; it comes back here when the rule goes, also when the rule goes before the removal was looked at",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: removal_right_after_an_ignore_rule,
        },
        Scenario {
            id: "S81",
            name: "burst-starts-in-seconds",
            proves: "a burst of new files that the watcher folds into one scan of their folder starts to reach the cloud a few seconds after the burst ends, not at the end of the 30 s that the scan may be put off for",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: burst_starts_in_seconds,
        },
        Scenario {
            id: "S286",
            name: "second-burst-during-the-scan-of-the-first",
            proves: "a burst of new files in a folder whose scan is under way, after that scan passed the folder and went on in the 8,000 folders under it, reaches the cloud with no other change and no scan of everything",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: second_burst_during_the_scan_of_the_first,
        },
        Scenario {
            id: "S295",
            name: "cloud-folder-replaced-while-stopped",
            proves: "while Vapor does not run, another device moves one cloud folder away and removes another one, and makes a new folder with new files at each of the two places; this device has a copy from a backup at both. After the start the old folder is at its new place, each copy and each new folder has all its files, both sides are equal, and nobody is asked. A cloud folder that got another place in that time is the same folder on this device (same inode)",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_folder_replaced_while_stopped,
        },
        Scenario {
            id: "S152",
            name: "save-next-to-a-storm",
            proves: "a save in a folder next to one where a tool rewrites 300 files twice a second reaches the cloud in seconds, and does not wait for the scan that the storm put off",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: save_next_to_a_storm,
        },
        Scenario {
            id: "S301",
            name: "folder-removed-in-the-cloud-during-a-save",
            proves: "another device removes a synced folder while the user saves one of its files and puts a new one in it: the other files leave this device and are in the trash, and the two saved files stay and are in the cloud again",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: folder_removed_during_a_save,
        },
        Scenario {
            id: "S85",
            name: "deletion-burst-needs-no-answer",
            proves: "40 files that are removed one by one on this device leave the cloud, and 40 that are removed in the cloud leave this device: half of what the profile syncs each time, with no question to the user",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: deletion_burst_needs_no_answer,
        },
        Scenario {
            id: "S215",
            name: "each-synced-file-has-a-row",
            proves: "a file that is added, changed, renamed, and removed on this device, and one that comes from the cloud and goes there, each have a row in vapor timeline with the name, the side, and what happened; --files gives only those rows and --events none of them",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: each_synced_file_has_a_row,
        },
        Scenario {
            id: "S216",
            name: "large-sync-keeps-the-events",
            proves: "a sync of more files than timelineLimit pushes neither a conflict nor the file of another profile out of vapor timeline: each profile keeps its newest files, and the answer counts the ones it dropped",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: large_sync_keeps_the_events,
        },
        Scenario {
            id: "S223",
            name: "timeline-counts-what-it-left-out",
            proves: "vapor timeline counts, for each profile, the events and the synced files that it no longer lists: a quiet profile whose events the others pushed out has their exact number, a busy profile the number of its files that fell off, and a profile that lost nothing is not counted",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: timeline_counts_what_it_left_out,
        },
        Scenario {
            id: "S332",
            name: "timeline-goes-on-from-a-cursor",
            proves: "vapor timeline --after the cursor of an earlier answer gives only what came later, and nothing when nothing did; after a restart of the daemon, whose entries count from 1 again, it says that it does not continue and gives everything",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: timeline_goes_on_from_a_cursor,
        },
        Scenario {
            id: "S312",
            name: "statistics-over-restarts",
            proves: "vapor stats counts the files of both directions with a time for each that Vapor saw change, gives the same numbers while Vapor does not run, goes on after a restart, and counts one end that nobody asked for after a kill and none after a stop in order; the export and the file of the statistics hold no name of a file",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: statistics_over_restarts,
        },
        Scenario {
            id: "S347",
            name: "the-newer-version-keeps-the-name-at-a-first-contact",
            proves: "two full folders meet for the first time, and three files differ: the newer version of each keeps the name on both sides, whichever side it comes from, the older one stays next to it on both sides, and of two versions with one time the one of the cloud keeps the name; Vapor asks for each of the three which version stays, and where this device kept the name the answers say which one is newer and which one is older; the answer for the older one gives that one the name",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: the_newer_version_keeps_the_name_at_a_first_contact,
        },
    ]
}

/// Starts the primary daemon with the scope configured. Most sync
/// scenarios begin this way.
pub fn start_primary(ctx: &mut Ctx) -> Result<usize, Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    ctx.start_daemon()
}

/// The entries of `vapor timeline --json` of one kind, oldest first.
pub(crate) fn timeline_of(
    cli: &crate::cli::Cli,
    kind: &str,
) -> Result<Vec<serde_json::Value>, Failure> {
    let timeline = cli.json(&["timeline", "--json"])?;
    Ok(timeline["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["kind"] == kind)
        .cloned()
        .collect())
}

fn each_synced_file_has_a_row(ctx: &mut Ctx) -> Result<(), Failure> {
    use constants::timeline::{
        ACTION_ADDED, ACTION_CHANGED, ACTION_MOVED, ACTION_REMOVED, DIRECTION_DOWN, DIRECTION_UP,
        KIND_FILE,
    };
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let wait_row = |ctx: &Ctx, message: &str, direction: &str, action: &str| {
        ctx.wait_until(
            CONVERGE_TIMEOUT,
            &format!("the timeline to have the row '{message}'"),
            || {
                timeline_of(&ctx.cli(), KIND_FILE).is_ok_and(|rows| {
                    rows.iter().any(|row| {
                        row["message"] == message
                            && row["direction"] == direction
                            && row["action"] == action
                    })
                })
            },
        )
    };

    fs::create_dir_all(home.local.join("docs"))?;
    let report = home.local.join("docs/report.txt");
    write_file(&report, "first draft\n")?;
    wait_row(ctx, "uploaded docs/report.txt", DIRECTION_UP, ACTION_ADDED)?;
    write_file(&report, "second draft, longer\n")?;
    wait_row(
        ctx,
        "uploaded docs/report.txt",
        DIRECTION_UP,
        ACTION_CHANGED,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::rename(&report, home.local.join("docs/final.txt"))?;
    wait_row(
        ctx,
        "renamed docs/report.txt to docs/final.txt in the cloud",
        DIRECTION_UP,
        ACTION_MOVED,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::remove_file(home.local.join("docs/final.txt"))?;
    wait_row(
        ctx,
        "removed docs/final.txt from the cloud: it was deleted on this device",
        DIRECTION_UP,
        ACTION_REMOVED,
    )?;

    write_file(&home.cloud.join("from-cloud.txt"), "born in the cloud\n")?;
    wait_row(
        ctx,
        "downloaded from-cloud.txt",
        DIRECTION_DOWN,
        ACTION_ADDED,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::remove_file(home.cloud.join("from-cloud.txt"))?;
    wait_row(
        ctx,
        "removed from-cloud.txt from this device: it was deleted in the cloud",
        DIRECTION_DOWN,
        ACTION_REMOVED,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // One row for each thing that happened, with the name in a field of
    // its own for a surface that shows it.
    let rows = timeline_of(&ctx.cli(), KIND_FILE)?;
    let seen: Vec<(Option<&str>, Option<&str>)> = rows
        .iter()
        .map(|row| (row["path"].as_str(), row["oldPath"].as_str()))
        .collect();
    let expected = [
        (Some("docs/report.txt"), None),
        (Some("docs/report.txt"), None),
        (Some("docs/final.txt"), Some("docs/report.txt")),
        (Some("docs/final.txt"), None),
        (Some("from-cloud.txt"), None),
        (Some("from-cloud.txt"), None),
    ];
    ensure!(seen == expected, "the file rows are {rows:?}");

    let said = ctx.cli().ok(&["timeline", "--files"])?;
    ensure!(
        said.lines().count() == expected.len() && said.contains("file: uploaded docs/report.txt"),
        "vapor timeline --files says: {said}"
    );
    let events = ctx.cli().json(&["timeline", "--events", "--json"])?;
    ensure!(
        events["entries"].as_array().is_some_and(|entries| {
            !entries.is_empty() && entries.iter().all(|entry| entry["kind"] != KIND_FILE)
        }),
        "vapor timeline --events gives: {events}"
    );
    Ok(())
}

fn statistics_over_restarts(ctx: &mut Ctx) -> Result<(), Failure> {
    const WORD: &str = "marzipan";
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for name in ["one", "two", "three"] {
        let name = format!("{WORD}-{name}.txt");
        write_file(&home.local.join(&name), "from here\n")?;
        ctx.wait_exists(&home.cloud.join(&name), CONVERGE_TIMEOUT)?;
    }
    let back = format!("{WORD}-back.txt");
    write_file(&home.cloud.join(&back), "born in the cloud\n")?;
    ctx.wait_exists(&home.local.join(&back), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // A week, so that a run over midnight counts the same.
    let stats = |ctx: &Ctx| {
        ctx.cli()
            .json(&["stats", "--range", "week", "--json", "--full"])
    };
    let files = |answer: &serde_json::Value| {
        let detail = &answer["detail"];
        [
            &answer["summary"]["files"]["added"],
            &detail["deviceToCloud"]["files"],
            &detail["cloudToDevice"]["files"],
        ]
        .map(|count| count.as_u64().unwrap_or(0))
    };
    let running = stats(ctx)?;
    ensure!(
        files(&running) == [4, 3, 1],
        "the numbers are not the ones of three files up and one down: {running}"
    );
    let median = running["detail"]["deviceToCloud"]["median"].as_f64();
    ensure!(
        median.is_some_and(|seconds| seconds < CONVERGE_TIMEOUT.as_secs_f64()),
        "no plausible time from a save to the cloud: {running}"
    );

    let file = home
        .dir
        .join(constants::runtime::STATE_DIRECTORY_NAME)
        .join(constants::runtime::STATISTICS_DATABASE_FILE_NAME);
    let marks = crate::db::StateDb::at(&file);
    let runs = |marks: &crate::db::StateDb| {
        marks.scalar_i64("SELECT value FROM marks WHERE name = 'runs'")
    };
    ctx.stop_daemon(first)?;
    ensure!(
        runs(&marks) == Some(0),
        "the stop in order left the mark of a run"
    );
    let stopped = stats(ctx)?;
    ensure!(
        files(&stopped) == files(&running),
        "the numbers changed with the stop: {stopped}"
    );
    let glance = ctx.cli().ok(&["stats"])?;
    ensure!(
        glance.contains("Vapor does not run now"),
        "vapor stats does not say that Vapor stopped: {glance}"
    );

    let second = ctx.start_daemon()?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the mark of the second run", || {
        runs(&marks) == Some(1)
    })?;
    ctx.kill_daemon(second)?;
    ctx.start_daemon()?;
    let ends = |ctx: &Ctx| {
        let answer = stats(ctx).unwrap_or_default();
        answer["detail"]["stops"].as_u64()
    };
    ctx.wait_until(CONVERGE_TIMEOUT, "the kill to be counted", || {
        ends(ctx) == Some(1)
    })?;
    // A row that is there already takes the numbers of this run too.
    ctx.settle(CONVERGE_TIMEOUT)?;
    let later = format!("{WORD}-later.txt");
    write_file(&home.local.join(&later), "after the restarts\n")?;
    ctx.wait_exists(&home.cloud.join(&later), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let after = stats(ctx)?;
    ensure!(
        files(&after) == [5, 4, 1],
        "the count did not go on after the restarts: {after}"
    );

    let export = ctx.sandbox.root.join("numbers.json");
    let shown = export.to_string_lossy().into_owned();
    ctx.cli().ok(&["stats", "--export", &shown])?;
    // The rows are in the log until it moves into the file.
    let log = file.with_extension("sqlite-wal");
    ensure!(
        fs::metadata(&log)?.len() > 0,
        "the log of the statistics is empty"
    );
    for path in [&export, &file, &log] {
        let bytes = fs::read(path)?;
        ensure!(
            !bytes.windows(WORD.len()).any(|at| at == WORD.as_bytes()),
            "{} holds the name of a file",
            path.display()
        );
    }
    Ok(())
}

fn large_sync_keeps_the_events(ctx: &mut Ctx) -> Result<(), Failure> {
    use constants::timeline::{KIND_CONFLICT, KIND_FILE, MIN_ENTRIES};
    const FILES: usize = MIN_ENTRIES + 86;
    let home = ctx.primary.clone();
    let cloud = ctx.sandbox.root.join("cloud");
    let (busy, busy_cloud) = (ctx.sandbox.root.join("busy"), cloud.join("Busy"));
    let (quiet, quiet_cloud) = (ctx.sandbox.root.join("quiet"), cloud.join("Quiet"));
    let cli = ctx.cli();
    cli.config_set(
        "profiles",
        &serde_json::json!([
            { "id": "busy", "name": "Busy", "enabled": true,
              "localRoot": busy.to_string_lossy(), "cloudRoot": busy_cloud.to_string_lossy() },
            { "id": "quiet", "name": "Quiet", "enabled": true,
              "localRoot": quiet.to_string_lossy(), "cloudRoot": quiet_cloud.to_string_lossy() },
        ])
        .to_string(),
    )?;
    cli.config_set(
        constants::config::KEY_TIMELINE_LIMIT,
        &MIN_ENTRIES.to_string(),
    )?;
    let first = ctx.start_daemon()?;
    write_file(&busy.join("doc.txt"), "version one\n")?;
    ctx.wait_exists(&busy_cloud.join("doc.txt"), CONVERGE_TIMEOUT)?;
    let busy_db = crate::db::StateDb::at(&home.profile_state_db("busy"));
    ctx.wait_until(CONVERGE_TIMEOUT, "the first upload to be recorded", || {
        busy_db.queue_drained()
    })?;
    ctx.stop_daemon(first)?;
    write_file(&busy.join("doc.txt"), "edited here while down\n")?;
    write_file(
        &busy_cloud.join("doc.txt"),
        "edited in the cloud while down\n",
    )?;
    ctx.start_daemon()?;
    let conflicts = |ctx: &Ctx| timeline_of(&ctx.cli(), KIND_CONFLICT).unwrap_or_default();
    ctx.wait_until(CONVERGE_TIMEOUT, "the conflict on the timeline", || {
        !conflicts(ctx).is_empty()
    })?;
    let conflict = conflicts(ctx);
    write_file(&quiet.join("alone.txt"), "the one file of this profile\n")?;
    ctx.wait_exists(&quiet_cloud.join("alone.txt"), CONVERGE_TIMEOUT)?;

    fs::create_dir_all(busy.join("photos"))?;
    for index in 0..FILES {
        write_file(
            &busy.join(format!("photos/photo-{index:03}.txt")),
            format!("photo {index}\n"),
        )?;
    }
    let names_of = |rows: &[serde_json::Value], profile: &str| -> Vec<String> {
        rows.iter()
            .filter(|row| row["profileId"] == profile)
            .filter_map(|row| row["path"].as_str().map(str::to_string))
            .collect()
    };
    let answer = || ctx.cli().json(&["timeline", "--json"]).unwrap_or_default();
    // The rows alone do not say it: the conflict has rows of its own, and a
    // photo in its quiet time is in no queue.
    ctx.wait_until(CONVERGE_TIMEOUT, "every photo in the cloud folder", || {
        (0..FILES).all(|index| {
            busy_cloud
                .join(format!("photos/photo-{index:03}.txt"))
                .is_file()
        })
    })?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the timeline to count every synced file",
        || answer()["olderFiles"]["busy"].as_u64() >= Some((FILES - MIN_ENTRIES) as u64),
    )?;

    let rows = timeline_of(&ctx.cli(), KIND_FILE)?;
    let newest = names_of(&rows, "busy");
    ensure!(
        newest.len() == MIN_ENTRIES && newest.iter().all(|path| path.starts_with("photos/")),
        "the busy profile does not keep its {MIN_ENTRIES} newest files: {newest:?}"
    );
    ensure!(
        names_of(&rows, "quiet") == ["alone.txt"],
        "the sync of one profile took the file of the other: {rows:?}"
    );
    ensure!(
        conflicts(ctx) == conflict,
        "the conflict left the timeline: {}",
        answer()
    );
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");

    ctx.wait_until(CONVERGE_TIMEOUT, "the last uploads to be recorded", || {
        busy_db.queue_drained()
    })?;
    let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
        extra_ignore_rules: Vec::new(),
        compare_mode: cfg!(unix),
    })?;
    for (local, cloud) in [(&busy, &busy_cloud), (&quiet, &quiet_cloud)] {
        let report = oracle.compare(local, cloud)?;
        ensure!(report.is_clean(), "{}", report.summary(10));
    }
    ctx.set_oracle(crate::scenario::OracleMode::Skip(
        "profiles use their own roots; compared explicitly above".to_string(),
    ));
    Ok(())
}

fn timeline_goes_on_from_a_cursor(ctx: &mut Ctx) -> Result<(), Failure> {
    use constants::timeline::KIND_FILE;
    let cli = ctx.cli();
    let after = |cursor: &str| cli.json(&["timeline", "--after", cursor, "--json"]);
    let cursor_of = |answer: &serde_json::Value| -> String {
        answer["cursor"].as_str().unwrap_or_default().to_string()
    };
    let files = |answer: &serde_json::Value| -> Vec<String> {
        answer["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["kind"] == KIND_FILE)
            .filter_map(|entry| entry["path"].as_str().map(str::to_string))
            .collect()
    };
    // The answer once the daemon has nothing more to say.
    let settled = |ctx: &mut Ctx, name: &str| -> Result<serde_json::Value, Failure> {
        write_file(&ctx.primary.local.join(name), format!("{name}\n"))?;
        ctx.settle(CONVERGE_TIMEOUT)?;
        ctx.wait_until(CONVERGE_TIMEOUT, "the row of the file", || {
            ctx.cli()
                .json(&["timeline", "--json"])
                .is_ok_and(|answer| files(&answer).iter().any(|path| path == name))
        })?;
        ctx.cli().json(&["timeline", "--json"])
    };

    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let first = ctx.start_daemon()?;
    let one = settled(ctx, "one.txt")?;
    ensure!(one["continues"] == false, "a whole answer: {one}");
    let none = after(&cursor_of(&one))?;
    ensure!(
        none["continues"] == true && files(&none).is_empty(),
        "nothing came later: {none}"
    );

    let two = settled(ctx, "two.txt")?;
    let next = after(&cursor_of(&one))?;
    ensure!(
        next["continues"] == true && files(&next) == ["two.txt"],
        "only the second file came later: {next}"
    );
    ensure!(cursor_of(&next) == cursor_of(&two), "{next}");

    ctx.stop_daemon(first)?;
    ctx.start_daemon()?;
    settled(ctx, "three.txt")?;
    let whole = after(&cursor_of(&next))?;
    ensure!(
        whole["continues"] == false && files(&whole) == ["three.txt"],
        "another daemon cannot go on from that cursor: {whole}"
    );
    Ok(())
}

fn timeline_counts_what_it_left_out(ctx: &mut Ctx) -> Result<(), Failure> {
    use constants::timeline::{KIND_FILE, KIND_RECONCILE, KIND_RUN_STATE, MIN_ENTRIES};
    const FILES: usize = MIN_ENTRIES + 10;
    // Their first scans give fewer events than the list holds, and each
    // pause and each resume one more.
    const NOISY: usize = 6;
    let local = |id: &str| ctx.sandbox.root.join(id);
    let cloud = |id: &str| ctx.sandbox.root.join("cloud").join(id);
    let noisy: Vec<String> = (1..=NOISY).map(|n| format!("noisy-{n}")).collect();
    let ids: Vec<&str> = ["quiet", "busy"]
        .into_iter()
        .chain(noisy.iter().map(String::as_str))
        .collect();
    let profiles: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| {
            serde_json::json!({ "id": id, "name": id, "enabled": true,
              "localRoot": local(id).to_string_lossy(),
              "cloudRoot": cloud(id).to_string_lossy() })
        })
        .collect();
    let (quiet, quiet_cloud) = (local("quiet"), cloud("quiet"));
    let (busy, busy_cloud) = (local("busy"), cloud("busy"));
    let cli = ctx.cli();
    cli.config_set("profiles", &serde_json::Value::from(profiles).to_string())?;
    cli.config_set(
        constants::config::KEY_TIMELINE_LIMIT,
        &MIN_ENTRIES.to_string(),
    )?;
    ctx.start_daemon()?;

    let answer = || cli.json(&["timeline", "--json"]).unwrap_or_default();
    let entries = |answer: &serde_json::Value, id: &str| -> Vec<serde_json::Value> {
        answer["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["profileId"] == id)
            .cloned()
            .collect()
    };
    let events = |answer: &serde_json::Value, id: &str| {
        entries(answer, id)
            .into_iter()
            .filter(|entry| entry["kind"] != KIND_FILE)
            .collect::<Vec<_>>()
    };
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "every profile to end its first scan",
        || {
            let answer = answer();
            ids.iter().all(|id| {
                events(&answer, id)
                    .iter()
                    .any(|event| event["kind"] == KIND_RECONCILE)
            })
        },
    )?;
    write_file(&quiet.join("alone.txt"), "the one file of this profile\n")?;
    ctx.wait_exists(&quiet_cloud.join("alone.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the row of the file of `quiet`", || {
        !entries(&answer(), "quiet")
            .iter()
            .all(|entry| entry["kind"] != KIND_FILE)
    })?;
    let before = answer();
    ensure!(
        before["olderEvents"] == serde_json::json!({})
            && before["olderFiles"] == serde_json::json!({}),
        "the answer counts what it did not leave out: {before}"
    );
    let quiet_events = events(&before, "quiet").len() as u64;

    for index in 0..FILES {
        write_file(
            &busy.join(format!("file-{index:03}.txt")),
            format!("file {index}\n"),
        )?;
    }
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "every file of `busy` to have its row",
        || {
            let answer = answer();
            let given = entries(&answer, "busy")
                .iter()
                .filter(|entry| entry["kind"] == KIND_FILE)
                .count() as u64;
            given + answer["olderFiles"]["busy"].as_u64().unwrap_or(0) >= FILES as u64
        },
    )?;

    // Each round puts two events of each noisy profile on the list, and
    // none of `quiet`.
    let last_run_state = |answer: &serde_json::Value, id: &str| {
        events(answer, id)
            .into_iter()
            .rfind(|event| event["kind"] == KIND_RUN_STATE)
            .and_then(|event| event["message"].as_str().map(str::to_string))
            .unwrap_or_default()
    };
    let started = Instant::now();
    while !events(&answer(), "quiet").is_empty() {
        ensure!(
            started.elapsed() < CONVERGE_TIMEOUT,
            "the events of the other profiles do not push those of `quiet` out: {}",
            answer()
        );
        for (verb, state) in [("pause", "paused:"), ("resume", "running:")] {
            for id in &noisy {
                cli.ok(&[verb, "--profile", id])?;
            }
            ctx.wait_until(
                CONVERGE_TIMEOUT,
                &format!("the event `{state}` of each noisy profile"),
                || {
                    let answer = answer();
                    noisy
                        .iter()
                        .all(|id| last_run_state(&answer, id).starts_with(state))
                },
            )?;
        }
    }

    let after = answer();
    ensure!(
        after["olderEvents"]["quiet"].as_u64() == Some(quiet_events),
        "the answer does not count the {quiet_events} events of `quiet` that it left out: {}",
        after["olderEvents"]
    );
    let busy_files = entries(&after, "busy")
        .iter()
        .filter(|entry| entry["kind"] == KIND_FILE)
        .count();
    ensure!(
        busy_files == MIN_ENTRIES
            && after["olderFiles"] == serde_json::json!({ "busy": (FILES - MIN_ENTRIES) as u64 }),
        "`busy` does not keep its {MIN_ENTRIES} newest files and count the {} others, or \
         `quiet` is counted: {busy_files} rows, olderFiles {}",
        FILES - MIN_ENTRIES,
        after["olderFiles"]
    );

    let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
        extra_ignore_rules: Vec::new(),
        compare_mode: cfg!(unix),
    })?;
    for (local, cloud) in [(&busy, &busy_cloud), (&quiet, &quiet_cloud)] {
        let report = oracle.compare(local, cloud)?;
        ensure!(report.is_clean(), "{}", report.summary(10));
    }
    ctx.set_oracle(crate::scenario::OracleMode::Skip(
        "profiles use their own roots; compared explicitly above".to_string(),
    ));
    Ok(())
}

fn bidirectional_round_trip(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("up.txt"), "vapor e2e payload\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(
        &home.local.join("up.txt"),
        &home.cloud.join("up.txt"),
        CONVERGE_TIMEOUT,
    )?;

    // External cloud writes bypass the provider's changes feed, so a
    // reconcile is the designed discovery path for them.
    write_file(&home.cloud.join("from-cloud.txt"), "born in the cloud\n")?;
    ctx.cli().reconcile()?;
    ctx.wait_same_content(
        &home.cloud.join("from-cloud.txt"),
        &home.local.join("from-cloud.txt"),
        CONVERGE_TIMEOUT,
    )?;

    // An executable script must stay executable on the other replica.
    let script = home.local.join("run.sh");
    let mark = ctx.mark();
    write_file(&script, "#!/bin/sh\necho ok\n")?;
    set_mode(&script, 0o755)?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    let uploaded = home.cloud.join("run.sh");
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "uploaded script to carry mode 755",
        || mode_of(&uploaded) == Some(0o755),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn keep_both_conflict(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("doc.txt"), "conflict v1\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("doc.txt"), CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;

    write_file(&home.local.join("doc.txt"), "edited locally while down\n")?;
    write_file(&home.cloud.join("doc.txt"), "edited in cloud while down\n")?;
    ctx.start_daemon()?;
    ctx.cli().reconcile()?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "a keep-both conflict copy to appear",
        || conflict_copy_exists(&home.local, "doc") || conflict_copy_exists(&home.cloud, "doc"),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        tree_contains_content(&home.local, b"edited locally while down\n")
            || tree_contains_content(&home.cloud, b"edited locally while down\n"),
        "the local edit was lost"
    );
    ensure!(
        tree_contains_content(&home.local, b"edited in cloud while down\n")
            || tree_contains_content(&home.cloud, b"edited in cloud while down\n"),
        "the cloud edit was lost"
    );
    // The timeline names the conflicted file, so a notification can too.
    let timeline = ctx.cli().json(&["timeline", "--json"])?;
    let named = timeline["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|entry| {
            entry["kind"] == "conflict"
                && entry["message"]
                    .as_str()
                    .is_some_and(|message| message.ends_with("doc.txt"))
        });
    ensure!(
        named,
        "no conflict entry on the timeline names doc.txt: {timeline}"
    );
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    Ok(())
}

fn pull_only_folder_removed_here(ctx: &mut Ctx) -> Result<(), Failure> {
    // Removing a synced folder on this device in pull-only is
    // divergence from the cloud: its files come back. The watcher
    // also reports the folder itself gone, and that event used to
    // become a download of a directory, which retried forever and
    // held the queue open. A local-only folder created afterwards is
    // removed file by file, never uploaded.
    let home = ctx.primary.clone();
    fs::create_dir_all(home.cloud.join("shared/inner"))?;
    write_file(&home.cloud.join("shared/doc.txt"), "cloud canonical\n")?;
    write_file(
        &home.cloud.join("shared/inner/deep.txt"),
        "deeper canonical\n",
    )?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "pull-only")?;
    ctx.start_daemon_confirming_one_way()?;
    ctx.wait_exists(&home.local.join("shared/inner/deep.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    fs::remove_dir_all(home.local.join("shared"))?;
    ctx.wait_exists(&home.local.join("shared/doc.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.local.join("shared/inner/deep.txt"), CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&home.local.join("shared/doc.txt"))? == "cloud canonical\n",
        "the removed folder did not come back from the cloud"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;

    fs::create_dir_all(home.local.join("scratch"))?;
    write_file(&home.local.join("scratch/note.txt"), "local intruder\n")?;
    ctx.wait_absent(&home.local.join("scratch/note.txt"), CONVERGE_TIMEOUT)?;
    ensure!(
        !home.cloud.join("scratch").exists(),
        "pull-only mode uploaded a local folder"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn cloud_in_place_append(ctx: &mut Ctx) -> Result<(), Failure> {
    // An append made in place on the cloud object keeps the op-id tag
    // Vapor wrote at upload time. The change is another writer's edit
    // all the same, and it has to reach this device as the canonical,
    // not be dropped as an echo and not become a conflict copy.
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    write_file(&home.local.join("log.txt"), "line one\n")?;
    ctx.wait_exists(&home.cloud.join("log.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(home.cloud.join("log.txt"))?;
        file.write_all(b"line two\n")?;
        file.sync_all()?;
    }
    ctx.wait_same_content(
        &home.local.join("log.txt"),
        &home.cloud.join("log.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ensure!(
        read_string(&home.local.join("log.txt"))? == "line one\nline two\n",
        "the cloud append did not reach the local file"
    );
    ensure!(
        !conflict_copy_exists(&home.local, "log") && !conflict_copy_exists(&home.cloud, "log"),
        "an in-place cloud append was resolved as a conflict"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn pull_only_mirror(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.cloud)?;
    write_file(&home.cloud.join("doc.txt"), "cloud canonical\n")?;
    #[cfg(unix)]
    let elsewhere = crate::scenarios::modes::link_to_a_folder_outside(ctx, "linked")?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "pull-only")?;
    ctx.start_daemon_confirming_one_way()?;
    ctx.wait_exists(&home.local.join("doc.txt"), CONVERGE_TIMEOUT)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(home.local.join("doc.txt"), home.local.join("latest.txt"))?;
    write_file(&home.local.join("extra.txt"), "local intruder\n")?;
    ctx.cli().reconcile()?;
    ctx.wait_absent(&home.local.join("extra.txt"), CONVERGE_TIMEOUT)?;
    ensure!(
        !home.cloud.join("extra.txt").exists(),
        "pull-only mode uploaded a local file"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    #[cfg(unix)]
    {
        ensure!(
            fs::symlink_metadata(home.local.join("latest.txt")).is_ok()
                && !home.cloud.join("latest.txt").exists(),
            "a link of the user left the local folder, or reached the cloud"
        );
        ensure!(
            fs::symlink_metadata(home.local.join("linked"))?.is_dir()
                && read_string(&home.local.join("linked/shared.txt"))? == "of the cloud folder\n",
            "the cloud folder did not come down in the place of a link"
        );
        crate::scenarios::modes::ensure_outside_is_untouched(&elsewhere)?;
    }
    Ok(())
}

fn symmetric_ignore(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    write_file(&home.local.join(".DS_Store"), "local finder state\n")?;
    write_file(
        &home.cloud.join(".DS_Store"),
        "divergent cloud finder state\n",
    )?;
    write_file(&home.cloud.join("residue.tmp"), "cloud temp residue\n")?;
    let mark = ctx.mark();
    write_file(&home.local.join("control.txt"), "s14 control\n")?;
    ctx.cli().reconcile()?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("control.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&home.local.join(".DS_Store"))? == "local finder state\n",
        "local .DS_Store was overwritten from the cloud side"
    );
    ensure!(
        read_string(&home.cloud.join(".DS_Store"))? == "divergent cloud finder state\n",
        "cloud .DS_Store was overwritten from the local side"
    );
    ensure!(
        !home.local.join("residue.tmp").exists(),
        "an ignored cloud-side name downloaded into the local root"
    );
    ensure!(
        !conflict_copy_exists(&home.local, ".DS_Store")
            && !conflict_copy_exists(&home.cloud, ".DS_Store"),
        "ignored divergence manufactured a ~conflict copy"
    );
    Ok(())
}

fn ignore_rules_decide_one_way(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    // Rules and files that are there before the daemon starts.
    write_file(
        &home.local.join(".vaporignore"),
        "draft.txt\nkeepers/\n!keepers/keep.txt\n",
    )?;
    write_file(&home.local.join("draft.txt"), "not ready\n")?;
    // `build/` is one of the default rules: it names folders.
    write_file(&home.local.join("notes/build"), "a file named build\n")?;
    ctx.start_daemon()?;
    ctx.wait_same_content(
        &home.local.join("notes/build"),
        &home.cloud.join("notes/build"),
        CONVERGE_TIMEOUT,
    )?;

    // A live write under the excluded folder: the watcher must decide
    // it the way the walk does, so the negation does not bring it back.
    let mark = ctx.mark();
    write_file(
        &home.local.join("keepers/keep.txt"),
        "under an excluded folder\n",
    )?;
    write_file(&home.local.join("control.txt"), "control\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("control.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !home.cloud.join("keepers").exists(),
        "a file under an excluded folder synced through its negation"
    );
    ensure!(
        !home.cloud.join("draft.txt").exists(),
        "an ignored file synced"
    );

    // The rules go. Nothing touches the files they hid.
    write_file(&home.local.join(".vaporignore"), "")?;
    ctx.wait_same_content(
        &home.local.join("draft.txt"),
        &home.cloud.join("draft.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.wait_same_content(
        &home.local.join("keepers/keep.txt"),
        &home.cloud.join("keepers/keep.txt"),
        CONVERGE_TIMEOUT,
    )?;
    Ok(())
}

fn ignore_file_in_a_folder_that_a_rule_shows(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    let (build, build_there) = (home.local.join("build"), home.cloud.join("build"));
    let shows = home.local.join(".vaporignore");
    let hides = build.join(".gitignore");
    write_file(&shows, "!build/\n")?;
    write_file(&hides, "secret.env\n")?;
    write_file(&build.join("secret.env"), "TOKEN=not-for-the-cloud\n")?;
    write_file(&build.join("today.log"), "a log\n")?;
    write_file(&build.join("app.js"), "one\n")?;
    // Braces are plain characters in a rule: the folder of a template.
    let template = "{{cookiecutter.name}}";
    write_file(&home.local.join(".gitignore"), format!("{template}/.env\n"))?;
    write_file(&home.local.join(template).join(".env"), "KEY=test\n")?;
    write_file(&home.local.join(template).join("app.py"), "print(1)\n")?;
    ctx.oracle_ignore(".env");
    ctx.start_daemon()?;
    let arrives = |ctx: &Ctx, name: &str| {
        ctx.wait_same_content(&build.join(name), &build_there.join(name), CONVERGE_TIMEOUT)
    };
    arrives(ctx, "app.js")?;
    ctx.wait_exists(&home.cloud.join(template).join("app.py"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let in_the_cloud: Vec<PathBuf> = [
        build_there.join("secret.env"),
        build_there.join("today.log"),
        home.cloud.join(template).join(".env"),
    ]
    .into_iter()
    .filter(|path| path.exists())
    .collect();
    ensure!(
        in_the_cloud.is_empty(),
        "a rule hides these files, and they went to the cloud: {in_the_cloud:?}"
    );

    // A rule and the file that it hides, written in the same moment.
    write_file(&hides, "secret.env\n*.key\n")?;
    write_file(&build.join("id.key"), "not a real key\n")?;
    write_file(&build.join("lib.js"), "a library\n")?;
    arrives(ctx, "lib.js")?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !build_there.join("id.key").exists(),
        "a live write that the ignore file in build names went to the cloud"
    );

    if make_unreadable(ctx, &hides)? {
        ctx.allow_warning(RULES_NOT_KNOWN);
        write_file(&build.join("new.js"), "new\n")?;
        wait_for_the_held_folder(ctx, &build, &hides)?;
        wait::hold_for(
            Duration::from_secs(5),
            "nothing of build goes to the cloud while its ignore file cannot be read",
            || !build_there.join("new.js").exists() && !build_there.join("id.key").exists(),
        )?;
        set_mode(&hides, 0o644)?;
        arrives(ctx, "new.js")?;
        ctx.settle(CONVERGE_TIMEOUT)?;
    }

    // Hidden again by the built-in rule: nothing is removed on either
    // side, and nothing goes up.
    write_file(&shows, "")?;
    write_file(&home.local.join("control.txt"), "control\n")?;
    ctx.wait_exists(&home.cloud.join("control.txt"), CONVERGE_TIMEOUT)?;
    write_file(&build.join("app.js"), "two, while a rule hides it\n")?;
    ctx.cli().reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&build_there.join("app.js"))? == "one\n"
            && build_there.join("lib.js").exists()
            && build.join("lib.js").exists(),
        "a folder that a rule hides again must stay as it is on both sides"
    );
    write_file(&shows, "!build/\n")?;
    arrives(ctx, "app.js")?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for hidden in ["secret.env", "today.log", "id.key"] {
        ensure!(
            build.join(hidden).exists() && !build_there.join(hidden).exists(),
            "build/{hidden} must be on this device only"
        );
    }
    Ok(())
}

fn ignore_rules_take_capitals_as_the_volume_does(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    write_file(
        &home.local.join(".GitIgnore"),
        "secret.env\n*.KEY\ncontrase\u{f1}as.txt\n",
    )?;
    let hidden = ["secret.env", "id.key", "contrasen\u{303}as.txt"];
    for name in hidden {
        write_file(&home.local.join(name), "not for the cloud\n")?;
        ctx.oracle_ignore(name);
    }
    write_file(&home.local.join("notes.txt"), "notes\n")?;
    ctx.start_daemon()?;
    ctx.wait_exists(&home.cloud.join("notes.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let in_the_cloud: Vec<&str> = hidden
        .into_iter()
        .filter(|name| home.cloud.join(name).exists())
        .collect();
    ensure!(
        in_the_cloud.is_empty(),
        "a rule hides these files, and they went to the cloud: {in_the_cloud:?}"
    );
    for mode in ["two-way", "pull-only", "push-only"] {
        synced_folders_that_the_built_in_rules_hide_stay(ctx, mode)?;
    }
    Ok(())
}

/// `Build` and `Target` sync in `mode` while two rules show them. The rules
/// go, as in an update that brings rules which hide the folders.
fn synced_folders_that_the_built_in_rules_hide_stay(
    ctx: &mut Ctx,
    mode: &str,
) -> Result<(), Failure> {
    let home = ctx.new_home(mode)?;
    ctx.configure_scope(&home)?;
    let cli = ctx.cli_for(&home);
    let show = |rules: &str| cli.config_set("postIgnoreRules", rules);
    show("[\"!Build/\",\"!Target/\"]")?;
    cli.config_set("syncMode", mode)?;
    let decides = if mode == "pull-only" {
        &home.cloud
    } else {
        &home.local
    };
    let app = PathBuf::from("Build/app.txt");
    let contract = PathBuf::from("Target/contract.txt");
    write_file(&decides.join(&app), "one\n")?;
    write_file(&decides.join(&contract), "signed\n")?;
    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon_in(&home, kind, mode == "two-way")?;
    if mode != "two-way" {
        ctx.confirm_one_way(&home)?;
    }
    let arrives = |ctx: &Ctx, name: &PathBuf| {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )
    };
    arrives(ctx, &app)?;
    arrives(ctx, &contract)?;
    let quiet = Duration::from_secs(3);
    ctx.settle_home(&home, quiet, CONVERGE_TIMEOUT)?;

    show("[]")?;
    let hides = |rule: &str| {
        cli.json(&["ignored", "--json"])
            .is_ok_and(|report| report.to_string().contains(rule))
    };
    ctx.wait_until(CONVERGE_TIMEOUT, "the built-in rules hide Build", || {
        hides("build/") && hides("target/")
    })?;
    write_file(&decides.join("control.txt"), "control\n")?;
    arrives(ctx, &PathBuf::from("control.txt"))?;
    write_file(&decides.join(&app), "two, while a rule hides it\n")?;
    cli.reconcile()?;
    ctx.settle_home(&home, quiet, CONVERGE_TIMEOUT)?;
    let follows = if mode == "pull-only" {
        &home.local
    } else {
        &home.cloud
    };
    wait::hold_for(
        Duration::from_secs(4),
        &format!("in {mode}, both folders stay on both sides as they are"),
        || {
            let reads = |path: PathBuf, text: &str| read_string(&path).is_ok_and(|is| is == text);
            reads(follows.join(&app), "one\n")
                && reads(follows.join(&contract), "signed\n")
                && reads(decides.join(&contract), "signed\n")
        },
    )?;
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "in {mode}, nothing goes to a trash: {trash}"
    );

    show("[\"!Build/\"]")?;
    arrives(ctx, &app)?;
    ctx.settle_home(&home, quiet, CONVERGE_TIMEOUT)
}

fn ignore_file_with_a_line_that_is_not_text(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    // A comment saved as Latin-1 by an older editor: `\xe9` alone is not
    // UTF-8.
    write_file(
        &home.local.join(".vaporignore"),
        b"# caf\xe9 notes\nsecret.env\n*.key\n",
    )?;
    write_file(&home.local.join("secret.env"), "API_TOKEN=test\n")?;
    write_file(&home.local.join("visible.txt"), "visible\n")?;
    ctx.start_daemon()?;
    ctx.wait_same_content(
        &home.local.join("visible.txt"),
        &home.cloud.join("visible.txt"),
        CONVERGE_TIMEOUT,
    )?;

    let mark = ctx.mark();
    write_file(&home.local.join("id.key"), "not a real key\n")?;
    write_file(&home.local.join("control.txt"), "control\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("control.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !home.cloud.join("secret.env").exists(),
        "a file that the ignore file names synced"
    );
    ensure!(
        !home.cloud.join("id.key").exists(),
        "a live write that the ignore file names synced"
    );
    ensure!(
        crate::logs::contains(
            &home.daemon_log(),
            "Ignore rule lines hold bytes that are not UTF-8 text"
        ),
        "the daemon log does not name the file"
    );
    // The two hidden files are on this device only, by the rules.
    ctx.oracle_ignore("secret.env");
    ctx.oracle_ignore("*.key");
    Ok(())
}

/// The common `.gitignore` of a Node project: 59 rules.
const NODE_GITIGNORE: &str = "logs\n*.log\nnpm-debug.log*\nyarn-debug.log*\nyarn-error.log*\n\
    lerna-debug.log*\n.pnpm-debug.log*\nreport.[0-9]*.[0-9]*.[0-9]*.[0-9]*.json\npids\n*.pid\n\
    *.seed\n*.pid.lock\nlib-cov\ncoverage\n*.lcov\n.nyc_output\n.grunt\nbower_components\n\
    .lock-wscript\nbuild/Release\nnode_modules/\njspm_packages/\nweb_modules/\n*.tsbuildinfo\n\
    .npm\n.eslintcache\n.stylelintcache\n.rpt2_cache/\n.rts2_cache_cjs/\n.rts2_cache_es/\n\
    .rts2_cache_umd/\n.node_repl_history\n*.tgz\n.yarn-integrity\n.env\n.env.development.local\n\
    .env.test.local\n.env.production.local\n.env.local\n.cache\n.parcel-cache\n.next\nout\n\
    .nuxt\ndist\n.cache/\n.vuepress/dist\n.temp\n.docusaurus\n.serverless/\n.fusebox/\n\
    .dynamodb/\n.tern-port\n.vscode-test\n.yarn/cache\n.yarn/unplugged\n.yarn/build-state.yml\n\
    .yarn/install-state.gz\n.pnp.*\n";

fn many_ignore_files_keep_every_rule(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    // More globs than one automaton of the filter holds.
    let folders = 160;
    for index in 0..folders {
        let project = home.local.join(format!("project-{index}"));
        write_file(&project.join(".gitignore"), NODE_GITIGNORE)?;
        write_file(&project.join("index.js"), format!("// project {index}\n"))?;
    }
    let last = folders - 1;
    for index in [0, last] {
        write_file(
            &home.local.join(format!("project-{index}/.env")),
            "API_TOKEN=test\n",
        )?;
    }
    ctx.start_daemon()?;
    for index in [0, last] {
        ctx.wait_same_content(
            &home.local.join(format!("project-{index}/index.js")),
            &home.cloud.join(format!("project-{index}/index.js")),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    for index in 0..folders {
        ensure!(
            home.cloud
                .join(format!("project-{index}/index.js"))
                .exists(),
            "project-{index}/index.js did not sync"
        );
    }
    for index in [0, last] {
        ensure!(
            !home.cloud.join(format!("project-{index}/.env")).exists(),
            "project-{index}/.env reached the cloud"
        );
    }
    // The two hidden files are on this device only, by the rules.
    ctx.oracle_ignore(".env");
    Ok(())
}

fn local_delete_propagates(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("gone.txt"), "to be deleted\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("gone.txt"), CONVERGE_TIMEOUT)?;
    fs::remove_file(home.local.join("gone.txt"))?;
    ctx.wait_absent(&home.cloud.join("gone.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn special_files_inert(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let fifo = home.local.join("pipe.fifo");
    let status = std::process::Command::new("mkfifo").arg(&fifo).status()?;
    ensure!(status.success(), "mkfifo failed");
    let mark = ctx.mark();
    write_file(&home.local.join("control.txt"), "s17 control\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("control.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !home.cloud.join("pipe.fifo").exists(),
        "a special file produced a remote object"
    );
    Ok(())
}

fn feed_driven_cloud_delete(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(
        &home.local.join("feed-delete.txt"),
        "uploaded then deleted in the cloud\n",
    )?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("feed-delete.txt"), CONVERGE_TIMEOUT)?;
    fs::remove_file(home.cloud.join("feed-delete.txt"))?;
    // The deletion travels through the live feed; no reconcile is
    // requested. The budget covers the slowest poll cadence (throttled)
    // a loaded host can put the daemon in.
    let local = home.local.join("feed-delete.txt");
    ctx.wait_until(
        Duration::from_secs(90),
        "cloud deletion to propagate through the changes feed",
        || !local.exists(),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn offline_same_size_edit(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let target = home.local.join("offline.txt");
    let mark = ctx.mark();
    write_file(&target, "offline-edit-AAAA")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(&target, &home.cloud.join("offline.txt"), CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;
    // Same byte count, mtime pushed clearly past what the index recorded.
    write_file(&target, "offline-edit-BBBB")?;
    let future = std::time::SystemTime::now() + Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(&target)?
        .set_modified(future)?;
    ctx.start_daemon()?;
    ctx.wait_same_content(
        &target,
        &home.cloud.join("offline.txt"),
        Duration::from_secs(60),
    )?;
    ensure!(
        read_string(&home.cloud.join("offline.txt"))? == "offline-edit-BBBB",
        "the cloud copy does not carry the offline edit"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn another_file_of_the_same_size_and_time(ctx: &mut Ctx) -> Result<(), Failure> {
    // The date that npm gives each file of a package.
    let time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(499_162_500);
    let package = |folder: &std::path::Path, version: &str| -> Result<(), Failure> {
        for (name, body) in [
            ("LICENSE", "the same for all".to_string()),
            ("index.js", format!("module.exports = '{version}';")),
        ] {
            let file = folder.join(name);
            write_file(&file, &body)?;
            fs::File::options()
                .write(true)
                .open(&file)?
                .set_modified(time)?;
        }
        Ok(())
    };
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    package(&home.local.join("replaced"), "1.0")?;
    package(&home.local.join("unpacked"), "1.0")?;
    ctx.converge_from(&mark, 4, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;
    let licences = ["replaced/LICENSE", "unpacked/LICENSE"].map(|path| home.cloud.join(path));
    let sent = [inode_of(&licences[0])?, inode_of(&licences[1])?];
    // A file system can give the inode of a removed file to the next one, so
    // the time when the file was made counts too.
    let which_file = |path: &std::path::Path| -> Result<_, Failure> {
        Ok((inode_of(path)?, fs::metadata(path)?.created().ok()))
    };
    let old = which_file(&home.local.join("unpacked/index.js"))?;

    let new = ctx.sandbox.root.join("new");
    package(&new.join("replaced"), "1.1")?;
    fs::remove_dir_all(home.local.join("replaced"))?;
    fs::rename(new.join("replaced"), home.local.join("replaced"))?;
    package(&new.join("unpacked"), "1.1")?;
    let archive = new.join("package.tar");
    let tar = |action: &str, folder: &std::path::Path| -> Result<(), Failure> {
        let mut command = std::process::Command::new("tar");
        command.arg(action).arg(&archive).arg("-C").arg(folder);
        if action == "-cf" {
            command.arg("unpacked");
        }
        let status = command.status()?;
        ensure!(status.success(), "tar {action} ended with {status}");
        Ok(())
    };
    tar("-cf", &new)?;
    tar("-xf", &home.local)?;
    let unpacked = home.local.join("unpacked/index.js");
    let (now, modified) = (which_file(&unpacked)?, fs::metadata(&unpacked)?.modified()?);
    ensure!(
        now != old && modified == time,
        "tar did not put another file of the same time there: {old:?}, then {now:?} of {modified:?}"
    );

    ctx.start_daemon()?;
    for folder in ["replaced", "unpacked"] {
        let path = std::path::Path::new(folder).join("index.js");
        ctx.wait_same_content(
            &home.local.join(&path),
            &home.cloud.join(&path),
            Duration::from_secs(60),
        )?;
        ensure!(
            read_string(&home.cloud.join(&path))? == "module.exports = '1.1';",
            "the cloud does not hold the new version of {folder}"
        );
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        [inode_of(&licences[0])?, inode_of(&licences[1])?] == sent,
        "a copy with the same content went to the cloud again"
    );
    Ok(())
}

fn put_back_within_seconds(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let trash = ctx.sandbox.root.join("a-trash-of-the-system");
    fs::create_dir_all(&trash)?;
    // Vapor remembers a write of its own for this long. A machine that is slower
    // proves nothing, and that is no fault.
    let life = Duration::from_millis(constants::self_write_cache::DEFAULT_TTL_MILLIS);
    let in_time = |ctx: &mut Ctx, since: Instant, what: &str| {
        if since.elapsed() >= life {
            ctx.note(format!("{what} came back too late to prove anything"));
        }
    };

    let photos = ["fresh/one.jpg", "fresh/two.jpg", "fresh/sub/three.jpg"];
    for photo in photos {
        write_file(&home.cloud.join(photo), photo)?;
    }
    for photo in photos {
        ctx.wait_exists(&home.local.join(photo), CONVERGE_TIMEOUT)?;
    }
    let came = Instant::now();
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::rename(home.local.join("fresh"), trash.join("fresh"))?;
    ctx.wait_absent(&home.cloud.join("fresh"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::rename(trash.join("fresh"), home.local.join("fresh"))?;
    in_time(ctx, came, "the folder");
    for photo in photos {
        ctx.wait_exists(&home.cloud.join(photo), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    write_file(&home.cloud.join("note.txt"), "a note")?;
    ctx.wait_exists(&home.local.join("note.txt"), CONVERGE_TIMEOUT)?;
    let came = Instant::now();
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::rename(home.local.join("note.txt"), home.local.join("other.txt"))?;
    ctx.wait_exists(&home.cloud.join("other.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::rename(home.local.join("other.txt"), home.local.join("note.txt"))?;
    in_time(ctx, came, "the name of the file");
    ctx.wait_exists(&home.cloud.join("note.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.cloud.join("other.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    write_file(&home.local.join("sent.txt"), "from this device")?;
    ctx.wait_exists(&home.cloud.join("sent.txt"), CONVERGE_TIMEOUT)?;
    let went = Instant::now();
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::rename(home.cloud.join("sent.txt"), trash.join("sent.txt"))?;
    ctx.wait_absent(&home.local.join("sent.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::rename(trash.join("sent.txt"), home.cloud.join("sent.txt"))?;
    in_time(ctx, went, "the file in the cloud");
    ctx.wait_exists(&home.local.join("sent.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)
}

fn folder_that_the_cloud_left(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let files = [
        "a/details/one.txt",
        "a/details/two.txt",
        "a/x.txt",
        "b/y.txt",
    ];
    for file in files {
        write_file(&home.cloud.join(file), file)?;
    }
    for file in files {
        ctx.wait_exists(&home.local.join(file), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    ctx.stop_daemon(first)?;
    fs::rename(home.cloud.join("a/details"), home.cloud.join("b/DETAILS"))?;
    write_file(&home.local.join("b/details/own.txt"), "own")?;
    let second = ctx.start_daemon()?;
    for file in ["one.txt", "two.txt"] {
        ctx.wait_exists(&home.local.join("b/DETAILS").join(file), CONVERGE_TIMEOUT)?;
    }
    write_file(&home.local.join("a/details/mine.txt"), "a file of the user")?;
    ctx.stop_daemon(second)?;
    fs::rename(home.cloud.join("b/DETAILS"), home.cloud.join("b/again"))?;
    ctx.start_daemon()?;

    ctx.wait_exists(&home.local.join("b/again/one.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for root in [&home.local, &home.cloud] {
        ensure!(
            root.join("a/details/mine.txt").exists() && !root.join("b/again/mine.txt").exists(),
            "the new file is not where the user made it, in {}",
            root.display()
        );
    }
    Ok(())
}

/// Longer than the 30 seconds for which the daemon knows its own writes.
const A_SLEEP: Duration = Duration::from_secs(33);

fn a_late_report_of_an_own_removal(ctx: &mut Ctx) -> Result<(), Failure> {
    let daemon = start_primary(ctx)?;
    let (here, there) = (ctx.primary.local.join("in"), ctx.primary.cloud.join("in"));
    write_file(&here.join("a.txt"), "a\n")?;
    write_file(&ctx.primary.local.join("stays.txt"), "stays\n")?;
    ctx.wait_exists(&there.join("a.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    fs::remove_dir_all(&there)?;
    ctx.wait_absent(&here, CONVERGE_TIMEOUT)?;
    ctx.daemon(daemon).signal(Signal::Stop)?;
    fs::create_dir(&there)?;
    std::thread::sleep(A_SLEEP);
    ctx.daemon(daemon).signal(Signal::Cont)?;
    ctx.cli().reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        there.is_dir(),
        "the daemon took its own removal for one of the user, and the new folder left the cloud"
    );

    write_file(&here.join("b.txt"), "b\n")?;
    ctx.wait_exists(&there.join("b.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::remove_dir_all(&here)?;
    ctx.wait_absent(&there, CONVERGE_TIMEOUT)
}

fn removal_after_two_folders_changed_names(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let files = [
        "Photos/one.txt",
        "Photos/two.txt",
        "Invoices/three.txt",
        "Invoices/four.txt",
    ];
    for file in files {
        write_file(&home.local.join(file), file)?;
    }
    for file in files {
        ctx.wait_exists(&home.cloud.join(file), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    for (from, to) in [
        ("Photos", "aside"),
        ("Invoices", "Photos"),
        ("aside", "Invoices"),
    ] {
        fs::rename(home.local.join(from), home.local.join(to))?;
    }
    for file in [
        "Invoices/one.txt",
        "Invoices/two.txt",
        "Photos/three.txt",
        "Photos/four.txt",
    ] {
        ctx.wait_exists(&home.cloud.join(file), CONVERGE_TIMEOUT)?;
    }
    ctx.wait_absent(&home.cloud.join("Photos/one.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.cloud.join("Invoices/three.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let gone = ["Invoices/one.txt", "Photos/three.txt"];
    for file in gone {
        fs::remove_file(home.cloud.join(file))?;
    }
    for file in gone {
        ctx.wait_absent(&home.local.join(file), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    for root in [&home.local, &home.cloud] {
        for file in gone {
            ensure!(
                !root.join(file).exists(),
                "{file} is back in {}",
                root.display()
            );
        }
        for file in ["Invoices/two.txt", "Photos/four.txt"] {
            ensure!(
                root.join(file).exists(),
                "{file} is gone from {}",
                root.display()
            );
        }
    }
    Ok(())
}

fn write_with_the_old_date_while_stopped(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    for folder in ["lib/package", "app"] {
        write_file(
            &home.local.join(folder).join("index.js"),
            "module.exports = 1;",
        )?;
    }
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    for folder in ["lib/package", "app"] {
        ctx.wait_same_content(
            &home.local.join(folder).join("index.js"),
            &home.cloud.join(folder).join("index.js"),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    let folder = inode_of(&home.cloud.join("lib"))?;

    // No watcher runs, and each file has its old size, its old date, and its old
    // number. Only the time of its last change is another one.
    ctx.stop_daemon(first)?;
    for file in ["lib/package/index.js", "app/index.js"] {
        let file = home.local.join(file);
        let before = fs::metadata(&file)?;
        let mut writer = fs::File::options().write(true).open(&file)?;
        std::io::Write::write_all(&mut writer, b"module.exports = 2;")?;
        writer.set_modified(before.modified()?)?;
        drop(writer);
        let after = fs::metadata(&file)?;
        ensure!(
            after.len() == before.len() && after.modified()? == before.modified()?,
            "the write shows in the size or in the date of the file"
        );
    }
    fs::rename(home.local.join("lib"), home.local.join("lib-new"))?;
    ctx.start_daemon()?;

    for file in ["lib-new/package/index.js", "app/index.js"] {
        ctx.wait_exists(&home.cloud.join(file), CONVERGE_TIMEOUT)?;
        ctx.wait_same_content(
            &home.local.join(file),
            &home.cloud.join(file),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    for file in ["lib-new/package/index.js", "app/index.js"] {
        ensure!(
            read_string(&home.cloud.join(file))? == "module.exports = 2;",
            "the cloud holds the old content of {file}"
        );
    }
    ensure!(
        inode_of(&home.cloud.join("lib-new"))? == folder,
        "the folder is not one move"
    );
    Ok(())
}

fn write_with_the_old_date_before_a_move(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let file = home.local.join("lib/package/index.js");
    let mark = ctx.mark();
    write_file(&file, "module.exports = 1;")?;
    write_file(&home.local.join("lib/package/LICENSE"), "the same")?;
    write_file(&home.local.join("other/notes.txt"), "a folder that stays")?;
    ctx.converge_from(&mark, 3, CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(
        &file,
        &home.cloud.join("lib/package/index.js"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let folder = inode_of(&home.cloud.join("lib"))?;

    ctx.cli().pause()?;
    ctx.cli().wait_run_state("paused", CONVERGE_TIMEOUT)?;
    // As `rsync --inplace --times` and `touch -r` do it: the same file, with its
    // old size and its old time.
    let before = fs::metadata(&file)?;
    let which = inode_of(&file)?;
    let mut writer = fs::File::options().write(true).open(&file)?;
    std::io::Write::write_all(&mut writer, b"module.exports = 2;")?;
    writer.set_modified(before.modified()?)?;
    drop(writer);
    let after = fs::metadata(&file)?;
    ensure!(
        inode_of(&file)? == which
            && after.len() == before.len()
            && after.modified()? == before.modified()?,
        "the write shows in the metadata of the file"
    );
    let database = ctx.db();
    ctx.wait_until(CONVERGE_TIMEOUT, "the write to be in the queue", || {
        database
            .scalar_i64(
                "SELECT COUNT(*) FROM queue_intents WHERE path_text LIKE '%/package/index.js';",
            )
            .is_some_and(|rows| rows > 0)
    })?;
    // From here on only the index can say that the content is another one.
    ctx.stop_daemon(first)?;
    fs::rename(home.local.join("lib"), home.local.join("other/lib"))?;
    // The pause lasts over the start.
    ctx.start_daemon_in(&home, ctx.paths.daemon_kind, false)?;
    ctx.cli().wait_run_state("paused", CONVERGE_TIMEOUT)?;
    ctx.cli().resume()?;

    let there = home.cloud.join("other/lib/package/index.js");
    ctx.wait_exists(&there, CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(
        &home.local.join("other/lib/package/index.js"),
        &there,
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&there)? == "module.exports = 2;",
        "the cloud holds the old content"
    );
    ensure!(
        inode_of(&home.cloud.join("other/lib"))? == folder,
        "the folder is not one move"
    );
    Ok(())
}

fn offline_same_size_cloud_edit(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let target = home.local.join("offline.txt");
    let cloud = home.cloud.join("offline.txt");
    let mark = ctx.mark();
    write_file(&target, "offline-edit-AAAA")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(&target, &cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;
    // The cloud side rewrites the file in place (the op-id tag survives),
    // same byte count, mtime clearly past what the index recorded.
    write_file(&cloud, "offline-edit-CCCC")?;
    let future = std::time::SystemTime::now() + Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(&cloud)?
        .set_modified(future)?;
    ctx.start_daemon()?;
    ctx.wait_same_content(&target, &cloud, Duration::from_secs(60))?;
    ensure!(
        read_string(&target)? == "offline-edit-CCCC",
        "the local copy does not carry the cloud edit"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !conflict_copy_exists(&home.local, "offline")
            && !conflict_copy_exists(&home.cloud, "offline"),
        "an unchanged local copy must not become a conflict copy"
    );
    Ok(())
}

pub fn set_mode(path: &std::path::Path, mode: u32) -> Result<(), Failure> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

pub fn mode_of(path: &std::path::Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .ok()
            .map(|metadata| metadata.permissions().mode() & 0o777)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn cloud_event_without_new_bytes(ctx: &mut Ctx) -> Result<(), Failure> {
    // Three files that another tool put in the cloud folder, so no
    // object carries an op-id. Each gets a local edit that waits (the
    // daemon is paused), and then an event in the cloud that changes
    // no bytes. The edit is the one change there is: it must go up
    // under its name, with no conflict copy on either side.
    let home = ctx.primary.clone();
    let names = ["mode.txt", "touched.txt", "rewritten.txt"];
    fs::create_dir_all(&home.cloud)?;
    for name in names {
        write_file(
            &home.cloud.join(name),
            format!("{name} from another tool\n"),
        )?;
    }
    start_primary(ctx)?;
    for name in names {
        ctx.wait_same_content(
            &home.cloud.join(name),
            &home.local.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The event in the cloud comes first, so its download is the older
    // intent and is planned before the upload of the edit: the order
    // that used to end in a conflict copy.
    ctx.cli().pause()?;
    set_mode(&home.cloud.join("mode.txt"), 0o600)?;
    let later = std::time::SystemTime::now() + Duration::from_secs(90);
    fs::File::options()
        .write(true)
        .open(home.cloud.join("touched.txt"))?
        .set_modified(later)?;
    write_file(
        &home.cloud.join("rewritten.txt"),
        "rewritten.txt from another tool\n",
    )?;
    for name in names {
        write_file(&home.local.join(name), format!("{name} edited here\n"))?;
    }
    ctx.cli().resume()?;
    // Reads the feed now, not at its next poll.
    ctx.cli().reconcile()?;

    for name in names {
        let cloud = home.cloud.join(name);
        let expected = format!("{name} edited here\n");
        ctx.wait_until(
            Duration::from_secs(90),
            &format!("the local edit of {name} to reach the cloud"),
            || fs::read_to_string(&cloud).is_ok_and(|text| text == expected),
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    for name in names {
        let stem = name.trim_end_matches(".txt");
        ensure!(
            !conflict_copy_exists(&home.local, stem) && !conflict_copy_exists(&home.cloud, stem),
            "an event that changed no bytes of {name} made a conflict copy"
        );
        ensure!(
            read_string(&home.local.join(name))? == format!("{name} edited here\n"),
            "the local edit of {name} lost its name"
        );
    }
    Ok(())
}

fn cloud_copy_keeps_the_original(ctx: &mut Ctx) -> Result<(), Failure> {
    // A new cloud object with the size, the time, and the content of a
    // synced file looks like that file renamed. It is a rename only
    // when the old name is gone from the cloud; here it is not.
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("original.bin"), "one body, two names\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("original.bin"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let modified_at = fs::metadata(home.cloud.join("original.bin"))?.modified()?;
    fs::copy(home.cloud.join("original.bin"), home.cloud.join("copy.bin"))?;
    fs::File::options()
        .write(true)
        .open(home.cloud.join("copy.bin"))?
        .set_modified(modified_at)?;

    ctx.wait_until(
        Duration::from_secs(90),
        "the copy to arrive on this device",
        || home.local.join("copy.bin").is_file(),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        home.local.join("original.bin").is_file(),
        "the original left this device when its copy arrived"
    );
    ensure!(
        read_string(&home.local.join("copy.bin"))? == "one body, two names\n",
        "the copy holds other bytes"
    );
    Ok(())
}

fn cloud_renames_among_files_of_one_size(ctx: &mut Ctx) -> Result<(), Failure> {
    // Each synced file has the size and the time of the new name. The
    // one to rename on this device is the file whose old name the cloud
    // removed, whatever the order of the index rows.
    const FILES: usize = 8;
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let name = |index: usize| format!("page{index}.txt");
    let renamed = |index: usize| format!("page{index}-final.txt");
    let one_time = std::time::UNIX_EPOCH
        + Duration::from_secs(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|error| Failure::new(format!("the clock: {error}")))?
                .as_secs()
                - 3_600,
        );
    for index in 0..FILES {
        let path = home.cloud.join(name(index));
        write_file(&path, format!("page {index} of a report\n"))?;
        fs::File::options()
            .write(true)
            .open(&path)?
            .set_modified(one_time)?;
    }
    ctx.wait_until(CONVERGE_TIMEOUT, "the files on this device", || {
        (0..FILES).all(|index| home.local.join(name(index)).is_file())
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The last file written goes first, so that no order of writing
    // puts the right row first by chance.
    for index in (0..FILES).rev() {
        let inode = inode_of(&home.local.join(name(index)))?;
        fs::rename(
            home.cloud.join(name(index)),
            home.cloud.join(renamed(index)),
        )?;
        ctx.wait_exists(&home.local.join(renamed(index)), Duration::from_secs(60))?;
        ctx.wait_absent(&home.local.join(name(index)), Duration::from_secs(60))?;
        ensure!(
            inode_of(&home.local.join(renamed(index)))? == inode,
            "{} came down again: the cloud rename was not a rename on this device",
            renamed(index)
        );
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    let trash = ctx.cli().json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "a cloud rename put the old name in the trash of this device: {trash}"
    );
    Ok(())
}

/// The trash of this device holds a file with each of `contents`.
pub(crate) fn each_is_in_the_trash(home: &Home, contents: &[Vec<u8>]) -> Result<(), Failure> {
    let trash = home.dir.join(constants::runtime::TRASH_DIRECTORY_NAME);
    for content in contents {
        ensure!(
            tree_contains_content(&trash, content),
            "a file that left this device is not in its trash: {:?}",
            String::from_utf8_lossy(content).lines().next()
        );
    }
    Ok(())
}

fn folder_removed_during_a_save(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let removed = ["trip/days/one.txt", "trip/days/two.txt", "trip/map.txt"];
    let saved = ["trip/plan.txt", "trip/new.txt"];
    let text = |name: &str| format!("{name} before the trip\n").into_bytes();
    let synced = [removed[0], removed[1], removed[2], saved[0], "stays.txt"];
    for name in synced {
        write_file(&home.local.join(name), text(name))?;
    }
    ctx.wait_until(CONVERGE_TIMEOUT, "the files in the cloud", || {
        synced.iter().all(|name| home.cloud.join(name).exists())
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // Vapor sees the saves and the removal together.
    ctx.cli().pause()?;
    for name in saved {
        write_file(&home.local.join(name), format!("{name}, saved\n"))?;
    }
    fs::remove_dir_all(home.cloud.join("trip"))?;
    ctx.cli().resume()?;

    ctx.wait_until(
        Duration::from_secs(90),
        "the other files to leave this device",
        || removed.iter().all(|name| !home.local.join(name).exists()),
    )?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the saved files in the cloud", || {
        saved.iter().all(|name| {
            fs::read(home.cloud.join(name))
                .is_ok_and(|now| now == format!("{name}, saved\n").as_bytes())
        })
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for name in saved {
        ensure!(
            read_string(&home.local.join(name))? == format!("{name}, saved\n"),
            "{name} has other content than the user gave it"
        );
    }
    each_is_in_the_trash(&home, &removed.map(text))
}

fn deletion_burst_needs_no_answer(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILES: usize = 40;
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    for folder in ["here", "there"] {
        for index in 0..FILES {
            write_file(
                &home.local.join(folder).join(format!("file{index:02}.txt")),
                "removed with the rest of its folder\n",
            )?;
        }
    }
    let files_in = |folder: &std::path::Path| {
        fs::read_dir(folder).map_or(0, |entries| {
            entries
                .flatten()
                .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
                .count()
        })
    };
    ctx.wait_until(CONVERGE_TIMEOUT, "both folders in the cloud", || {
        files_in(&home.cloud.join("here")) == FILES && files_in(&home.cloud.join("there")) == FILES
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // Half of what the profile syncs goes on this device, file by
    // file: 40 deletions and no removal of a folder that would stand
    // for them. The cloud follows, and nobody is asked.
    let remove_each = |folder: &std::path::Path| -> Result<(), Failure> {
        for index in 0..FILES {
            fs::remove_file(folder.join(format!("file{index:02}.txt")))?;
        }
        Ok(())
    };
    remove_each(&home.local.join("here"))?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the files to leave the cloud", || {
        files_in(&home.cloud.join("here")) == 0
    })?;

    // The other half goes in the cloud. This device follows, with its
    // files in the trash.
    remove_each(&home.cloud.join("there"))?;
    ctx.wait_until(
        Duration::from_secs(90),
        "the files to leave this device",
        || files_in(&home.local.join("there")) == 0,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let report = ctx.cli().json(&["decisions", "list", "--json"])?;
    let asked = report["decisions"]
        .as_array()
        .map(|decisions| decisions.len())
        .ok_or_else(|| Failure::new("decisions list gave no list"))?;
    ensure!(
        asked == 0,
        "the removal of the files asked the user something: {report}"
    );
    Ok(())
}

fn burst_starts_in_seconds(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILES: usize = 800;
    // The scan of a burst's folder may be put off for 30 s. In `Idle`
    // it starts when the burst is over; this is far from both.
    const STARTS_WITHIN: Duration = Duration::from_secs(20);
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let burst = home.local.join("burst");
    fs::create_dir_all(&burst)?;
    for index in 0..FILES {
        fs::write(burst.join(format!("file{index:04}.txt")), "burst\n")?;
    }
    let written = std::time::Instant::now();
    let cloud_burst = home.cloud.join("burst");
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the first file of the burst in the cloud",
        || {
            fs::read_dir(&cloud_burst).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
            })
        },
    )?;
    let first_after = written.elapsed();
    ensure!(
        first_after < STARTS_WITHIN,
        "the first file of the burst reached the cloud after {first_after:?}"
    );
    ctx.wait_until(
        Duration::from_secs(120),
        "the whole burst in the cloud",
        || {
            fs::read_dir(&cloud_burst).is_ok_and(|entries| {
                entries
                    .flatten()
                    .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
                    .count()
                    == FILES
            })
        },
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn second_burst_during_the_scan_of_the_first(ctx: &mut Ctx) -> Result<(), Failure> {
    const FOLDERS: usize = 8_000;
    const FILES: usize = 300;
    const TRIES: usize = 5;
    // So many folders take a slow host a while.
    const LONG: Duration = Duration::from_secs(120);
    let home = ctx.primary.clone();
    // The scan of the folder needs seconds for the folders under it.
    let make_folders = |try_number: usize| -> Result<(), Failure> {
        for root in [&home.local, &home.cloud] {
            for index in 0..FOLDERS {
                fs::create_dir_all(root.join(format!("big/below{try_number}-{index:04}")))?;
            }
        }
        Ok(())
    };
    make_folders(0)?;
    start_primary(ctx)?;
    ctx.settle(LONG)?;

    let (here, there) = (home.local.join("big"), home.cloud.join("big"));
    let files_there = |burst: &str| {
        fs::read_dir(&there).map_or(0, |entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(burst))
                .count()
        })
    };
    let burst = |name: &str| -> Result<(), Failure> {
        for index in 0..FILES {
            fs::write(here.join(format!("{name}{index:03}.txt")), "burst\n")?;
        }
        Ok(())
    };
    let scanned_once_more = || {
        fs::read_to_string(home.daemon_log()).map_or(0, |log| {
            log.matches("A folder was named again while its walk was under way")
                .count()
        })
    };
    for number in 0..TRIES {
        let before = scanned_once_more();
        let [first, second] = ["first", "second"].map(|name| format!("{name}{number}-"));
        burst(&first)?;
        // The scan compares the folder itself before the ones under it.
        ctx.wait_until(LONG, "a file of the first burst", || {
            files_there(&first) > 0
        })?;
        burst(&second)?;
        ctx.wait_until(LONG, "every file of both bursts", || {
            files_there(&first) == FILES && files_there(&second) == FILES
        })?;
        ctx.settle(LONG)?;
        if scanned_once_more() > before {
            return Ok(());
        }
        // On a fast host the scan can be over before the second burst is.
        // More folders make it longer.
        make_folders(number + 1)?;
        ctx.settle(LONG)?;
    }
    fail!(
        "no burst came during the scan of the one before; the scenario proves nothing on this host"
    )
}

/// A tool that rewrites `FILES` files in one folder twice a second,
/// each pass with other bytes, until it is dropped.
struct Storm {
    passes: Arc<AtomicUsize>,
    stop: Option<mpsc::Sender<()>>,
    writer: Option<thread::JoinHandle<()>>,
}

impl Storm {
    const FILES: usize = 300;
    const PASS_GAP: Duration = Duration::from_millis(500);

    fn start(folder: PathBuf) -> Self {
        let passes = Arc::new(AtomicUsize::new(0));
        let (stop, stopped) = mpsc::channel::<()>();
        let writer = thread::spawn({
            let passes = passes.clone();
            move || {
                for pass in 0usize.. {
                    for index in 0..Self::FILES {
                        // A write that fails makes the storm smaller,
                        // and the scenario holds for any storm.
                        let _ = fs::write(
                            folder.join(format!("gen{index}.ts")),
                            format!("pass {pass} file {index}\n{}", "#".repeat(pass % 64)),
                        );
                    }
                    passes.fetch_add(1, Ordering::Relaxed);
                    if !matches!(
                        stopped.recv_timeout(Self::PASS_GAP),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        return;
                    }
                }
            }
        });
        Self {
            passes,
            stop: Some(stop),
            writer: Some(writer),
        }
    }

    fn passes(&self) -> usize {
        self.passes.load(Ordering::Relaxed)
    }
}

impl Drop for Storm {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

fn save_next_to_a_storm(ctx: &mut Ctx) -> Result<(), Failure> {
    // A save on its own reaches the cloud in about 1.5 s: the quiet
    // window of a code file and one copy. A save that waits for the
    // scan a storm put off waits until 30 s after the storm began on
    // an idle device. 10 s is far from both, and the clock is not
    // scaled with the load of the run. It holds only when the storm
    // tripped: on a host too slow for that, the save is a plain save
    // behind the uploads of the storm, with the time of any other.
    const ARRIVES_WITHIN: Duration = Duration::from_secs(10);
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // A project, and next to it a new folder where a tool starts at
    // once. The project and the new folder are changes next to the
    // storm in the same moment as its first pass.
    let code = home.local.join("code");
    let busy = code.join("demo");
    write_file(&code.join("other-project").join("seed.ts"), "seed\n")?;
    fs::create_dir_all(&busy)?;
    let storm = Storm::start(busy.clone());
    ctx.wait_until(CONVERGE_TIMEOUT, "two passes of the storm", || {
        storm.passes() >= 2
    })?;

    let save = code.join("other-project").join("save.ts");
    let cloud_save = home
        .cloud
        .join("code")
        .join("other-project")
        .join("save.ts");
    let bytes = "a save next to the storm\n";
    let tripped = ctx
        .cli()
        .status()
        .is_some_and(|status| status.reconcile.state == constants::reconcile_state::WAITING);
    write_file(&save, bytes)?;
    let saved = Instant::now();
    let mut arrived = None;
    let mut probe = || {
        if arrived.is_none() && fs::read(&cloud_save).is_ok_and(|held| held == bytes.as_bytes()) {
            arrived = Some(saved.elapsed());
        }
        arrived.is_some()
    };
    if tripped {
        ctx.wait_until(
            ARRIVES_WITHIN * 2,
            "the save in the cloud, or the end of its time",
            || probe() || saved.elapsed() >= ARRIVES_WITHIN,
        )?;
    } else {
        ctx.wait_until(CONVERGE_TIMEOUT, "the save in the cloud", probe)?;
    }
    let passes = storm.passes();
    drop(storm);
    let arrived = arrived.ok_or_else(|| {
        Failure::new(format!(
            "the save next to the storm was not in the cloud after {ARRIVES_WITHIN:?}"
        ))
    })?;
    ctx.note(if tripped {
        format!("the save reached the cloud after {arrived:?}, with {passes} passes of the storm")
    } else {
        format!(
            "the storm did not trip on this host; the save reached the cloud after {arrived:?} as a plain save"
        )
    });

    let cloud_busy = home.cloud.join("code").join("demo");
    ctx.wait_until(CONVERGE_TIMEOUT, "the busy folder in the cloud", || {
        (0..Storm::FILES).all(|index| {
            let name = format!("gen{index}.ts");
            fs::read(busy.join(&name))
                .is_ok_and(|held| fs::read(cloud_busy.join(&name)).is_ok_and(|up| up == held))
        })
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn cloud_removal_under_an_ignore_rule(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let names = ["a.secret", "media/deep/b.txt"];
    let sides = |name: &str| (home.local.join(name), home.cloud.join(name));
    for name in names {
        let (local, cloud) = sides(name);
        write_file(&local, format!("{name}, synced\n"))?;
        ctx.wait_same_content(&local, &cloud, CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The rules arrive, and the scan that they ask for passes. Then
    // another device removes the file and the folder.
    let rules = home.local.join(".vaporignore");
    write_file(&rules, "*.secret\nmedia/\n")?;
    ctx.wait_same_content(&rules, &home.cloud.join(".vaporignore"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::remove_file(home.cloud.join("a.secret"))?;
    fs::remove_dir_all(home.cloud.join("media"))?;
    ctx.cli().reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for name in names {
        let (local, cloud) = sides(name);
        ensure!(
            local.exists() && !cloud.exists(),
            "{name}: hidden, it stays on this device and out of the cloud"
        );
    }

    write_file(&rules, "")?;
    for name in names {
        let (local, cloud) = sides(name);
        ctx.wait_until(
            CONVERGE_TIMEOUT,
            "a file that a rule hid to go up again, or to leave this device",
            || cloud.exists() || !local.exists(),
        )?;
        ensure!(
            local.exists(),
            "{name}: the end of the rule removed the file from this device"
        );
        ctx.wait_same_content(&local, &cloud, CONVERGE_TIMEOUT)?;
        ensure!(
            read_string(&local)? == format!("{name}, synced\n"),
            "{name}: other content than before the rule"
        );
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn removal_right_after_an_ignore_rule(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let (above, alone) = ("photos/renders/out.png", "work/renders/cut.mov");
    let not_hidden = "photos/a.txt";
    let sides = |name: &str| (home.local.join(name), home.cloud.join(name));
    for name in [above, alone, not_hidden] {
        let (local, cloud) = sides(name);
        write_file(&local, format!("{name}, synced\n"))?;
        ctx.wait_same_content(&local, &cloud, CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    let db = ctx.db_for(&home);
    let the_removal_waits = |folder: &str| {
        db.scalar_i64(&format!(
            "SELECT count(*) FROM queue_intents WHERE kind = 'delete' AND path_text LIKE '%/{folder}'"
        ))
        .is_some_and(|queued| queued > 0)
    };
    let in_the_cloud = |name: &str| -> Result<(), Failure> {
        ensure!(
            read_string(&sides(name).1)? == format!("{name}, synced\n"),
            "{name}: hidden, and the cloud lost it"
        );
        Ok(())
    };

    // The pause keeps every scan and every removal back, as a cloud that is
    // away does.
    let rules = home.local.join(".vaporignore");
    cli.pause()?;
    write_file(&rules, "renders/\n")?;
    fs::remove_dir_all(home.local.join("photos"))?;
    fs::remove_dir_all(home.local.join("work/renders"))?;
    for folder in ["photos", "work/renders"] {
        ctx.wait_until(CONVERGE_TIMEOUT, "the removals to reach the queue", || {
            the_removal_waits(folder)
        })?;
    }
    cli.resume()?;
    ctx.wait_absent(&sides(not_hidden).1, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for name in [above, alone] {
        in_the_cloud(name)?;
        ensure!(!sides(name).0.exists(), "{name}: hidden, and it came down");
    }

    fs::remove_file(&rules)?;
    for name in [above, alone] {
        let (local, cloud) = sides(name);
        ctx.wait_same_content(&local, &cloud, CONVERGE_TIMEOUT)?;
        in_the_cloud(name)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The rule goes before anything looked at the removal.
    cli.pause()?;
    write_file(&rules, "renders/\n")?;
    fs::remove_dir_all(home.local.join("work/renders"))?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the removal to reach the queue", || {
        the_removal_waits("work/renders")
    })?;
    fs::remove_file(&rules)?;
    cli.resume()?;
    let (local, cloud) = sides(alone);
    ctx.wait_same_content(&local, &cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    in_the_cloud(alone)
}

fn recovered_file_waits_for_a_name(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    // As a stop between the two renames of a landing leaves it.
    let aside = home.local.join(format!(
        "{}aside-op-1",
        constants::provider::TEMP_FILE_PREFIX
    ));
    write_file(&aside, "private\n")?;
    let daemon = start_primary(ctx)?;
    ctx.allow_warning("its name is not known");
    let recovered = |side: &Path| -> Option<String> {
        let entries = fs::read_dir(side).ok()?;
        entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .find(|name| name.starts_with("recovered-file~conflict-"))
    };
    ctx.wait_until(CONVERGE_TIMEOUT, "the file to come back", || {
        recovered(&home.local).is_some()
    })?;
    let name = recovered(&home.local).ok_or_else(|| Failure::new("the file went"))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.cli().reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(daemon)?;
    ctx.start_daemon()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        recovered(&home.cloud).is_none(),
        "a file that a rule can hide went to the cloud"
    );
    let ignored = ctx.cli().json(&["ignored", "--json"])?;
    ensure!(
        ignored["entries"].as_array().is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry["path"]
                    .as_str()
                    .is_some_and(|path| path.ends_with(&name))
                    && entry["rule"] == constants::conflict::UNKNOWN_ORIGINAL_RULE
            })
        }),
        "vapor ignored does not name {name}: {ignored}"
    );

    fs::rename(home.local.join(&name), home.local.join("plan.txt"))?;
    ctx.wait_same_content(
        &home.local.join("plan.txt"),
        &home.cloud.join("plan.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)
}

fn conflict_copies_under_an_ignore_rule(ctx: &mut Ctx) -> Result<(), Failure> {
    const FIRST: &str = "plan~conflict-other-mac-1766000000000.txt";
    const SECOND: &str = "plan~conflict-other-mac-1766000000001.txt";
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let sides = |name: &str| (home.local.join(name), home.cloud.join(name));
    for (name, text) in [("plan.txt", "the plan\n"), (FIRST, "another plan\n")] {
        let (local, cloud) = sides(name);
        write_file(&local, text)?;
        ctx.wait_same_content(&local, &cloud, CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    let rules = home.local.join(".vaporignore");
    write_file(&rules, "plan.txt\n")?;
    ctx.wait_exists(&home.cloud.join(".vaporignore"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    write_file(&sides(FIRST).0, "edited while hidden\n")?;
    write_file(&sides(SECOND).0, "made while hidden\n")?;
    ctx.cli().reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&sides(FIRST).1)? == "another plan\n",
        "a copy of a hidden file synced"
    );
    ensure!(
        !sides(SECOND).1.exists(),
        "a new copy of a hidden file went to the cloud"
    );
    let ignored = ctx.cli().json(&["ignored", "--json"])?;
    for name in [FIRST, SECOND] {
        ensure!(
            ignored["entries"].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry["path"]
                        .as_str()
                        .is_some_and(|path| path.ends_with(name))
                        && entry["rule"] == "plan.txt"
                })
            }),
            "vapor ignored does not name the rule of {name}: {ignored}"
        );
    }

    fs::remove_file(&rules)?;
    for (name, text) in [
        (FIRST, "edited while hidden\n"),
        (SECOND, "made while hidden\n"),
    ] {
        ctx.wait_until(CONVERGE_TIMEOUT, "a copy to sync with no rule", || {
            fs::read_to_string(sides(name).1).is_ok_and(|found| found == text)
        })?;
    }
    ctx.settle(CONVERGE_TIMEOUT)
}

fn edit_under_an_ignore_rule(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let (local, cloud) = (home.local.join("a.secret"), home.cloud.join("a.secret"));
    write_file(&local, "synced\n")?;
    ctx.wait_same_content(&local, &cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The rule arrives, and the scan that a rule change asks for
    // passes while the file is hidden.
    write_file(&home.local.join(".vaporignore"), "*.secret\n")?;
    ctx.wait_exists(&home.cloud.join(".vaporignore"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    write_file(&local, "edited while hidden\n")?;
    ctx.cli().reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&cloud)? == "synced\n",
        "a file that an ignore rule hides synced"
    );

    // The rule goes. The edit is the one change there is.
    write_file(&home.local.join(".vaporignore"), "")?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the edit to reach the cloud once the rule is gone",
        || fs::read_to_string(&cloud).is_ok_and(|text| text == "edited while hidden\n"),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !conflict_copy_exists(&home.local, "a") && !conflict_copy_exists(&home.cloud, "a"),
        "an edit made under an ignore rule became a conflict copy"
    );
    ensure!(
        read_string(&local)? == "edited while hidden\n",
        "the edit lost its name on this device"
    );
    Ok(())
}

/// Puts a copy of the folder in its place, with the times of its files, as a
/// restore from a backup does.
fn replace_with_a_copy(folder: &Path, aside: &Path) -> Result<(), Failure> {
    fs::create_dir(aside)?;
    for entry in fs::read_dir(folder)? {
        let from = entry?.path();
        let to = aside.join(from.file_name().unwrap_or_default());
        fs::write(&to, fs::read(&from)?)?;
        fs::File::options()
            .write(true)
            .open(&to)?
            .set_modified(fs::metadata(&from)?.modified()?)?;
    }
    fs::remove_dir_all(folder)?;
    Ok(fs::rename(aside, folder)?)
}

fn cloud_folder_replaced_while_stopped(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    for folder in ["moved", "removed", "named"] {
        for name in ["a.txt", "x.raw"] {
            let text = format!("{folder}: old {name}\n");
            write_file(&home.local.join(folder).join(name), text)?;
        }
    }
    write_file(&home.local.join("third/t.txt"), "a folder that stays\n")?;
    for name in ["moved/x.raw", "removed/x.raw", "named/x.raw", "third/t.txt"] {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    let number = inode_of(&home.local.join("named"))?;
    ctx.stop_daemon(first)?;

    // Another device.
    fs::rename(home.cloud.join("moved"), home.cloud.join("third/moved"))?;
    fs::rename(home.cloud.join("named"), home.cloud.join("third/named"))?;
    fs::remove_dir_all(home.cloud.join("removed"))?;
    for folder in ["moved", "removed"] {
        for name in ["a.txt", "theirs.txt"] {
            let text = format!("{folder}: new {name}\n");
            write_file(&home.cloud.join(folder).join(name), text)?;
        }
        // And the user of this one.
        let aside = ctx.sandbox.root.join(format!("backup-of-{folder}"));
        replace_with_a_copy(&home.local.join(folder), &aside)?;
    }
    ctx.start_daemon()?;

    let mut texts = Vec::new();
    for folder in ["moved", "removed"] {
        for name in ["old a.txt", "old x.raw", "new a.txt", "new theirs.txt"] {
            texts.push(format!("{folder}: {name}\n"));
        }
    }
    for text in &texts {
        for (side, root) in [("this device", &home.local), ("the cloud", &home.cloud)] {
            let what = format!("{:?} on {side}", text.trim_end());
            ctx.wait_until(CONVERGE_TIMEOUT, &what, || {
                tree_contains_content(root, text.as_bytes())
            })?;
        }
    }
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    ctx.settle(CONVERGE_TIMEOUT)?;
    for name in [
        "moved/theirs.txt",
        "removed/theirs.txt",
        "third/moved/x.raw",
    ] {
        ensure!(
            home.local.join(name).is_file(),
            "{name} is not on this device"
        );
    }
    for name in ["moved/x.raw", "removed/x.raw"] {
        ensure!(
            home.cloud.join(name).is_file(),
            "the copy of {name} left its folder"
        );
    }
    ensure!(
        inode_of(&home.local.join("third/named"))? == number,
        "the folder that got another place is another folder on this device"
    );
    let decisions = ctx.cli().json(&["decisions", "list", "--json"])?;
    ensure!(
        decisions["decisions"].as_array().is_some_and(|all| all
            .iter()
            .all(|one| one["kind"] == constants::decision::KIND_CONFLICT)),
        "a question that nobody needs: {decisions}"
    );
    Ok(())
}

fn the_newer_version_keeps_the_name_at_a_first_contact(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    let day = Duration::from_secs(24 * 60 * 60);
    let now = std::time::SystemTime::now();
    let cases = [
        ("newer-here.txt", 1, 300, "device"),
        ("newer-there.txt", 300, 1, "cloud"),
        ("one-time.txt", 2, 2, "cloud"),
    ];
    for (name, days_here, days_there, _) in cases {
        for (root, side, days) in [
            (&home.local, "device", days_here),
            (&home.cloud, "cloud", days_there),
        ] {
            let path = root.join("work").join(name);
            write_file(&path, format!("{name} of the {side}\n"))?;
            let file = fs::File::options().write(true).open(&path)?;
            file.set_modified(now - day * days)?;
        }
    }
    ctx.start_daemon()?;
    let both = |root: &Path| -> std::io::Result<Vec<(String, String)>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(root.join("work"))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') {
                files.push((name, fs::read_to_string(entry.path())?));
            }
        }
        files.sort();
        Ok(files)
    };
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "both versions of each file on both sides",
        || {
            let sides = [&home.local, &home.cloud].map(|root| both(root).unwrap_or_default());
            sides[0].len() == 2 * cases.len() && sides[0] == sides[1]
        },
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for root in [&home.local, &home.cloud] {
        let files = both(root)?;
        ensure!(files.len() == 2 * cases.len(), "too many files: {files:?}");
        for (name, _, _, keeps) in cases {
            let wanted = (name.to_string(), format!("{name} of the {keeps}\n"));
            ensure!(
                files.contains(&wanted),
                "the version of the {keeps} did not keep the name {name}: {files:?}"
            );
        }
    }
    let cli = ctx.cli();
    let asked = || -> Result<Vec<serde_json::Value>, Failure> {
        let list = cli.json(&["decisions", "list", "--json"])?;
        let questions = list["decisions"].as_array().cloned().unwrap_or_default();
        let is_one = |question: &serde_json::Value| {
            question["kind"] == constants::decision::KIND_CONFLICT && question["choice"].is_null()
        };
        Ok(questions.into_iter().filter(is_one).collect())
    };
    ctx.wait_until(CONVERGE_TIMEOUT, "a question for each file", || {
        asked().is_ok_and(|questions| questions.len() == cases.len())
    })?;
    let questions = asked()?;
    for (name, _, _, keeps) in cases {
        let path = home.local.join("work").join(name);
        let question = questions
            .iter()
            .find(|question| question["path"].as_str() == path.to_str());
        let question = question
            .ok_or_else(|| Failure::new(format!("no question for {name}: {questions:?}")))?;
        let options = question["options"].as_array().cloned().unwrap_or_default();
        ensure!(options.len() == 2, "{name} has no two answers: {question}");
        let is_older = |option: &&serde_json::Value| option["key"].as_str() != Some(name);
        let older = options.iter().find(is_older);
        let older = older.and_then(|option| option["key"].as_str());
        // The app proposes the version with the newest time.
        let versions = question["evidence"]["versions"].as_array().cloned();
        let time = |is_the_file: bool| {
            let version = (versions.iter().flatten())
                .find(|version| (version["file"].as_str() == Some(name)) == is_the_file);
            version.and_then(|version| version["modifiedAtMs"].as_u64())
        };
        if keeps == "device" {
            let labels: Vec<_> = options.iter().map(|option| &option["label"]).collect();
            ensure!(
                labels == ["Keep the Newer Version", "Keep the Older Version"],
                "the answers for {name} name the wrong version: {question}"
            );
            ensure!(
                time(true) > time(false),
                "the older version of {name} looks newer: {question}"
            );
        }
        cli.ok(&[
            "decisions",
            "resolve",
            &question["id"].to_string(),
            "--choose",
            older.unwrap_or_default(),
        ])?;
    }
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the version that the user chose on both sides",
        || {
            [&home.local, &home.cloud].iter().all(|root| {
                let wanted: Vec<(String, String)> = cases
                    .iter()
                    .map(|(name, _, _, kept)| {
                        let chosen = if *kept == "cloud" { "device" } else { "cloud" };
                        (name.to_string(), format!("{name} of the {chosen}\n"))
                    })
                    .collect();
                both(root).is_ok_and(|files| files == wanted)
            })
        },
    )
}
