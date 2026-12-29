//! `vapor ignored`: what does not sync on this device, and why. An
//! entry is out of sync by an ignore rule, or because it is a folder on
//! another volume than its sync folder: a disk mounted inside it.
//!
//! The default rules name things that are safe to skip for most people
//! (`node_modules/`, `build/`, `*.log`). A folder of the user's own can
//! have one of those names, and then nothing under it syncs. This list
//! is how the user finds out. The walk reads the local roots only, so
//! it works with or without a running daemon, and it finds each disk
//! inside a local root as it is now. A disk mounted inside a cloud
//! folder is seen by the daemon only: the list names those that the
//! daemon names in its status.

use std::fs::Metadata;
use std::path::{Path, PathBuf};

use serde::Serialize;
use vapor_daemon::path_filter::{EventPathFilter, EventPathFilterOptions, UnknownRules};
use vapor_daemon::profiles::resolve_profiles;
use vapor_daemon::volumes::VolumeBoundary;
use vapor_ipc::StatusResponse;
use vapor_shared::config::VaporConfig;
use vapor_shared::constants::conflict::UNKNOWN_ORIGINAL_RULE;

/// The most entries one answer lists.
pub const LIST_LIMIT: usize = 5_000;

/// The cause of an entry that an ignore rule keeps out of sync.
pub const CAUSE_RULE: &str = "rule";
/// The cause of a folder on another volume than its sync folder.
pub const CAUSE_OTHER_VOLUME: &str = "other-volume";

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IgnoredEntry {
    pub profile_id: String,
    pub path: PathBuf,
    /// `file` or `folder`. A folder stands for everything under it.
    pub kind: &'static str,
    /// Why the entry does not sync: [`CAUSE_RULE`] or
    /// [`CAUSE_OTHER_VOLUME`].
    pub cause: &'static str,
    /// The rule as it is written (`build/`, `*.log`), for the cause
    /// [`CAUSE_RULE`] only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IgnoredReport {
    pub entries: Vec<IgnoredEntry>,
    /// True when the list stopped at its limit.
    pub truncated: bool,
    /// Whether the daemon answered. With no answer, the folders on
    /// another volume inside a cloud folder are not in the list.
    pub daemon_answered: bool,
    /// Per profile, when the daemon counts more folders on another
    /// volume than the list names: the profile, the count of the
    /// daemon, and how many the list names. The daemon log names each
    /// one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub other_volume_not_listed: Vec<NotListed>,
    /// Each ignore file that could not be read, and each folder that
    /// could not be listed for its ignore files. What their rules hide
    /// is not in the list, and nothing in the folder syncs until they
    /// can be read.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unread_rules: Vec<UnreadRules>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnreadRules {
    pub profile_id: String,
    /// The ignore file, or the folder.
    pub path: PathBuf,
    /// What `path` is: `file` for an ignore file, `folder` for a folder
    /// that could not be listed.
    pub kind: &'static str,
    /// What stopped the read, with no path: `permission denied`.
    pub error: String,
    /// The whole sentence: what, why, and what ends the wait.
    pub reason: String,
}

impl UnreadRules {
    fn new(profile_id: &str, unknown: &UnknownRules) -> Self {
        Self {
            profile_id: profile_id.to_string(),
            path: unknown.path().to_path_buf(),
            kind: if unknown.ignore_file.is_some() {
                "file"
            } else {
                "folder"
            },
            error: unknown.cause.clone(),
            reason: unknown.reason(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotListed {
    pub profile_id: String,
    pub counted: u64,
    pub listed: u64,
}

/// The entries of `profile`, or of every profile, up to `limit`.
/// `daemon` is the status of the running daemon, when it answered: the
/// folders on another volume that it names are added.
pub fn list_ignored(
    config: &VaporConfig,
    profile: Option<&str>,
    limit: usize,
    daemon: Option<&StatusResponse>,
) -> Result<IgnoredReport, String> {
    list_with(config, profile, limit, daemon, |root| {
        let boundary = VolumeBoundary::new(root);
        move |path: &Path, metadata: &Metadata| boundary.look().entry_is_outside(path, metadata)
    })
}

/// [`list_ignored`], with the test of another volume made for each root
/// by `outside_of`.
fn list_with<F>(
    config: &VaporConfig,
    profile: Option<&str>,
    limit: usize,
    daemon: Option<&StatusResponse>,
    outside_of: impl Fn(&Path) -> F,
) -> Result<IgnoredReport, String>
where
    F: Fn(&Path, &Metadata) -> bool,
{
    let profiles = resolve_profiles(config);
    if let Some(wanted) = profile
        && !profiles.iter().any(|candidate| candidate.id == wanted)
    {
        return Err(format!("no profile '{wanted}'"));
    }
    let options = EventPathFilterOptions::from_config(config);
    let mut report = IgnoredReport {
        entries: Vec::new(),
        truncated: false,
        daemon_answered: daemon.is_some(),
        other_volume_not_listed: Vec::new(),
        unread_rules: Vec::new(),
    };
    for candidate in profiles
        .iter()
        .filter(|candidate| profile.is_none_or(|wanted| candidate.id == wanted))
    {
        // The spelling of the daemon, which names the folders under
        // the root with no link on the way.
        let Some(root) = candidate
            .scope
            .local_root
            .as_deref()
            .and_then(|root| vapor_shared::paths::canonicalize(root).ok())
        else {
            continue;
        };
        if !root.is_dir() {
            continue;
        }
        let filter = EventPathFilter::for_watch_root(&root, &options);
        report.unread_rules.extend(
            filter
                .unknown_rules()
                .map(|unknown| UnreadRules::new(&candidate.id, unknown)),
        );
        collect(
            &filter,
            &outside_of(&root),
            &candidate.id,
            &root,
            limit,
            &mut report,
        );
        let Some(status) =
            daemon.and_then(|status| status.profiles.iter().find(|row| row.id == candidate.id))
        else {
            continue;
        };
        // The walk found the folders of this device as they are now,
        // so the daemon gives the ones of the cloud side only: those
        // it names by their path in the cloud folder.
        for path in status
            .other_volume_folders
            .iter()
            .map(PathBuf::from)
            .filter(|path| path.starts_with(&candidate.scope.cloud_root))
        {
            if report.entries.len() >= limit {
                report.truncated = true;
                break;
            }
            report.entries.push(IgnoredEntry {
                profile_id: candidate.id.clone(),
                path,
                kind: "folder",
                cause: CAUSE_OTHER_VOLUME,
                rule: None,
            });
        }
        let listed = report
            .entries
            .iter()
            .filter(|entry| entry.profile_id == candidate.id && entry.cause == CAUSE_OTHER_VOLUME)
            .count() as u64;
        if let Some(counted) = status.other_volume_folder_count
            && counted > listed
        {
            report.other_volume_not_listed.push(NotListed {
                profile_id: candidate.id.clone(),
                counted,
                listed,
            });
        }
    }
    report.entries.sort_by(|a, b| {
        a.profile_id
            .cmp(&b.profile_id)
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(report)
}

fn collect(
    filter: &EventPathFilter,
    outside: &impl Fn(&Path, &Metadata) -> bool,
    profile_id: &str,
    root: &Path,
    limit: usize,
    report: &mut IgnoredReport,
) {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            // It left while the walk ran.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                // The filter names it already when it looks for ignore
                // files there.
                let unread = UnreadRules::new(
                    profile_id,
                    &UnknownRules::refused_listing(&directory, &error),
                );
                if !report.unread_rules.contains(&unread) {
                    report.unread_rules.push(unread);
                }
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // A link counts as what it is, never as its target.
            let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
            // The rules first, as the daemon judges an entry.
            let (cause, rule) = if let Some(rule) = filter.ignored_by_rule(&path, is_folder) {
                (CAUSE_RULE, Some(rule.to_string()))
            } else if is_folder
                && entry
                    .metadata()
                    .is_ok_and(|metadata| outside(&path, &metadata))
            {
                (CAUSE_OTHER_VOLUME, None)
            } else {
                if is_folder && !filter.should_ignore_kind(&path, true) {
                    pending.push(path);
                }
                continue;
            };
            if report.entries.len() >= limit {
                report.truncated = true;
                return;
            }
            report.entries.push(IgnoredEntry {
                profile_id: profile_id.to_string(),
                path,
                kind: if is_folder { "folder" } else { "file" },
                cause,
                rule,
            });
        }
    }
}

/// What the list says when no daemon answers.
pub const WITH_NO_DAEMON: &str = "Vapor did not answer, so this list leaves out the folders on another disk inside a cloud folder.";

pub fn render(report: &IgnoredReport) -> String {
    let mut lines: Vec<String> = report
        .entries
        .iter()
        .map(|entry| {
            let folder = if entry.kind == "folder" { "/" } else { "" };
            match &entry.rule {
                Some(rule) => format!(
                    "{}{folder} [{}] rule: {rule}",
                    entry.path.display(),
                    entry.profile_id
                ),
                None => format!(
                    "{}{folder} [{}] on another disk",
                    entry.path.display(),
                    entry.profile_id
                ),
            }
        })
        .collect();
    if report.entries.is_empty() && !report.unread_rules.is_empty() {
        lines.push(
            "No ignored file or folder was found, but Vapor does not know every rule:".to_string(),
        );
    } else if report.entries.is_empty() {
        lines.push("No file or folder on this device is ignored.".to_string());
    } else {
        lines.push(format!(
            "{}{} path(s) are not synced. A folder stands for everything under it.",
            vapor_shared::count_text(report.entries.len() as u64),
            if report.truncated { " or more" } else { "" }
        ));
    }
    if report.entries.iter().any(|entry| entry.cause == CAUSE_RULE) {
        lines.push(
            "Change the rules in a .vaporignore file or with preIgnoreRules and postIgnoreRules."
                .to_string(),
        );
    }
    if report
        .entries
        .iter()
        .any(|entry| entry.rule.as_deref() == Some(UNKNOWN_ORIGINAL_RULE))
    {
        lines.push(format!(
            "No rule brings back a file with the rule {UNKNOWN_ORIGINAL_RULE}. Give it another name, and it syncs."
        ));
    }
    if report
        .entries
        .iter()
        .any(|entry| entry.cause == CAUSE_OTHER_VOLUME)
    {
        lines.push(
            "A folder on another disk does not sync while the disk is mounted there.".to_string(),
        );
    }
    for gap in &report.other_volume_not_listed {
        lines.push(format!(
            "[{}] Vapor counts {} folder(s) on another disk and this list names {}; the daemon log names each one.",
            gap.profile_id, gap.counted, gap.listed
        ));
    }
    lines.extend(
        report
            .unread_rules
            .iter()
            .map(|unread| format!("[{}] Vapor {}", unread.profile_id, unread.reason)),
    );
    if !report.daemon_answered {
        lines.push(WITH_NO_DAEMON.to_string());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// The id of the first profile.
    const FIRST: &str = vapor_shared::constants::profile::DEFAULT_PROFILE_ID;

    fn config(root: &Path) -> VaporConfig {
        VaporConfig {
            local_root: Some(root.display().to_string()),
            cloud_root: Some("/tmp/vapor-test-cloud".to_string()),
            ..VaporConfig::default()
        }
    }

    fn seed(root: &Path, files: &[&str]) {
        for file in files {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            std::fs::write(path, b"x").expect("seed");
        }
    }

    /// Each entry as its path under `root`, its kind, and its rule or
    /// cause.
    fn listed(report: &IgnoredReport, root: &Path) -> Vec<(String, &'static str, String)> {
        report
            .entries
            .iter()
            .map(|entry| {
                let path = entry.path.strip_prefix(root).map_or_else(
                    |_| entry.path.display().to_string(),
                    |relative| {
                        relative
                            .components()
                            .map(|part| part.as_os_str().to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join("/")
                    },
                );
                let why = entry
                    .rule
                    .clone()
                    .unwrap_or_else(|| entry.cause.to_string());
                (path, entry.kind, why)
            })
            .collect()
    }

    #[test]
    fn the_list_names_each_hidden_entry_and_its_rule_and_never_looks_inside_one() {
        let temp = TempDir::new().expect("temp");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
        seed(
            &root,
            &[
                "notes/plan.txt",
                "notes/build",
                "build/huge/a.o",
                "build/huge/b.o",
                "photos/trip.log",
                ".vapor-tmp-upload",
            ],
        );

        let report = list_ignored(&config(&root), None, LIST_LIMIT, None).expect("list");
        assert_eq!(
            listed(&report, &root),
            vec![
                // The folder, one time: not the files under it.
                ("build".to_string(), "folder", "build/".to_string()),
                ("photos/trip.log".to_string(), "file", "*.log".to_string()),
            ],
            "a file named build syncs, and Vapor's own files are not listed"
        );
        assert!(!report.truncated);
        let text = render(&report);
        assert!(text.contains("2 path(s) are not synced"), "{text}");
        assert!(
            text.contains("Change the rules in a .vaporignore file"),
            "{text}"
        );

        let short = list_ignored(&config(&root), None, 1, None).expect("list");
        assert_eq!(short.entries.len(), 1);
        assert!(short.truncated);
        assert!(list_ignored(&config(&root), Some("other"), 10, None).is_err());
    }

    #[test]
    fn a_folder_on_another_disk_is_listed_once_with_its_cause_and_what_is_not_seen_is_said() {
        let temp = TempDir::new().expect("temp");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
        seed(
            &root,
            &[
                "disk/inside.log",
                "disk/deep/file.txt",
                "build/disk/a.o",
                "photos/trip.jpg",
            ],
        );
        let disk = root.join("disk");
        // Every folder named `disk` is on another volume here.
        let outside_of = |_: &Path| {
            |path: &Path, _: &Metadata| path.file_name().is_some_and(|name| name == "disk")
        };

        // With no daemon: the folder of this device, and nothing under
        // it; a folder that a rule hides stays the rule's.
        let alone = list_with(&config(&root), None, LIST_LIMIT, None, outside_of).expect("list");
        assert_eq!(
            listed(&alone, &root),
            vec![
                ("build".to_string(), "folder", "build/".to_string()),
                ("disk".to_string(), "folder", CAUSE_OTHER_VOLUME.to_string()),
            ]
        );
        let text = render(&alone);
        assert!(
            text.contains(&format!("{}/ [{}] on another disk", disk.display(), FIRST)),
            "{text}"
        );
        assert!(text.contains(WITH_NO_DAEMON), "{text}");

        // The daemon names the folder of this device, one whose disk
        // left since, one under a spelling of the local root that the
        // walk does not use, one on the cloud side, and counts four in
        // all. The walk answers for every name outside the cloud folder.
        let cloud_disk = "/tmp/vapor-test-cloud/archive".to_string();
        let status = StatusResponse {
            profiles: vec![vapor_ipc::ProfileStatus {
                id: FIRST.to_string(),
                other_volume_folder_count: Some(4),
                other_volume_folders: vec![
                    cloud_disk.clone(),
                    disk.display().to_string(),
                    root.join("photos").display().to_string(),
                    "/tmp/vapor-test-other-spelling/disk".to_string(),
                ],
                ..vapor_ipc::ProfileStatus::default()
            }],
            ..StatusResponse::default()
        };
        let report =
            list_with(&config(&root), None, LIST_LIMIT, Some(&status), outside_of).expect("list");
        let mut both = listed(&report, &root);
        both.sort();
        let mut expected = vec![
            ("build".to_string(), "folder", "build/".to_string()),
            ("disk".to_string(), "folder", CAUSE_OTHER_VOLUME.to_string()),
            (cloud_disk, "folder", CAUSE_OTHER_VOLUME.to_string()),
        ];
        expected.sort();
        assert_eq!(
            both, expected,
            "the folder that both name is listed once, and a disk that left is not listed"
        );
        assert_eq!(
            report.other_volume_not_listed,
            vec![NotListed {
                profile_id: FIRST.to_string(),
                counted: 4,
                listed: 2,
            }]
        );
        let text = render(&report);
        assert!(!text.contains(WITH_NO_DAEMON), "{text}");
        assert!(
            text.contains(&format!(
                "[{FIRST}] Vapor counts 4 folder(s) on another disk and this list names 2"
            )),
            "{text}"
        );
    }

    /// A root set through a link is walked in the spelling of the
    /// daemon, so a folder that both name is listed once.
    #[cfg(unix)]
    #[test]
    fn a_root_set_through_a_link_lists_a_disk_once() {
        let temp = TempDir::new().expect("temp");
        let base = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
        let root = base.join("real");
        seed(&root, &["disk/file.txt"]);
        let link = base.join("link");
        std::os::unix::fs::symlink(&root, &link).expect("link");
        let disk = root.join("disk");
        let status = StatusResponse {
            profiles: vec![vapor_ipc::ProfileStatus {
                id: "default".to_string(),
                other_volume_folder_count: Some(1),
                other_volume_folders: vec![disk.display().to_string()],
                ..vapor_ipc::ProfileStatus::default()
            }],
            ..StatusResponse::default()
        };
        let outside_of = |_: &Path| {
            |path: &Path, _: &Metadata| path.file_name().is_some_and(|name| name == "disk")
        };
        let report =
            list_with(&config(&link), None, LIST_LIMIT, Some(&status), outside_of).expect("list");
        assert_eq!(
            report
                .entries
                .iter()
                .map(|entry| entry.path.clone())
                .collect::<Vec<_>>(),
            vec![disk]
        );
        assert!(report.other_volume_not_listed.is_empty());
        let text = render(&report);
        assert!(
            !text.contains(".vaporignore"),
            "no rule keeps the folder out: {text}"
        );
    }

    /// The list says which rules it does not know, so it does not read
    /// as complete.
    #[cfg(unix)]
    #[test]
    fn an_ignore_file_that_cannot_be_read_is_named() {
        let temp = TempDir::new().expect("temp dir");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("root");
        seed(&root, &["app/secret.env", "build/out.o"]);
        let rules = root.join("app/.gitignore");
        std::os::unix::fs::symlink("gone", &rules).expect("a link to nothing");
        let report = list_ignored(&config(&root), None, LIST_LIMIT, None).expect("list");
        assert_eq!(listed(&report, &root).len(), 1, "{report:?}");
        assert_eq!(report.unread_rules.len(), 1);
        let unread = &report.unread_rules[0];
        assert_eq!(unread.path, rules);
        assert_eq!(
            (unread.kind, unread.error.as_str()),
            ("file", "it is a link to nothing")
        );
        let text = render(&report);
        assert!(
            text.contains(&format!(
                "[{FIRST}] Vapor cannot read the ignore file {}: it is a link to nothing;",
                rules.display()
            )),
            "{text}"
        );
    }

    /// A folder that cannot be listed is named also with both kinds of
    /// ignore file turned off, and one time when a kind is on. A list
    /// with no entry says that it is not the whole answer.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_listed_is_named_whatever_is_turned_on() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
        seed(&root, &["notes/plan.txt", "locked/page.txt"]);
        let locked = root.join("locked");
        let set_mode = |mode| {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode)).expect("mode");
        };
        set_mode(0o000);
        let refused = std::fs::read_dir(&locked).is_err();
        let reports = [true, false].map(|on| {
            let config = VaporConfig {
                use_gitignore: on,
                use_vaporignore: on,
                ..config(&root)
            };
            list_ignored(&config, None, LIST_LIMIT, None).expect("list")
        });
        set_mode(0o755);
        if !refused {
            // Permissions do not stop the user that runs the tests.
            return;
        }
        for report in reports {
            let named: Vec<(&Path, &str, &str)> = report
                .unread_rules
                .iter()
                .map(|unread| (unread.path.as_path(), unread.kind, unread.error.as_str()))
                .collect();
            assert_eq!(named, [(locked.as_path(), "folder", "permission denied")]);
            let text = render(&report);
            assert!(
                text.starts_with(&format!(
                    "No ignored file or folder was found, but Vapor does not know every rule:\n[{FIRST}] Vapor cannot list the folder "
                )),
                "{text}"
            );
        }
    }

    #[test]
    fn the_json_shape_is_stable() {
        let report = IgnoredReport {
            entries: vec![
                IgnoredEntry {
                    profile_id: "default".to_string(),
                    path: PathBuf::from("/r/build"),
                    kind: "folder",
                    cause: CAUSE_RULE,
                    rule: Some("build/".to_string()),
                },
                IgnoredEntry {
                    profile_id: "default".to_string(),
                    path: PathBuf::from("/r/disk"),
                    kind: "folder",
                    cause: CAUSE_OTHER_VOLUME,
                    rule: None,
                },
            ],
            truncated: false,
            daemon_answered: true,
            other_volume_not_listed: vec![NotListed {
                profile_id: "default".to_string(),
                counted: 12,
                listed: 10,
            }],
            unread_rules: vec![UnreadRules {
                profile_id: "default".to_string(),
                path: PathBuf::from("/r/app/.gitignore"),
                kind: "file",
                error: "permission denied".to_string(),
                reason: "cannot read it".to_string(),
            }],
        };
        assert_eq!(
            serde_json::to_string(&report).expect("serialize"),
            concat!(
                r#"{"entries":[{"profileId":"default","path":"/r/build","kind":"folder","cause":"rule","rule":"build/"},"#,
                r#"{"profileId":"default","path":"/r/disk","kind":"folder","cause":"other-volume"}],"#,
                r#""truncated":false,"daemonAnswered":true,"#,
                r#""otherVolumeNotListed":[{"profileId":"default","counted":12,"listed":10}],"#,
                r#""unreadRules":[{"profileId":"default","path":"/r/app/.gitignore","kind":"file","#,
                r#""error":"permission denied","reason":"cannot read it"}]}"#
            )
        );
    }
}
