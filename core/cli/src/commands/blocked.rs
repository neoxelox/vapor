//! `vapor blocked`: the files that cannot sync, and why. A file is
//! blocked while its tries keep failing: Vapor tries it again, minutes
//! apart. A folder, and each file with work in it, is blocked while
//! Vapor cannot read its ignore rules, with no try. A file failed for
//! good when an error said that no try can work, and Vapor stopped
//! trying. A change of the file, or `vapor reconcile`, starts a new try
//! of either.
//!
//! The list comes from the state database of each profile, as `vapor
//! decisions` reads it, so it works with or without a running daemon.
//! What stops a whole profile (a folder that is missing, a full disk, a
//! question, a cloud that is away) is no file, and only the status of the
//! daemon has it.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use vapor_daemon::profiles::resolve_profiles;
use vapor_daemon::state_db::{CannotSync, DurableStateDb};
use vapor_ipc::StatusResponse;
use vapor_shared::config::VaporConfig;
use vapor_shared::constants::{run_state, throttle_state};

/// The most entries one answer lists.
pub const LIST_LIMIT: usize = 1_000;

/// A file whose tries keep failing, and that Vapor tries again, or one
/// that waits until Vapor can read the ignore rules of its folder.
pub const KIND_BLOCKED: &str = "blocked";
/// A file that failed for good: Vapor stopped trying.
pub const KIND_FAILED: &str = "failed";

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CannotSyncEntry {
    pub id: i64,
    pub profile_id: String,
    /// [`KIND_BLOCKED`] or [`KIND_FAILED`].
    pub kind: &'static str,
    pub path: PathBuf,
    /// What Vapor tries to do with the file: one of
    /// `constants::intent::ACTION_*`.
    pub action: &'static str,
    /// Why the last try failed, or what the file waits for.
    pub reason: String,
    pub attempts: u32,
    /// When the next try of a blocked file is due, in milliseconds
    /// since the Unix epoch. Absent for a file that waits until Vapor
    /// can read the ignore rules of its folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_attempt_ms: Option<u64>,
    /// When a file failed for good, in milliseconds since the Unix
    /// epoch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_at_ms: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnreadProfile {
    pub profile_id: String,
    pub reason: String,
}

/// The [`HeldProfile::state`] of a profile that runs and cannot reach
/// its cloud.
pub const STATE_CLOUD_UNREACHABLE: &str = "cloud-unreachable";

/// A profile of which it is not true that every file can sync: all or a
/// part of its sync waits.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldProfile {
    /// Absent for what the status says of no single profile: an entry of
    /// `vapor.json` that the daemon skips, or no profile that runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    /// The run state that `vapor status` gives, `suspended` for a
    /// throttle that lets nothing move, or [`STATE_CLOUD_UNREACHABLE`].
    /// Absent for a profile that the daemon does not run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    pub reason: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedReport {
    /// The blocked files of each profile, oldest first, then the ones
    /// that failed for good, newest first.
    pub entries: Vec<CannotSyncEntry>,
    /// How many files are blocked, listed or not.
    pub blocked: u64,
    /// How many files failed for good, listed or not.
    pub failed: u64,
    /// True when the list stopped at its limit.
    pub truncated: bool,
    /// The profiles whose state could not be read: their files are not
    /// in the list or in the counts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<UnreadProfile>,
    /// Whether the daemon said of each listed profile if something holds
    /// it as a whole. With no answer nobody knows. Nor does anybody while
    /// the answer leaves a fact out: right after a start, or from a daemon
    /// of an older build.
    pub daemon_answered: bool,
    /// The profiles whose sync waits, all of it or a part.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<HeldProfile>,
}

/// The files of `profile`, or of every enabled profile, up to `limit`.
/// `daemon` is the status of the running daemon, when it answered.
pub fn list_blocked(
    config: &VaporConfig,
    profile: Option<&str>,
    limit: usize,
    daemon: Option<&StatusResponse>,
) -> Result<BlockedReport, String> {
    list_in(config, profile, limit, daemon, |id| {
        vapor_shared::runtime_paths::profile_database_path(id)
    })
}

/// [`list_blocked`], with the state database of each profile at
/// `database_of(id)`.
fn list_in(
    config: &VaporConfig,
    profile: Option<&str>,
    limit: usize,
    daemon: Option<&StatusResponse>,
    database_of: impl Fn(&str) -> PathBuf,
) -> Result<BlockedReport, String> {
    let profiles = resolve_profiles(config);
    if let Some(wanted) = profile
        && !profiles.iter().any(|candidate| candidate.id == wanted)
    {
        return Err(format!("no profile '{wanted}'"));
    }
    let mut report = BlockedReport {
        daemon_answered: daemon.is_some_and(|status| {
            status
                .profiles
                .iter()
                .filter(|row| profile.is_none_or(|wanted| row.id == wanted))
                // Any other state says itself what holds the profile.
                .filter(|row| row.run.state == run_state::RUNNING)
                .all(|row| row.cloud_unreachable.is_some() && row.unread_rules.is_some())
        }),
        ..BlockedReport::default()
    };
    for candidate in profiles.iter().filter(|candidate| match profile {
        Some(wanted) => candidate.id == wanted,
        None => candidate.enabled,
    }) {
        report
            .held
            .extend(daemon.and_then(|status| held(&candidate.id, candidate.enabled, status)));
        let read = DurableStateDb::open_read_only(database_of(&candidate.id)).and_then(|db| {
            db.map(|db| db.files_that_cannot_sync(limit.saturating_sub(report.entries.len())))
                .transpose()
        });
        let list = match read {
            Ok(Some(list)) => list,
            // A profile that never ran has no state yet, and no file.
            Ok(None) => continue,
            Err(error) => {
                report.unread.push(UnreadProfile {
                    profile_id: candidate.id.clone(),
                    reason: error.to_string(),
                });
                continue;
            }
        };
        report.blocked += list.blocked as u64;
        report.failed += list.failed as u64;
        report.entries.extend(
            list.files
                .into_iter()
                .map(|file| entry(&candidate.id, file)),
        );
    }
    if let Some(status) = daemon {
        // For one profile, only while the daemon should run it and has no
        // row for it: then the reason is there.
        let is_about_the_list = profile.is_none_or(|wanted| {
            profiles
                .iter()
                .any(|candidate| candidate.id == wanted && candidate.enabled)
                && status.profiles.iter().all(|row| row.id != wanted)
        });
        if is_about_the_list {
            report.held.extend(held_as_a_whole(status, &report.held));
        }
    }
    report.truncated = (report.entries.len() as u64) < report.blocked + report.failed;
    Ok(report)
}

/// Why the sync of the profile `id` waits, if it does.
fn held(id: &str, enabled: bool, status: &StatusResponse) -> Option<HeldProfile> {
    let row = status.profiles.iter().find(|row| row.id == id);
    let (state, reason) = match row {
        Some(row) if row.run.state != run_state::RUNNING => {
            (Some(row.run.state.as_str()), row.run.reason.as_str())
        }
        Some(row) if row.cloud_unreachable == Some(true) => {
            (Some(STATE_CLOUD_UNREACHABLE), row.run.reason.as_str())
        }
        Some(row) => match &row.throttle {
            Some(throttle) if throttle.state == throttle_state::SUSPENDED => {
                (Some(throttle_state::SUSPENDED), throttle.reason.as_str())
            }
            _ => return None,
        },
        None if enabled => (None, "Vapor does not run this profile"),
        None => (None, "the profile is switched off"),
    };
    Some(HeldProfile {
        profile_id: Some(id.to_string()),
        state: state.map(str::to_string),
        reason: reason.to_string(),
    })
}

/// What the status says of the daemon as a whole, when it is not
/// `running`, without what a profile in `named` says already: an entry of
/// `vapor.json` that the daemon skips has no row, and neither has any
/// profile while none runs.
fn held_as_a_whole(status: &StatusResponse, named: &[HeldProfile]) -> Option<HeldProfile> {
    let run = &status.run;
    if run.state == run_state::RUNNING {
        return None;
    }
    // The daemon puts the reason of a profile before that of an entry
    // that it skips.
    let reason = named
        .iter()
        .filter(|held| held.state.as_ref() == Some(&run.state))
        .find_map(|held| run.reason.strip_prefix(held.reason.as_str()))
        .map_or(run.reason.as_str(), |rest| {
            rest.strip_prefix("; ").unwrap_or(rest)
        });
    let is_named = reason.is_empty() && !named.is_empty();
    (!is_named).then(|| HeldProfile {
        profile_id: None,
        state: Some(run.state.clone()),
        reason: reason.to_string(),
    })
}

fn entry(profile_id: &str, file: CannotSync) -> CannotSyncEntry {
    let at_ms = millis(file.at);
    let is_tried_again = !file.failed && !file.waits_for_a_repair();
    CannotSyncEntry {
        id: file.id,
        profile_id: profile_id.to_string(),
        kind: if file.failed {
            KIND_FAILED
        } else {
            KIND_BLOCKED
        },
        path: file.path,
        action: file.kind.wire_action(),
        reason: file.reason,
        attempts: file.tries,
        next_attempt_ms: is_tried_again.then_some(at_ms),
        failed_at_ms: file.failed.then_some(at_ms),
    }
}

fn millis(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

/// What the list says when no daemon answers, or one that leaves a fact
/// out.
pub const WITH_NO_DAEMON: &str =
    "This list does not say whether a whole profile is held: Vapor gave no answer to that.";

pub fn render(report: &BlockedReport) -> String {
    let now_ms = super::when::now_ms();
    let several_profiles = report
        .entries
        .iter()
        .any(|entry| entry.profile_id != report.entries[0].profile_id);
    let line = |entry: &CannotSyncEntry, when: Option<String>| {
        let profile = if several_profiles {
            format!("[{}] ", entry.profile_id)
        } else {
            String::new()
        };
        // The reason of work that waits for a repair says when it goes
        // on, whatever was tried before.
        let tried = when.map_or_else(String::new, |when| match entry.attempts {
            0 => format!("; {when}"),
            1 => format!("; 1 try, {when}"),
            tries => format!("; {tries} tries, {when}"),
        });
        format!(
            "  {profile}{} ({}): {}{tried}",
            entry.path.display(),
            entry.action,
            entry.reason,
        )
    };
    let mut lines = Vec::new();
    if report.blocked > 0 {
        // The reason of one that waits for a repair says what ends the
        // wait: no later try does.
        let all_tried_again = report
            .entries
            .iter()
            .all(|entry| entry.kind != KIND_BLOCKED || entry.next_attempt_ms.is_some());
        lines.push(format!(
            "{} file(s) cannot sync for now{}:",
            vapor_shared::count_text(report.blocked),
            if all_tried_again {
                ". Vapor tries each one again later"
            } else {
                ""
            }
        ));
        lines.extend(
            report
                .entries
                .iter()
                .filter(|entry| entry.kind == KIND_BLOCKED)
                .map(|entry| {
                    let next = entry
                        .next_attempt_ms
                        .map(|next| format!("next try {}", super::when::until(next, now_ms)));
                    line(entry, next)
                }),
        );
    }
    if report.failed > 0 {
        lines.push(format!(
            "{} file(s) failed. Vapor stopped trying; a change of the file or `vapor reconcile` tries again:",
            vapor_shared::count_text(report.failed)
        ));
        lines.extend(
            report
                .entries
                .iter()
                .filter(|entry| entry.kind == KIND_FAILED)
                .map(|entry| {
                    let at = entry.failed_at_ms.unwrap_or(0);
                    line(entry, Some(format!("failed {}", super::when::clock(at))))
                }),
        );
    }
    if lines.is_empty() && report.unread.is_empty() {
        lines.push(
            if !report.held.is_empty() {
                "No single file is held back, but a profile has a problem or does not sync now:"
            } else if report.daemon_answered {
                "Every file can sync."
            } else {
                "No single file is held back."
            }
            .to_string(),
        );
    }
    for held in &report.held {
        let parts = [held.state.as_deref().unwrap_or(""), held.reason.as_str()];
        let why = parts
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(": ");
        lines.push(match &held.profile_id {
            Some(id) => format!("[{id}] {why}"),
            None => why,
        });
    }
    if report.truncated {
        lines.push(format!("The list stops at {} files.", report.entries.len()));
    }
    for unread in &report.unread {
        lines.push(format!(
            "Profile {} could not be read: {}",
            unread.profile_id, unread.reason
        ));
    }
    if !report.daemon_answered {
        lines.push(WITH_NO_DAEMON.to_string());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Duration;
    use tempfile::TempDir;
    use vapor_daemon::event_intents::PendingIntentKind;
    use vapor_daemon::retry::RetryFailureKind;
    use vapor_ipc::{ProfileStatus, StateReason};

    fn at(ms: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(ms)
    }

    fn config_with(profiles: serde_json::Value) -> VaporConfig {
        VaporConfig {
            profiles: serde_json::from_value(profiles).expect("profiles"),
            ..VaporConfig::default()
        }
    }

    /// The path of a profile's database in a test: under `root`.
    fn database_under(root: &Path, id: &str) -> PathBuf {
        root.join(id).join("vapor.sqlite")
    }

    /// A database at `path` with one file that failed for good.
    fn one_failed(path: &Path, file: &str) {
        let mut db = DurableStateDb::open(path).expect("open");
        db.enqueue_intent(&PathBuf::from(file), PendingIntentKind::Upload, at(0))
            .expect("enqueue");
        let leased = db.lease_next_ready(at(1_000)).expect("lease").expect("due");
        db.finalize_leased_failure(
            leased.id,
            RetryFailureKind::Permanent,
            "the cloud refused the name",
            at(1_000),
        )
        .expect("finalize");
    }

    #[test]
    fn the_list_names_the_files_of_each_enabled_profile_with_both_counts() {
        let temp = TempDir::new().expect("temp dir");
        let config = config_with(serde_json::json!([
            { "id": "home", "localRoot": "/h", "cloudRoot": "/c1" },
            { "id": "work", "localRoot": "/w", "cloudRoot": "/c2" },
            { "id": "off", "localRoot": "/o", "cloudRoot": "/c3", "enabled": false },
            { "id": "new", "localRoot": "/n", "cloudRoot": "/c4" },
        ]));
        one_failed(&database_under(temp.path(), "home"), "/h/a.txt");
        one_failed(&database_under(temp.path(), "work"), "/w/b.txt");
        one_failed(&database_under(temp.path(), "off"), "/o/c.txt");

        let report = list_in(&config, None, LIST_LIMIT, None, |id| {
            database_under(temp.path(), id)
        })
        .expect("list");
        let listed: Vec<(&str, &str)> = report
            .entries
            .iter()
            .map(|entry| (entry.profile_id.as_str(), entry.kind))
            .collect();
        assert_eq!(listed, [("home", KIND_FAILED), ("work", KIND_FAILED)]);
        assert_eq!(
            (report.blocked, report.failed, report.truncated),
            (0, 2, false)
        );
        assert_eq!(report.entries[0].failed_at_ms, Some(1_000));
        assert_eq!(report.entries[0].next_attempt_ms, None);
        assert_eq!(report.entries[0].action, "upload");

        // One profile by its id, also a disabled one.
        let off = list_in(&config, Some("off"), LIST_LIMIT, None, |id| {
            database_under(temp.path(), id)
        })
        .expect("list");
        assert_eq!(off.entries.len(), 1);
        assert_eq!(off.entries[0].path, PathBuf::from("/o/c.txt"));
        assert!(
            list_in(&config, Some("typo"), LIST_LIMIT, None, |id| {
                database_under(temp.path(), id)
            })
            .is_err()
        );

        // The limit cuts the list and keeps the counts.
        let cut =
            list_in(&config, None, 1, None, |id| database_under(temp.path(), id)).expect("list");
        assert_eq!((cut.entries.len(), cut.failed, cut.truncated), (1, 2, true));
    }

    #[test]
    fn a_state_that_cannot_be_read_is_named_and_not_counted() {
        let temp = TempDir::new().expect("temp dir");
        let config = config_with(serde_json::json!([
            { "id": "home", "localRoot": "/h", "cloudRoot": "/c1" },
        ]));
        let path = database_under(temp.path(), "home");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        std::fs::write(&path, b"not a database").expect("write");

        let report = list_in(&config, None, LIST_LIMIT, None, |id| {
            database_under(temp.path(), id)
        })
        .expect("list");
        assert!(report.entries.is_empty());
        assert_eq!(report.unread.len(), 1);
        assert_eq!(report.unread[0].profile_id, "home");
        assert!(render(&report).contains("Profile home could not be read"));
        assert_eq!(std::fs::read(&path).expect("read"), b"not a database");
    }

    /// A folder whose ignore file Vapor cannot read waits for the user.
    /// The row in the queue has a time, and it is no time of a try.
    #[test]
    fn work_that_waits_for_a_repair_has_no_time_of_a_next_try() {
        let temp = TempDir::new().expect("temp dir");
        let config = config_with(serde_json::json!([
            { "id": "home", "localRoot": "/h", "cloudRoot": "/c1" },
        ]));
        let reason = "cannot read the ignore file /h/top/.gitignore: permission denied; \
                      its folder syncs when Vapor can read it";
        let mut db = DurableStateDb::open(database_under(temp.path(), "home")).expect("open");
        db.queue_walk_that_waits(Path::new("/h/top"), reason, at(900_000))
            .expect("queue");
        drop(db);

        let report = list_in(&config, None, LIST_LIMIT, None, |id| {
            database_under(temp.path(), id)
        })
        .expect("list");
        assert_eq!((report.blocked, report.entries.len()), (1, 1));
        // The database writes a path with the separators of the OS.
        assert_eq!(report.entries[0].path, Path::new("/h/top"));
        assert_eq!(report.entries[0].next_attempt_ms, None);
        let json = serde_json::to_value(&report.entries[0]).expect("json");
        assert!(json.get("nextAttemptMs").is_none(), "{json}");
        let text = render(&report);
        assert!(
            text.contains(&format!(
                "1 file(s) cannot sync for now:\n  {} (reconcile): {reason}\n",
                report.entries[0].path.display()
            )),
            "{text}"
        );
    }

    const HOME: &str = "home";
    const EVERY_FILE: &str = "Every file can sync.";
    const NO_SINGLE_FILE: &str =
        "No single file is held back, but a profile has a problem or does not sync now:";

    fn two_profiles_and_one_that_is_off() -> VaporConfig {
        config_with(serde_json::json!([
            { "id": HOME, "localRoot": "/h", "cloudRoot": "/c1" },
            { "id": "work", "localRoot": "/w", "cloudRoot": "/c2" },
            { "id": "off", "localRoot": "/o", "cloudRoot": "/c3", "enabled": false },
        ]))
    }

    fn state(state: &str, reason: &str) -> StateReason {
        StateReason {
            state: state.to_string(),
            reason: reason.to_string(),
        }
    }

    /// A status of the profile `work`, which runs, and of `home`. The
    /// run state at the top is the one of `home`, as the daemon gives it.
    fn status_with(home: Option<ProfileStatus>) -> StatusResponse {
        let work = ProfileStatus {
            id: "work".to_string(),
            run: state(run_state::RUNNING, "watching /w"),
            cloud_unreachable: Some(false),
            unread_rules: Some(0),
            ..ProfileStatus::default()
        };
        StatusResponse {
            run: home
                .as_ref()
                .map_or_else(|| work.run.clone(), |home| home.run.clone()),
            profiles: home.into_iter().chain([work]).collect(),
            ..StatusResponse::default()
        }
    }

    fn home(run: StateReason) -> ProfileStatus {
        ProfileStatus {
            id: HOME.to_string(),
            run,
            throttle: Some(state(throttle_state::LIGHT, "on battery")),
            cloud_unreachable: Some(false),
            unread_rules: Some(0),
            ..ProfileStatus::default()
        }
    }

    /// Whatever stops a whole profile is no file, so the list of files is
    /// empty and says nothing about it.
    #[test]
    fn every_file_can_sync_is_said_only_while_every_listed_profile_syncs() {
        let temp = TempDir::new().expect("temp dir");
        let config = two_profiles_and_one_that_is_off();
        let text = |profile: Option<&str>, status: &StatusResponse| {
            render(
                &list_in(&config, profile, LIST_LIMIT, Some(status), |id| {
                    database_under(temp.path(), id)
                })
                .expect("list"),
            )
        };
        let running = || state(run_state::RUNNING, "watching /h");
        assert_eq!(text(None, &status_with(Some(home(running())))), EVERY_FILE);

        let away = "watching /h; the cloud cannot be reached now";
        for (row, why) in [
            (
                home(state(run_state::ERROR, "cannot read the ignore file")),
                "error: cannot read the ignore file",
            ),
            (
                home(state(run_state::ERROR, "downloads wait: no room")),
                "error: downloads wait: no room",
            ),
            (
                home(state(run_state::PAUSED, "user paused")),
                "paused: user paused",
            ),
            (home(state(run_state::STARTING, "")), "starting"),
            (
                ProfileStatus {
                    cloud_unreachable: Some(true),
                    ..home(state(run_state::RUNNING, away))
                },
                "cloud-unreachable: watching /h; the cloud cannot be reached now",
            ),
            (
                ProfileStatus {
                    throttle: Some(state(throttle_state::SUSPENDED, "critical heat")),
                    ..home(running())
                },
                "suspended: critical heat",
            ),
        ] {
            let status = status_with(Some(row));
            assert_eq!(
                text(None, &status),
                format!("{NO_SINGLE_FILE}\n[{HOME}] {why}")
            );
            assert_eq!(
                text(Some("work"), &status),
                EVERY_FILE,
                "the list is of the other profile"
            );
        }

        // With no daemon nobody knows it, and a daemon of an older build
        // does not say whether the cloud is away.
        let nobody_knows = format!("No single file is held back.\n{WITH_NO_DAEMON}");
        let alone = list_in(&config, None, LIST_LIMIT, None, |id| {
            database_under(temp.path(), id)
        })
        .expect("list");
        assert_eq!(render(&alone), nobody_knows);
        let older = |run| ProfileStatus {
            cloud_unreachable: None,
            unread_rules: None,
            ..home(run)
        };
        let status = status_with(Some(older(running())));
        assert_eq!(text(None, &status), nobody_knows);
        assert_eq!(text(Some("work"), &status), EVERY_FILE);
        // What it does say is no riddle.
        let status = status_with(Some(older(state(run_state::ERROR, "a root is missing"))));
        assert_eq!(
            text(None, &status),
            format!("{NO_SINGLE_FILE}\n[{HOME}] error: a root is missing")
        );
        // Right after a start the ignore files are not read yet, and the
        // one at the top can hold the profile.
        let starts = status_with(Some(ProfileStatus {
            unread_rules: None,
            ..home(running())
        }));
        assert_eq!(text(None, &starts), nobody_knows);
    }

    /// An entry of `vapor.json` that the daemon skips has no row, and
    /// neither has any profile while none runs.
    #[test]
    fn what_the_status_says_of_no_single_profile_is_in_the_list_too() {
        let temp = TempDir::new().expect("temp dir");
        let config = two_profiles_and_one_that_is_off();
        let text = |config: &VaporConfig, profile: Option<&str>, status: &StatusResponse| {
            render(
                &list_in(config, profile, LIST_LIMIT, Some(status), |id| {
                    database_under(temp.path(), id)
                })
                .expect("list"),
            )
        };
        let skipped = "profile 3 does not sync: an id has small letters only";
        let mut status = status_with(Some(home(state(run_state::RUNNING, "watching /h"))));
        status.run = state(run_state::ERROR, skipped);
        assert_eq!(
            text(&config, None, &status),
            format!("{NO_SINGLE_FILE}\nerror: {skipped}")
        );
        assert_eq!(
            text(&config, Some(HOME), &status),
            EVERY_FILE,
            "the other entry is not in the list of this profile"
        );

        // Next to a profile in error the daemon gives both reasons as one.
        let missing = "a root is missing";
        let mut status = status_with(Some(home(state(run_state::ERROR, missing))));
        status.run = state(run_state::ERROR, &format!("{missing}; {skipped}"));
        assert_eq!(
            text(&config, None, &status),
            format!("{NO_SINGLE_FILE}\n[{HOME}] error: {missing}\nerror: {skipped}")
        );

        // A profile that should run and has no row: the reason is at the
        // top.
        let removal = "the removal of profile `home` is not over yet";
        let mut status = status_with(None);
        status.run = state(run_state::ERROR, removal);
        for profile in [None, Some(HOME)] {
            assert_eq!(
                text(&config, profile, &status),
                format!(
                    "{NO_SINGLE_FILE}\n[{HOME}] Vapor does not run this profile\nerror: {removal}"
                )
            );
        }
        assert_eq!(
            text(&config, Some("off"), &status),
            format!("{NO_SINGLE_FILE}\n[off] the profile is switched off")
        );

        let none = StatusResponse {
            run: state(run_state::UNCONFIGURED, "every profile is disabled (off)"),
            ..StatusResponse::default()
        };
        let every_one_off = config_with(serde_json::json!([
            { "id": "off", "localRoot": "/o", "cloudRoot": "/c3", "enabled": false },
        ]));
        assert_eq!(
            text(&every_one_off, None, &none),
            format!("{NO_SINGLE_FILE}\nunconfigured: every profile is disabled (off)")
        );
    }

    /// The list of the files does not hide that the whole profile waits.
    #[test]
    fn a_profile_that_is_held_is_named_next_to_its_files() {
        let temp = TempDir::new().expect("temp dir");
        one_failed(&database_under(temp.path(), HOME), "/h/a.txt");
        let status = status_with(Some(home(state(run_state::ERROR, "a root is missing"))));
        let report = list_in(
            &two_profiles_and_one_that_is_off(),
            None,
            LIST_LIMIT,
            Some(&status),
            |id| database_under(temp.path(), id),
        )
        .expect("list");
        let text = render(&report);
        assert!(
            text.starts_with("1 file(s) failed.")
                && text.ends_with("\n[home] error: a root is missing"),
            "{text}"
        );
    }

    /// A surface tells "nobody knows" and "nothing" apart by the fields
    /// that are there.
    #[test]
    fn a_field_with_nothing_to_say_is_not_in_the_json() {
        let json = |held: Vec<HeldProfile>| {
            serde_json::to_value(BlockedReport {
                daemon_answered: true,
                held,
                ..BlockedReport::default()
            })
            .expect("json")
        };
        assert!(json(Vec::new()).get("held").is_none());
        let not_run = json(vec![HeldProfile {
            profile_id: Some("off".to_string()),
            state: None,
            reason: "the profile is switched off".to_string(),
        }]);
        assert_eq!(
            not_run["held"],
            serde_json::json!([{ "profileId": "off", "reason": "the profile is switched off" }])
        );
        let at_the_top = json(vec![HeldProfile {
            profile_id: None,
            state: Some("error".to_string()),
            reason: "profile 2 does not sync".to_string(),
        }]);
        assert_eq!(
            at_the_top["held"],
            serde_json::json!([{ "state": "error", "reason": "profile 2 does not sync" }])
        );
    }

    #[test]
    fn the_json_shape_is_stable() {
        let report = BlockedReport {
            entries: vec![
                CannotSyncEntry {
                    id: 7,
                    profile_id: "default".to_string(),
                    kind: KIND_BLOCKED,
                    path: PathBuf::from("/r/locked.txt"),
                    action: "upload",
                    reason: "cannot stat local file: Permission denied".to_string(),
                    attempts: 5,
                    next_attempt_ms: Some(1_795_364_849_500),
                    failed_at_ms: None,
                },
                CannotSyncEntry {
                    id: 3,
                    profile_id: "default".to_string(),
                    kind: KIND_FAILED,
                    path: PathBuf::from("/r/bad.txt"),
                    action: "download",
                    reason: "the cloud refused the name".to_string(),
                    attempts: 1,
                    next_attempt_ms: None,
                    failed_at_ms: Some(1_795_364_000_000),
                },
            ],
            blocked: 1,
            failed: 1,
            truncated: false,
            unread: vec![UnreadProfile {
                profile_id: "work".to_string(),
                reason: "database is locked".to_string(),
            }],
            daemon_answered: true,
            held: vec![HeldProfile {
                profile_id: Some("photos".to_string()),
                state: Some("error".to_string()),
                reason: "local root /p is missing".to_string(),
            }],
        };
        assert_eq!(
            serde_json::to_string(&report).expect("serialize"),
            concat!(
                r#"{"entries":[{"id":7,"profileId":"default","kind":"blocked","path":"/r/locked.txt","#,
                r#""action":"upload","reason":"cannot stat local file: Permission denied","attempts":5,"#,
                r#""nextAttemptMs":1795364849500},"#,
                r#"{"id":3,"profileId":"default","kind":"failed","path":"/r/bad.txt","action":"download","#,
                r#""reason":"the cloud refused the name","attempts":1,"failedAtMs":1795364000000}],"#,
                r#""blocked":1,"failed":1,"truncated":false,"#,
                r#""unread":[{"profileId":"work","reason":"database is locked"}],"#,
                r#""daemonAnswered":true,"#,
                r#""held":[{"profileId":"photos","state":"error","reason":"local root /p is missing"}]}"#
            )
        );
    }
}
