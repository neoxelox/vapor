use std::collections::BTreeMap;
use std::env;
use std::fs::{File, OpenOptions};
use std::io::{Write, stderr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{constants, runtime_paths};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum LogLevel {
    Debug,
    Info,
    Warning,
    Error,
}

impl LogLevel {
    fn as_label(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
        }
    }

    fn parse(input: &str) -> Option<Self> {
        match input.to_ascii_lowercase().as_str() {
            "debug" => Some(Self::Debug),
            "info" => Some(Self::Info),
            "warning" | "warn" => Some(Self::Warning),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// The open log file plus enough state to size-rotate it without a
/// per-line `stat`.
struct LogSink {
    file: File,
    path: PathBuf,
    written: u64,
}

type SharedSink = Arc<Mutex<LogSink>>;

/// The log files that this process has open, by path. Each component of the
/// daemon has a logger of its own, and they all write one file. With an open
/// file each, a rotation by one of them would leave the others in the file
/// that was set aside, and later in one that is removed.
static SINKS: Mutex<BTreeMap<PathBuf, SharedSink>> = Mutex::new(BTreeMap::new());

/// The sink of the log file at `path`, opened by the first logger that asks.
fn shared_sink(path: PathBuf) -> std::io::Result<SharedSink> {
    let mut sinks = SINKS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(sink) = sinks.get(&path) {
        return Ok(sink.clone());
    }
    let file = open_log_file(&path)?;
    let written = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    let sink = Arc::new(Mutex::new(LogSink {
        file,
        path: path.clone(),
        written,
    }));
    sinks.insert(path, sink.clone());
    Ok(sink)
}

pub struct StructuredLogger {
    component: &'static str,
    min_level: LogLevel,
    /// `None` when the file cannot be opened: the lines go to stderr.
    sink: Option<SharedSink>,
}

impl StructuredLogger {
    pub fn new(component: &'static str, file_name: &str) -> Self {
        Self::at(component, logs_directory().join(file_name))
    }

    fn at(component: &'static str, file_path: PathBuf) -> Self {
        let min_level = env::var(constants::env::VAPOR_LOG_LEVEL)
            .ok()
            .and_then(|value| LogLevel::parse(&value))
            .unwrap_or_else(build_default_level);

        let sink = shared_sink(file_path.clone())
            .inspect_err(|error| {
                let _ = writeln!(
                    stderr(),
                    "vapor logging fallback: failed to open {}: {}",
                    file_path.display(),
                    error
                );
            })
            .ok();

        Self {
            component,
            min_level,
            sink,
        }
    }

    pub fn log(&self, level: LogLevel, message: &str, metadata: &[(&str, String)]) {
        #[cfg(feature = "id-guard")]
        given_out::check(message, metadata);
        if level < self.min_level {
            return;
        }

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or_default();

        let mut line = format!(
            "{} [{}] ({}): {}.",
            now_ms,
            level.as_label(),
            sanitize_text(self.component),
            sanitize_message(message)
        );

        if !metadata.is_empty() {
            line.push(' ');
            for (index, (key, value)) in metadata.iter().enumerate() {
                if index > 0 {
                    line.push(' ');
                }
                line.push_str(&format!(
                    "{}={}",
                    sanitize_text(key),
                    sanitize_metadata_value(key, value)
                ));
            }
        }

        line.push('\n');

        let Some(sink) = &self.sink else {
            let _ = stderr().write_all(line.as_bytes());
            return;
        };
        let mut sink = sink.lock().unwrap_or_else(PoisonError::into_inner);
        if sink.file.write_all(line.as_bytes()).is_ok() {
            let _ = sink.file.flush();
            sink.written += line.len() as u64;
            if sink.written >= constants::runtime::LOG_FILE_MAX_BYTES {
                rotate_sink(&mut sink);
            }
        }
    }
}

/// Size-rotates a full log file: shifts `<name>.{N-1}` → `<name>.N`
/// (dropping the oldest), moves the live file to `<name>.1`, and reopens
/// a fresh live file. When no fresh file opens, the lines go on in the file
/// that is open.
///
/// A live file with less in it than this process knows of is not the full
/// one: somebody removed that, or another process set it aside. Then nothing
/// is shifted, and the lines go on in the live file.
fn rotate_sink(sink: &mut LogSink) {
    let is_full = std::fs::metadata(&sink.path).is_ok_and(|live| live.len() >= sink.written);
    // Before a step can fail: a new try at each line would push the kept
    // generations out one by one.
    sink.written = 0;
    let generations = constants::runtime::LOG_FILE_GENERATIONS;
    if generations == 0 {
        // No generations kept: just truncate in place.
        if let Ok(file) = reopen_truncated(&sink.path) {
            sink.file = file;
        }
        return;
    }
    let mut is_aside = false;
    if is_full {
        // Drop the oldest kept generation, then cascade the rest down.
        let _ = std::fs::remove_file(rotated_path(&sink.path, generations));
        for generation in (1..generations).rev() {
            let _ = std::fs::rename(
                rotated_path(&sink.path, generation),
                rotated_path(&sink.path, generation + 1),
            );
        }
        is_aside = std::fs::rename(&sink.path, rotated_path(&sink.path, 1)).is_ok();
    }
    match open_log_file(&sink.path) {
        Ok(file) => {
            if !is_full {
                sink.written = file.metadata().map_or(0, |live| live.len());
            }
            sink.file = file;
        }
        Err(error) => {
            if is_aside {
                // The lines go on in it, and a reader looks for the live name.
                let _ = std::fs::rename(rotated_path(&sink.path, 1), &sink.path);
            }
            let _ = writeln!(
                stderr(),
                "vapor logging: failed to reopen {} after rotation: {error}",
                sink.path.display()
            );
        }
    }
}

/// Truncates a service-manager stdout/stderr redirect file at daemon
/// startup if it has grown past the size cap. These are held open by
/// launchd/systemd, so (unlike the structured log) we truncate in
/// place: the service's fd stays valid and its `O_APPEND` writes resume
/// from the new (zero) EOF, whereas renaming the inode would leave the
/// service writing into the rotated-away file forever.
pub fn trim_redirect_log_if_oversized(path: &std::path::Path) {
    let over_cap = std::fs::metadata(path)
        .map(|metadata| metadata.len() >= constants::runtime::LOG_FILE_MAX_BYTES)
        .unwrap_or(false);
    if over_cap && let Err(error) = OpenOptions::new().write(true).truncate(true).open(path) {
        let _ = writeln!(
            stderr(),
            "vapor logging: could not trim redirect log {}: {error}",
            path.display()
        );
    }
}

/// `<path>.<generation>`: the rotated-generation file name.
pub fn rotated_path(path: &std::path::Path, generation: u32) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{generation}"));
    PathBuf::from(name)
}

fn reopen_truncated(path: &std::path::Path) -> std::io::Result<File> {
    runtime_paths::ensure_private_file(path)?;
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
}

/// The ids that a Google Drive of a test gave out. An id opens a shared
/// folder, so no line of a log holds one. The logger of a test program looks at
/// each line of each thread, also at one below the level that it writes, and
/// ends the program at the first id: a panic in a worker would only look like
/// a request that failed.
#[cfg(feature = "id-guard")]
pub mod given_out {
    use std::collections::HashSet;
    use std::io::Write as _;
    use std::sync::{Mutex, PoisonError};

    static IDS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

    pub fn note(id: &str) {
        let mut ids = IDS.lock().unwrap_or_else(PoisonError::into_inner);
        ids.get_or_insert_default().insert(id.to_string());
    }

    /// The first id in `line`, as a word of its own.
    pub fn find(line: &str) -> Option<String> {
        let ids = IDS.lock().unwrap_or_else(PoisonError::into_inner);
        let is_in_an_id =
            |letter: char| letter.is_ascii_alphanumeric() || matches!(letter, '-' | '_');
        line.split(|letter| !is_in_an_id(letter))
            .find(|word| ids.as_ref().is_some_and(|ids| ids.contains(*word)))
            .map(str::to_string)
    }

    pub(super) fn check(message: &str, metadata: &[(&str, String)]) {
        for text in std::iter::once(message).chain(metadata.iter().map(|(_, value)| value.as_str()))
        {
            if let Some(id) = find(text) {
                // `eprintln!` of a test is shown at its end, which never comes.
                let _ = writeln!(
                    std::io::stderr(),
                    "a line of the log holds the id {id}: {message} {metadata:?}"
                );
                std::process::abort();
            }
        }
    }
}

pub struct GlobalComponentLogger {
    component: &'static str,
    file_name: &'static str,
    logger: OnceLock<StructuredLogger>,
}

impl GlobalComponentLogger {
    pub const fn new(component: &'static str, file_name: &'static str) -> Self {
        Self {
            component,
            file_name,
            logger: OnceLock::new(),
        }
    }

    pub fn log(&self, level: LogLevel, message: &str, metadata: &[(&str, String)]) {
        self.global().log(level, message, metadata)
    }

    pub fn debug(&self, message: &str, metadata: &[(&str, String)]) {
        self.log(LogLevel::Debug, message, metadata)
    }

    pub fn info(&self, message: &str, metadata: &[(&str, String)]) {
        self.log(LogLevel::Info, message, metadata)
    }

    pub fn warning(&self, message: &str, metadata: &[(&str, String)]) {
        self.log(LogLevel::Warning, message, metadata)
    }

    pub fn error(&self, message: &str, metadata: &[(&str, String)]) {
        self.log(LogLevel::Error, message, metadata)
    }

    fn global(&self) -> &StructuredLogger {
        self.logger
            .get_or_init(|| StructuredLogger::new(self.component, self.file_name))
    }
}

fn build_default_level() -> LogLevel {
    match env::var(constants::env::VAPOR_ENV)
        .ok()
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        Some("dev") => LogLevel::Debug,
        _ => LogLevel::Info,
    }
}

fn logs_directory() -> PathBuf {
    runtime_paths::logs_directory()
}

fn open_log_file(path: &std::path::Path) -> std::io::Result<File> {
    runtime_paths::ensure_private_file(path)?;
    OpenOptions::new().create(true).append(true).open(path)
}

fn sanitize_text(raw: &str) -> String {
    raw.replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

pub fn sanitize_diagnostic_text(raw: &str) -> String {
    redact_inline_secrets(sanitize_text(raw))
}

fn sanitize_message(raw: &str) -> String {
    sanitize_diagnostic_text(raw)
}

fn sanitize_metadata_value(key: &str, value: &str) -> String {
    if is_sensitive_key(key) {
        return "[REDACTED]".to_string();
    }

    sanitize_diagnostic_text(value)
}

fn is_sensitive_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    SENSITIVE_KEY_MARKERS
        .iter()
        .any(|marker| key.contains(marker))
}

fn redact_inline_secrets(raw: String) -> String {
    let lower = raw.to_ascii_lowercase();
    if INLINE_SECRET_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
    {
        "[REDACTED]".to_string()
    } else {
        raw
    }
}

const SENSITIVE_KEY_MARKERS: &[&str] = &[
    "api_key",
    "apikey",
    "auth_header",
    "authorization",
    "client_secret",
    "cookie",
    "credential",
    "keychain",
    "oauth",
    "password",
    "refresh",
    "secret",
    "session",
    "token",
];

const INLINE_SECRET_MARKERS: &[&str] = &[
    "access_token=",
    "api_key=",
    "api-key:",
    "apikey=",
    "authorization:",
    "bearer ",
    "client_secret=",
    "id_token=",
    "password=",
    "refresh_token=",
    "secret=",
    "session=",
    "set-cookie:",
    "token=",
    "x-api-key:",
    // JSON colon-quote forms (`"access_token": "ya29..."`): the `=`/`:`
    // markers above miss a token embedded in a JSON body, so one careless
    // log of an OAuth response body would leak verbatim.
    "\"access_token\"",
    "\"refresh_token\"",
    "\"id_token\"",
    "\"client_secret\"",
    "\"password\"",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_code_is_logged_and_a_key_that_names_a_credential_is_not() {
        // The OAuth error code (`invalid_grant`) is what a runbook looks
        // for; its key must not look like a credential to the redactor.
        assert!(!is_sensitive_key("error_code"));
        assert!(is_sensitive_key("oauth_error"));
        assert!(is_sensitive_key("refresh_token"));
    }

    #[test]
    fn parses_expected_log_levels() {
        assert_eq!(LogLevel::parse("debug"), Some(LogLevel::Debug));
        assert_eq!(LogLevel::parse("INFO"), Some(LogLevel::Info));
        assert_eq!(LogLevel::parse("warn"), Some(LogLevel::Warning));
        assert_eq!(LogLevel::parse("error"), Some(LogLevel::Error));
        assert_eq!(LogLevel::parse("verbose"), None);
    }

    #[test]
    fn sanitizes_control_characters() {
        let sanitized = sanitize_text("a\tb\nc\r");
        assert_eq!(sanitized, "a\\tb\\nc\\r");
    }

    #[test]
    fn redacts_sensitive_metadata_values() {
        assert_eq!(
            sanitize_metadata_value("auth_token", "secret-value"),
            "[REDACTED]"
        );
        assert_eq!(
            sanitize_metadata_value("note", "Bearer abc123"),
            "[REDACTED]"
        );
    }

    #[test]
    fn redacts_inline_secret_shapes_for_common_auth_patterns() {
        let redacted_markers = [
            "request body: access_token=abc123",
            "replied with Set-Cookie: session=xyz",
            "api_key=secret-123",
            "X-Api-Key: keep-private",
            "client_secret=shhh",
            "response: refresh_token=rotate-me",
            "request header Authorization: Bearer xyz",
            "header authorization: basic abc",
            "cached id_token=value",
        ];
        for input in redacted_markers {
            assert_eq!(
                sanitize_diagnostic_text(input),
                "[REDACTED]",
                "input should be redacted: {input}"
            );
        }

        assert_eq!(
            sanitize_diagnostic_text("routine event without secrets"),
            "routine event without secrets"
        );
    }

    #[test]
    fn redacts_json_shaped_token_bodies() {
        for input in [
            r#"token response: {"access_token": "ya29.abc", "expires_in": 3600}"#,
            r#"{"refresh_token":"1//rotate"}"#,
            r#"{"client_secret": "shhh"}"#,
        ] {
            assert_eq!(
                sanitize_diagnostic_text(input),
                "[REDACTED]",
                "JSON token body should be redacted: {input}"
            );
        }
    }

    #[test]
    fn metadata_keys_with_auth_related_markers_are_sensitive() {
        for key in [
            "api_key",
            "apiKey",
            "client_secret",
            "refresh_token",
            "session_id",
            "OAuth-State",
        ] {
            assert_eq!(
                sanitize_metadata_value(key, "value-should-not-leak"),
                "[REDACTED]",
                "key {key} should force metadata redaction"
            );
        }
    }

    #[test]
    fn opening_log_file_gracefully_fails_for_directory_path() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let directory_path = temp_dir.path().join("logs-as-directory");
        std::fs::create_dir_all(&directory_path).expect("create directory path");

        let result = open_log_file(&directory_path);

        assert!(result.is_err());
    }

    fn open_sink(path: &std::path::Path) -> LogSink {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open");
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        LogSink {
            file,
            path: path.to_path_buf(),
            written,
        }
    }

    #[test]
    fn rotation_moves_the_full_file_aside_and_reopens_empty() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("vapord.log");
        std::fs::write(&path, b"first generation\n").expect("seed");

        let mut sink = open_sink(&path);
        rotate_sink(&mut sink);

        assert_eq!(sink.written, 0, "reopened live file starts empty");
        assert_eq!(std::fs::read(&path).expect("live"), b"");
        assert_eq!(
            std::fs::read(rotated_path(&path, 1)).expect(".1"),
            b"first generation\n"
        );
    }

    #[test]
    fn rotation_cascades_generations_and_drops_the_oldest() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("vapord.log");
        let generations = constants::runtime::LOG_FILE_GENERATIONS;

        // Rotate one more time than we keep, tagging each live file so we
        // can tell which generation survived.
        for round in 0..=generations {
            std::fs::write(&path, format!("round {round}\n")).expect("seed");
            let mut sink = open_sink(&path);
            rotate_sink(&mut sink);
        }

        // Exactly `generations` rotated files exist; the very first round
        // has aged out.
        assert!(
            !rotated_path(&path, generations + 1).exists(),
            "no generation beyond the cap is kept"
        );
        assert_eq!(
            std::fs::read(rotated_path(&path, 1)).expect(".1"),
            format!("round {generations}\n").into_bytes(),
            "newest rotation is at .1"
        );
        assert_eq!(
            std::fs::read(rotated_path(&path, generations)).expect("oldest kept"),
            b"round 1\n",
            "oldest kept generation is round 1 (round 0 aged out)"
        );
    }

    /// A line that fills a log file, so that the file is set aside.
    fn fill(logger: &StructuredLogger) {
        let text = "x".repeat(constants::runtime::LOG_FILE_MAX_BYTES as usize);
        logger.log(LogLevel::Error, &text, &[]);
    }

    #[test]
    fn the_lines_of_two_components_stay_in_order_over_several_rotations() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("vapord.log");
        let loggers = ["vapord", "providers"]
            .map(|component| (component, StructuredLogger::at(component, path.clone())));
        let mut said = Vec::new();
        for round in 0..=constants::runtime::LOG_FILE_GENERATIONS {
            if round > 0 {
                // Each of the two sets the file aside in its turn.
                fill(&loggers[round as usize % 2].1);
            }
            for (component, logger) in &loggers {
                logger.log(LogLevel::Error, &format!("Line {round}"), &[]);
                said.push(format!("({component}): Line {round}."));
            }
        }

        let set_aside = (1..=constants::runtime::LOG_FILE_GENERATIONS).rev();
        let kept: String = set_aside
            .map(|generation| rotated_path(&path, generation))
            .chain([path.clone()])
            .map(|file| std::fs::read_to_string(file).expect("a kept file"))
            .collect();
        let kept: Vec<&str> = kept
            .lines()
            .filter_map(|line| line.split_once("[ERROR] "))
            .map(|(_, line)| line)
            .filter(|line| line.contains("Line"))
            .collect();
        assert_eq!(kept, said);
    }

    /// The older files with a text each, and what is in them now.
    fn older_files(path: &std::path::Path) -> impl Fn() -> bool {
        let files: Vec<PathBuf> = (1..=constants::runtime::LOG_FILE_GENERATIONS)
            .map(|generation| rotated_path(path, generation))
            .collect();
        let text = |file: &PathBuf| format!("older: {}", file.display());
        for file in &files {
            std::fs::write(file, text(file)).expect("older");
        }
        move || {
            files
                .iter()
                .all(|file| std::fs::read_to_string(file).is_ok_and(|found| found == text(file)))
        }
    }

    #[test]
    fn a_log_file_that_somebody_removed_comes_back_and_pushes_no_older_one_out() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("vapord.log");
        let logger = StructuredLogger::at("vapord", path.clone());
        let older_ones_stay = older_files(&path);
        std::fs::remove_file(&path).expect("remove");
        fill(&logger);
        for _ in 0..=constants::runtime::LOG_FILE_GENERATIONS {
            logger.log(LogLevel::Error, "Here again", &[]);
        }
        let live = std::fs::read_to_string(&path).expect("live");
        assert!(live.contains("Here again"));
        assert!(older_ones_stay());
    }

    #[test]
    fn a_file_that_another_process_set_aside_is_not_set_aside_again() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("vapord.log");
        let logger = StructuredLogger::at("vapord", path.clone());
        // The full file of this process got another name, and the other
        // process wrote in a new one.
        std::fs::rename(&path, dir.path().join("aside")).expect("aside");
        std::fs::write(&path, "The other process.\n").expect("live");
        let older_ones_stay = older_files(&path);
        fill(&logger);
        logger.log(LogLevel::Error, "In the same file", &[]);
        let live = std::fs::read_to_string(&path).expect("live");
        assert!(live.starts_with("The other process.\n"));
        assert!(live.contains("In the same file"));
        assert!(older_ones_stay());
    }

    #[test]
    fn a_live_file_of_another_process_counts_with_what_is_in_it() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let path = dir.path().join("vapord.log");
        let mut sink = open_sink(&path);
        sink.written = constants::runtime::LOG_FILE_MAX_BYTES;
        std::fs::rename(&path, dir.path().join("aside")).expect("aside");
        let theirs = "The other process.\n";
        std::fs::write(&path, theirs).expect("live");
        rotate_sink(&mut sink);
        assert_eq!(sink.written, theirs.len() as u64);
    }
}
