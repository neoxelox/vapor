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
//! What holds a whole profile (a folder that is missing, a full disk, a
//! question) is no file, and only the status of the daemon has it.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use vapor_daemon::profiles::resolve_profiles;
use vapor_daemon::state_db::{CannotSync, DurableStateDb};
use vapor_ipc::StatusResponse;
use vapor_shared::config::VaporConfig;
use vapor_shared::constants::run_state;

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

/// A profile that is not `running`, so that every file can sync is not
/// true of it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldProfile {
    pub profile_id: String,
    /// The run state, as `vapor status` gives it. Absent for a profile
    /// that the daemon does not run.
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
    /// Whether the daemon answered. With no answer, nothing says whether
    /// a whole profile is held.
    pub daemon_answered: bool,
    /// The profiles that are not `running`.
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
        daemon_answered: daemon.is_some(),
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
    report.truncated = (report.entries.len() as u64) < report.blocked + report.failed;
    Ok(report)
}

/// Why the profile `id` is not `running`, if it is not.
fn held(id: &str, enabled: bool, status: &StatusResponse) -> Option<HeldProfile> {
    let row = status.profiles.iter().find(|row| row.id == id);
    let (state, reason) = match row {
        Some(row) if row.run.state == run_state::RUNNING => return None,
        Some(row) => (Some(row.run.state.clone()), row.run.reason.as_str()),
        None if enabled => (None, "Vapor does not run this profile"),
        None => (None, "the profile is switched off"),
    };
    Some(HeldProfile {
        profile_id: id.to_string(),
        state,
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

/// What the list says when no daemon answers.
pub const WITH_NO_DAEMON: &str =
    "Vapor did not answer, so this list does not say whether a whole profile is held.";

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
            report.blocked,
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
            report.failed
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
                "No single file is held back, but a whole profile is:"
            } else if report.daemon_answered {
                "Every file can sync."
            } else {
                "No single file is held back."
            }
            .to_string(),
        );
    }
    for held in &report.held {
        lines.push(match &held.state {
            Some(state) if held.reason.is_empty() => {
                format!("[{}] Run state: {state}", held.profile_id)
            }
            Some(state) => format!("[{}] Run state: {state} ({})", held.profile_id, held.reason),
            None => format!("[{}] {}", held.profile_id, held.reason),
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

    /// Whatever holds a whole profile is no file, so the list of files is
    /// empty and says nothing about it.
    #[test]
    fn every_file_can_sync_is_said_only_while_every_listed_profile_runs() {
        let temp = TempDir::new().expect("temp dir");
        let config = config_with(serde_json::json!([
            { "id": "home", "localRoot": "/h", "cloudRoot": "/c1" },
            { "id": "work", "localRoot": "/w", "cloudRoot": "/c2" },
            { "id": "off", "localRoot": "/o", "cloudRoot": "/c3", "enabled": false },
        ]));
        let text = |profile: Option<&str>, home: Option<(&str, &str)>| {
            let row = |id: &str, state: &str, reason: &str| ProfileStatus {
                id: id.to_string(),
                run: StateReason {
                    state: state.to_string(),
                    reason: reason.to_string(),
                },
                ..ProfileStatus::default()
            };
            let mut profiles = vec![row("work", run_state::RUNNING, "watching /w")];
            profiles.extend(home.map(|(state, reason)| row("home", state, reason)));
            let status = StatusResponse {
                profiles,
                ..StatusResponse::default()
            };
            render(
                &list_in(&config, profile, LIST_LIMIT, Some(&status), |id| {
                    database_under(temp.path(), id)
                })
                .expect("list"),
            )
        };

        assert_eq!(
            text(None, Some((run_state::RUNNING, "watching /h"))),
            "Every file can sync."
        );
        for (state, reason) in [
            (
                run_state::ERROR,
                "cannot read the ignore file /h/.gitignore",
            ),
            (run_state::ERROR, "downloads wait: the disk is full"),
            (run_state::PAUSED, "paused by the user"),
            (run_state::STARTING, "checking the cloud folder /c1"),
        ] {
            assert_eq!(
                text(None, Some((state, reason))),
                format!(
                    "No single file is held back, but a whole profile is:\n\
                     [home] Run state: {state} ({reason})"
                )
            );
            assert_eq!(
                text(Some("work"), Some((state, reason))),
                "Every file can sync.",
                "the list is of the other profile"
            );
        }
        assert!(text(None, None).ends_with("[home] Vapor does not run this profile"));
        assert!(text(Some("off"), None).ends_with("[off] the profile is switched off"));

        // With no daemon nobody knows it.
        let alone = list_in(&config, None, LIST_LIMIT, None, |id| {
            database_under(temp.path(), id)
        })
        .expect("list");
        assert_eq!(
            render(&alone),
            format!("No single file is held back.\n{WITH_NO_DAEMON}")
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
                profile_id: "photos".to_string(),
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
