//! Log hygiene. A healthy run emits no `[ERROR]` line and no warning
//! outside the set a scenario declares it expects.

use std::fs;
use std::io;
use std::path::Path;

use vapor_shared::constants::runtime::LOG_FILE_GENERATIONS;
use vapor_shared::logging::rotated_path;

/// Warnings a healthy daemon may emit on routine transitions. Empty:
/// a healthy run has a warning budget of zero. Never grows without a
/// comment naming the transition and the task that demotes it.
pub const ROUTINE_WARNINGS: &[&str] = &[];

#[derive(Clone, Debug, Default)]
pub struct LogReport {
    pub errors: Vec<String>,
    pub unexpected_warnings: Vec<String>,
    pub warning_count: usize,
    pub line_count: usize,
}

impl LogReport {
    pub fn is_clean(&self) -> bool {
        self.errors.is_empty() && self.unexpected_warnings.is_empty()
    }
}

/// The line of a daemon that lost its cloud folder. It has a routine
/// level, because the look that follows writes a warning with the cause.
const LOST_CLOUD_ROOT: &str = "Cloud root became unavailable";

/// The warnings with such a cause. With none of them the daemon lost a
/// folder that was in place, and the line counts as a warning.
const CAUSES_OF_A_LOST_ROOT: &[&str] = &[
    "Sync root is missing",
    "Sync root replaced",
    "The cloud folder cannot be checked",
];

/// The text of the log at `path` and of each file that rotation set aside,
/// the oldest first. The newest is read first: a rotation in between then
/// gives a text two times and hides none.
pub fn kept_texts(path: &Path) -> io::Result<Vec<String>> {
    let set_aside = (1..=LOG_FILE_GENERATIONS).map(|generation| rotated_path(path, generation));
    let mut texts = Vec::new();
    for file in std::iter::once(path.to_path_buf()).chain(set_aside) {
        texts.extend(text_of(&file)?);
    }
    texts.reverse();
    Ok(texts)
}

/// The text of one log file. `None` when there is no such file.
pub fn text_of(file: &Path) -> io::Result<Option<String>> {
    match fs::read(file) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Scans one daemon log, with the files that rotation set aside. `allowed`
/// are substrings of warning lines the caller expects on top of
/// [`ROUTINE_WARNINGS`]; `allowed_errors` the same for errors (only a
/// scenario that provokes an error uses it).
pub fn scan(path: &Path, allowed: &[String], allowed_errors: &[String]) -> LogReport {
    let texts = kept_texts(path).unwrap_or_default();
    scan_texts(&texts, allowed, allowed_errors)
}

/// [`scan`] for texts in hand, the oldest first.
pub fn scan_texts(texts: &[String], allowed: &[String], allowed_errors: &[String]) -> LogReport {
    let mut report = LogReport::default();
    let lines = || texts.iter().flat_map(|text| text.lines());
    let has_a_cause = lines().any(|line| {
        line.contains("[WARNING]")
            && CAUSES_OF_A_LOST_ROOT
                .iter()
                .any(|cause| line.contains(cause))
    });
    for line in lines() {
        report.line_count += 1;
        if line.contains("[ERROR]") {
            if !allowed_errors
                .iter()
                .any(|pattern| line.contains(pattern.as_str()))
            {
                report.errors.push(line.to_string());
            }
        } else if line.contains("[WARNING]") || (!has_a_cause && line.contains(LOST_CLOUD_ROOT)) {
            report.warning_count += 1;
            let routine = ROUTINE_WARNINGS
                .iter()
                .any(|pattern| line.contains(pattern));
            let expected = allowed
                .iter()
                .any(|pattern| line.contains(pattern.as_str()));
            if !routine && !expected {
                report.unexpected_warnings.push(line.to_string());
            }
        }
    }
    report
}

/// Last `n` lines of a file, for diagnostics.
pub fn tail(path: &Path, n: usize) -> Vec<String> {
    let Ok(contents) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let lines: Vec<&str> = contents.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..]
        .iter()
        .map(|line| (*line).to_string())
        .collect()
}

/// The last `n` lines that say something: the daemon's once-a-second
/// polling-permission debug line is left out, since a tail made of it
/// hides the events that matter.
pub fn tail_of_interest(path: &Path, n: usize) -> Vec<String> {
    let Ok(contents) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let lines: Vec<&str> = contents
        .lines()
        .filter(|line| !line.contains("Evaluated remote polling permission"))
        .collect();
    let start = lines.len().saturating_sub(n);
    lines[start..]
        .iter()
        .map(|line| (*line).to_string())
        .collect()
}

/// `true` when any line of the file contains `needle`.
pub fn contains(path: &Path, needle: &str) -> bool {
    fs::read_to_string(path)
        .map(|contents| contents.lines().any(|line| line.contains(needle)))
        .unwrap_or(false)
}

/// `true` when one line of the file contains each of `parts`.
pub fn has_line(path: &Path, parts: &[&str]) -> bool {
    fs::read_to_string(path).is_ok_and(|contents| {
        contents
            .lines()
            .any(|line| parts.iter().all(|part| line.contains(part)))
    })
}

/// The last line containing `needle`, if any.
pub fn last_line_containing(path: &Path, needle: &str) -> Option<String> {
    let contents = fs::read_to_string(path).ok()?;
    contents
        .lines()
        .rfind(|line| line.contains(needle))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon that loses a cloud folder that is in place gives no cause
    /// for it, and finds the folder again at the next look.
    #[test]
    fn a_lost_cloud_root_needs_a_cause() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let log = dir.path().join("daemon.log");
        let lost = format!("1 [INFO] (vapord): {LOST_CLOUD_ROOT}; blocking sync work\n");
        let cause = "2 [WARNING] (vapord): Sync root replaced; holding the profile\n";
        let allowed = ["Sync root replaced".to_string()];
        for (lines, clean) in [(lost.clone(), false), (lost + cause, true)] {
            fs::write(&log, &lines).expect("log");
            assert_eq!(scan(&log, &allowed, &[]).is_clean(), clean, "{lines}");
        }
    }

    #[test]
    fn an_error_in_a_file_that_rotation_set_aside_is_an_error_of_the_run() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let log = dir.path().join("daemon.log");
        let line = |number: u32| format!("{number} [ERROR] (vapord): Something failed.\n");
        fs::write(&log, line(9)).expect("log");
        for generation in 1..=LOG_FILE_GENERATIONS {
            fs::write(rotated_path(&log, generation), line(generation)).expect("log");
        }
        let errors = scan(&log, &[], &[]).errors;
        let expected: Vec<String> = [3, 2, 1, 9].map(|n| line(n).trim().to_string()).into();
        assert_eq!(errors, expected, "the oldest first");
    }
}
