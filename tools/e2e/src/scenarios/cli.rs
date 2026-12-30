//! CLI surfaces: observability commands, conflict tooling, pipeline
//! friendliness, a misconfigured daemon, and live configuration reload.

use std::fs;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

use vapor_shared::constants::{self, profile::DEFAULT_PROFILE_ID};

use crate::daemon::DaemonKind;
use crate::diskimage::{DiskImage, ImageFs};
use crate::host::Need;
use crate::logs;
use crate::process::InTurn;
use crate::scenario::{
    CONVERGE_TIMEOUT, Ctx, Expect, OracleMode, Scenario, conflict_copies, conflict_copy_exists,
    read_string, write_file,
};
use crate::scenarios::sync::start_primary;
use crate::wait;
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S13",
            name: "observability",
            proves: "diagnostics answers over IPC and vapor report exports config, logs, and live captures with a manifest",
            needs: &[Need::NativeWatcher],
            expect: Expect::Pass,
            run: observability,
        },
        Scenario {
            id: "S65",
            name: "report-hides-names",
            proves: "vapor report replaces every folder path and file name by a code in the config, the logs, and the live state, and says so; --keep-paths keeps them and says that the report is not for a public issue",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: report_hides_names,
        },
        Scenario {
            id: "S66",
            name: "ignored-paths-are-shown",
            proves: "vapor status counts the paths that the ignore rules keep out of sync, and vapor ignored lists each one with its rule, a folder one time and never a file that only shares a folder rule's name",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: ignored_paths_are_shown,
        },
        Scenario {
            id: "S15",
            name: "conflict-decisions",
            proves: "every version of a file edited in three places is one conflict decision naming each device, decisions resolve --choose <file> keeps that version at once and trashes the others, the resolution syncs, and the question closes",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: conflict_tooling,
        },
        Scenario {
            id: "S79",
            name: "replaced-version-is-a-question",
            proves: "a version that an upload replaced without having seen it, which the provider leaves next to the file as a copy named ~conflict-replaced, comes to this device and is one conflict decision whose option says what the copy is; the answer keeps it under the name on both sides",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: replaced_version_is_a_question,
        },
        Scenario {
            id: "S51",
            name: "sync-under-lasting-conditions",
            proves: "with a user at the keyboard, on battery, and Low Power Mode on, the startup scan runs with no request and an offline divergence resolves as a keep-both copy; under critical thermal pressure a new file waits and status says why; it uploads when the pressure clears",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: sync_under_lasting_conditions,
        },
        Scenario {
            id: "S18",
            name: "sigpipe",
            proves: "a downstream reader that closes the pipe early does not make the CLI panic",
            needs: &[Need::NativeWatcher, Need::Unix],
            expect: Expect::Pass,
            run: sigpipe,
        },
        Scenario {
            id: "S21",
            name: "misconfigured-daemon-serves-status",
            proves: "a daemon whose only profile cannot be composed stays up and names the reason in status",
            needs: &[Need::NativeWatcher],
            expect: Expect::Pass,
            run: misconfigured_daemon,
        },
        Scenario {
            id: "S55",
            name: "sign-in-required-holds-the-queue",
            proves: "a gdrive profile with no stored sign-in holds its queue instead of failing it, and status names the profile and the command that ends the hold",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::SecretStore],
            expect: Expect::Pass,
            run: sign_in_required_holds_the_queue,
        },
        Scenario {
            id: "S22",
            name: "live-config-reload",
            proves: "a resource ceiling set with vapor config reaches the running daemon; a restart-required key is reported in status",
            needs: &[Need::NativeWatcher],
            expect: Expect::Pass,
            run: live_config_reload,
        },
        Scenario {
            id: "S113",
            name: "profile-limits-apply-live",
            proves: "vapor profiles set changes the limits of one profile in vapor.json, and the daemon that runs takes them with no restart and without starting the profile again: a lower CPU ceiling and a boost turned off show in status, a value outside its range changes nothing, and null gives the profile the global values back",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: profile_limits_apply_live,
        },
        Scenario {
            id: "S124",
            name: "config-set-refuses-a-limit-outside-its-range",
            proves: "vapor config set refuses a limit outside its range with the words and the range of vapor profiles set, for a dotted key, a whole group, and a group inside profiles; vapor.json stays as it was, and a value inside the range still applies live to the running daemon, with no warning for a pair of limits that a documented rule settles",
            needs: &[Need::NativeWatcher],
            expect: Expect::Pass,
            run: config_set_refuses_a_limit_outside_its_range,
        },
        Scenario {
            id: "S125",
            name: "first-profile-moves-with-its-provider-and-mode",
            proves: "the command that moves the first profile into the profiles list takes the top-level provider and syncMode out of vapor.json with the roots, so the entry is the one place for them; config get syncMode says that no profile uses its value; the running daemon keeps the profile running with no new one-way question, and the mirror goes on syncing",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: first_profile_moves_with_its_provider_and_mode,
        },
        Scenario {
            id: "S126",
            name: "user-activity-applies-live",
            proves: "userActivity takes auto, always, and never and refuses another value; a running daemon on the host's own inputs applies a change with no restart and logs what it does on this host; where the host gives no input signal, always holds sync at throttled and never at suspended",
            needs: &[Need::NativeWatcher],
            expect: Expect::Pass,
            run: user_activity_applies_live,
        },
        Scenario {
            id: "S127",
            name: "profiles-list-gives-the-limits-in-effect",
            proves: "vapor profiles list gives the limits in effect after the merge of the global groups with those of the enabled profiles, each with the profile it comes from, and the running daemon applies the same CPU ceiling and boost state; profiles set says which limit it wrote the daemon does not use as written; a disabled profile counts for nothing",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: profiles_list_gives_the_limits_in_effect,
        },
        Scenario {
            id: "S141",
            name: "folders-on-another-disk-are-named",
            proves: "a disk mounted inside the local folder or inside the cloud folder is counted and named by vapor status, the one in the cloud folder by its path there, and listed by vapor ignored with its cause and no rule, and with no daemon vapor ignored lists the local one and says that the cloud ones need the daemon; a disk mounted in the local folder while the daemon runs is counted with no scan asked for, and when the disks leave while the daemon runs the count is zero with no scan asked for",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: folders_on_another_disk_are_named,
        },
        Scenario {
            id: "S142",
            name: "files-still-written-are-counted",
            proves: "a file whose writes never pause, on this device or in the cloud folder, is counted by vapor status as waiting for its writer and is not sent; when its writes stop it syncs whole and the count is zero",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: files_still_written_are_counted,
        },
        Scenario {
            id: "S143",
            name: "held-throttle-state-keeps-its-reason",
            proves: "while the daemon holds a throttle state after its cause ended, vapor status gives the reason for which the state was entered and says that it is held, never the reason of the state that comes next",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: held_throttle_state_keeps_its_reason,
        },
        Scenario {
            id: "S172",
            name: "trash-commands-reach-the-cloud-trash",
            proves: "vapor trash lists what a deletion put in the trash of a cloud folder on a disk next to the trash of this device, each with its place; restore puts a file of the cloud trash back while the daemon runs the profile and with no daemon, and the file comes down again; empty --yes removes both places and counts each",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: trash_commands_reach_the_cloud_trash,
        },
        Scenario {
            id: "S365",
            name: "a-copy-to-look-at",
            proves: "vapor trash copy --json gives the path of a copy with the same bytes that nobody can write into, for an item of this device and of the cloud folder, and the same path a second time; a script gets none, with the code trash-not-a-document; the copy goes with a restore, which brings back the bytes, and at the end of the daemon, and a copy that a killed daemon left goes at the next start",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_copy_to_look_at,
        },
        Scenario {
            id: "S201",
            name: "trash-list-names-a-disk-that-is-away",
            proves: "vapor trash list --json gives a count, a size, and a mark for each profile and place, and the same mark for the same items after their disk was connected again; empty --yes --mark removes the set that has the mark, and refuses with the code trash-changed and removes nothing when an item came since; with the disk away, the list names both places as away with exit code 0, and its text does not say that the trash is empty; a refused restore --json gives a code",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: trash_list_names_a_disk_that_is_away,
        },
        Scenario {
            id: "S205",
            name: "an-answer-is-for-the-question-that-was-read",
            proves: "vapor decisions list --json gives each question a mark; after a version of a conflict changed and the daemon rewrote the question under the same number, resolve --mark with the old mark is refused with the code versions-changed on stdout alone, and every version stays; the new mark is taken, and the version that the user chose syncs",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: an_answer_is_for_the_question_that_was_read,
        },
        Scenario {
            id: "S252",
            name: "a-conflict-question-waits-for-its-folder",
            proves: "while another folder with versions of its own is at the path of the local folder, a conflict question stays in vapor decisions list with its number and its mark, also with the daemon stopped and after a restart; an answer to it is refused with the reason, and no file moves in either folder; when the folder is back, the question is the same one, and the answer with the first mark is taken and syncs",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_conflict_question_waits_for_its_folder,
        },
        Scenario {
            id: "S206",
            name: "an-answer-loses-no-more-than-it-said",
            proves: "with the trash turned off after the list, the mark of an option that said trash is refused with the code versions-changed, and nothing goes; an answer that was taken, and that waits in a pause while the trash goes off, is not applied: the question opens again under its number and says permanent, the timeline says why, and the file stays; the answer with its new mark is applied after the resume",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: an_answer_loses_no_more_than_it_said,
        },
        Scenario {
            id: "S207",
            name: "names-with-accents-and-a-file-that-cannot-be-read",
            proves: "a conflict about a name with an accent is answered, and an item of the trash of a cloud folder is restored, with the accent in the other Unicode form, as the argument of a Mac app arrives; with a vapor.json that cannot be read, decisions list --json fails with a code and the reason, and trash list --json names the same reason in problems; both are as before when the file is back",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: names_with_accents_and_a_file_that_cannot_be_read,
        },
        Scenario {
            id: "S224",
            name: "blocked-names-each-file-that-cannot-sync",
            proves: "a file that the daemon cannot read is listed by vapor blocked, as text and as JSON, with its profile, the reason, its tries and the time of the next try, also with the daemon stopped and with --profile; it counts one time, also after a scan found it too; an unknown profile is refused; when the file can be read again a scan syncs it and the list is empty; while an ignore file at the top that cannot be read holds the whole profile, vapor blocked gives that reason and does not say that every file can sync",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: blocked_names_each_file_that_cannot_sync,
        },
        Scenario {
            id: "S248",
            name: "service-status-with-a-broken-file",
            proves: "while a vapor.json does not parse, or autoLaunch has a value of the wrong type, vapor service status still answers, counts autoLaunch as true, and says in its note why; the daemon goes on and vapor status follows its pause; after the repair the note is gone",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: service_status_with_a_broken_file,
        },
        Scenario {
            id: "S306",
            name: "one-log-after-a-full-file",
            proves: "when `vapord.log` is full, the daemon goes on in a new one with the lines of all its parts: after that, `vapor logs` shows a changed setting and the event of a new cloud file",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: one_log_after_a_full_file,
        },
    ]
}

fn observability(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let diagnostics = cli.json(&["diagnostics", "--json"])?;
    ensure!(
        diagnostics.get("schemaVersion").is_some(),
        "diagnostics --json lacks schemaVersion: {diagnostics}"
    );
    let output_dir = ctx.sandbox.root.join("reports");
    let report = cli.json(&[
        "report",
        "--output",
        &output_dir.to_string_lossy(),
        "--json",
    ])?;
    ensure!(
        report.get("daemonReachable") == Some(&serde_json::Value::Bool(true)),
        "the support report did not capture the live daemon: {report}"
    );
    let report_dir = fs::read_dir(&output_dir)?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("vapor-report-"))
        })
        .ok_or_else(|| Failure::new("support report directory missing"))?;
    for required in ["manifest.json", "status.json"] {
        ensure!(
            report_dir.join(required).is_file(),
            "the support report lacks {required}"
        );
    }
    let _ = home;
    Ok(())
}

/// Every text file of a report, joined.
fn report_text(report_dir: &std::path::Path) -> Result<String, Failure> {
    let mut text = String::new();
    let mut pending = vec![report_dir.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                text.push_str(&String::from_utf8_lossy(&fs::read(&path)?));
                text.push('\n');
            }
        }
    }
    Ok(text)
}

fn report_hides_names(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    // Names that appear nowhere else, one of them with spaces. No word
    // of them is one the daemon logs on its own: a long sandbox path
    // makes it log that the socket path is over its "budget".
    let mark = ctx.mark();
    write_file(
        &home.local.join("Quarterly Plans/zebra ledger draft.txt"),
        "figures\n",
    )?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(
        &home.cloud.join("Quarterly Plans/zebra ledger draft.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // The reports are judged by a name that the daemon's log holds. The
    // log lines that name the file come a moment after the transfer
    // (the cloud feed's own event, the second look at the file), so the
    // scenario waits for one: a report written before it would hold no
    // name to hide, and none to keep.
    let daemon_log = home.daemon_log();
    ctx.wait_until(CONVERGE_TIMEOUT, "the daemon log to name the file", || {
        read_string(&daemon_log).is_ok_and(|log| log.contains("zebra ledger draft.txt"))
    })?;
    let sandbox_name = ctx
        .sandbox
        .root
        .parent()
        .and_then(|run| run.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    let write_report =
        |extra: &[&str], into: &str| -> Result<(serde_json::Value, String, String), Failure> {
            let output_dir = ctx.sandbox.root.join(into);
            let output = output_dir.to_string_lossy().into_owned();
            let mut args = vec!["report", "--output", output.as_str()];
            args.extend_from_slice(extra);
            let human = cli.ok(&args)?;
            let report_dir = fs::read_dir(&output_dir)?
                .flatten()
                .map(|entry| entry.path())
                .next()
                .ok_or_else(|| Failure::new("support report directory missing"))?;
            let manifest: serde_json::Value =
                serde_json::from_str(&read_string(&report_dir.join("manifest.json"))?)
                    .map_err(|error| Failure::new(format!("manifest is not JSON: {error}")))?;
            Ok((manifest, report_text(&report_dir)?, human))
        };

    let (manifest, text, human) = write_report(&[], "reports-redacted")?;
    ensure!(
        manifest["pathsRedacted"] == true,
        "the manifest must say that paths were redacted: {manifest}"
    );
    for name in [
        "zebra",
        "ledger",
        "Quarterly",
        "Plans",
        sandbox_name.as_str(),
    ] {
        ensure!(
            !text.contains(name),
            "the report still holds the name {name:?}"
        );
    }
    ensure!(
        text.contains(&format!("<local-root:{DEFAULT_PROFILE_ID}>")) && text.contains("p-"),
        "the report must show where a path stood"
    );
    ensure!(
        human.contains("read the report before you share it"),
        "the command must say on the terminal what the report can still hold: {human}"
    );

    let (manifest, text, human) = write_report(&["--keep-paths"], "reports-kept")?;
    ensure!(
        manifest["pathsRedacted"] == false && text.contains("zebra ledger draft.txt"),
        "--keep-paths must keep the names"
    );
    ensure!(
        human.contains("public issue"),
        "the command must warn about a report with names in it: {human}"
    );
    Ok(())
}

fn ignored_paths_are_shown(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    // `build/` and `*.log` are default rules.
    write_file(&home.local.join("build/out/app.o"), "object\n")?;
    write_file(&home.local.join("build/out/lib.o"), "object\n")?;
    write_file(&home.local.join("notes/today.log"), "log\n")?;
    write_file(&home.local.join("notes/build"), "a file named build\n")?;
    write_file(&home.local.join("notes/plan.txt"), "plan\n")?;
    ctx.start_daemon()?;
    let cli = ctx.cli();
    ctx.wait_exists(&home.cloud.join("notes/plan.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("notes/build"), CONVERGE_TIMEOUT)?;

    // The startup scan counted what the rules hid.
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "status to count the ignored paths",
        || {
            cli.json(&["status", "--json"])
                .is_ok_and(|status| status["profiles"][0]["ignoredPaths"] == 2)
        },
    )?;
    let text = cli.ok(&["status"])?;
    ensure!(
        text.contains("Ignored: 2 path(s)") && text.contains("vapor ignored"),
        "status must say how many paths are ignored and how to list them: {text}"
    );

    let listed = cli.json(&["ignored", "--json"])?;
    let mut entries: Vec<(String, String, String)> = listed["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|entry| {
            (
                entry["path"].as_str().unwrap_or_default().to_string(),
                entry["kind"].as_str().unwrap_or_default().to_string(),
                entry["rule"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    entries.sort();
    let expected = vec![
        (
            home.local.join("build").to_string_lossy().into_owned(),
            "folder".to_string(),
            "build/".to_string(),
        ),
        (
            home.local
                .join("notes/today.log")
                .to_string_lossy()
                .into_owned(),
            "file".to_string(),
            "*.log".to_string(),
        ),
    ];
    ensure!(
        entries == expected,
        "vapor ignored must list the folder one time and the log file, each with its rule: {listed}"
    );
    ensure!(
        !home.cloud.join("build").exists() && !home.cloud.join("notes/today.log").exists(),
        "what the list names is what did not sync"
    );
    Ok(())
}

fn conflict_tooling(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("doc.txt"), "v1\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("doc.txt"), CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;
    // Three edits of one file while no daemon watched: this device's,
    // the one that reached the cloud first, and a third device's that
    // already lost its race and sits in the cloud as its copy.
    write_file(&home.local.join("doc.txt"), "local divergence\n")?;
    write_file(&home.cloud.join("doc.txt"), "cloud divergence\n")?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|age| age.as_millis())
        .unwrap_or_default();
    let third = format!("doc~conflict-third-device-{now_ms}.txt");
    write_file(&home.cloud.join(&third), "third device\n")?;
    ctx.start_daemon()?;
    ctx.cli().reconcile()?;
    ctx.wait_until(CONVERGE_TIMEOUT, "both conflict copies to be here", || {
        conflict_copies(&home.local, "doc").count() == 2
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");

    let cli = ctx.cli();
    // The three versions are one question, within the daemon's
    // matching cadence.
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "one conflict decision listing the three versions",
        || {
            open_conflicts(&cli).is_some_and(|open| {
                open.len() == 1 && open[0]["options"].as_array().is_some_and(|o| o.len() == 3)
            })
        },
    )?;
    let decision = open_conflicts(&cli)
        .unwrap_or_default()
        .into_iter()
        .next()
        .ok_or_else(|| Failure::new("no conflict decision to answer"))?;
    ensure!(
        decision["path"].as_str() == home.local.join("doc.txt").to_str(),
        "the decision is not about doc.txt: {decision}"
    );
    let third_option = decision["options"]
        .as_array()
        .and_then(|options| {
            options
                .iter()
                .find(|option| option["key"] == third.as_str())
        })
        .cloned()
        .ok_or_else(|| {
            Failure::new(format!(
                "the third device's version is not offered: {decision}"
            ))
        })?;
    ensure!(
        third_option["label"] == "Keep the Version from third-device",
        "the option does not name the device: {third_option}"
    );
    ensure!(
        decision["evidence"]["versions"]
            .as_array()
            .is_some_and(
                |versions| versions.iter().filter(|v| v["device"].is_string()).count() == 2
            ),
        "the evidence does not name a device per copy: {decision}"
    );
    // The status endpoint counts it with the other decisions, so
    // surfaces can flag it without listing.
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "status to count the conflict decision",
        || cli.status().is_some_and(|status| status.decisions == 1),
    )?;

    let mark = ctx.mark();
    let answered = cli.json(&[
        "decisions",
        "resolve",
        &decision["id"].to_string(),
        "--choose",
        &third,
        "--json",
    ])?;
    ensure!(
        answered["appliedAtMs"].is_number(),
        "a conflict answer must apply at once: {answered}"
    );
    ensure!(
        read_string(&home.local.join("doc.txt"))? == "third device\n",
        "the chosen version did not take the name"
    );
    ensure!(
        !conflict_copy_exists(&home.local, "doc"),
        "a conflict copy is still here after the answer"
    );
    let trash = cli.json(&["trash", "list", "--json"])?;
    let trashed = trash["entries"]
        .as_array()
        .map(|entries| entries.iter().filter(|e| e["reason"] == "conflict").count())
        .unwrap_or_default();
    ensure!(
        trashed == 2,
        "the two versions not kept must be in the trash: {trash}"
    );
    // At least the rename and the removals produced intents.
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the conflict copies to disappear from the cloud root",
        || !conflict_copy_exists(&home.cloud, "doc"),
    )?;
    ctx.wait_same_content(
        &home.local.join("doc.txt"),
        &home.cloud.join("doc.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "no conflict question to remain open",
        || open_conflicts(&cli).is_some_and(|open| open.is_empty()),
    )?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "status to count no open decision after resolution",
        || cli.status().is_some_and(|status| status.decisions == 0),
    )?;
    Ok(())
}

fn replaced_version_is_a_question(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("doc.txt"), "the edit that kept the name\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("doc.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // Two uploads of one file landed in the same moment, and the
    // second replaced the first without having compared it. The
    // provider keeps the first next to the file under this name.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|age| age.as_millis())
        .unwrap_or_default();
    let copy = format!("doc~conflict-replaced-{now_ms}.txt");
    write_file(&home.cloud.join(&copy), "the edit that was replaced\n")?;
    ctx.wait_exists(&home.local.join(&copy), CONVERGE_TIMEOUT)?;

    let cli = ctx.cli();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "one conflict decision with the two versions",
        || {
            open_conflicts(&cli).is_some_and(|open| {
                open.len() == 1 && open[0]["options"].as_array().is_some_and(|o| o.len() == 2)
            })
        },
    )?;
    let decision = open_conflicts(&cli)
        .unwrap_or_default()
        .into_iter()
        .next()
        .ok_or_else(|| Failure::new("no conflict decision to answer"))?;
    ensure!(
        decision["path"].as_str() == home.local.join("doc.txt").to_str(),
        "the decision is not about doc.txt: {decision}"
    );
    let option = decision["options"]
        .as_array()
        .and_then(|options| options.iter().find(|option| option["key"] == copy.as_str()))
        .cloned()
        .ok_or_else(|| Failure::new(format!("the replaced version is not offered: {decision}")))?;
    ensure!(
        option["label"] == "Keep the Replaced Version",
        "the option does not say what the copy is: {option}"
    );

    let mark = ctx.mark();
    cli.json(&[
        "decisions",
        "resolve",
        &decision["id"].to_string(),
        "--choose",
        &copy,
        "--json",
    ])?;
    ensure!(
        read_string(&home.local.join("doc.txt"))? == "the edit that was replaced\n",
        "the chosen version did not take the name"
    );
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the copy to leave the cloud folder",
        || !conflict_copy_exists(&home.cloud, "doc"),
    )?;
    ctx.wait_same_content(
        &home.local.join("doc.txt"),
        &home.cloud.join("doc.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

/// The open `conflict` decisions `vapor decisions list --json` reports.
fn open_conflicts(cli: &crate::cli::Cli) -> Option<Vec<serde_json::Value>> {
    let listed = cli.json(&["decisions", "list", "--json"]).ok()?;
    Some(
        listed["decisions"]
            .as_array()?
            .iter()
            .filter(|decision| decision["kind"] == "conflict" && decision["choice"].is_null())
            .cloned()
            .collect(),
    )
}

/// Writes the throttle inputs the daemon reads on its next sample.
pub(crate) fn write_throttle_inputs(
    path: &std::path::Path,
    inputs: vapor_shared::ThrottleInputs,
) -> Result<(), Failure> {
    let document = serde_json::json!({ "inputs": inputs, "idle_seconds": 0 });
    fs::write(path, serde_json::to_string_pretty(&document)?)?;
    Ok(())
}

fn sync_under_lasting_conditions(ctx: &mut Ctx) -> Result<(), Failure> {
    // Throttle inputs from a file: a user who types, on battery, with
    // Low Power Mode on. Each of the three can hold for hours, so none
    // of them may stop sync.
    let inputs_path = ctx.sandbox.root.join("throttle-inputs.json");
    let lasting = vapor_shared::ThrottleInputs {
        user_active: true,
        on_battery: true,
        low_power_mode: true,
        ..vapor_shared::ThrottleInputs::default()
    };
    write_throttle_inputs(&inputs_path, lasting)?;
    let mut home = ctx.primary.clone();
    home.extra_env.insert(
        constants::env::VAPOR_THROTTLE_INPUTS.to_string(),
        format!(
            "{}{}",
            constants::engine::THROTTLE_INPUTS_FILE_PREFIX,
            inputs_path.display()
        ),
    );
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;

    // The same name written on both sides while no daemon watched.
    fs::create_dir_all(&home.local)?;
    fs::create_dir_all(&home.cloud)?;
    write_file(&home.local.join("alex.txt"), "local\n")?;
    write_file(&home.cloud.join("alex.txt"), "cloud\n")?;
    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon_in(&home, kind, true)?;
    let cli = ctx.cli_for(&home);

    // Nobody asks for a reconcile: the startup scan runs at the
    // Throttled caps.
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the offline divergence to resolve as a keep-both copy on both sides",
        || conflict_copy_exists(&home.local, "alex") && conflict_copy_exists(&home.cloud, "alex"),
    )?;
    ctx.settle_home(&home, crate::scenario::SETTLE_QUIET, CONVERGE_TIMEOUT)?;
    let status = cli
        .status()
        .ok_or_else(|| Failure::new("status did not answer"))?;
    ensure!(
        status.throttle.state == "throttled",
        "the file inputs must hold the daemon at Throttled, got {}",
        status.throttle.state
    );
    for root in [&home.local, &home.cloud] {
        let mut payloads: Vec<String> = fs::read_dir(root)?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("alex"))
            })
            .map(|path| read_string(&path))
            .collect::<Result<_, _>>()?;
        payloads.sort();
        ensure!(
            payloads == ["cloud\n", "local\n"],
            "both versions must survive under {}: {payloads:?}",
            root.display()
        );
    }

    // A device about to overheat is the one condition that stops sync.
    write_throttle_inputs(
        &inputs_path,
        vapor_shared::ThrottleInputs {
            thermal_pressure: vapor_shared::ThermalPressure::Critical,
            ..lasting
        },
    )?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "status to report the suspended state",
        || {
            cli.status()
                .is_some_and(|status| status.throttle.state == "suspended")
        },
    )?;
    write_file(&home.local.join("while-hot.txt"), "waits\n")?;
    std::thread::sleep(Duration::from_secs(8));
    ensure!(
        !home.cloud.join("while-hot.txt").exists(),
        "nothing uploads while sync is suspended"
    );
    let status = cli
        .status()
        .ok_or_else(|| Failure::new("status did not answer"))?;
    ensure!(
        status
            .throttle
            .reason
            .contains("thermal pressure is critical"),
        "status must say why sync is stopped: {:?}",
        status.throttle.reason
    );

    // It cools down: the file goes up with no request.
    write_throttle_inputs(&inputs_path, lasting)?;
    ctx.wait_same_content(
        &home.local.join("while-hot.txt"),
        &home.cloud.join("while-hot.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle_home(&home, crate::scenario::SETTLE_QUIET, CONVERGE_TIMEOUT)?;
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    ctx.allow_warning("Updated throttle state");
    Ok(())
}

fn sigpipe(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    // `vapor logs | head -n 1`: the reader closes after one line. The CLI
    // must die quietly like other Unix tools, never print a panic.
    let mut command = Command::new(&ctx.paths.cli_bin);
    command.arg("logs");
    home.apply_env(&mut command);
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_in_turn()?;
    // The read end closes with the thread, and the writer gets SIGPIPE.
    let mut stdout = child.stdout.take().expect("piped stdout");
    std::thread::spawn(move || stdout.read(&mut [0u8; 1]));
    let limit = wait::scaled(Duration::from_secs(90));
    let ended = crate::process::end_within(child, limit, "vapor logs", &|_| String::new())?;
    let (status, stderr) = (ended.status, ended.stderr);
    ensure!(
        !stderr.contains("panicked"),
        "vapor logs | head panicked on SIGPIPE: {stderr}"
    );
    ctx.note(format!(
        "vapor logs exited {status} after the reader closed the pipe"
    ));
    Ok(())
}

fn misconfigured_daemon(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut home = ctx.primary.clone();
    home.removed_env
        .push(constants::env::VAPOR_GDRIVE_CLIENT_ID.to_string());
    ctx.register_home(home.clone());
    let cli = ctx.cli_for(&home);
    cli.config_set("localRoot", &home.local.to_string_lossy())?;
    cli.config_set("cloudRoot", "/VaporBad")?;
    cli.config_set("provider", "gdrive")?;
    let daemon = ctx.start_daemon_in(&home, DaemonKind::CliRun, false)?;
    wait::wait_until(
        CONVERGE_TIMEOUT,
        "misconfigured daemon to report its suspension reason",
        || {
            cli.status().is_some_and(|status| {
                status.profiles.iter().any(|profile| {
                    profile.suspended && profile.run.reason.contains("VAPOR_GDRIVE_CLIENT_ID")
                })
            })
        },
    )?;
    // Still alive well past the first idle ticks, and still answering.
    wait::hold_for(
        Duration::from_secs(3),
        "misconfigured daemon stays up and answers status",
        || ctx.daemon(daemon).is_alive() && cli.status().is_some(),
    )?;
    ensure!(
        logs::contains(&home.daemon_log(), "serving status"),
        "daemon log does not say it is serving status only"
    );
    ctx.allow_error("Profile has an invalid provider; suspending it until the config is fixed");
    ctx.allow_warning("Every profile is suspended by its configuration; serving status only");
    ctx.set_oracle(OracleMode::Skip("no sync scope was composed".to_string()));
    Ok(())
}

/// A profile id no `vapor auth login` on a developer machine uses, so
/// the daemon's keychain lookup finds nothing and no request is made.
const SIGNED_OUT_PROFILE: &str = "e2e-signed-out";

fn sign_in_required_holds_the_queue(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut home = ctx.primary.clone();
    // A client id is enough to build the provider; with no token stored
    // for the profile every call fails before it reaches the network.
    home.extra_env.insert(
        constants::env::VAPOR_GDRIVE_CLIENT_ID.to_string(),
        "e2e-placeholder.apps.googleusercontent.com".to_string(),
    );
    home.removed_env
        .push(constants::env::VAPOR_GDRIVE_CLIENT_SECRET.to_string());
    ctx.register_home(home.clone());
    let cli = ctx.cli_for(&home);
    let profiles = serde_json::json!([{
        constants::profile::KEY_ID: SIGNED_OUT_PROFILE,
        constants::profile::KEY_NAME: "Signed out",
        constants::profile::KEY_ENABLED: true,
        constants::profile::KEY_PROVIDER: constants::provider::GDRIVE,
        constants::profile::KEY_LOCAL_ROOT: home.local.to_string_lossy(),
        constants::profile::KEY_CLOUD_ROOT: "/VaporE2E",
    }]);
    cli.config_set("profiles", &profiles.to_string())?;
    ctx.start_daemon_in(&home, DaemonKind::CliRun, false)?;

    let command = format!("vapor auth login --profile {SIGNED_OUT_PROFILE}");
    wait::wait_until(
        CONVERGE_TIMEOUT,
        "the profile to report that it needs a sign-in",
        || {
            cli.status().is_some_and(|status| {
                status.profiles.iter().any(|profile| {
                    profile.id == SIGNED_OUT_PROFILE
                        && profile.sign_in_required
                        && profile.run.state == constants::run_state::ERROR
                        && profile.run.reason
                            == "Vapor needs to sign in to Google Drive: sync is on hold until then"
                })
            })
        },
    )?;

    // A change made while signed out waits in the queue.
    write_file(&home.local.join("draft.txt"), "written while signed out\n")?;
    let db = crate::db::StateDb::at(&home.profile_state_db(SIGNED_OUT_PROFILE));
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the change to reach the durable queue",
        || db.pending_intents().is_some_and(|pending| pending >= 1),
    )?;
    wait::hold_for(
        Duration::from_secs(3),
        "the change stays queued and nothing fails",
        || {
            db.failed_intents() == Some(0)
                && db.pending_intents().is_some_and(|pending| pending >= 1)
        },
    )?;

    let text = cli.ok(&["status"])?;
    ensure!(
        text.contains(&format!(
            "Sign-in required: profile {SIGNED_OUT_PROFILE} is on hold ({command})"
        )),
        "vapor status does not name the sign-in: {text}"
    );

    ctx.allow_warning(
        "The provider refused the sign-in; sync is on hold until the user signs in again",
    );
    ctx.set_oracle(OracleMode::Skip(
        "the profile syncs to Google Drive and is held before any transfer".to_string(),
    ));
    Ok(())
}

fn live_config_reload(ctx: &mut Ctx) -> Result<(), Failure> {
    start_primary(ctx)?;
    let cli = ctx.cli();
    let said = cli.config_set("resourceLimits", r#"{"cpuPercent": 7}"#)?;
    ensure!(
        said.contains("within a few seconds"),
        "config set did not say the key applies live: {said}"
    );
    wait::wait_until(
        Duration::from_secs(15),
        "the running daemon to adopt cpuPercent 7",
        || {
            cli.status()
                .and_then(|status| status.resources)
                .is_some_and(|resources| resources.cpu.limit_percent == 7)
        },
    )?;
    // The name of the device goes into conflict copies and operation
    // ids, so a new one waits for a restart.
    let said = cli.config_set("deviceId", "e2e-other-device")?;
    ensure!(
        said.contains("restart the daemon"),
        "config set did not say deviceId needs a restart: {said}"
    );
    wait::wait_until(
        Duration::from_secs(15),
        "status to report the pending restart",
        || {
            cli.status()
                .and_then(|status| status.restart_required)
                .is_some_and(|keys| keys.contains("deviceId"))
        },
    )?;
    ctx.allow_warning("Configuration keys changed that take effect on the next daemon start");
    Ok(())
}

fn profile_limits_apply_live(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    // The CPU ceiling in force, and whether the configuration turned
    // the boost off, from one status answer. No answer is `None`: it
    // proves neither that a limit holds nor that it is gone.
    let limits_in_force = || {
        cli.status()
            .and_then(|status| status.resources)
            .map(|resources| {
                (
                    resources.cpu.limit_percent,
                    resources
                        .idle_boost
                        .reason
                        .contains("disabled by configuration"),
                )
            })
    };
    // How many times the daemon started or ended a profile so far.
    let profile_events = || -> Result<usize, Failure> {
        let timeline = cli.json(&["timeline", "--json"])?;
        Ok(timeline["entries"]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .filter(|entry| entry["kind"] == constants::timeline::KIND_PROFILE)
                    .count()
            })
            .unwrap_or(0))
    };

    let global = constants::resource_limits::DEFAULT_CPU_PERCENT;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the daemon to start with the global CPU ceiling and with the boost not turned off",
        || limits_in_force() == Some((global, false)),
    )?;
    let mark = ctx.mark();
    write_file(&home.local.join("before.txt"), "before the limits\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("before.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let events_before = profile_events()?;

    // Two limits of the profile in one call. The daemon that runs
    // takes both, and the profile runs on.
    let set = cli.json(&[
        "profiles",
        "set",
        DEFAULT_PROFILE_ID,
        "--resource-limits-cpu-percent",
        "7",
        "--idle-boost-enabled",
        "off",
        "--json",
    ])?;
    ensure!(
        set["changed"] == true
            && set["profile"]["resourceLimits"]["cpuPercent"] == 7
            && set["profile"]["idleBoost"]["enabled"] == false,
        "set reports the limits of the profile as they are written now: {set}"
    );
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the running daemon to take the CPU ceiling of the profile and to turn the boost off",
        || limits_in_force() == Some((7, true)),
    )?;
    let Some(status) = cli.status() else {
        return Err(Failure::new("no status after profiles set"));
    };
    ensure!(
        status.restart_required.is_none(),
        "status asks for a restart after a limit changed: {:?}",
        status.restart_required
    );
    ensure!(
        profile_events()? == events_before,
        "the daemon started the profile again for a limit"
    );
    let listed = cli.json(&["profiles", "list", "--json"])?;
    ensure!(
        listed["profiles"][0]["resourceLimits"]["cpuPercent"] == 7,
        "profiles list does not show the limit of the profile: {listed}"
    );

    // A value outside its range: refused with the range, and nothing
    // changes in the file or in the daemon.
    let refused = cli.run(&[
        "profiles",
        "set",
        DEFAULT_PROFILE_ID,
        "--resource-limits-cpu-percent",
        "500",
    ])?;
    ensure!(
        refused.code == Some(1) && refused.stderr.contains("from 1 to 100"),
        "a ceiling of 500 percent was not refused with its range: {}",
        refused.combined()
    );
    let listed = cli.json(&["profiles", "list", "--json"])?;
    ensure!(
        listed["profiles"][0]["resourceLimits"]["cpuPercent"] == 7,
        "a refused value changed the profile: {listed}"
    );

    // Sync goes on under the new limits.
    let mark = ctx.mark();
    write_file(&home.local.join("after.txt"), "after the limits\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("after.txt"), CONVERGE_TIMEOUT)?;

    // `null` takes both values away: the profile follows the global
    // ones again, and the daemon with it.
    let said = cli.ok(&[
        "profiles",
        "set",
        DEFAULT_PROFILE_ID,
        "--resource-limits-cpu-percent",
        "null",
        "--idle-boost-enabled",
        "null",
    ])?;
    ensure!(
        said.contains("follows the global values"),
        "set did not say that the profile follows the global values: {said}"
    );
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the running daemon to go back to the global CPU ceiling and boost",
        || limits_in_force() == Some((global, false)),
    )?;
    ensure!(
        profile_events()? == events_before,
        "the daemon started the profile again when a limit was taken away"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn config_set_refuses_a_limit_outside_its_range(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let global = constants::resource_limits::DEFAULT_CPU_PERCENT;
    let cpu_limit = || {
        cli.status()
            .and_then(|status| status.resources)
            .map(|resources| resources.cpu.limit_percent)
    };
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the daemon to start with the global CPU ceiling",
        || cpu_limit() == Some(global),
    )?;
    let before = fs::read_to_string(home.config_path())?;
    let percent = "takes a whole number from 1 to 100";
    let cases: [(&str, &str, &str); 5] = [
        ("resourceLimits.cpuPercent", "0", percent),
        ("resourceLimits.cpuPercent", "200", percent),
        (
            "idleBoost.rampUpSeconds",
            "0",
            "takes a whole number of seconds, 1 or more",
        ),
        ("resourceLimits", r#"{"cpuPercent": 0}"#, percent),
        (
            "profiles",
            r#"[{"id": "default", "resourceLimits": {"cpuPercent": 200}}]"#,
            percent,
        ),
    ];
    for (key, value, takes) in cases {
        let refused = cli.run(&["config", "set", key, value])?;
        ensure!(
            refused.code == Some(1) && refused.stderr.contains(takes),
            "config set {key} {value} was not refused with its range: {}",
            refused.combined()
        );
        ensure!(
            fs::read_to_string(home.config_path())? == before,
            "a refused config set {key} {value} changed vapor.json"
        );
    }
    // `vapor profiles set` refuses the same value in the same words.
    let refused = cli.run(&[
        "profiles",
        "set",
        DEFAULT_PROFILE_ID,
        "--resource-limits-cpu-percent",
        "200",
    ])?;
    ensure!(
        refused.code == Some(1) && refused.stderr.contains(percent),
        "profiles set did not refuse 200 percent in the same words: {}",
        refused.combined()
    );

    // A value inside the range applies live, and nothing was clamped.
    let said = cli.config_set("resourceLimits.cpuPercent", "9")?;
    ensure!(
        said.contains("within a few seconds"),
        "config set did not say the limit applies live: {said}"
    );
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the running daemon to take the CPU ceiling of 9",
        || cpu_limit() == Some(9),
    )?;

    // Two pairs that every command accepts and the daemon reads by a
    // documented rule: a CPU ceiling above the boost ceiling, and a
    // down-ramp longer than the up-ramp. Nothing in them asks the user
    // to act, so the daemon logs no warning (the log check at the end).
    cli.config_set("resourceLimits.cpuPercent", "60")?;
    cli.config_set("idleBoost.rampDownSeconds", "60")?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the running daemon to take the CPU ceiling of 60",
        || cpu_limit() == Some(60),
    )?;
    Ok(())
}

/// The keys of the top level of `vapor.json` that belong to the first
/// profile while it is the implicit one.
const SCOPE_KEYS: [&str; 4] = [
    constants::config::KEY_PROVIDER,
    constants::config::KEY_SYNC_MODE,
    constants::config::KEY_LOCAL_ROOT,
    constants::config::KEY_CLOUD_ROOT,
];

fn first_profile_moves_with_its_provider_and_mode(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let cli = ctx.cli();
    // The first profile of an install, as `vapor profiles add` writes
    // it: the top-level keys, a mirror that the daemon asks about. The
    // folder that it copies from has to be there, and an empty one asks
    // one more time.
    write_file(&home.local.join("first.txt"), "first\n")?;
    cli.ok(&[
        "profiles",
        "add",
        "--local",
        &home.local.to_string_lossy(),
        "--cloud",
        &home.cloud.to_string_lossy(),
        "--mode",
        constants::sync_mode::PUSH_ONLY,
    ])?;
    cli.config_set(
        "resourceLimits",
        &format!(
            "{{\"concurrentTransfers\": {}}}",
            crate::scenario::SANDBOX_CONCURRENT_TRANSFERS
        ),
    )?;
    let written: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(home.config_path())?)?;
    ensure!(
        SCOPE_KEYS.iter().all(|key| written.get(key).is_some()),
        "the first add writes the top-level keys: {written}"
    );
    ctx.start_daemon_confirming_one_way()?;
    let mark = ctx.mark();
    write_file(&home.local.join("before.txt"), "before the move\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("before.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let profile_events = || -> Result<usize, Failure> {
        let timeline = cli.json(&["timeline", "--json"])?;
        Ok(timeline["entries"]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .filter(|entry| entry["kind"] == constants::timeline::KIND_PROFILE)
                    .count()
            })
            .unwrap_or(0))
    };
    let events_before = profile_events()?;

    // The move: a name needs an entry of the list.
    cli.ok(&["profiles", "rename", DEFAULT_PROFILE_ID, "Home"])?;
    let moved: serde_json::Value = serde_json::from_str(&fs::read_to_string(home.config_path())?)?;
    for key in SCOPE_KEYS {
        ensure!(
            moved.get(key).is_none(),
            "{key} stayed at the top level after the move: {moved}"
        );
    }
    let entry = &moved["profiles"][0];
    ensure!(
        entry["provider"] == constants::provider::FILESYSTEM
            && entry["syncMode"] == constants::sync_mode::PUSH_ONLY
            && entry["localRoot"].is_string()
            && entry["cloudRoot"].is_string(),
        "the entry holds the provider, the mode, and the roots: {entry}"
    );
    let got = cli.run(&["config", "get", "syncMode"])?;
    ensure!(
        got.success()
            && got.stdout.trim() == constants::sync_mode::DEFAULT
            && got.stderr.contains("no profile uses this value"),
        "config get syncMode does not say that every profile sets its own: {}",
        got.combined()
    );

    // The daemon that runs takes the new name, starts nothing again,
    // and asks no new question about the mirror.
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the running daemon to take the new name",
        || {
            cli.status()
                .is_some_and(|status| status.profiles.iter().any(|profile| profile.name == "Home"))
        },
    )?;
    let status = cli
        .status()
        .ok_or_else(|| Failure::new("status did not answer after the move"))?;
    ensure!(
        status.restart_required.is_none() && status.decisions == 0,
        "the move asks for a restart or a decision: {:?}, {} decisions",
        status.restart_required,
        status.decisions
    );
    ensure!(
        profile_events()? == events_before,
        "the daemon started the profile again for the move"
    );
    let mark = ctx.mark();
    write_file(&home.local.join("after.txt"), "after the move\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("after.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn user_activity_applies_live(ctx: &mut Ctx) -> Result<(), Failure> {
    // The host's own throttle inputs: the setting is read only by the
    // idle source of the host.
    let mut home = ctx.primary.clone();
    home.extra_env.insert(
        constants::env::VAPOR_THROTTLE_INPUTS.to_string(),
        constants::engine::THROTTLE_INPUTS_HOST.to_string(),
    );
    ctx.register_home(home.clone());
    let cli = ctx.cli_for(&home);
    ensure!(
        cli.config_get("userActivity")? == constants::user_activity::DEFAULT,
        "userActivity does not read as auto before it is set"
    );
    let refused = cli.run(&["config", "set", "userActivity", "sometimes"])?;
    ensure!(
        refused.code == Some(1) && refused.stderr.contains("auto, always, never"),
        "an unknown userActivity was not refused with the three values: {}",
        refused.combined()
    );
    ctx.configure_scope(&home)?;
    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon_in(&home, kind, true)?;
    let log = home.daemon_log();
    let started = logs::last_line_containing(&log, "Throttle inputs come from the host")
        .ok_or_else(|| Failure::new("the daemon did not say that it reads the host's inputs"))?;
    ensure!(
        started.contains("user_activity=auto"),
        "the start line does not name the setting: {started}"
    );

    let said = cli.config_set("userActivity", constants::user_activity::ALWAYS)?;
    ensure!(
        said.contains("within a few seconds"),
        "config set did not say userActivity applies live: {said}"
    );
    let mut applied = String::new();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the running daemon to apply userActivity always",
        || {
            applied = logs::last_line_containing(&log, "Applied the user activity setting")
                .unwrap_or_default();
            applied.contains("setting=always")
        },
    )?;
    ensure!(
        cli.status()
            .is_some_and(|status| status.restart_required.is_none()),
        "userActivity asked for a restart"
    );

    if applied.contains("reads its keyboard and pointer") {
        // A host that reads its own input keeps that reading, and both
        // the command and the daemon say so.
        ensure!(
            said.contains("userActivity has no effect here"),
            "config set did not say that the value changes nothing here: {said}"
        );
    } else {
        // No input signal: a user counts as present, so sync runs at
        // the pace of a user at the keyboard, and never stops.
        ctx.wait_until(
            CONVERGE_TIMEOUT,
            "always to hold the throttle at throttled",
            || {
                cli.status().is_some_and(|status| {
                    status.throttle.state == constants::throttle_state::THROTTLED
                })
            },
        )?;
    }

    cli.config_set("userActivity", constants::user_activity::NEVER)?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the running daemon to apply userActivity never",
        || {
            logs::last_line_containing(&log, "Applied the user activity setting")
                .is_some_and(|line| line.contains("setting=never"))
        },
    )?;
    ensure!(
        cli.status()
            .is_some_and(|status| status.throttle.state != constants::throttle_state::SUSPENDED),
        "a user activity setting stopped sync"
    );
    Ok(())
}

fn profiles_list_gives_the_limits_in_effect(ctx: &mut Ctx) -> Result<(), Failure> {
    let roots = |id: &str| {
        (
            ctx.sandbox.root.join(format!("{id}-local")),
            ctx.sandbox.root.join("cloud").join(id),
        )
    };
    let (alpha_local, alpha_cloud) = roots("alpha");
    let (beta_local, beta_cloud) = roots("beta");
    let cli = ctx.cli();
    for (id, local, cloud) in [
        ("alpha", &alpha_local, &alpha_cloud),
        ("beta", &beta_local, &beta_cloud),
    ] {
        cli.json(&[
            "profiles",
            "add",
            "--id",
            id,
            "--provider",
            "filesystem",
            "--local",
            &local.to_string_lossy(),
            "--cloud",
            &cloud.to_string_lossy(),
            "--json",
        ])?;
    }
    ctx.start_daemon()?;
    let runs = |id: &str| {
        cli.status().is_some_and(|status| {
            status
                .profiles
                .iter()
                .any(|profile| profile.id == id && profile.run.state == "running")
        })
    };
    ctx.wait_until(CONVERGE_TIMEOUT, "both profiles to run", || {
        runs("alpha") && runs("beta")
    })?;
    write_file(&alpha_local.join("a.txt"), "alpha\n")?;
    write_file(&beta_local.join("b.txt"), "beta\n")?;
    ctx.wait_exists(&alpha_cloud.join("a.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&beta_cloud.join("b.txt"), CONVERGE_TIMEOUT)?;

    // One limit in effect as `{ value, profile }`; a null profile is
    // the global value.
    let in_effect = |key: &str| -> Result<serde_json::Value, Failure> {
        let (group, field) = key.split_once('.').unwrap_or((key, ""));
        Ok(cli.json(&["profiles", "list", "--json"])?["inEffect"][group][field].clone())
    };
    let global_cpu = constants::resource_limits::DEFAULT_CPU_PERCENT;
    let value = |value: serde_json::Value, profile: Option<&str>| serde_json::json!({ "value": value, "profile": profile });
    for (key, expected) in [
        ("resourceLimits.cpuPercent", value(global_cpu.into(), None)),
        (
            "resourceLimits.concurrentTransfers",
            value(serde_json::Value::Null, None),
        ),
        ("idleBoost.enabled", value(true.into(), None)),
    ] {
        let got = in_effect(key)?;
        ensure!(got == expected, "{key} in effect is {got}, not {expected}");
    }

    // Each profile tightens other limits; the most cautious one holds
    // for the whole daemon, with the profile that set it.
    cli.ok(&[
        "profiles",
        "set",
        "alpha",
        "--resource-limits-cpu-percent",
        "9",
        "--resource-limits-concurrent-transfers",
        "3",
    ])?;
    cli.ok(&[
        "profiles",
        "set",
        "beta",
        "--resource-limits-cpu-percent",
        "6",
        "--idle-boost-cpu-percent",
        "2",
        "--idle-boost-enabled",
        "off",
    ])?;
    for (key, expected) in [
        ("resourceLimits.cpuPercent", value(6.into(), Some("beta"))),
        (
            "resourceLimits.concurrentTransfers",
            value(3.into(), Some("alpha")),
        ),
        ("idleBoost.enabled", value(false.into(), Some("beta"))),
        // Under its base, a boost ceiling is the base.
        ("idleBoost.cpuPercent", value(6.into(), Some("beta"))),
    ] {
        let got = in_effect(key)?;
        ensure!(got == expected, "{key} in effect is {got}, not {expected}");
    }
    let text = cli.ok(&["profiles", "list"])?;
    ensure!(
        text.contains("resourceLimits: cpuPercent 6 (profile beta)")
            && text.contains("concurrentTransfers 3 (profile alpha)")
            && text.contains("idleBoost: enabled false (profile beta)"),
        "the text of profiles list does not say what the JSON says: {text}"
    );
    let applied = || {
        cli.status()
            .and_then(|status| status.resources)
            .map(|resources| {
                (
                    resources.cpu.limit_percent,
                    resources
                        .idle_boost
                        .reason
                        .contains("disabled by configuration"),
                )
            })
    };
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the running daemon to apply the limits that profiles list gives",
        || applied() == Some((6, true)),
    )?;

    // A ceiling above the one in effect does not hold as written, and
    // set says so.
    let said = cli.ok(&[
        "profiles",
        "set",
        "alpha",
        "--resource-limits-cpu-percent",
        "40",
    ])?;
    ensure!(
        said.contains("The daemon does not use these limits as written: resourceLimits.cpuPercent 40 (it uses 6, profile beta)"),
        "profiles set does not say that the daemon does not use its limit as written: {said}"
    );

    // A disabled profile counts for nothing: the global values hold
    // again, in the list and in the daemon.
    cli.ok(&["profiles", "disable", "beta"])?;
    for (key, expected) in [
        ("resourceLimits.cpuPercent", value(global_cpu.into(), None)),
        ("idleBoost.enabled", value(true.into(), None)),
    ] {
        let got = in_effect(key)?;
        ensure!(got == expected, "{key} in effect is {got}, not {expected}");
    }
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the running daemon to drop the limits of the disabled profile",
        || applied() == Some((global_cpu, false)),
    )?;
    write_file(&alpha_local.join("after.txt"), "after the limits\n")?;
    ctx.wait_exists(&alpha_cloud.join("after.txt"), CONVERGE_TIMEOUT)?;

    let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
        extra_ignore_rules: Vec::new(),
        compare_mode: cfg!(unix),
    })?;
    for (label, local, cloud) in [
        ("alpha", &alpha_local, &alpha_cloud),
        ("beta", &beta_local, &beta_cloud),
    ] {
        let report = oracle.compare(local, cloud)?;
        ensure!(report.is_clean(), "profile {label}: {}", report.summary(10));
    }
    ctx.set_oracle(OracleMode::Skip(
        "profiles use their own roots; compared explicitly above".to_string(),
    ));
    Ok(())
}

fn folders_on_another_disk_are_named(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let daemon = start_primary(ctx)?;
    let cli = ctx.cli();
    let mark = ctx.mark();
    write_file(&home.local.join("synced.txt"), "synced\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;

    let counted = |folders: &serde_json::Value| {
        cli.json(&["status", "--json"]).is_ok_and(|status| {
            let profile = &status["profiles"][0];
            profile["otherVolumeFolderCount"]
                == folders.as_array().map_or(0, |folders| folders.len())
                && profile["otherVolumeFolders"] == *folders
        })
    };

    // A disk is mounted inside the local folder while the daemon runs.
    // No event says so: the check of the disks finds it, with no scan
    // asked for.
    let local_disk = home.local.join("backup");
    let mut local_image = DiskImage::create_at(
        &ctx.sandbox.root.join("local-disk.dmg"),
        &local_disk,
        "localdisk",
        16,
        ImageFs::Apfs,
    )?;
    write_file(&local_disk.join("on-the-disk.txt"), "local disk\n")?;
    let local_folder = vapor_shared::paths::canonicalize(&local_disk)?
        .display()
        .to_string();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "vapor status to count the disk mounted in the local folder, with no scan",
        || counted(&serde_json::json!([local_folder])),
    )?;

    // A disk in the cloud folder, found by a scan.
    let cloud_disk = home.cloud.join("archive");
    let mut cloud_image = DiskImage::create_at(
        &ctx.sandbox.root.join("cloud-disk.dmg"),
        &cloud_disk,
        "clouddisk",
        16,
        ImageFs::Apfs,
    )?;
    write_file(&cloud_disk.join("on-the-disk.txt"), "cloud disk\n")?;
    cli.ok(&["reconcile"])?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cloud_folder = vapor_shared::paths::canonicalize(&cloud_disk)?
        .display()
        .to_string();
    let mut both = vec![local_folder.clone(), cloud_folder.clone()];
    both.sort();
    let both = serde_json::json!(both);
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "vapor status to count and name the two folders on another disk",
        || counted(&both),
    )?;
    let text = cli.ok(&["status"])?;
    ensure!(
        text.contains("On another disk: 2 folder(s) inside a sync folder do not sync")
            && text.contains(&local_folder)
            && text.contains(&cloud_folder),
        "the text of vapor status does not name the folders on another disk: {text}"
    );
    ensure!(
        !home.cloud.join("backup/on-the-disk.txt").exists()
            && !home.local.join("archive/on-the-disk.txt").exists(),
        "a file of a disk was synced"
    );

    let listed = cli.json(&["ignored", "--json"])?;
    for folder in [&local_folder, &cloud_folder] {
        ensure!(
            listed["entries"].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry["path"].as_str() == Some(folder.as_str())
                        && entry["cause"] == "other-volume"
                        && entry["kind"] == "folder"
                        && entry.get("rule").is_none()
                })
            }),
            "vapor ignored --json does not list {folder} as on another disk: {listed}"
        );
    }
    let text = cli.ok(&["ignored"])?;
    ensure!(
        text.contains(&format!("{local_folder}/ [")) && text.contains("on another disk"),
        "the text of vapor ignored does not name the folder on another disk: {text}"
    );

    // With no daemon the CLI walks the local folders only, and says
    // what it cannot see.
    ctx.stop_daemon(daemon)?;
    let text = cli.ok(&["ignored"])?;
    ensure!(
        text.contains(&format!("{local_folder}/ [")) && !text.contains(&cloud_folder),
        "with no daemon vapor ignored must name the local folder on another disk only: {text}"
    );
    ensure!(
        text.contains(IGNORED_WITH_NO_DAEMON),
        "with no daemon vapor ignored must say that the cloud folders need it: {text}"
    );

    // The disks leave while the daemon runs. No event says so: the
    // check of the disks counts nothing, with no scan asked for, and
    // nothing was deleted on either side.
    ctx.start_daemon()?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the startup scan to count the two folders on another disk",
        || counted(&both),
    )?;
    local_image.detach()?;
    cloud_image.detach()?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "vapor status to count no folder on another disk, with no scan",
        || {
            cli.json(&["status", "--json"]).is_ok_and(|status| {
                let profile = &status["profiles"][0];
                profile["otherVolumeFolderCount"] == 0
                    && profile.get("otherVolumeFolders").is_none()
            })
        },
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        home.cloud.join("synced.txt").is_file(),
        "the synced file left the cloud"
    );
    Ok(())
}

/// What `vapor ignored` says when no daemon answers. It is the CLI's own
/// text (`core/cli/src/commands/ignored.rs`).
const IGNORED_WITH_NO_DAEMON: &str = "folders on another disk inside a cloud folder";

/// Appends a line to `path` twice a second until `stop` is set: a writer
/// that never pauses as long as the quiet window of the daemon.
fn keep_writing(
    path: std::path::PathBuf,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::thread::JoinHandle<std::io::Result<()>> {
    std::thread::spawn(move || {
        use std::io::Write;
        let mut line = 0;
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            writeln!(file, "line {line}")?;
            line += 1;
            std::thread::sleep(Duration::from_millis(500));
        }
        Ok(())
    })
}

fn files_still_written_are_counted(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    // A scan sends a file as the scan finds it, so the writes start
    // once the startup scan has ended.
    ctx.settle(CONVERGE_TIMEOUT)?;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let local = home.local.join("growing.csv");
    let cloud = home.cloud.join("growing-in-the-cloud.csv");
    let writers = [
        keep_writing(local.clone(), stop.clone()),
        keep_writing(cloud.clone(), stop.clone()),
    ];
    let waited = ctx.wait_until(
        CONVERGE_TIMEOUT,
        "vapor status to count one file that waits for its writer on each side",
        || {
            cli.json(&["status", "--json"]).is_ok_and(|status| {
                let counted = |wait: &serde_json::Value| wait["local"] == 1 && wait["cloud"] == 1;
                counted(&status["waitingForWriter"])
                    && counted(&status["profiles"][0]["waitingForWriter"])
            })
        },
    );
    let text = cli.ok(&["status"]);
    let crossed = home.cloud.join("growing.csv").exists()
        || home.local.join("growing-in-the-cloud.csv").exists();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for writer in writers {
        writer
            .join()
            .map_err(|_| Failure::new("a writer thread panicked"))??;
    }
    waited?;
    let text = text?;
    ensure!(
        text.contains("Still being written: 1 file(s) on this device, 1 in the cloud"),
        "the text of vapor status does not count the files still being written: {text}"
    );
    ensure!(!crossed, "a file was sent while its writes went on");

    // The writes stop. Each file syncs whole, and nothing waits.
    ctx.wait_same_content(&local, &home.cloud.join("growing.csv"), CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(
        &cloud,
        &home.local.join("growing-in-the-cloud.csv"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let status = cli.json(&["status", "--json"])?;
    ensure!(
        status["waitingForWriter"] == serde_json::json!({ "local": 0, "cloud": 0 }),
        "files still count as written after their writes stopped: {}",
        status["waitingForWriter"]
    );
    ensure!(
        !cli.ok(&["status"])?.contains("Still being written"),
        "the text of vapor status still counts files being written"
    );
    Ok(())
}

/// The daemon's reason while it counts a user at the device, and the
/// same reason while it holds the state after the user left. Both are
/// the daemon's own text (`core/daemon/src/throttle.rs`).
const USER_ACTIVITY_REASON: &str = "user activity is active";
const USER_ACTIVITY_HELD_REASON: &str = "user activity was active; held for a few more seconds";

fn held_throttle_state_keeps_its_reason(ctx: &mut Ctx) -> Result<(), Failure> {
    let inputs_path = ctx.sandbox.root.join("throttle-inputs.json");
    write_throttle_inputs(&inputs_path, vapor_shared::ThrottleInputs::default())?;
    let mut home = ctx.primary.clone();
    home.extra_env.insert(
        constants::env::VAPOR_THROTTLE_INPUTS.to_string(),
        format!(
            "{}{}",
            constants::engine::THROTTLE_INPUTS_FILE_PREFIX,
            inputs_path.display()
        ),
    );
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon_in(&home, kind, true)?;
    let cli = ctx.cli_for(&home);
    let throttle = || {
        cli.status()
            .map(|status| (status.throttle.state, status.throttle.reason))
    };

    // A user comes to the device: the daemon slows down at once.
    write_throttle_inputs(
        &inputs_path,
        vapor_shared::ThrottleInputs {
            user_active: true,
            ..vapor_shared::ThrottleInputs::default()
        },
    )?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "vapor status to give the user at the device as the reason for Throttled",
        || {
            throttle().is_some_and(|(state, reason)| {
                state == "throttled" && reason == USER_ACTIVITY_REASON
            })
        },
    )?;

    // The user leaves at once. The daemon keeps the state for a few
    // seconds: each read in that time gives the reason of that state.
    write_throttle_inputs(&inputs_path, vapor_shared::ThrottleInputs::default())?;
    let mut seen = Vec::new();
    let mut wrong = None;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the daemon to leave Throttled once the user left",
        || {
            let Some((state, reason)) = throttle() else {
                return false;
            };
            let fits = if state == "throttled" {
                reason == USER_ACTIVITY_REASON || reason == USER_ACTIVITY_HELD_REASON
            } else {
                !reason.contains("user activity")
            };
            if !fits && wrong.is_none() {
                wrong = Some(format!("{state}: {reason}"));
            }
            let left = state != "throttled";
            if seen.last() != Some(&(state.clone(), reason.clone())) {
                seen.push((state, reason));
            }
            left
        },
    )?;
    ensure!(
        wrong.is_none(),
        "vapor status gave a reason that does not belong to its state ({}); it read {seen:?}",
        wrong.unwrap_or_default()
    );
    ensure!(
        seen.iter()
            .any(|(state, reason)| state == "throttled" && reason == USER_ACTIVITY_HELD_REASON),
        "vapor status never said that the state was held; it read {seen:?}"
    );
    Ok(())
}

/// Puts `name` in sync, then a second version of it in the cloud, as two
/// uploads in the same moment leave it. Returns the name of that version
/// once it is here.
fn a_second_version(ctx: &Ctx, stem: &str) -> Result<String, Failure> {
    let home = &ctx.primary;
    let name = format!("{stem}.txt");
    write_file(&home.local.join(&name), "the edit that kept the name\n")?;
    ctx.wait_exists(&home.cloud.join(&name), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|age| age.as_millis())
        .unwrap_or_default();
    let copy = format!("{stem}~conflict-replaced-{now_ms}.txt");
    write_file(&home.cloud.join(&copy), "the edit that was replaced\n")?;
    ctx.wait_exists(&home.local.join(&copy), CONVERGE_TIMEOUT)?;
    Ok(copy)
}

/// `vapor decisions resolve --json` with the mark of `question`.
pub(crate) fn answer_with_its_mark(
    cli: &crate::cli::Cli,
    question: &serde_json::Value,
    choice: &str,
) -> Result<crate::cli::CliOutput, Failure> {
    cli.run(&[
        "decisions",
        "resolve",
        &question["id"].to_string(),
        &format!("--choose={choice}"),
        "--mark",
        question["mark"].as_str().unwrap_or("no mark in the list"),
        "--json",
    ])
}

/// The code of a command that was refused: exit code 1, and the document
/// on stdout alone.
pub(crate) fn refusal_code(output: &crate::cli::CliOutput) -> Result<String, Failure> {
    ensure!(
        output.code == Some(1) && output.stderr.is_empty(),
        "a refusal is exit code 1 and a document on stdout: {output:?}"
    );
    let refusal: serde_json::Value = serde_json::from_str(&output.stdout)
        .map_err(|error| Failure::new(format!("{error}: {}", output.combined())))?;
    Ok(refusal["code"].as_str().unwrap_or_default().to_string())
}

fn an_answer_is_for_the_question_that_was_read(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let copy = a_second_version(ctx, "doc")?;
    let question = || open_conflicts(&cli).and_then(|open| open.into_iter().next());
    ctx.wait_until(CONVERGE_TIMEOUT, "the question", || question().is_some())?;
    let read = question().unwrap_or_default();

    // The user looks at the question while the file is edited, and the
    // daemon rewrites the question.
    write_file(&home.local.join("doc.txt"), "an edit that nobody saw\n")?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the question to be rewritten", || {
        question().is_some_and(|now| now["evidence"] != read["evidence"])
    })?;
    let now = question().unwrap_or_default();
    ensure!(
        now["id"] == read["id"] && now["mark"] != read["mark"],
        "the number stays and the mark changes: {read}, then {now}"
    );
    let code = refusal_code(&answer_with_its_mark(&cli, &read, &copy)?)?;
    ensure!(code == "versions-changed", "the code is {code}");
    ensure!(
        read_string(&home.local.join("doc.txt"))? == "an edit that nobody saw\n"
            && home.local.join(&copy).exists(),
        "a refused answer moved a version"
    );

    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.wait_until(CONVERGE_TIMEOUT, "an answer with the mark of now", || {
        question().is_some_and(|now| {
            answer_with_its_mark(&cli, &now, &copy).is_ok_and(|answer| answer.success())
        })
    })?;
    for root in [&home.local, &home.cloud] {
        ctx.wait_until(CONVERGE_TIMEOUT, "the chosen version on each side", || {
            !root.join(&copy).exists()
                && read_string(&root.join("doc.txt"))
                    .is_ok_and(|text| text == "the edit that was replaced\n")
        })?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn a_conflict_question_waits_for_its_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let copy = a_second_version(ctx, "doc")?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the question", || {
        open_conflicts(&cli).is_some_and(|open| open.len() == 1)
    })?;
    let read = open_conflicts(&cli).unwrap_or_default().remove(0);
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The folder leaves, and another one with the same names and a
    // version more takes its path.
    let away = ctx.sandbox.root.join("local-that-is-away");
    fs::rename(&home.local, &away)?;
    let third = "doc~conflict-another-mac-1750000000456.txt";
    let own = ["doc.txt", copy.as_str(), third];
    for name in own {
        write_file(&home.local.join(name), "a file of the other folder\n")?;
    }
    let same_question = |when: &str| -> Result<(), Failure> {
        let listed = open_conflicts(&cli)
            .ok_or_else(|| Failure::new(format!("{when}: decisions list did not answer")))?;
        ensure!(
            listed == [read.clone()],
            "{when}: the question must stay as it was: {read}, then {listed:?}"
        );
        Ok(())
    };
    let stays_for = |when: &str, seconds: u64| -> Result<(), Failure> {
        let end = std::time::Instant::now() + Duration::from_secs(seconds);
        while std::time::Instant::now() < end {
            same_question(when)?;
            std::thread::sleep(Duration::from_millis(500));
        }
        Ok(())
    };
    same_question("right after the swap")?;
    crate::scenarios::resilience::wait_open_decision(&cli, "root-replaced", CONVERGE_TIMEOUT)?;
    // Longer than the time between two looks of the daemon.
    stays_for(
        "behind the hold",
        constants::conflict::DECISION_SYNC_SECONDS + 3,
    )?;

    let refused = answer_with_its_mark(&cli, &read, &copy)?;
    let code = refusal_code(&refused)?;
    ensure!(
        code == "answer-failed"
            && refused
                .stdout
                .contains("is not the folder this profile adopted"),
        "the answer must be refused with the reason: {refused:?}"
    );
    same_question("after the refused answer")?;
    ctx.stop_daemon(0)?;
    same_question("with the daemon stopped")?;
    ctx.start_daemon_in(&home, ctx.paths.daemon_kind, false)?;
    crate::scenarios::resilience::wait_open_decision(&cli, "root-replaced", CONVERGE_TIMEOUT)?;
    stays_for(
        "after a restart",
        constants::conflict::DECISION_SYNC_SECONDS + 3,
    )?;
    for name in own {
        ensure!(
            read_string(&home.local.join(name))? == "a file of the other folder\n",
            "{name} of the other folder changed"
        );
        ensure!(
            !home.cloud.join(third).exists(),
            "a file of the other folder went to the cloud"
        );
    }
    ensure!(
        read_string(&away.join("doc.txt"))? == "the edit that kept the name\n"
            && read_string(&away.join(&copy))? == "the edit that was replaced\n",
        "a version in the folder that is away changed"
    );

    // The folder is back: nothing was lost, and the number and the mark
    // that the user read first still answer.
    fs::remove_dir_all(&home.local)?;
    fs::rename(&away, &home.local)?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    stays_for(
        "with the folder back",
        constants::conflict::DECISION_SYNC_SECONDS + 3,
    )?;
    let taken = answer_with_its_mark(&cli, &read, &copy)?;
    ensure!(taken.success(), "the first mark still answers: {taken:?}");
    for root in [&home.local, &home.cloud] {
        ctx.wait_until(CONVERGE_TIMEOUT, "the chosen version on each side", || {
            !root.join(&copy).exists()
                && read_string(&root.join("doc.txt"))
                    .is_ok_and(|text| text == "the edit that was replaced\n")
        })?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_warning("Sync root replaced");
    Ok(())
}

fn an_answer_loses_no_more_than_it_said(ctx: &mut Ctx) -> Result<(), Failure> {
    use super::modes::open_decisions;
    let home = ctx.primary.clone();
    ctx.allow_warning("type mismatch");
    // A file here against a folder in the cloud.
    let file = home.local.join("name");
    write_file(&file, "the file here\n")?;
    write_file(&home.cloud.join("name").join("inner.txt"), "in the cloud\n")?;
    start_primary(ctx)?;
    let cli = ctx.cli();
    let question = || {
        open_decisions(&cli)
            .ok()
            .and_then(|open| open.into_iter().next())
    };
    let says = |loss: &str| {
        question().filter(|question| {
            question["options"].as_array().is_some_and(|options| {
                options
                    .iter()
                    .any(|option| option["key"] == "prefer-cloud" && option["loss"] == loss)
            })
        })
    };
    let is_there = || read_string(&file).is_ok_and(|text| text == "the file here\n");
    ctx.wait_until(CONVERGE_TIMEOUT, "the question", || says("trash").is_some())?;

    let read = says("trash").unwrap_or_default();
    cli.config_set("trash.enabled", "false")?;
    let code = refusal_code(&answer_with_its_mark(&cli, &read, "prefer-cloud")?)?;
    ensure!(
        code == "versions-changed" && is_there(),
        "the code is {code}, and the file must stay"
    );

    // The same list, and an answer that waits in a pause.
    cli.config_set("trash.enabled", "true")?;
    cli.pause()?;
    let read = says("trash").ok_or_else(|| Failure::new("the trash is on again"))?;
    let taken = answer_with_its_mark(&cli, &read, "prefer-cloud")?;
    ensure!(taken.success(), "the mark is the one of now: {taken:?}");
    cli.config_set("trash.enabled", "false")?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the question to open again", || {
        says("permanent").is_some_and(|again| again["id"] == read["id"])
    })?;
    let timeline = cli.json(&["timeline", "--json"])?;
    ensure!(
        timeline
            .to_string()
            .contains("that trash keeps nothing now"),
        "the timeline must say why the question is open again: {timeline}"
    );
    cli.resume()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        is_there(),
        "an answer that said trash removed the file for good"
    );

    let again = says("permanent").ok_or_else(|| Failure::new("the question is open"))?;
    let taken = answer_with_its_mark(&cli, &again, "prefer-cloud")?;
    ensure!(taken.success(), "the user saw the loss: {taken:?}");
    ctx.wait_until(CONVERGE_TIMEOUT, "the folder of the cloud here", || {
        read_string(&file.join("inner.txt")).is_ok_and(|text| text == "in the cloud\n")
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn names_with_accents_and_a_file_that_cannot_be_read(ctx: &mut Ctx) -> Result<(), Failure> {
    const COMPOSED: &str = "caf\u{e9}";
    const DECOMPOSED: &str = "cafe\u{301}";
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let copy = a_second_version(ctx, COMPOSED)?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the question", || {
        open_conflicts(&cli).is_some_and(|open| open.len() == 1)
    })?;
    let question = open_conflicts(&cli).unwrap_or_default().remove(0);
    let given = copy.replace(COMPOSED, DECOMPOSED);
    let taken = answer_with_its_mark(&cli, &question, &given)?;
    ensure!(taken.success(), "the name in the other form: {taken:?}");
    let file = home.local.join(format!("{COMPOSED}.txt"));
    ensure!(
        read_string(&file)? == "the edit that was replaced\n",
        "the answer keeps the version that it names"
    );
    ctx.wait_until(CONVERGE_TIMEOUT, "the copy to leave the cloud", || {
        !home.cloud.join(&copy).exists()
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let trash = || cli.json(&["trash", "list", "--json"]);
    let cloud_item = || -> Option<String> {
        let name = format!("{COMPOSED}.txt");
        let listed = trash().ok()?;
        let held = listed["entries"].as_array()?.iter().find(|entry| {
            entry["location"] == "cloud"
                && entry["id"].as_str().is_some_and(|id| id.ends_with(&name))
        })?;
        held["id"].as_str().map(str::to_string)
    };
    fs::remove_file(&file)?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the file in the trash of the cloud",
        || cloud_item().is_some(),
    )?;
    let id = cloud_item().unwrap_or_default();
    let given = id.replace(COMPOSED, DECOMPOSED);
    let restored = cli.json(&["trash", "restore", &given, "--json"])?;
    ensure!(restored["id"] == id.as_str(), "{restored}");
    ctx.wait_exists(&file, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // With no daemon: it would go on with the file that it read before.
    ctx.stop_daemon(0)?;
    let config = home.dir.join("vapor.json");
    let before = fs::read(&config)?;
    let problems = || -> Result<serde_json::Value, Failure> { Ok(trash()?["problems"].clone()) };
    ensure!(problems()? == serde_json::json!([]), "the file is there");
    fs::write(&config, "{ \"profiles\": [")?;
    let listed = cli.run(&["decisions", "list", "--json"])?;
    let code = refusal_code(&listed)?;
    ensure!(
        code == "configuration-unreadable" && listed.stdout.contains("vapor.json cannot be read"),
        "the list must fail with the reason: {listed:?}"
    );
    let named = problems()?;
    ensure!(
        named[0]
            .as_str()
            .is_some_and(|problem| problem.starts_with("vapor.json cannot be read")),
        "the list of the trash must name the reason: {named}"
    );
    fs::write(&config, before)?;
    ensure!(
        problems()? == serde_json::json!([]) && open_conflicts(&cli).is_some(),
        "both lists are as before"
    );
    Ok(())
}

fn trash_list_names_a_disk_that_is_away(ctx: &mut Ctx) -> Result<(), Failure> {
    // Both folders of the profile are on a disk of their own. The
    // runtime directory stays on the volume of the sandbox.
    let mut disk = DiskImage::create(&ctx.sandbox.root, "trash-disk", 64, ImageFs::Apfs)?;
    let mut home = ctx.primary.clone();
    home.local = disk.mount_point.join("local");
    home.cloud = disk.mount_point.join("cloud");
    fs::create_dir_all(&home.local)?;
    fs::create_dir_all(&home.cloud)?;
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    let daemon = ctx.start_daemon()?;
    let cli = ctx.cli();
    let mark = ctx.mark();
    let names = ["a.txt", "b.txt", "c.txt", "d.txt"];
    for name in names {
        write_file(&home.local.join("docs").join(name), format!("{name}\n"))?;
    }
    ctx.converge_from(&mark, names.len() as i64, CONVERGE_TIMEOUT)?;
    for name in names {
        ctx.wait_exists(&home.cloud.join("docs").join(name), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    let listed = || cli.json(&["trash", "list", "--json"]);
    let place = |location: &str| -> Result<serde_json::Value, Failure> {
        let listed = listed()?;
        Ok(listed["places"]
            .as_array()
            .and_then(|places| places.iter().find(|place| place["location"] == location))
            .cloned()
            .unwrap_or_default())
    };
    let holds = |location: &str, count: u64| {
        ctx.wait_until(
            CONVERGE_TIMEOUT,
            &format!("{count} item(s) in the trash, in the place {location}"),
            || place(location).is_ok_and(|place| place["count"] == count),
        )
    };
    let empty = |location: &str, mark: &serde_json::Value| {
        cli.run(&[
            "trash",
            "empty",
            "--yes",
            "--profile",
            DEFAULT_PROFILE_ID,
            "--location",
            location,
            "--mark",
            mark.as_str().unwrap_or("no mark in the list"),
            "--json",
        ])
    };

    // One item in each place, then a second one after the caller read
    // the marks: both empties refuse, and nothing goes.
    fs::remove_file(home.local.join("docs/a.txt"))?;
    fs::remove_file(home.cloud.join("docs/b.txt"))?;
    holds("cloud", 1)?;
    holds("device", 1)?;
    let before = (place("cloud")?, place("device")?);
    fs::remove_file(home.local.join("docs/c.txt"))?;
    fs::remove_file(home.cloud.join("docs/d.txt"))?;
    holds("cloud", 2)?;
    holds("device", 2)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for (location, old) in [("cloud", &before.0), ("device", &before.1)] {
        let refused = empty(location, &old["mark"])?;
        let answer: serde_json::Value = serde_json::from_str(&refused.stdout)
            .map_err(|error| Failure::new(format!("{error}: {}", refused.combined())))?;
        ensure!(
            refused.code == Some(1)
                && answer["code"] == "trash-changed"
                && refused.stderr.is_empty(),
            "an old mark must be refused with a code, on stdout alone: {refused:?}"
        );
        let held = place(location)?;
        ensure!(
            held["count"] == 2 && held["sizeBytes"] == 2 * "a.txt\n".len(),
            "a refused empty removed an item: {}",
            listed()?
        );
    }

    // The disk goes. Both places are named, and the command succeeds.
    ctx.stop_daemon(daemon)?;
    let connected = listed()?;
    ensure!(
        connected["unread"].as_array().is_some_and(Vec::is_empty),
        "every place is there to read: {connected}"
    );
    disk.disconnect()?;
    let away = listed()?;
    let rows: Vec<(&str, &str)> = away["unread"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["location"].as_str()?, row["code"].as_str()?)))
        .collect();
    ensure!(
        rows == [("device", "away"), ("cloud", "away")],
        "the list must name both places of the disk that is away: {away}"
    );
    let text = cli.ok(&["trash", "list"])?;
    ensure!(
        !text.contains("The trash is empty.") && text.matches("Not read: ").count() == 2,
        "the text must name the places that were not read: {text}"
    );
    let lost = cli.run(&["trash", "restore", "nope", "--json"])?;
    ensure!(
        lost.code == Some(1) && lost.stdout.contains("\"trash-restore-failed\""),
        "an item can be on the disk that is away: {lost:?}"
    );

    // The same disk again: the same marks, and each removes its set.
    disk.connect()?;
    let again = listed()?;
    ensure!(
        again == connected,
        "the list must be the same after the disk came back: {connected}, then {again}"
    );
    let gone = cli.run(&["trash", "restore", "nope", "--json"])?;
    ensure!(
        gone.code == Some(1) && gone.stdout.contains("\"trash-gone\""),
        "every place was read: {gone:?}"
    );
    for location in ["cloud", "device"] {
        let emptied = empty(location, &place(location)?["mark"])?;
        let answer: serde_json::Value = serde_json::from_str(&emptied.stdout)
            .map_err(|error| Failure::new(format!("{error}: {}", emptied.combined())))?;
        ensure!(
            emptied.code == Some(0) && answer["removed"] == 2 && answer[location] == 2,
            "the mark of the list must remove its set: {emptied:?}"
        );
    }
    ensure!(
        listed()?["entries"].as_array().is_some_and(Vec::is_empty),
        "both places were emptied"
    );

    ctx.start_daemon()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.keep_alive(Box::new(disk));
    Ok(())
}

fn a_copy_to_look_at(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let kind = ctx.paths.daemon_kind;
    let first = start_primary(ctx)?;
    let cli = ctx.cli();
    let mark = ctx.mark();
    let names = ["here.txt", "cloud.txt", "run.command"];
    for name in names {
        write_file(&home.local.join(name), format!("the text of {name}\n"))?;
    }
    ctx.converge_from(&mark, names.len() as i64, CONVERGE_TIMEOUT)?;
    for name in names {
        ctx.wait_exists(&home.cloud.join(name), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    // What leaves the cloud goes to the trash of this device, and the other
    // way round.
    fs::remove_file(home.cloud.join("here.txt"))?;
    fs::remove_file(home.cloud.join("run.command"))?;
    fs::remove_file(home.local.join("cloud.txt"))?;
    let entry_of = |location: &str, name: &str| -> Option<serde_json::Value> {
        let listed = cli.json(&["trash", "list", "--json"]).ok()?;
        let entries = listed["entries"].as_array()?;
        let is_it = |entry: &&serde_json::Value| {
            entry["location"] == location
                && entry["originalPath"]
                    .as_str()
                    .is_some_and(|path| path.ends_with(name))
        };
        entries.iter().find(is_it).cloned()
    };
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the two trashes to list the files",
        || {
            entry_of("device", "here.txt").is_some()
                && entry_of("device", "run.command").is_some()
                && entry_of("cloud", "cloud.txt").is_some()
        },
    )?;

    let script = entry_of("device", "run.command").unwrap_or_default();
    let refused = cli.run(&["trash", "copy", id_of(&script), "--json"])?;
    ensure!(
        script["canOpen"] == false && refusal_code(&refused)? == "trash-not-a-document",
        "a script gets a copy to open: {script} {}",
        refused.combined()
    );
    let copy_of = |entry: &serde_json::Value, name: &str| -> Result<std::path::PathBuf, Failure> {
        let answer = cli.json(&["trash", "copy", id_of(entry), "--json"])?;
        let copy = std::path::PathBuf::from(answer["path"].as_str().unwrap_or_default());
        ensure!(
            entry["canOpen"] == true
                && fs::read_to_string(&copy)? == format!("the text of {name}\n"),
            "`{}` is no copy of {name}",
            copy.display()
        );
        ensure!(
            fs::write(&copy, "an edit").is_err(),
            "a program can save into `{}`",
            copy.display()
        );
        Ok(copy)
    };
    let (here, cloud) = (
        entry_of("device", "here.txt").unwrap_or_default(),
        entry_of("cloud", "cloud.txt").unwrap_or_default(),
    );
    let copy = copy_of(&here, "here.txt")?;
    let again = copy_of(&here, "here.txt")?;
    ensure!(copy == again, "a second look makes a second copy");
    let of_the_cloud = copy_of(&cloud, "cloud.txt")?;

    cli.ok(&["trash", "restore", id_of(&here), "--json"])?;
    ensure!(
        !copy.exists() && of_the_cloud.exists(),
        "a restore takes the copy of its item, and only that one"
    );
    let back = fs::read_to_string(home.local.join("here.txt"))?;
    ensure!(
        back == "the text of here.txt\n",
        "the restore brought back {back:?}"
    );
    ctx.daemon(first).terminate(Duration::from_secs(20))?;
    ensure!(
        !of_the_cloud.exists(),
        "a copy outlives the end of the daemon"
    );

    let second = ctx.start_daemon_in(&home, kind, false)?;
    cli.wait_run_state(constants::run_state::RUNNING, Duration::from_secs(20))?;
    let left = copy_of(&cloud, "cloud.txt")?;
    ctx.daemon(second).kill()?;
    ensure!(left.exists(), "a killed daemon removed a copy");
    ctx.start_daemon()?;
    cli.wait_run_state(constants::run_state::RUNNING, Duration::from_secs(20))?;
    ensure!(
        !left.exists(),
        "a copy outlives the next start of the daemon"
    );
    ctx.wait_exists(&home.cloud.join("here.txt"), CONVERGE_TIMEOUT)
}

fn id_of(entry: &serde_json::Value) -> &str {
    entry["id"].as_str().unwrap_or_default()
}

fn trash_commands_reach_the_cloud_trash(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let cli = ctx.cli();
    let mark = ctx.mark();
    let names = ["a.txt", "b.txt", "c.txt", "d.txt"];
    for name in names {
        write_file(&home.local.join("docs").join(name), format!("{name}\n"))?;
    }
    ctx.converge_from(&mark, names.len() as i64, CONVERGE_TIMEOUT)?;
    for name in names {
        ctx.wait_exists(&home.cloud.join("docs").join(name), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    // Whether the daemon runs the profile, and has not suspended it.
    let runs_the_profile = || {
        cli.status().is_some_and(|status| {
            status.profiles.iter().any(|profile| {
                !profile.suspended && profile.run.state == constants::run_state::RUNNING
            })
        })
    };
    // The id of the entry of `name` in the trash at `location`.
    let entry_of = |location: &str, name: &str| -> Option<String> {
        let listed = cli.json(&["trash", "list", "--json"]).ok()?;
        listed["entries"]
            .as_array()?
            .iter()
            .find(|entry| {
                entry["location"] == location
                    && entry["originalPath"].as_str().is_some_and(|path| {
                        std::path::Path::new(path)
                            .ends_with(std::path::Path::new("docs").join(name))
                    })
            })
            .and_then(|entry| entry["id"].as_str().map(str::to_string))
    };
    let count = |location: &str| -> Result<usize, Failure> {
        Ok(
            cli.json(&["trash", "list", "--location", location, "--json"])?["entries"]
                .as_array()
                .map_or(0, Vec::len),
        )
    };

    // Removed on this device: the cloud copies go to the trash of the
    // cloud folder. Removed in the cloud folder: the copy on this
    // device goes to the trash of this device.
    fs::remove_file(home.local.join("docs/a.txt"))?;
    fs::remove_file(home.local.join("docs/b.txt"))?;
    fs::remove_file(home.cloud.join("docs/c.txt"))?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the two trashes to list the three files",
        || {
            entry_of("cloud", "a.txt").is_some()
                && entry_of("cloud", "b.txt").is_some()
                && entry_of("device", "c.txt").is_some()
        },
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        count("cloud")? == 2 && count("device")? == 1,
        "each place lists its own files: {}",
        cli.ok(&["trash", "list", "--json"])?
    );

    // While the daemon runs the profile: the command acts on the trash
    // of the cloud folder itself, and the daemon syncs what came back.
    let a = entry_of("cloud", "a.txt").ok_or_else(|| Failure::new("a.txt left the trash"))?;
    let restored = cli.json(&["trash", "restore", &a, "--json"])?;
    ensure!(
        restored["location"] == "cloud"
            && restored["restoredTo"]
                .as_str()
                .is_some_and(|path| std::path::Path::new(path).ends_with("docs/a.txt")),
        "a.txt must go back to its path in the cloud folder: {restored}"
    );
    ensure!(
        read_string(&home.cloud.join("docs/a.txt"))? == "a.txt\n",
        "the restored file must hold its bytes"
    );
    ctx.wait_same_content(
        &home.cloud.join("docs/a.txt"),
        &home.local.join("docs/a.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ensure!(
        runs_the_profile(),
        "the daemon must run the profile while the command restores a file of its cloud trash"
    );

    // With no daemon, the command acts the same way.
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;
    let b = entry_of("cloud", "b.txt").ok_or_else(|| Failure::new("b.txt left the trash"))?;
    let restored = cli.json(&["trash", "restore", &b, "--location", "cloud", "--json"])?;
    ensure!(
        restored["location"] == "cloud",
        "b.txt comes from the trash of the cloud folder: {restored}"
    );
    ensure!(
        read_string(&home.cloud.join("docs/b.txt"))? == "b.txt\n",
        "a restore with no daemon must put b.txt back in the cloud folder"
    );
    ctx.start_daemon()?;
    ctx.wait_same_content(
        &home.cloud.join("docs/b.txt"),
        &home.local.join("docs/b.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // One more file in the cloud trash, then everything goes.
    fs::remove_file(home.local.join("docs/d.txt"))?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the trash of the cloud folder to list d.txt",
        || entry_of("cloud", "d.txt").is_some(),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let emptied = cli.json(&["trash", "empty", "--yes", "--json"])?;
    ensure!(
        emptied["removed"] == 2 && emptied["device"] == 1 && emptied["cloud"] == 1,
        "empty must remove one file in each place: {emptied}"
    );
    ensure!(
        runs_the_profile(),
        "the daemon must run the profile while the command empties its cloud trash"
    );
    ensure!(
        count("cloud")? == 0 && count("device")? == 0,
        "the trash must be empty: {}",
        cli.ok(&["trash", "list", "--json"])?
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

/// The rows of `vapor blocked --json` whose path ends with `name`.
fn blocked_rows(
    cli: &crate::cli::Cli,
    args: &[&str],
    name: &str,
) -> Result<(serde_json::Value, Vec<serde_json::Value>), Failure> {
    let report = cli.json(args)?;
    let rows = report["entries"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter(|entry| {
                    entry["path"]
                        .as_str()
                        .is_some_and(|path| path.ends_with(name))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    Ok((report, rows))
}

fn blocked_names_each_file_that_cannot_sync(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let daemon = start_primary(ctx)?;
    let closed = home.local.join("closed.txt");
    // As a program saves that writes another file and gives it the name.
    let unnamed = home.local.with_file_name("closed.new");
    write_file(&unnamed, "closed\n")?;
    crate::scenarios::sync::set_mode(&unnamed, 0o000)?;
    fs::rename(&unnamed, &closed)?;
    if fs::read(&closed).is_ok() {
        ctx.note("permissions do not stop this user: the file can be read");
        crate::scenarios::sync::set_mode(&closed, 0o644)?;
        ctx.settle(CONVERGE_TIMEOUT)?;
        return Ok(());
    }
    write_file(&home.local.join("open.txt"), "open\n")?;
    ctx.wait_same_content(
        &home.local.join("open.txt"),
        &home.cloud.join("open.txt"),
        CONVERGE_TIMEOUT,
    )?;

    let cli = ctx.cli();
    let mut listed = serde_json::Value::Null;
    wait::wait_until(
        Duration::from_secs(90),
        "`vapor blocked` to name the file that cannot be read",
        || {
            let Ok((report, rows)) = blocked_rows(&cli, &["blocked", "--json"], "/closed.txt")
            else {
                return false;
            };
            let found = rows.len() == 1 && report["blocked"] == 1;
            if found {
                listed = report;
            }
            found
        },
    )?;
    let row = listed["entries"]
        .as_array()
        .and_then(|entries| {
            entries.iter().find(|entry| {
                entry["path"]
                    .as_str()
                    .is_some_and(|path| path.ends_with("/closed.txt"))
            })
        })
        .cloned()
        .unwrap_or_default();
    ensure!(
        row["kind"] == "blocked"
            // The scan of the start or the watcher asked first.
            && [constants::intent::ACTION_UPLOAD, constants::intent::ACTION_RENAME]
                .contains(&row["action"].as_str().unwrap_or_default())
            && row["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("Permission denied"))
            && row["attempts"].as_u64().is_some_and(|tries| tries >= 1)
            && row["nextAttemptMs"].as_u64().is_some()
            && row.get("failedAtMs").is_none(),
        "the row of the file is not a blocked upload with its reason and its next try: {row}"
    );
    ensure!(
        listed["failed"] == 0 && listed["truncated"] == false && listed.get("unread").is_none(),
        "the counts of the list are wrong: {listed}"
    );
    let profile = row["profileId"].as_str().unwrap_or_default().to_string();
    ensure!(!profile.is_empty(), "the row names no profile: {row}");
    let text = cli.ok(&["blocked"])?;
    ensure!(
        text.contains("closed.txt") && text.contains("Permission denied"),
        "the text of vapor blocked does not name the file and the reason: {text}"
    );

    // A scan finds the file too. It is one file still, with one row in the queue.
    let db = ctx.db();
    let no_scan_waits = || {
        let scans = "SELECT COUNT(*) FROM queue_intents WHERE kind = 'reconcile_subtree';";
        db.scalar_i64(scans) == Some(0)
    };
    // A blocked file gets a comparison of its folder. The scan would join it.
    wait::wait_until(CONVERGE_TIMEOUT, "the comparison to end", no_scan_waits)?;
    let asked_before = db.enqueue_high_water();
    cli.reconcile()?;
    wait::wait_until(CONVERGE_TIMEOUT, "the scan to end", || {
        db.enqueue_high_water() > asked_before && no_scan_waits()
    })?;
    wait::wait_until(Duration::from_secs(10), "one row for the file", || {
        db.scalar_i64("SELECT COUNT(*) FROM queue_intents WHERE path_text LIKE '%/closed.txt';")
            == Some(1)
    })?;
    let (report, rows) = blocked_rows(&cli, &["blocked", "--json"], "/closed.txt")?;
    ensure!(
        rows.len() == 1 && report["blocked"] == 1,
        "after a scan the file does not count one time: {report}"
    );

    // The list is read from the state database, so it needs no daemon.
    ctx.stop_daemon(daemon)?;
    let (_, rows) = blocked_rows(
        &cli,
        &["blocked", "--profile", &profile, "--json"],
        "/closed.txt",
    )?;
    ensure!(
        rows.len() == 1 && rows[0]["id"] == row["id"],
        "with the daemon stopped, vapor blocked --profile does not list the same row: {rows:?}"
    );
    let unknown = cli.run(&["blocked", "--profile", "no-such-profile", "--json"])?;
    ensure!(
        !unknown.success() && unknown.combined().contains("no-such-profile"),
        "an unknown profile is not refused: {}",
        unknown.combined()
    );

    // The file can be read again: a scan syncs it, and the list is empty.
    crate::scenarios::sync::set_mode(&closed, 0o644)?;
    ctx.start_daemon()?;
    cli.reconcile()?;
    ctx.wait_same_content(&closed, &home.cloud.join("closed.txt"), CONVERGE_TIMEOUT)?;
    wait::wait_until(CONVERGE_TIMEOUT, "`vapor blocked` to list no file", || {
        cli.json(&["blocked", "--json"]).is_ok_and(|report| {
            report["entries"].as_array().is_some_and(Vec::is_empty)
                && report["blocked"] == 0
                && report["failed"] == 0
        })
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // An ignore file at the top holds the whole profile, and no file is
    // the one that cannot sync.
    let every_file = "Every file can sync.";
    // A daemon that is busy can miss one answer.
    let wait_for_text = |timeout: Duration, what: &str, check: &dyn Fn(&str) -> bool| {
        let mut last = String::new();
        wait::wait_until(timeout, what, || {
            last = cli.ok(&["blocked"]).unwrap_or_default();
            check(last.trim())
        })
        .map_err(|failure| Failure::new(format!("{failure}; the last text: {last}")))
    };
    let says_that_every_file_can_sync = |timeout: Duration| {
        wait_for_text(
            timeout,
            "`vapor blocked` to say that every file can sync",
            &|text| text == every_file,
        )
    };
    says_that_every_file_can_sync(CONVERGE_TIMEOUT)?;
    let rules = home.local.join(".vaporignore");
    write_file(&rules, "*.tmp\n")?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_warning(crate::scenarios::modes::RULES_NOT_KNOWN);
    crate::scenarios::sync::set_mode(&rules, 0o000)?;
    wait::wait_until(
        CONVERGE_TIMEOUT,
        "`vapor blocked` to give the reason that holds the whole profile",
        || {
            cli.json(&["blocked", "--json"]).is_ok_and(|report| {
                report["held"][0]["state"] == constants::run_state::ERROR
                    && report["held"][0]["reason"]
                        .as_str()
                        .is_some_and(|reason| reason.contains(".vaporignore"))
            })
        },
    )?;
    wait_for_text(
        CONVERGE_TIMEOUT,
        "the text of `vapor blocked` to name the ignore file",
        &|text| !text.contains(every_file) && text.contains(".vaporignore"),
    )?;
    crate::scenarios::sync::set_mode(&rules, 0o644)?;
    says_that_every_file_can_sync(crate::scenarios::modes::RULES_READ_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

/// The note of `vapor service status --json` about a file that cannot be
/// read. In a sandbox the service manager is not reached, and the note
/// says that too.
fn unreadable_note(status: &serde_json::Value) -> Option<&str> {
    let note = status["note"].as_str()?;
    note.contains("vapor.json cannot be read").then_some(note)
}

fn service_status_with_a_broken_file(ctx: &mut Ctx) -> Result<(), Failure> {
    start_primary(ctx)?;
    let cli = ctx.cli();
    let config = ctx.primary.dir.join("vapor.json");
    let whole = fs::read(&config)?;
    let status = || cli.json(&["service", "status", "--json"]);
    let before = status()?;
    ensure!(
        unreadable_note(&before).is_none(),
        "the file is good: {before}"
    );

    // The rest of the file stays: a daemon that reads it in between has to
    // keep its profile.
    let mut wrong_type: serde_json::Value = serde_json::from_slice(&whole)?;
    wrong_type["autoLaunch"] = "no".into();
    let wrong_type = wrong_type.to_string();
    for broken in ["{ \"autoLaunch\": fal", wrong_type.as_str()] {
        fs::write(&config, broken)?;
        let answer = status()?;
        ensure!(
            answer["autoLaunch"] == true
                && answer["autoLaunchAgrees"].is_null()
                && unreadable_note(&answer).is_some(),
            "with `{broken}` the status must answer and say why: {answer}"
        );
        fs::write(&config, &whole)?;
    }

    // The daemon keeps what it applied, and still does what it is asked.
    fs::write(&config, "{ \"autoLaunch\": fal")?;
    cli.ok(&["pause"])?;
    wait::wait_until(
        CONVERGE_TIMEOUT,
        "vapor status to report the pause while the file is broken",
        || {
            cli.json(&["status", "--json"])
                .is_ok_and(|status| status["run"]["state"] == "paused")
        },
    )?;
    ensure!(
        unreadable_note(&status()?).is_some(),
        "the file is still broken"
    );
    cli.ok(&["resume"])?;
    fs::write(&config, &whole)?;
    let after = status()?;
    ensure!(
        after == before,
        "after the repair the status is as before: {after}, not {before}"
    );
    ctx.allow_warning("Configuration file changed but does not parse");
    ctx.allow_warning("Configuration file has keys Vapor cannot use");
    Ok(())
}

/// The daemon and its provider write one log, and both have it open when it is
/// full. The daemon says that it applied a setting, the provider names each
/// file that the watcher of the cloud folder reports.
fn one_log_after_a_full_file(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let cli = ctx.cli();
    let log = home.daemon_log();
    // Almost full at the start, so that the lines of some files fill it.
    let room = 64 * 1024;
    let line = "1000000000000 [DEBUG] (vapord): An older line.\n";
    let full = constants::runtime::LOG_FILE_MAX_BYTES as usize;
    write_file(&log, line.repeat((full - room) / line.len()))?;
    start_primary(ctx)?;

    let set_aside = vapor_shared::logging::rotated_path(&log, 1);
    for batch in 0..20 {
        for number in 0..30 {
            write_file(&home.cloud.join(format!("{batch}/{number}.txt")), "text\n")?;
        }
        ctx.wait_exists(
            &home.local.join(format!("{batch}/29.txt")),
            CONVERGE_TIMEOUT,
        )?;
        if set_aside.exists() {
            break;
        }
    }
    ensure!(set_aside.exists(), "the log was never full");
    ctx.settle(CONVERGE_TIMEOUT)?;

    cli.config_set("resourceLimits", r#"{"bandwidthPercent": 30}"#)?;
    write_file(&home.cloud.join("after.txt"), "text\n")?;
    ctx.wait_exists(&home.local.join("after.txt"), CONVERGE_TIMEOUT)?;
    for (part, says) in [
        ("(vapord)", "Applied a live configuration change"),
        ("(providers)", "after.txt"),
    ] {
        ctx.wait_until(
            CONVERGE_TIMEOUT,
            &format!("vapor logs to show a line of {part} with `{says}`"),
            || {
                cli.ok(&["logs"]).is_ok_and(|shown| {
                    let mut lines = shown.lines();
                    lines.any(|line| line.contains(part) && line.contains(says))
                })
            },
        )?;
    }
    Ok(())
}
