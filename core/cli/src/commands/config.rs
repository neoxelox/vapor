//! `vapor config get|set <key> [value]`.
//!
//! Reads / writes user-facing keys in `<vapor_dir>/vapor.json`. The
//! shape matches the macOS Swift `VaporConfigurationStore` so both
//! surfaces share one file. Unknown keys are preserved on every write:
//! the CLI only touches the key it was asked to
//! touch.

use std::error::Error;
use std::fmt::{self, Display};
use std::io;
use std::path::Path;

use serde_json::Value;
use vapor_shared::constants;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigCommand {
    Get { key: String },
    Set { key: String, value: String },
}

#[derive(Debug)]
pub enum ConfigError {
    Io(io::Error),
    Parse(String),
    UnknownKey(String),
    /// A limit outside its range, in the words `vapor profiles set`
    /// uses for it.
    OutOfRange(String),
}

impl Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "config I/O error: {error}"),
            Self::Parse(reason) => write!(f, "config parse error: {reason}"),
            Self::UnknownKey(key) => write!(f, "config key '{key}' is not recognized"),
            Self::OutOfRange(refusal) => write!(f, "{refusal}"),
        }
    }
}

impl Error for ConfigError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ConfigError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Result of a `get`: the persisted value, or the compiled default
/// when the key has never been persisted. `None` for keys with no
/// default (the two sync roots until the user sets them, `deviceId`
/// before the daemon's first run,
/// `resourceLimits.concurrentTransfers` while automatic). A dotted key
/// (`resourceLimits.cpuPercent`) reads one field of a group.
pub fn get(path: &Path, key: &str) -> Result<Option<String>, ConfigError> {
    let segments = validate_key(key)?;
    let document = read_or_empty_object(path)?;
    if let Some(value) = lookup(&document, &segments).filter(|value| !value.is_null()) {
        return Ok(Some(format_json_scalar(value)));
    }
    let defaults = serde_json::to_value(vapor_shared::config::VaporConfig::default())
        .map_err(|error| ConfigError::Parse(error.to_string()))?;
    Ok(lookup(&defaults, &segments)
        .filter(|value| !value.is_null())
        .map(format_json_scalar))
}

fn lookup<'a>(document: &'a Value, segments: &[&str]) -> Option<&'a Value> {
    segments
        .iter()
        .try_fold(document, |value, segment| value.get(*segment))
}

/// One line telling the user when the value takes effect, from the
/// same key classes the daemon's live reload uses. A one-way sync mode
/// adds what it does to the other side and that the daemon asks before
/// it runs.
pub fn apply_hint(key: &str, value: &str) -> String {
    let top = key.split('.').next().unwrap_or(key);
    let mut hint = if constants::config::LIVE_RELOAD_KEYS.contains(&top) {
        format!("{key} saved; a running daemon applies it within a few seconds")
    } else if constants::config::RESTART_REQUIRED_KEYS.contains(&top) {
        format!("{key} saved; restart the daemon to apply it (vapor service restart)")
    } else {
        format!("{key} saved")
    };
    if let Some(warning) = one_way_warning(key, value) {
        hint.push('\n');
        hint.push_str(&warning);
    }
    if key == constants::config::KEY_USER_ACTIVITY
        && vapor_platform::NativeIdleNotifier::installed_daemon_reads_input()
    {
        hint.push('\n');
        hint.push_str(USER_ACTIVITY_HAS_NO_EFFECT);
    }
    hint
}

/// What `config set deviceId` adds when the device id was `old` before:
/// the trash folders of an install on another disk are named after its
/// device id, so the folders of the old id stay where they are, and no
/// reader of the trash finds them. `None` for another key, for a first
/// device id, and for a value that names the same folders.
pub fn old_device_id_hint(key: &str, old: Option<&str>, value: &str) -> Option<String> {
    use constants::provider::{CLOUD_TRASH_COMPARING_DIRECTORY, CLOUD_TRASH_DIRECTORY};
    use constants::runtime::{VAPOR_DIRECTORY_NAME, VOLUME_TRASH_DIRECTORY_NAME};
    use vapor_shared::runtime_paths::volume_trash_scope;
    if key != constants::config::KEY_DEVICE_ID {
        return None;
    }
    let install = volume_trash_scope(old?)?;
    if volume_trash_scope(value).as_ref() == Some(&install) {
        return None;
    }
    Some(format!(
        "The trash folders of the old device id stay, and Vapor no longer lists or purges them:\n  \
         <disk>/{VAPOR_DIRECTORY_NAME}/{VOLUME_TRASH_DIRECTORY_NAME}/{install}/ on a disk other than \
         the one of the runtime directory\n  \
         <cloud folder>/{VAPOR_DIRECTORY_NAME}/{CLOUD_TRASH_DIRECTORY}/{CLOUD_TRASH_COMPARING_DIRECTORY}/{install}/ \
         in a cloud folder on a disk\n\
         A daemon that still runs uses them until it is restarted. Remove them by hand after the \
         restart, when you no longer need what they hold."
    ))
}

/// What `config set userActivity` adds where the daemon of the installed
/// service reads the keyboard and pointer, and the key changes nothing
/// for it. The command may run with no such signal (over SSH) while that
/// daemon has one, so it asks the platform and not its own session.
const USER_ACTIVITY_HAS_NO_EFFECT: &str = "userActivity has no effect here: Vapor reads the \
     keyboard and pointer of this device in your login session. It applies where no such \
     signal exists, such as on a server or for `vapor run` over SSH.";

/// What `config get` adds, on stderr, for a key that profiles set for
/// themselves (the folders, the provider, the mode). The top-level
/// value that stdout carries is then not the value of those profiles:
/// it is the value of a profile that sets none, and with no such value
/// stdout is an empty line.
pub fn get_hint(path: &Path, key: &str) -> Option<String> {
    let with_their_own = profiles_with_their_own(path, key);
    if with_their_own.is_empty() {
        return None;
    }
    let names = with_their_own.join(", ");
    if with_their_own.len() == profile_entries(path).len() {
        return Some(format!(
            "no profile uses this value: each one sets its own {key} ({names}), and the value \
             is for a profile that sets none. See them with: vapor profiles list"
        ));
    }
    Some(format!(
        "{key} is set in the entry of each of these profiles: {names}. See them with: vapor profiles list"
    ))
}

/// The profiles of the list whose entry sets `key` itself. Empty for a
/// key that is not one of the four a profile may set, and for a file
/// with no list.
fn profiles_with_their_own(path: &Path, key: &str) -> Vec<String> {
    use constants::config as keys;
    const OF_EACH_PROFILE: [&str; 4] = [
        keys::KEY_LOCAL_ROOT,
        keys::KEY_CLOUD_ROOT,
        keys::KEY_PROVIDER,
        keys::KEY_SYNC_MODE,
    ];
    if !OF_EACH_PROFILE.contains(&key) {
        return Vec::new();
    }
    profile_entries(path)
        .iter()
        .filter(|entry| entry.get(key).is_some_and(|own| !own.is_null()))
        .map(|entry| {
            entry
                .get(constants::profile::KEY_ID)
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string()
        })
        .collect()
}

fn profile_entries(path: &Path) -> Vec<Value> {
    read_or_empty_object(path)
        .ok()
        .and_then(|document| document.get(constants::config::KEY_PROFILES).cloned())
        .and_then(|profiles| profiles.as_array().cloned())
        .unwrap_or_default()
}

/// What `config set` says after it saved `key`. The folders, the
/// provider, and the mode are set at the top level for a profile that
/// sets none of its own. Where a profile of the list sets its own,
/// that one wins, and the answer says which profiles the value did not
/// change: a user who turns a mirror back to `two-way` must not read
/// "saved" for a profile that is still a mirror.
pub fn set_hint(path: &Path, key: &str, value: &str) -> String {
    use constants::config as keys;
    let with_their_own = profiles_with_their_own(path, key);
    if with_their_own.is_empty() {
        return apply_hint(key, value);
    }
    let entries = profile_entries(path);
    let names = with_their_own.join(", ");
    let flag = match key {
        keys::KEY_LOCAL_ROOT => "--local",
        keys::KEY_CLOUD_ROOT => "--cloud",
        keys::KEY_PROVIDER => "--provider",
        _ => "--mode",
    };
    let command = format!("vapor profiles set <id> {flag} {value}");
    if with_their_own.len() == entries.len() {
        return format!(
            "{key} saved as the value for a profile that sets none of its own.\n\
             No profile changed: each one sets its own {key} ({names}). \
             Change one profile with: {command}"
        );
    }
    format!(
        "{}\nNot changed: {names}. A profile that sets its own {key} keeps it; \
         change one profile with: {command}",
        apply_hint(key, value)
    )
}

/// What a one-way `syncMode` does, for the command that sets it. The
/// mode does not run on this alone: the daemon holds the profile behind
/// a decision until the user confirms.
pub fn one_way_warning(key: &str, value: &str) -> Option<String> {
    if key != constants::config::KEY_SYNC_MODE {
        return None;
    }
    let effect = match vapor_shared::SyncMode::from_config_value(value)? {
        vapor_shared::SyncMode::TwoWay => return None,
        vapor_shared::SyncMode::PullOnly => {
            "pull-only makes this device an exact copy of the cloud: it overwrites files that \
             differ here and removes files that are only here"
        }
        vapor_shared::SyncMode::PushOnly => {
            "push-only makes the cloud an exact copy of this device: it overwrites files that \
             differ in the cloud and removes files that are only in the cloud"
        }
    };
    Some(format!(
        "Warning: {effect}. The profile syncs nothing until you confirm: vapor decisions list"
    ))
}

/// Updates one key in place and keeps every other key, so the Swift
/// `VaporConfigurationStore` and the daemon never lose state. A dotted
/// key (`resourceLimits.cpuPercent`) changes one field of a group and
/// keeps its other fields; `null` removes the field so it takes its
/// default. A whole group given as JSON replaces the group.
pub fn set(path: &Path, key: &str, value: &str) -> Result<(), ConfigError> {
    use vapor_shared::config::{LimitRange, NULL_TAKES_THE_DEFAULT, limit_refusal};
    let segments = validate_key(key)?;
    let top = segments[0];
    let field_value = if segments.len() == 1 {
        // A limit outside its range is named before the type check
        // speaks of the type that holds it.
        if let Ok(given) = serde_json::from_str::<Value>(value)
            && let Some(refusal) = limit_out_of_range(top, &given)
        {
            return Err(ConfigError::OutOfRange(refusal));
        }
        parse_value_for_key(top, value)?
    } else if let Some(range) = LimitRange::of(top, segments[1])
        && value.trim() != "null"
    {
        // One limit: read as `vapor profiles set` reads it, and checked
        // alone, so a value that a hand edit left in another field of
        // the group does not refuse this one.
        let number = range.parse(value).ok_or_else(|| {
            ConfigError::OutOfRange(limit_refusal(
                key,
                &range.describe(),
                Some(NULL_TAKES_THE_DEFAULT),
                value.trim(),
            ))
        })?;
        Value::from(number)
    } else {
        // One field of a group: a number, a boolean, or `null` reads as
        // JSON; anything else is a string. The whole group is checked
        // below against the type the daemon loads.
        serde_json::from_str::<Value>(value).unwrap_or_else(|_| Value::String(value.to_string()))
    };

    // Serialize the whole read-modify-write against every other vapor.json
    // writer (the daemon, the app, a concurrent CLI): otherwise two writers
    // each read the same document and the last rename silently drops the
    // other's key.
    vapor_shared::runtime_paths::with_config_lock(path, || {
        let mut document = read_or_empty_object(path)?;
        let object = document
            .as_object_mut()
            .expect("read_or_empty_object returns an object");
        if segments.len() == 1 {
            object.insert(top.to_string(), field_value);
        } else {
            let mut group = object
                .get(top)
                .filter(|group| group.is_object())
                .cloned()
                .unwrap_or_else(|| Value::Object(Default::default()));
            let fields = group.as_object_mut().expect("the group is an object");
            if field_value.is_null() {
                fields.remove(segments[1]);
            } else {
                fields.insert(segments[1].to_string(), field_value);
            }
            let checked = parse_value_for_key(top, &group.to_string())?;
            object.insert(top.to_string(), checked);
        }
        vapor_shared::runtime_paths::write_config_document(path, &document)?;
        Ok(())
    })
}

/// The key's path: one segment for a top-level key, two for a field of
/// a group (`resourceLimits.cpuPercent`).
fn validate_key(key: &str) -> Result<Vec<&str>, ConfigError> {
    use constants::config as keys;
    let segments: Vec<&str> = key.split('.').collect();
    let known = match segments.as_slice() {
        [top] => keys::ALL_KEYS.contains(top),
        [keys::KEY_RESOURCE_LIMITS, field] => constants::resource_limits::ALL_KEYS.contains(field),
        [keys::KEY_IDLE_BOOST, field] => constants::idle_boost::ALL_KEYS.contains(field),
        [keys::KEY_TRASH, field] => constants::trash::ALL_KEYS.contains(field),
        _ => false,
    };
    if known {
        Ok(segments)
    } else {
        Err(ConfigError::UnknownKey(key.to_string()))
    }
}

fn read_or_empty_object(path: &Path) -> Result<Value, ConfigError> {
    match vapor_shared::runtime_paths::read_config_text(path) {
        Ok(contents) if contents.trim().is_empty() => Ok(Value::Object(Default::default())),
        Ok(contents) => serde_json::from_str(&contents)
            .map_err(|error| ConfigError::Parse(format!("{} (at {})", error, path.display()))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Ok(Value::Object(Default::default()))
        }
        Err(error) => Err(ConfigError::Io(error)),
    }
}

/// The value of a key that is `true` or `false`, as `config set` takes
/// it.
pub fn parse_switch(key: &str, raw: &str) -> Result<bool, ConfigError> {
    match raw {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(ConfigError::Parse(format!(
            "expected 'true' or 'false' for '{key}', got '{other}'"
        ))),
    }
}

fn parse_value_for_key(key: &str, raw: &str) -> Result<Value, ConfigError> {
    use constants::config::{
        KEY_AUTO_LAUNCH, KEY_FAST_FIRST_SYNC, KEY_IDLE_BOOST, KEY_KEEP_AWAKE,
        KEY_POST_IGNORE_RULES, KEY_PRE_IGNORE_RULES, KEY_PROFILES, KEY_PROVIDER,
        KEY_RESOURCE_LIMITS, KEY_SYNC_MODE, KEY_TIMELINE_LIMIT, KEY_TRASH, KEY_USE_GITIGNORE,
        KEY_USE_VAPORIGNORE, KEY_USER_ACTIVITY,
    };
    if matches!(
        key,
        KEY_AUTO_LAUNCH
            | KEY_FAST_FIRST_SYNC
            | KEY_KEEP_AWAKE
            | KEY_USE_GITIGNORE
            | KEY_USE_VAPORIGNORE
    ) {
        return parse_switch(key, raw).map(Value::Bool);
    }
    if key == KEY_TIMELINE_LIMIT {
        let parsed = raw.parse::<i64>().map_err(|error| {
            ConfigError::Parse(format!("expected integer for '{key}': {error}"))
        })?;
        // The daemon silently ignores non-positive limits (keeps the
        // default), so storing one would leave config and behavior in
        // permanent disagreement: reject it here.
        if parsed < 1 {
            return Err(ConfigError::Parse(format!(
                "'{key}' must be a positive integer, got {parsed}"
            )));
        }
        // The daemon keeps at most this many: the timeline is read back
        // in one IPC frame.
        if parsed > constants::config::MAX_TIMELINE_LIMIT {
            return Err(ConfigError::Parse(format!(
                "'{key}' is at most {}, got {parsed}",
                constants::config::MAX_TIMELINE_LIMIT
            )));
        }
        return Ok(Value::Number(parsed.into()));
    }
    if key == KEY_PROVIDER {
        return parse_enum_value(key, raw, constants::provider::ALL);
    }
    if key == KEY_SYNC_MODE {
        return parse_enum_value(key, raw, constants::sync_mode::ALL);
    }
    if key == KEY_USER_ACTIVITY {
        return parse_enum_value(key, raw, constants::user_activity::ALL);
    }
    if matches!(key, KEY_PRE_IGNORE_RULES | KEY_POST_IGNORE_RULES) {
        return parse_json_value::<Vec<String>>(
            key,
            raw,
            "a JSON array of rules such as [\"build/\", \"*.log\"]",
        );
    }
    if key == KEY_PROFILES {
        return parse_json_value::<Vec<vapor_shared::config::ProfileConfig>>(
            key,
            raw,
            "a JSON array of profile objects",
        );
    }
    if key == KEY_RESOURCE_LIMITS {
        return parse_json_value::<vapor_shared::config::ResourceLimitsConfig>(
            key,
            raw,
            "a JSON object such as {\"cpuPercent\": 10}",
        );
    }
    if key == KEY_IDLE_BOOST {
        return parse_json_value::<vapor_shared::config::IdleBoostConfig>(
            key,
            raw,
            "a JSON object such as {\"enabled\": false}",
        );
    }
    if key == KEY_TRASH {
        return parse_json_value::<vapor_shared::config::TrashConfig>(
            key,
            raw,
            "a JSON object such as {\"retentionDays\": 14}",
        );
    }
    Ok(Value::String(raw.to_string()))
}

/// Structured keys take JSON and must deserialize into the type the
/// daemon loads, with no field it does not know; otherwise the daemon
/// would fall back to defaults for what the user meant to set.
fn parse_json_value<T: serde::de::DeserializeOwned>(
    key: &str,
    raw: &str,
    shape: &str,
) -> Result<Value, ConfigError> {
    let value: Value = serde_json::from_str(raw).map_err(|error| {
        ConfigError::Parse(format!(
            "expected {shape} for '{key}', got '{raw}' ({error})"
        ))
    })?;
    serde_json::from_value::<T>(value.clone())
        .map_err(|error| ConfigError::Parse(format!("'{key}' is not {shape}: {error}")))?;
    let unknown = vapor_shared::config::unknown_nested_keys(key, &value);
    if !unknown.is_empty() {
        return Err(ConfigError::Parse(format!(
            "unknown field(s) {} in '{key}'; docs/product/configuration.md lists its fields",
            unknown.join(", ")
        )));
    }
    Ok(value)
}

/// The refusal of the first limit outside its range in a whole value
/// written for `key`: a `resourceLimits` or `idleBoost` group, or the two
/// groups of each entry of `profiles`. The ranges are the ones `vapor
/// profiles set` refuses with, and the daemon clamps with. A field of a
/// top-level group takes no `null`, so that refusal offers none.
fn limit_out_of_range(key: &str, value: &Value) -> Option<String> {
    use constants::config as keys;
    use vapor_shared::config::{NULL_FOLLOWS_THE_GLOBAL_VALUE, group_limit_refusal};
    match key {
        keys::KEY_RESOURCE_LIMITS | keys::KEY_IDLE_BOOST => {
            group_limit_refusal(key, key, value, None)
        }
        keys::KEY_PROFILES => value
            .as_array()?
            .iter()
            .enumerate()
            .find_map(|(index, entry)| {
                [keys::KEY_RESOURCE_LIMITS, keys::KEY_IDLE_BOOST]
                    .into_iter()
                    .find_map(|group| {
                        group_limit_refusal(
                            group,
                            &format!("{key}[{index}].{group}"),
                            entry.get(group)?,
                            Some(NULL_FOLLOWS_THE_GLOBAL_VALUE),
                        )
                    })
            }),
        _ => None,
    }
}

/// Enum-typed keys reject unknown values with the accepted list,
/// especially load-bearing for `syncMode`, whose one-way values are
/// destructive and must never be a typo away.
fn parse_enum_value(key: &str, raw: &str, accepted: &[&str]) -> Result<Value, ConfigError> {
    if accepted.contains(&raw) {
        Ok(Value::String(raw.to_string()))
    } else {
        Err(ConfigError::Parse(format!(
            "expected one of [{}] for '{key}', got '{raw}'",
            accepted.join(", ")
        )))
    }
}

fn format_json_scalar(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use tempfile::TempDir;

    fn config_path(dir: &TempDir) -> std::path::PathBuf {
        dir.path().join("vapor.json")
    }

    #[test]
    fn get_renders_the_compiled_default_for_an_unset_key() {
        let temp = TempDir::new().expect("temp");
        assert_eq!(
            get(&config_path(&temp), "syncMode").expect("get"),
            Some("two-way".to_string())
        );
        assert_eq!(
            get(&config_path(&temp), "autoLaunch").expect("get"),
            Some(constants::config::DEFAULT_AUTO_LAUNCH.to_string())
        );
        let limits = get(&config_path(&temp), "resourceLimits")
            .expect("get")
            .expect("has a default");
        assert!(limits.contains("\"cpuPercent\":15"), "{limits}");
        assert_eq!(get(&config_path(&temp), "deviceId").expect("get"), None);
    }

    #[test]
    fn a_value_that_each_profile_sets_for_itself_is_not_reported_as_a_change() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        // No list: the top-level value is the profile's value.
        std::fs::write(&path, r#"{"localRoot":"/tmp/a","cloudRoot":"/tmp/b"}"#).expect("write");
        assert_eq!(
            set_hint(&path, "syncMode", "two-way"),
            apply_hint("syncMode", "two-way")
        );

        // A list where the one profile is a mirror by its own entry:
        // the top-level value changes nothing, and the answer says so.
        std::fs::write(
            &path,
            r#"{"profiles":[{"id":"default","localRoot":"/tmp/a","cloudRoot":"/tmp/b","syncMode":"pull-only"}]}"#,
        )
        .expect("write");
        assert_eq!(
            get_hint(&path, "syncMode").as_deref(),
            Some(
                "no profile uses this value: each one sets its own syncMode (default), and \
                 the value is for a profile that sets none. See them with: vapor profiles list"
            )
        );
        assert_eq!(get_hint(&path, "timelineLimit"), None);
        let hint = set_hint(&path, "syncMode", "two-way");
        assert!(hint.contains("No profile changed"), "{hint}");
        assert!(hint.contains("(default)"), "{hint}");
        assert!(!hint.contains("applies it within"), "{hint}");
        assert!(
            hint.contains("vapor profiles set <id> --mode two-way"),
            "the answer names the command that changes one profile: {hint}"
        );

        // One profile sets its own and one takes the top-level value.
        std::fs::write(
            &path,
            r#"{"profiles":[
                {"id":"default","localRoot":"/tmp/a","cloudRoot":"/tmp/b","syncMode":"pull-only"},
                {"id":"work","localRoot":"/tmp/c","cloudRoot":"/tmp/d"}
            ]}"#,
        )
        .expect("write");
        let hint = set_hint(&path, "syncMode", "push-only");
        assert!(hint.contains("applies it within a few seconds"), "{hint}");
        assert!(hint.contains("Not changed: default."), "{hint}");
        assert_eq!(
            get_hint(&path, "syncMode").as_deref(),
            Some(
                "syncMode is set in the entry of each of these profiles: default. \
                 See them with: vapor profiles list"
            )
        );

        // A key that no profile sets for itself.
        assert_eq!(
            set_hint(&path, "timelineLimit", "50"),
            apply_hint("timelineLimit", "50")
        );
    }

    #[test]
    fn setting_a_one_way_mode_says_what_it_does_and_that_the_daemon_asks_first() {
        let pull = apply_hint("syncMode", "pull-only");
        assert!(pull.contains("applies it within a few seconds"), "{pull}");
        assert!(pull.contains("removes files that are only here"), "{pull}");
        assert!(pull.contains("vapor decisions list"), "{pull}");
        let push = apply_hint("syncMode", "push-only");
        assert!(
            push.contains("removes files that are only in the cloud"),
            "{push}"
        );
        assert!(!apply_hint("syncMode", "two-way").contains("Warning"));
        assert!(!apply_hint("provider", "pull-only").contains("Warning"));
    }

    #[test]
    fn setting_the_device_id_says_where_the_trash_of_the_old_id_stays() {
        assert!(apply_hint("deviceId", "studio").contains("restart the daemon"));
        let install = vapor_shared::runtime_paths::volume_trash_scope("laptop").expect("a name");
        let hint = old_device_id_hint("deviceId", Some("laptop"), "studio").expect("a hint");
        assert!(
            hint.contains(&format!("<disk>/.vapor/volume-trash/{install}/")),
            "{hint}"
        );
        assert!(
            hint.contains(&format!(
                "<cloud folder>/.vapor/cloud-trash/comparing/{install}/"
            )),
            "{hint}"
        );
        for (key, old, value) in [
            ("timelineLimit", Some("laptop"), "50"),
            ("deviceId", None, "studio"),
            ("deviceId", Some("laptop"), "laptop"),
        ] {
            assert_eq!(old_device_id_hint(key, old, value), None, "{key} {value}");
        }
    }

    #[test]
    fn the_sync_roots_have_no_default_until_they_are_set() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        assert_eq!(get(&path, "localRoot").expect("get"), None);
        assert_eq!(get(&path, "cloudRoot").expect("get"), None);
        set(&path, "provider", "gdrive").expect("set provider");
        assert_eq!(
            get(&path, "cloudRoot").expect("get"),
            None,
            "a provider does not choose a folder for the user"
        );
        set(&path, "cloudRoot", "/Work").expect("set root");
        assert_eq!(
            get(&path, "cloudRoot").expect("get"),
            Some("/Work".to_string())
        );
    }

    #[test]
    fn structured_keys_take_json_and_round_trip() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        set(&path, "resourceLimits", r#"{"cpuPercent": 5}"#).expect("set");
        assert_eq!(
            get(&path, "resourceLimits").expect("get"),
            Some(r#"{"cpuPercent":5}"#.to_string())
        );
        set(
            &path,
            "profiles",
            r#"[{"id": "work", "idleBoost": {"enabled": false}}]"#,
        )
        .expect("set profiles");
        let contents = fs::read_to_string(&path).expect("file");
        // Stored as JSON, not as a string containing JSON.
        assert!(contents.contains("\"profiles\": ["), "{contents}");
        let error = set(&path, "trash", "retentionDays=14").expect_err("not JSON");
        assert!(matches!(error, ConfigError::Parse(_)));
        let error = set(&path, "profiles", r#"{"id": "x"}"#).expect_err("wrong shape");
        assert!(error.to_string().contains("profiles"), "{error}");
        let error = set(&path, "idleBoost", r#"{"enabled": "yes"}"#).expect_err("wrong type");
        assert!(matches!(error, ConfigError::Parse(_)));
    }

    /// `config set` refuses each limit that `vapor profiles set`
    /// refuses, from the same table and in the same words, and writes
    /// nothing then: the daemon would clamp the value, and the file
    /// would say one thing while the daemon does another.
    #[test]
    fn a_limit_outside_its_range_is_refused_and_nothing_is_written() {
        use vapor_shared::config::{
            NULL_FOLLOWS_THE_GLOBAL_VALUE, NULL_TAKES_THE_DEFAULT, limit_refusal,
        };
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        set(&path, "resourceLimits", r#"{"cpuPercent": 10}"#).expect("a value in range");
        let before = fs::read_to_string(&path).expect("file");
        let percent = "a whole number from 1 to 100";
        let ramp = "a whole number of seconds, 1 or more";
        let dotted = Some(NULL_TAKES_THE_DEFAULT);
        let cases = [
            ("resourceLimits.cpuPercent", "0", percent, dotted, "0"),
            ("resourceLimits.cpuPercent", "200", percent, dotted, "200"),
            ("resourceLimits.cpuPercent", "lots", percent, dotted, "lots"),
            (
                "resourceLimits.concurrentTransfers",
                "17",
                "a whole number from 1 to 16",
                dotted,
                "17",
            ),
            ("idleBoost.rampUpSeconds", "0", ramp, dotted, "0"),
            ("idleBoost.headroomCpuPercent", "-5", percent, dotted, "-5"),
        ];
        for (key, value, takes, null_does, got) in cases {
            let error = set(&path, key, value).expect_err(key);
            assert_eq!(
                error.to_string(),
                limit_refusal(key, takes, null_does, got),
                "{key} {value}"
            );
        }
        // A whole top-level group: its fields take no `null`, so the
        // refusal offers none, and the value is quoted as JSON.
        for (value, name, got) in [
            (
                r#"{"memoryPercent": 0}"#,
                "resourceLimits.memoryPercent",
                "0",
            ),
            (
                r#"{"cpuPercent": "10"}"#,
                "resourceLimits.cpuPercent",
                "\"10\"",
            ),
        ] {
            let error = set(&path, "resourceLimits", value).expect_err(value);
            assert_eq!(error.to_string(), limit_refusal(name, percent, None, got));
        }
        for (profiles, name, takes, got) in [
            (
                r#"[{"id": "work", "resourceLimits": {"cpuPercent": 200}}]"#,
                "profiles[0].resourceLimits.cpuPercent",
                percent,
                "200",
            ),
            (
                r#"[{"id": "home"}, {"id": "work", "idleBoost": {"rampUpSeconds": 0}}]"#,
                "profiles[1].idleBoost.rampUpSeconds",
                ramp,
                "0",
            ),
        ] {
            let error = set(&path, "profiles", profiles).expect_err(profiles);
            assert_eq!(
                error.to_string(),
                limit_refusal(name, takes, Some(NULL_FOLLOWS_THE_GLOBAL_VALUE), got)
            );
        }
        assert_eq!(
            fs::read_to_string(&path).expect("file"),
            before,
            "a refused value writes nothing"
        );

        // The ends of a range are in it, and `null` still takes a field
        // away.
        set(&path, "resourceLimits.cpuPercent", "100").expect("the top of the range");
        set(&path, "idleBoost.rampUpSeconds", "1").expect("the shortest ramp");
        set(&path, "idleBoost.minIdleSeconds", "0").expect("no wait");
        set(
            &path,
            "profiles",
            r#"[{"id": "work", "resourceLimits": {"cpuPercent": 1, "memoryPercent": null}}]"#,
        )
        .expect("a profile limit in range");
        set(&path, "resourceLimits.cpuPercent", "null").expect("unset");
        assert_eq!(
            get(&path, "resourceLimits.cpuPercent").expect("get"),
            Some(constants::resource_limits::DEFAULT_CPU_PERCENT.to_string())
        );
    }

    /// A dotted key checks the one limit it writes, with the parser of
    /// `vapor profiles set`: a value that a hand edit left in another
    /// field of the group does not refuse it.
    #[test]
    fn a_dotted_limit_is_checked_alone_and_read_as_profiles_set_reads_it() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        fs::write(
            &path,
            r#"{"resourceLimits": {"cpuPercent": 0}, "idleBoost": {"rampUpSeconds": 0}}"#,
        )
        .expect("an edit by hand");
        set(&path, "resourceLimits.memoryPercent", "20").expect("another field of the group");
        set(&path, "idleBoost.enabled", "false").expect("a switch next to a bad ramp");
        for (raw, written) in [("+5", "5"), ("05", "5"), (" 7 ", "7")] {
            set(&path, "resourceLimits.bandwidthPercent", raw).expect(raw);
            assert_eq!(
                get(&path, "resourceLimits.bandwidthPercent")
                    .expect("get")
                    .as_deref(),
                Some(written),
                "{raw}"
            );
        }
        set(&path, "resourceLimits.cpuPercent", "null").expect("the bad field leaves");
        assert_eq!(
            get(&path, "resourceLimits.cpuPercent").expect("get"),
            Some(constants::resource_limits::DEFAULT_CPU_PERCENT.to_string())
        );
    }

    #[test]
    fn user_activity_takes_its_three_values_and_applies_live() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        assert_eq!(
            get(&path, "userActivity").expect("get"),
            Some("auto".to_string())
        );
        for value in ["always", "never", "auto"] {
            set(&path, "userActivity", value).expect(value);
            assert_eq!(
                get(&path, "userActivity").expect("get").as_deref(),
                Some(value)
            );
        }
        let error = set(&path, "userActivity", "sometimes").expect_err("unknown value");
        assert_eq!(
            error.to_string(),
            "config parse error: expected one of [auto, always, never] for 'userActivity', \
             got 'sometimes'"
        );
        assert_eq!(
            get(&path, "userActivity").expect("get").as_deref(),
            Some("auto")
        );
        let hint = apply_hint("userActivity", "always");
        assert!(
            hint.starts_with(
                "userActivity saved; a running daemon applies it within a few seconds"
            ),
            "{hint}"
        );
        assert_eq!(
            hint.contains(USER_ACTIVITY_HAS_NO_EFFECT),
            vapor_platform::NativeIdleNotifier::installed_daemon_reads_input(),
            "the hint says where the installed daemon reads its own input: {hint}"
        );
    }

    #[test]
    fn get_rejects_unknown_keys() {
        let temp = TempDir::new().expect("temp");
        let error = get(&config_path(&temp), "nonsense").expect_err("unknown key");
        assert!(matches!(error, ConfigError::UnknownKey(_)));
    }

    #[test]
    fn set_then_get_round_trips_a_boolean_key() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        set(&path, "autoLaunch", "false").expect("set");
        assert_eq!(
            get(&path, "autoLaunch").expect("get"),
            Some("false".to_string())
        );
    }

    #[test]
    fn set_preserves_other_keys() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        fs::write(
            &path,
            r#"{
  "autoLaunch": true,
  "language": "en"
}
"#,
        )
        .expect("seed");

        set(&path, "useGitignore", "false").expect("set");
        let contents = fs::read_to_string(&path).expect("file");
        assert!(contents.contains("\"autoLaunch\": true"));
        assert!(contents.contains("\"language\": \"en\""));
        assert!(contents.contains("\"useGitignore\": false"));
    }

    #[test]
    fn set_rejects_non_boolean_for_boolean_key() {
        let temp = TempDir::new().expect("temp");
        let error = set(&config_path(&temp), "autoLaunch", "maybe").expect_err("bad value");
        assert!(matches!(error, ConfigError::Parse(_)));
    }

    #[test]
    fn a_dotted_key_sets_one_field_and_keeps_the_rest_of_its_group() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        set(
            &path,
            "resourceLimits",
            r#"{"bandwidthPercent": 5, "concurrentTransfers": 2}"#,
        )
        .expect("set group");
        set(&path, "resourceLimits.cpuPercent", "10").expect("set field");
        assert_eq!(
            get(&path, "resourceLimits.cpuPercent").expect("get"),
            Some("10".into())
        );
        assert_eq!(
            get(&path, "resourceLimits.bandwidthPercent").expect("get"),
            Some("5".into())
        );

        // `null` removes the field, so it takes its default again.
        set(&path, "resourceLimits.concurrentTransfers", "null").expect("unset");
        assert_eq!(
            get(&path, "resourceLimits.concurrentTransfers").expect("get"),
            None
        );

        // The field's type is checked like the whole group's.
        assert!(set(&path, "resourceLimits.cpuPercent", "lots").is_err());
        assert!(matches!(
            set(&path, "resourceLimits.boostCpuPercent", "10"),
            Err(ConfigError::UnknownKey(_))
        ));
        assert!(apply_hint("resourceLimits.cpuPercent", "5").contains("within a few seconds"));
    }

    #[test]
    fn a_group_with_a_field_it_does_not_have_is_refused() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        let error = set(&path, "idleBoost", r#"{"boostCpuPercent": 10}"#).expect_err("old name");
        assert!(
            error.to_string().contains("idleBoost.boostCpuPercent"),
            "{error}"
        );
        let error = set(
            &path,
            "profiles",
            r#"[{"id": "work", "localSyncDirectory": "~/W"}]"#,
        )
        .expect_err("old name in a profile");
        assert!(
            error.to_string().contains("profiles[0].localSyncDirectory"),
            "{error}"
        );
    }

    #[test]
    fn ignore_rules_are_set_as_a_json_list() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        set(&path, "postIgnoreRules", r#"["build/", "*.log"]"#).expect("set");
        assert_eq!(
            get(&path, "postIgnoreRules").expect("get"),
            Some(r#"["build/","*.log"]"#.to_string())
        );
        let error = set(&path, "postIgnoreRules", "build/").expect_err("not a list");
        assert!(error.to_string().contains("JSON array"), "{error}");
    }

    #[test]
    fn set_persists_string_keys_verbatim() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        set(&path, "language", "es").expect("set");
        assert_eq!(get(&path, "language").expect("get"), Some("es".to_string()));
    }

    #[test]
    fn set_parses_integer_keys() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        set(&path, "timelineLimit", "2500").expect("set");
        assert_eq!(
            get(&path, "timelineLimit").expect("get"),
            Some("2500".to_string())
        );
    }

    #[test]
    fn provider_key_is_enum_validated() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        set(&path, "provider", "filesystem").expect("filesystem accepted");
        set(&path, "provider", "gdrive").expect("gdrive accepted");
        let error = set(&path, "provider", "dropbox").expect_err("unknown provider");
        assert!(matches!(error, ConfigError::Parse(_)));
        assert!(error.to_string().contains("filesystem"));
    }

    #[test]
    fn sync_mode_key_is_enum_validated() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        set(&path, "syncMode", "two-way").expect("two-way accepted");
        set(&path, "syncMode", "pull-only").expect("pull-only accepted");
        set(&path, "syncMode", "push-only").expect("push-only accepted");
        let error = set(&path, "syncMode", "mirror").expect_err("unknown mode");
        assert!(matches!(error, ConfigError::Parse(_)));
        assert!(error.to_string().contains("two-way"));
    }

    #[test]
    fn timeline_limit_rejects_non_positive_values() {
        let temp = TempDir::new().expect("temp");
        let path = config_path(&temp);
        set(&path, "timelineLimit", "500").expect("positive accepted");
        let too_large = set(&path, "timelineLimit", "10001").expect_err("over the maximum");
        assert!(
            too_large.to_string().contains("at most 10000"),
            "{too_large}"
        );
        for bad in ["0", "-100"] {
            let error = set(&path, "timelineLimit", bad).expect_err("non-positive rejected");
            assert!(matches!(error, ConfigError::Parse(_)), "got {error:?}");
        }
        // The valid value from the first set is intact.
        assert_eq!(
            get(&path, "timelineLimit").expect("get").as_deref(),
            Some("500")
        );
    }
}
