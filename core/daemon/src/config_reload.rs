//! Live reload of `vapor.json`.
//!
//! The daemon composes its pipeline from the configuration once, at
//! start. Some settings can change under a running daemon without
//! recomposing anything: resource ceilings, idle boost, ignore toggles
//! and rules, the timeline length, and who counts as a user at the
//! device. Those are
//! `constants::config::LIVE_RELOAD_KEYS`, and the multi-profile runtime
//! applies them at the first tick after the file changed. So is
//! the profile set: a profile that joins is composed and one that
//! leaves ends, and a profile whose roots, provider, or sync direction
//! changed ends and is composed again. Only `deviceId` waits for a
//! restart, and status reports it as `restartRequired` until then.
//!
//! The poll is one `stat` per tick, before a profile does any work, so
//! no work of a tick runs under settings that the user changed before
//! it. An idle daemon ticks once a second. A file that does not parse is
//! reported and left alone: the daemon keeps the configuration it last
//! applied rather than dropping to defaults because of a typo. A file
//! that parses with some bad keys still applies its valid keys; a key
//! whose new value is invalid keeps its applied value, and an unknown
//! key is reported and ignored.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use vapor_shared::config::{VaporConfig, VaporConfigLoadResult, load_from};
use vapor_shared::constants;

use crate::logging;

/// What changed between the applied configuration and the file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigChange {
    /// Live keys whose values differ; the runtime applies them.
    pub live: Vec<&'static str>,
    /// Restart-required keys whose values differ.
    pub restart: Vec<&'static str>,
}

impl ConfigChange {
    pub fn is_empty(&self) -> bool {
        self.live.is_empty() && self.restart.is_empty()
    }
}

/// Compares two configurations key by key. Keys that neither the
/// daemon nor its budget read (`language`, `autoLaunch`) are not
/// reported: nothing in the daemon changes when they do.
pub fn diff(applied: &VaporConfig, fresh: &VaporConfig) -> ConfigChange {
    use constants::config as keys;
    let mut change = ConfigChange::default();
    let mut live = |differs: bool, key: &'static str| {
        if differs {
            change.live.push(key);
        }
    };
    live(
        applied.use_gitignore != fresh.use_gitignore,
        keys::KEY_USE_GITIGNORE,
    );
    live(
        applied.use_vaporignore != fresh.use_vaporignore,
        keys::KEY_USE_VAPORIGNORE,
    );
    live(
        applied.pre_ignore_rules != fresh.pre_ignore_rules,
        keys::KEY_PRE_IGNORE_RULES,
    );
    live(
        applied.post_ignore_rules != fresh.post_ignore_rules,
        keys::KEY_POST_IGNORE_RULES,
    );
    live(
        applied.timeline_limit != fresh.timeline_limit,
        keys::KEY_TIMELINE_LIMIT,
    );
    live(
        applied.resource_limits != fresh.resource_limits,
        keys::KEY_RESOURCE_LIMITS,
    );
    live(applied.idle_boost != fresh.idle_boost, keys::KEY_IDLE_BOOST);
    live(applied.trash != fresh.trash, keys::KEY_TRASH);
    live(
        applied.user_activity != fresh.user_activity,
        keys::KEY_USER_ACTIVITY,
    );
    live(applied.keep_awake != fresh.keep_awake, keys::KEY_KEEP_AWAKE);
    live(
        applied.fast_first_sync != fresh.fast_first_sync,
        keys::KEY_FAST_FIRST_SYNC,
    );
    live(applied.local_root != fresh.local_root, keys::KEY_LOCAL_ROOT);
    live(applied.cloud_root != fresh.cloud_root, keys::KEY_CLOUD_ROOT);
    live(applied.provider != fresh.provider, keys::KEY_PROVIDER);
    live(applied.sync_mode != fresh.sync_mode, keys::KEY_SYNC_MODE);
    live(applied.profiles != fresh.profiles, keys::KEY_PROFILES);
    change
}

/// Watches one configuration file and yields the changes the runtime
/// has not applied yet.
pub struct ConfigReloader {
    path: PathBuf,
    applied: VaporConfig,
    /// The `deviceId` the daemon started with; it names conflict copies
    /// and op-ids, so a new one waits for a restart.
    started_device_id: Option<String>,
    read: Arc<ReadVersion>,
    /// The file that a poll found gone or empty, and when one first did,
    /// while none acted on it yet.
    gone_since: Option<(FileStamp, Instant)>,
    /// The last poll read the file in the middle of a save.
    is_being_saved: bool,
}

/// The modification time and the length of a file, or `None` when
/// there is no file.
pub type FileStamp = Option<(SystemTime, u64)>;

/// The version of the configuration file that the daemon read last. The
/// runtime of each profile shares it.
#[derive(Debug)]
pub struct ReadVersion {
    path: PathBuf,
    stamp: Mutex<FileStamp>,
}

impl ReadVersion {
    /// Whether the file is still the one that the daemon read. One
    /// `stat`.
    pub fn is_current(&self) -> bool {
        file_stamp(&self.path) == *self.stamp()
    }

    fn stamp(&self) -> MutexGuard<'_, FileStamp> {
        self.stamp.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ConfigReloader {
    /// `loaded` is the stamp of the file taken before `applied` was read
    /// from it. A write or a removal since then changes the stamp, and
    /// the first poll acts on it.
    pub fn new(path: &Path, applied: VaporConfig, loaded: FileStamp) -> Self {
        Self {
            path: path.to_path_buf(),
            read: Arc::new(ReadVersion {
                path: path.to_path_buf(),
                stamp: Mutex::new(loaded),
            }),
            started_device_id: vapor_shared::device_id::persisted(path),
            applied,
            gone_since: None,
            is_being_saved: false,
        }
    }

    pub fn applied(&self) -> &VaporConfig {
        &self.applied
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the last poll found the file gone, empty, or in the middle
    /// of a save, and left it for a later one.
    pub fn waits_for_the_file(&self) -> bool {
        self.is_being_saved || self.gone_since.is_some()
    }

    pub fn read_version(&self) -> Arc<ReadVersion> {
        self.read.clone()
    }

    /// Returns the change and the freshly loaded configuration when the
    /// file changed since the last poll and parses. One `stat`, and one
    /// more for a file that changed.
    pub fn poll(&mut self, now: Instant) -> Option<(ConfigChange, VaporConfig)> {
        self.poll_with(now, load_from)
    }

    /// [`Self::poll`] with the read of the file.
    fn poll_with(
        &mut self,
        now: Instant,
        read: impl FnOnce(&Path) -> VaporConfigLoadResult,
    ) -> Option<(ConfigChange, VaporConfig)> {
        let stamp = file_stamp(&self.path);
        if stamp == *self.read.stamp() {
            self.gone_since = None;
            self.is_being_saved = false;
            return None;
        }
        let loaded = read(&self.path);
        // A writer can change the file after the look above. What was read is
        // then neither of the two files, or a part of one. It counts for
        // nothing, and the next poll reads the file again.
        self.is_being_saved = file_stamp(&self.path) != stamp;
        if self.is_being_saved {
            self.gone_since = None;
            return None;
        }
        // A file that is gone or empty names no profile, and the daemon
        // then ends every profile that runs. A writer that truncates
        // the file and then writes it shows the same for a moment, so
        // this state counts only when it lasts. The text says that it is
        // empty, and not the length: a coarse file time can hide a
        // truncation from both looks. Two ticks can be a few milliseconds
        // apart, so the clock says how long it lasted. An idle daemon has
        // a second between two ticks, and the file can have had a text in
        // that time. So it has to be the same empty file.
        if loaded.empty || loaded.missing {
            let since = match self.gone_since {
                Some((seen, since)) if seen == stamp => since,
                _ => now,
            };
            self.gone_since = Some((stamp, since));
            let wait = Duration::from_millis(constants::engine::CONFIG_GONE_WAIT_MILLIS);
            if now.saturating_duration_since(since) < wait {
                return None;
            }
        }
        self.gone_since = None;
        *self.read.stamp() = stamp;
        if loaded.unreadable {
            logging::warning(
                "Configuration file changed but does not parse; keeping the applied configuration",
                &[
                    ("path", self.path.display().to_string()),
                    ("issue", loaded.load_issue.unwrap_or_default()),
                ],
            );
            return None;
        }
        if let Some(issue) = &loaded.load_issue {
            logging::warning(
                "Configuration file has keys Vapor cannot use; applying the rest and keeping the applied value of each invalid key",
                &[
                    ("path", self.path.display().to_string()),
                    ("issue", issue.clone()),
                ],
            );
        }
        let mut fresh = loaded.config;
        for key in &loaded.invalid_keys {
            fresh.take_key_from(&self.applied, key);
        }
        let mut change = diff(&self.applied, &fresh);
        if loaded.device_id != self.started_device_id {
            change.restart.push(constants::config::KEY_DEVICE_ID);
        }
        if change.is_empty() {
            return None;
        }
        self.applied = fresh.clone();
        Some((change, fresh))
    }
}

pub fn file_stamp(path: &Path) -> FileStamp {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_classifies_live_and_restart_keys_and_ignores_app_only_keys() {
        let applied = VaporConfig::default();
        let mut fresh = applied.clone();
        fresh.resource_limits.cpu_percent = 5;
        fresh.pre_ignore_rules = vec!["build/".to_string()];
        fresh.provider = "gdrive".to_string();
        fresh.language = "es".to_string();
        fresh.trash.retention_days = 14;
        fresh.user_activity = vapor_shared::UserActivitySetting::Always;
        fresh.keep_awake = !applied.keep_awake;
        fresh.fast_first_sync = !applied.fast_first_sync;
        let change = diff(&applied, &fresh);
        assert_eq!(
            change.live,
            vec![
                constants::config::KEY_PRE_IGNORE_RULES,
                constants::config::KEY_RESOURCE_LIMITS,
                constants::config::KEY_TRASH,
                constants::config::KEY_USER_ACTIVITY,
                constants::config::KEY_KEEP_AWAKE,
                constants::config::KEY_FAST_FIRST_SYNC,
                constants::config::KEY_PROVIDER,
            ]
        );
        assert!(change.restart.is_empty());
        assert!(diff(&applied, &applied).is_empty());
    }

    #[test]
    fn every_documented_key_is_classified_exactly_once() {
        // The constants drive the CLI hint and this module drives the
        // daemon; the two must name the same keys.
        for key in constants::config::ALL_KEYS {
            let live = constants::config::LIVE_RELOAD_KEYS.contains(key);
            let restart = constants::config::RESTART_REQUIRED_KEYS.contains(key);
            let app_only = matches!(
                *key,
                constants::config::KEY_AUTO_LAUNCH | constants::config::KEY_LANGUAGE
            );
            assert!(
                usize::from(live) + usize::from(restart) + usize::from(app_only) == 1,
                "{key} must be live, restart-required, or app-only"
            );
        }
    }

    #[test]
    fn reloader_reports_a_file_change_once_and_keeps_bad_files_out() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        // Every edit gets an explicit, strictly later mtime: the stamp
        // must never depend on what the filesystem assigns to a rewrite,
        // which on some hosts can equal the value already recorded.
        let epoch = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        write_at(&path, "{}\n", epoch);
        let (applied, stamp) = load(&path);
        let mut reloader = ConfigReloader::new(&path, applied, stamp);
        let start = Instant::now();
        assert!(reloader.poll(start).is_none(), "unchanged file");

        // A later mtime and a different length is a change.
        write_at(
            &path,
            "{\"timelineLimit\": 42}\n",
            epoch + Duration::from_secs(10),
        );
        let (change, fresh) = reloader
            .poll(start + Duration::from_secs(2))
            .expect("change detected");
        assert_eq!(change.live, vec![constants::config::KEY_TIMELINE_LIMIT]);
        assert_eq!(fresh.timeline_limit, 42);
        assert!(
            reloader.poll(start + Duration::from_secs(4)).is_none(),
            "a change is reported once"
        );

        // Same length, later mtime: still a change, and the next poll
        // sees it, however soon it comes.
        write_at(
            &path,
            "{\"timelineLimit\": 43}\n",
            epoch + Duration::from_secs(20),
        );
        assert!(reloader.poll(start + Duration::from_secs(4)).is_some());

        // A file that fails to load leaves the applied config alone.
        write_at(&path, "{ not json", epoch + Duration::from_secs(30));
        assert!(reloader.poll(start + Duration::from_secs(8)).is_none());
        assert_eq!(reloader.applied().timeline_limit, 43);
        assert!(
            reloader.read_version().is_current(),
            "that version is read, so the next tick does not warn again"
        );
    }

    #[test]
    fn a_change_written_between_the_load_and_the_watch_applies_at_the_first_poll() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        let epoch = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        write_at(&path, "{}\n", epoch);
        let (applied, stamp) = load(&path);

        // The daemon loaded the file and has not watched it yet.
        write_at(
            &path,
            "{\"trash\": {\"useSystem\": true}}\n",
            epoch + Duration::from_secs(10),
        );
        let mut reloader = ConfigReloader::new(&path, applied, stamp);

        let (change, fresh) = reloader
            .poll(Instant::now())
            .expect("the change written before the watch");
        assert_eq!(change.live, vec![constants::config::KEY_TRASH]);
        assert!(fresh.trash.use_system);
    }

    #[test]
    fn an_unchanged_file_gives_no_change_at_the_first_poll() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        let epoch = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        write_at(
            &path,
            "{\"timelineLimit\": 42, \"trash\": {\"useSystem\": true}}\n",
            epoch,
        );
        let (applied, stamp) = load(&path);
        let mut reloader = ConfigReloader::new(&path, applied, stamp);
        let start = Instant::now();

        assert!(reloader.poll(start).is_none(), "the file is what applies");
        assert!(reloader.poll(start + Duration::from_secs(2)).is_none());
    }

    #[test]
    fn a_file_that_does_not_parse_at_the_first_poll_keeps_the_applied_configuration() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        let epoch = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        write_at(&path, "{\"timelineLimit\": 42}\n", epoch);
        let (applied, stamp) = load(&path);
        write_at(&path, "{ not json", epoch + Duration::from_secs(10));
        let mut reloader = ConfigReloader::new(&path, applied, stamp);
        let start = Instant::now();

        assert!(reloader.poll(start).is_none());
        assert_eq!(reloader.applied().timeline_limit, 42);

        // As at any later poll, the next good file applies.
        write_at(
            &path,
            "{\"timelineLimit\": 43}\n",
            epoch + Duration::from_secs(20),
        );
        let (change, fresh) = reloader
            .poll(start + Duration::from_secs(2))
            .expect("the file parses again");
        assert_eq!(change.live, vec![constants::config::KEY_TIMELINE_LIMIT]);
        assert_eq!(fresh.timeline_limit, 43);
    }

    #[test]
    fn a_file_that_is_empty_for_a_moment_changes_nothing() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        let epoch = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let with_roots = "{\"localRoot\": \"/a\", \"cloudRoot\": \"/b\"}\n";
        write_at(&path, with_roots, epoch);
        let (applied, stamp) = load(&path);
        let mut reloader = ConfigReloader::new(&path, applied, stamp);
        let start = Instant::now();

        // A writer truncated the file and has not written it yet.
        write_at(&path, "", epoch + Duration::from_secs(10));
        for millis in [2_000, 2_010, 2_999] {
            assert!(
                reloader
                    .poll(start + Duration::from_millis(millis))
                    .is_none(),
                "a file that is empty for a moment is a file that is being written"
            );
            assert!(
                !reloader.read_version().is_current(),
                "what waits for the settings goes on waiting"
            );
        }
        write_at(&path, with_roots, epoch + Duration::from_secs(11));
        assert!(
            reloader.poll(start + Duration::from_secs(4)).is_none(),
            "the file is back as it was: nothing changed"
        );

        // A file that stays empty, or goes, is what the user did.
        write_at(&path, "", epoch + Duration::from_secs(20));
        assert!(reloader.poll(start + Duration::from_secs(6)).is_none());
        let (change, _) = reloader
            .poll(start + Duration::from_secs(8))
            .expect("a file that stays empty counts");
        assert_eq!(
            change.live,
            vec![
                constants::config::KEY_LOCAL_ROOT,
                constants::config::KEY_CLOUD_ROOT
            ]
        );
    }

    const SETTINGS: &str = "{\"localRoot\": \"/a\", \"cloudRoot\": \"/b\", \"deviceId\": \"mac-studio\", \"timelineLimit\": 41}\n";

    /// A reloader that applied [`SETTINGS`], and the folder and the path of its file.
    fn with_settings() -> (tempfile::TempDir, PathBuf, ConfigReloader) {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        write_at(&path, SETTINGS, at_second(0));
        let (applied, stamp) = load(&path);
        let reloader = ConfigReloader::new(&path, applied, stamp);
        (temp, path, reloader)
    }

    fn at_second(second: u64) -> std::time::SystemTime {
        std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + second)
    }

    /// The look before the read finds the whole file. Then a program saves it
    /// again, by a truncation and a write, and the read is somewhere in that.
    #[test]
    fn a_save_during_the_read_changes_nothing() {
        let (_temp, path, mut reloader) = with_settings();
        let [first, second] = ["42", "43"].map(|limit| SETTINGS.replace("41", limit));
        let start = Instant::now();
        let saved = at_second(10);

        // The read comes before the truncation or after it. After the read, the
        // file is empty still, or it has the text of the save. The last save has
        // the time and the length of the file before, as on a volume with coarse
        // times.
        for (tenths, reads_it_empty, text, time) in [
            (1, false, "", at_second(11)),
            (2, false, second.as_str(), at_second(11)),
            (3, true, "", at_second(11)),
            (4, true, second.as_str(), at_second(11)),
            (5, true, second.as_str(), saved),
        ] {
            write_at(&path, &first, saved);
            let found = reloader.poll_with(start + Duration::from_millis(100 * tenths), |path| {
                let whole = load_from(path);
                std::fs::write(path, "").expect("a truncation");
                let loaded = if reads_it_empty {
                    load_from(path)
                } else {
                    whole
                };
                write_at(path, text, time);
                loaded
            });
            let case = format!("reads it empty {reads_it_empty}, then [{text}]");
            assert!(found.is_none(), "{case}: a save says nothing");
            assert!(
                !reloader.read_version().is_current() && reloader.waits_for_the_file(),
                "{case}: what waits for the settings goes on waiting"
            );
        }

        // The save is over, and the next look finds the file as the last one did.
        // The settings and the id are of one text: another id that comes right
        // after the read is no news of that text.
        let (change, fresh) = reloader
            .poll_with(start + Duration::from_millis(600), |path| {
                let loaded = load_from(path);
                write_at(path, &second.replace("studio", "folder"), saved);
                loaded
            })
            .expect("the save counts");
        assert_eq!(change.live, vec![constants::config::KEY_TIMELINE_LIMIT]);
        assert_eq!(fresh.timeline_limit, 43);
        assert!(change.restart.is_empty(), "the device has its id still");
        assert!(reloader.read_version().is_current() && !reloader.waits_for_the_file());
    }

    /// The second that an empty file has to last begins again when the file had
    /// a text in between, also when nobody could read it.
    #[test]
    fn an_empty_file_counts_from_the_last_time_that_it_had_a_text() {
        let (_temp, path, mut reloader) = with_settings();
        let start = Instant::now();
        let at = |millis: u64| start + Duration::from_millis(millis);

        write_at(&path, "", at_second(1));
        assert!(reloader.poll(at(0)).is_none(), "empty for the first time");
        write_at(&path, SETTINGS, at_second(2));
        let found = reloader.poll_with(at(900), |path| {
            let loaded = load_from(path);
            write_at(path, "", at_second(3));
            loaded
        });
        assert!(found.is_none(), "a save during the read");
        for millis in [1_000, 1_900, 1_999] {
            assert!(reloader.poll(at(millis)).is_none(), "{millis} ms");
        }
        // Two saves, and no poll between the truncation of the first one and
        // the one of the second.
        write_at(&path, "", at_second(4));
        assert!(reloader.poll(at(2_000)).is_none(), "another empty file");

        // The file is back as the daemon read it, with nothing to apply: after
        // an empty one, and after a save during a read.
        write_at(&path, SETTINGS, at_second(0));
        assert!(reloader.poll(at(2_500)).is_none());
        assert!(!reloader.waits_for_the_file(), "the settings are there");
        write_at(&path, SETTINGS, at_second(5));
        let found = reloader.poll_with(at(2_600), |path| {
            write_at(path, SETTINGS, at_second(0));
            load_from(path)
        });
        assert!(found.is_none() && reloader.waits_for_the_file());
        assert!(reloader.poll(at(2_700)).is_none());
        assert!(!reloader.waits_for_the_file(), "the settings are there");

        write_at(&path, "", at_second(4));
        assert!(reloader.poll(at(3_000)).is_none(), "empty again");
        assert!(reloader.poll(at(4_000)).is_some(), "empty for a second");
    }

    /// A file with a line break and nothing else has a length, and no settings.
    #[test]
    fn a_file_with_blanks_only_is_an_empty_one() {
        let (_temp, path, mut reloader) = with_settings();
        let start = Instant::now();
        write_at(&path, " \n", at_second(1));
        assert!(reloader.poll(start).is_none() && reloader.waits_for_the_file());
        assert!(reloader.poll(start + Duration::from_secs(1)).is_some());
        assert!(reloader.read_version().is_current() && !reloader.waits_for_the_file());
    }

    #[test]
    fn a_bad_key_never_blocks_the_valid_ones() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        let epoch = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        write_at(&path, "{\"postIgnoreRules\": [\"private/\"]}\n", epoch);
        let (applied, stamp) = load(&path);
        let mut reloader = ConfigReloader::new(&path, applied, stamp);
        let start = Instant::now();

        // A leftover old key, a rule list in the old string shape, and
        // one good change: the good change applies, and the rules keep
        // their applied value instead of dropping to the default.
        write_at(
            &path,
            "{\"languageCode\": \"en\", \"postIgnoreRules\": \"private/\", \"timelineLimit\": 42}\n",
            epoch + Duration::from_secs(10),
        );
        let (change, fresh) = reloader.poll(start).expect("the valid key applies");
        assert_eq!(change.live, vec![constants::config::KEY_TIMELINE_LIMIT]);
        assert_eq!(fresh.timeline_limit, 42);
        assert_eq!(fresh.post_ignore_rules, vec!["private/"]);
    }

    #[test]
    fn a_user_activity_change_is_live_and_a_value_it_does_not_know_keeps_the_applied_one() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        let epoch = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        write_at(&path, "{}\n", epoch);
        let (applied, stamp) = load(&path);
        let mut reloader = ConfigReloader::new(&path, applied, stamp);
        let start = Instant::now();

        write_at(
            &path,
            "{\"userActivity\": \"always\"}\n",
            epoch + Duration::from_secs(10),
        );
        let (change, fresh) = reloader.poll(start).expect("a change");
        assert_eq!(change.live, vec![constants::config::KEY_USER_ACTIVITY]);
        assert!(change.restart.is_empty());
        assert_eq!(
            fresh.user_activity,
            vapor_shared::UserActivitySetting::Always
        );

        write_at(
            &path,
            "{\"userActivity\": \"sometimes\"}\n",
            epoch + Duration::from_secs(20),
        );
        assert!(
            reloader.poll(start + Duration::from_secs(2)).is_none(),
            "a value the build does not know keeps the applied one"
        );
        assert_eq!(
            reloader.applied().user_activity,
            vapor_shared::UserActivitySetting::Always
        );
    }

    #[test]
    fn a_new_device_id_waits_for_a_restart() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        let epoch = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        write_at(&path, "{\"deviceId\": \"mac-studio\"}\n", epoch);
        let (applied, stamp) = load(&path);
        let mut reloader = ConfigReloader::new(&path, applied, stamp);

        write_at(
            &path,
            "{\"deviceId\": \"studio-2\"}\n",
            epoch + Duration::from_secs(10),
        );
        let (change, _) = reloader.poll(Instant::now()).expect("a change");
        assert_eq!(change.restart, vec![constants::config::KEY_DEVICE_ID]);
        assert!(change.live.is_empty());
    }

    #[test]
    fn a_file_removed_between_the_load_and_the_watch_ends_its_profiles() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        let epoch = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        write_at(
            &path,
            "{\"localRoot\": \"/a\", \"cloudRoot\": \"/b\"}\n",
            epoch,
        );
        let (applied, stamp) = load(&path);
        std::fs::remove_file(&path).expect("remove");
        let mut reloader = ConfigReloader::new(&path, applied, stamp);
        let start = Instant::now();

        // As at any later poll, a file that is gone counts when it stays
        // gone.
        assert!(reloader.poll(start).is_none());
        let (change, _) = reloader
            .poll(start + Duration::from_secs(2))
            .expect("the removal before the watch");
        assert_eq!(
            change.live,
            vec![
                constants::config::KEY_LOCAL_ROOT,
                constants::config::KEY_CLOUD_ROOT
            ]
        );
    }

    #[test]
    fn a_broken_file_that_did_not_change_is_not_read_again_at_the_first_poll() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        let epoch = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let broken = "{\"timelineLimit\": 5,}\n";
        let valid = "{\"timelineLimit\": 55}\n";
        assert_eq!(broken.len(), valid.len());
        write_at(&path, broken, epoch);
        let load_result = load_from(&path);
        assert!(load_result.unreadable);
        let stamp = file_stamp(&path);

        // Other bytes behind the same stamp: a read would find a change,
        // so no change proves that the poll did not read the file, and
        // so did not report it a second time.
        write_at(&path, valid, epoch);
        assert_eq!(file_stamp(&path), stamp);
        let mut reloader = ConfigReloader::new(&path, load_result.config, stamp);
        assert!(reloader.poll(Instant::now()).is_none());
    }

    #[test]
    fn a_file_that_appears_after_a_start_with_none_is_read_at_the_next_poll() {
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        let (applied, stamp) = load(&path);
        assert!(stamp.is_none());
        let mut reloader = ConfigReloader::new(&path, applied, stamp);
        let start = Instant::now();
        assert!(reloader.poll(start).is_none(), "still no file");

        write_at(
            &path,
            "{\"timelineLimit\": 42}\n",
            std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
        );
        let (change, fresh) = reloader
            .poll(start + Duration::from_secs(2))
            .expect("the file that appeared");
        assert_eq!(change.live, vec![constants::config::KEY_TIMELINE_LIMIT]);
        assert_eq!(fresh.timeline_limit, 42);
    }

    /// Loads the file as the daemon does at its start: the stamp first,
    /// then the read.
    fn load(path: &Path) -> (VaporConfig, FileStamp) {
        let stamp = file_stamp(path);
        (load_from(path).config, stamp)
    }

    fn write_at(path: &Path, contents: &str, modified_at: std::time::SystemTime) {
        std::fs::write(path, contents).expect("write");
        std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(modified_at)
            .expect("set mtime");
    }
}
