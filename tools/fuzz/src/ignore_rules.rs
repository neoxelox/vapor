//! Ignore rules, as a user writes them in `.gitignore`, `.vaporignore`,
//! and the rule lists of `vapor.json`, through the filter that the
//! watcher and the reconcile walk ask.
//!
//! The input is the text of the rules, then a NUL byte, then the paths
//! to ask about, one on each line. With no NUL byte the paths come from
//! the rules themselves. The text is the `.gitignore` of the root, the
//! `.vaporignore` of a folder under it, and the first rule list of
//! `vapor.json`, which it fills in place of the defaults, as a user's
//! own list does.

use std::fs;
use std::path::{Path, PathBuf};

use vapor_daemon::path_filter::{EventPathFilter, EventPathFilterOptions};
use vapor_shared::config::VaporConfig;
use vapor_shared::constants::filtering::{GIT_IGNORE_FILE_NAME, VAPOR_IGNORE_FILE_NAME};

/// The folder that holds the nested ignore file, and the start of its
/// name when the first path asked about gives it one.
const NESTED: &str = "nested";

/// Bounds the work of one input: each path is asked several times.
const MAX_PATHS: usize = 16;

/// Paths that are Vapor's own: no rule may let them sync.
const INTERNAL_PATHS: &[&str] = &[
    ".vapor-tmp-upload",
    "a/.vapor-tmp-dl-op1",
    "a/report.md.vapor-meta.json",
    ".vapor",
    ".vapor/trash/day/file.txt",
    "a/b/.vapor/logs/vapord.log",
];

pub fn ignore_rules(data: &[u8]) {
    let (rules, asked) = match data.iter().position(|byte| *byte == 0) {
        Some(split) => (&data[..split], Some(&data[split + 1..])),
        None => (data, None),
    };
    let text = String::from_utf8_lossy(rules);
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let paths = paths_to_ask(asked.map(String::from_utf8_lossy).as_deref(), &lines);

    let temp = tempfile::tempdir().expect("a temporary directory");
    let root = vapor_shared::paths::canonicalize(temp.path()).expect("a canonical root");
    let nested = nested_folder(&root, paths.first());
    fs::write(root.join(GIT_IGNORE_FILE_NAME), rules).expect("write .gitignore");
    fs::write(nested.join(VAPOR_IGNORE_FILE_NAME), rules).expect("write .vaporignore");

    let filter = filter_with(&root, &lines, None);
    let again = filter_with(&root, &lines, None);
    assert_eq!(
        filter.signature(),
        again.signature(),
        "two builds of the same rules differ"
    );

    for internal in INTERNAL_PATHS {
        let path = root.join(internal);
        for is_folder in [false, true] {
            assert!(
                filter.should_ignore_kind(&path, is_folder),
                "the rules let Vapor's own {internal} sync"
            );
            assert_eq!(
                filter.ignored_by_rule(&path, is_folder),
                None,
                "a rule claims Vapor's own {internal}"
            );
        }
    }

    for relative in &paths {
        let path = root.join(relative);
        for is_folder in [false, true] {
            let ignored = filter.should_ignore_kind(&path, is_folder);
            if !ignored {
                assert_eq!(
                    filter.ignored_by_rule(&path, is_folder),
                    None,
                    "a rule claims {} and it syncs",
                    relative.display()
                );
            }
            if folder_above_is_ignored(&filter, &root, relative) {
                assert!(
                    ignored,
                    "{} syncs under an ignored folder: the walk and the watcher disagree",
                    relative.display()
                );
            }
        }
    }

    if let Some(relative) = paths.first()
        && let Some(pattern) = literal_rule(relative)
    {
        last_rule_decides(&root, &lines, relative, &pattern);
        nested_rule_decides(&root, &nested, rules, &lines, relative, &pattern);
    }
}

/// The filter the daemon builds for `root`: `lines` first, then the
/// ignore files under the root, then `last`.
fn filter_with(root: &Path, lines: &[String], last: Option<String>) -> EventPathFilter {
    let config = VaporConfig {
        pre_ignore_rules: lines.to_vec(),
        post_ignore_rules: last.into_iter().collect(),
        ..VaporConfig::default()
    };
    EventPathFilter::for_watch_root(root, &EventPathFilterOptions::from_config(&config))
}

/// The paths to ask about: the lines after the NUL byte, or each rule
/// read as a path. Only names this OS can give a file: a watcher
/// reports no `.`, `..`, or NUL, and `\` is a separator on Windows
/// only.
fn paths_to_ask(asked: Option<&str>, rules: &[String]) -> Vec<PathBuf> {
    let candidates: Vec<&str> = match asked {
        Some(asked) => asked.lines().collect(),
        None => rules.iter().map(String::as_str).collect(),
    };
    candidates
        .into_iter()
        .filter_map(|line| {
            let names: Vec<&str> = line
                .split(std::path::is_separator)
                .filter(|name| !name.is_empty() && *name != "." && *name != "..")
                .collect();
            let nameable = !names.is_empty() && !line.contains('\0');
            nameable.then(|| names.iter().collect::<PathBuf>())
        })
        .take(MAX_PATHS)
        .collect()
}

/// A folder under the root whose name ends with the first name of the
/// first path asked about, when this OS keeps that name as it is
/// (Windows drops a dot or a space at the end). The prefix keeps it off
/// the names that the walk for ignore files skips (`.git`, `build`,
/// `node_modules`).
fn nested_folder(root: &Path, first: Option<&PathBuf>) -> PathBuf {
    if let Some(name) = first.and_then(|path| path.iter().next()) {
        let mut named = std::ffi::OsString::from(NESTED);
        named.push(name);
        let folder = root.join(&named);
        if fs::create_dir(&folder).is_ok() {
            let kept = fs::read_dir(root)
                .expect("list the root")
                .any(|entry| entry.is_ok_and(|entry| entry.file_name() == named));
            if kept {
                return folder;
            }
            let _ = fs::remove_dir(&folder);
        }
    }
    let folder = root.join(NESTED);
    fs::create_dir(&folder).expect("create the nested folder");
    folder
}

fn folder_above_is_ignored(filter: &EventPathFilter, root: &Path, relative: &Path) -> bool {
    relative
        .ancestors()
        .skip(1)
        .filter(|folder| !folder.as_os_str().is_empty())
        .any(|folder| filter.should_ignore_kind(&root.join(folder), true))
}

/// A rule that names `relative` from the folder of its ignore file and
/// nothing else. `None` for a name with a space at either end: a rule
/// is trimmed when it is read, so it cannot name one.
fn literal_rule(relative: &Path) -> Option<String> {
    let names: Vec<String> = relative
        .iter()
        .map(|name| escape(&name.to_string_lossy()))
        .collect();
    let pattern = format!("/{}", names.join("/"));
    (pattern.trim() == pattern).then_some(pattern)
}

/// A rule that names a path, written last, decides it: the path is out
/// of sync, and a `!` rule brings it back unless a folder above it is
/// out. A rule set that loses a rule on the way (a glob set that fails
/// to build, a name that the escape does not keep) breaks this.
fn last_rule_decides(root: &Path, lines: &[String], relative: &Path, pattern: &str) {
    let path = root.join(relative);
    let with_last = |last: String| filter_with(root, lines, Some(last));

    let ignored = with_last(pattern.to_string());
    for is_folder in [false, true] {
        assert!(
            ignored.should_ignore_kind(&path, is_folder),
            "{pattern} came last and {} syncs",
            relative.display()
        );
    }

    let included = with_last(format!("!{pattern}"));
    let above = folder_above_is_ignored(&included, root, relative);
    for is_folder in [false, true] {
        // No rule decides a path of Vapor's own: it never syncs.
        if ignored.ignored_by_rule(&path, is_folder).is_none() {
            continue;
        }
        assert_eq!(
            included.should_ignore_kind(&path, is_folder),
            above,
            "!{pattern} came last, and a folder above is ignored: {above}"
        );
    }
}

/// A rule at the end of the ignore file of a folder keeps the path it
/// names under that folder out of sync, whatever the name of the folder
/// and whatever else the file holds.
fn nested_rule_decides(
    root: &Path,
    nested: &Path,
    rules: &[u8],
    lines: &[String],
    relative: &Path,
    pattern: &str,
) {
    let mut file = rules.to_vec();
    file.push(b'\n');
    file.extend_from_slice(pattern.as_bytes());
    file.push(b'\n');
    fs::write(nested.join(VAPOR_IGNORE_FILE_NAME), file).expect("write .vaporignore");
    let filter = filter_with(root, lines, None);
    let path = nested.join(relative);
    for is_folder in [false, true] {
        assert!(
            filter.should_ignore_kind(&path, is_folder),
            "{pattern} came last in {} and {} syncs",
            nested.join(VAPOR_IGNORE_FILE_NAME).display(),
            path.display()
        );
    }
}

/// `name` as a glob that matches it and nothing else.
fn escape(name: &str) -> String {
    let mut escaped = String::with_capacity(name.len());
    for character in name.chars() {
        if matches!(character, '\\' | '*' | '?' | '[' | ']' | '{' | '}') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}
