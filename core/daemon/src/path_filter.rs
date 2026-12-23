use std::fs;
use std::path::{Path, PathBuf};

use globset::{Candidate, Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use vapor_shared::constants;

use crate::logging;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventPathFilterOptions {
    pub use_gitignore: bool,
    pub use_vaporignore: bool,
    pub pre_user_rules: Vec<String>,
    pub post_user_rules: Vec<String>,
}

impl Default for EventPathFilterOptions {
    fn default() -> Self {
        Self {
            use_gitignore: true,
            use_vaporignore: true,
            pre_user_rules: vapor_shared::config::default_pre_ignore_rules(),
            post_user_rules: Vec::new(),
        }
    }
}

impl EventPathFilterOptions {
    /// The filter options `vapor.json` sets (defaults already baked into
    /// [`vapor_shared::config::VaporConfig`]).
    pub fn from_config(config: &vapor_shared::config::VaporConfig) -> Self {
        Self {
            use_gitignore: config.use_gitignore,
            use_vaporignore: config.use_vaporignore,
            pre_user_rules: parse_rule_lines(&config.pre_ignore_rules),
            post_user_rules: parse_rule_lines(&config.post_ignore_rules),
        }
    }
}

fn parse_rule_lines(rules: &[String]) -> Vec<String> {
    rules
        .iter()
        // A rule in a wrong form stays, so that the log can name it.
        .map(|rule| trim_rule(rule).unwrap_or(rule))
        .filter(|rule| !rule.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RuleAction {
    Ignore,
    Allow,
}

#[derive(Debug)]
struct CompiledRule {
    action: RuleAction,
    globs: Vec<RuleGlob>,
    /// The rule as it was written (`build/`, `*.log`), for the list of
    /// what the rules hide.
    pattern: String,
    /// The ignore file and the line the rule came from; `None` for a
    /// rule of `vapor.json`.
    origin: Option<(PathBuf, usize)>,
}

/// One glob of a rule.
#[derive(Debug)]
struct RuleGlob {
    glob: Glob,
    reach: GlobReach,
}

/// What a glob says about a path that it matches.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum GlobReach {
    /// The rule names the path.
    Path,
    /// The rule names the path when it is a folder: a rule that ends in
    /// `/`, so `build/` does not hide a file named `build`.
    Folder,
    /// The rule names a folder above the path. A hidden folder hides what
    /// is under it. A `!` rule shows what it names and nothing else: with
    /// `!build/`, a file in `build` that another rule hides stays hidden.
    Below,
}

#[derive(Clone, Copy, Debug)]
struct GlobOwner {
    rule: usize,
    action: RuleAction,
    reach: GlobReach,
}

#[derive(Debug)]
pub struct EventPathFilter {
    watch_root: PathBuf,
    rules: Vec<CompiledRule>,
    matcher: RuleMatcher,
    /// The globs of the ignore rules, matched with a compare that folds
    /// case; `None` when one of them did not build.
    folded: Option<RuleMatcher>,
    /// The ignore files these rules were read from, each with the
    /// state it had then. A walk that meets an ignore file in another
    /// state, or one that is not here, holds rules that are not in
    /// force yet.
    ignore_files: std::collections::BTreeMap<PathBuf, IgnoreFileState>,
    unknown_rules: UnknownRulesByFolder,
}

/// The folders whose rules are not known, by their [`lookup_key`].
type UnknownRulesByFolder = std::collections::BTreeMap<PathBuf, Vec<UnknownRules>>;

/// `path` under a key that it shares with each other spelling that a
/// volume can take for it: work can name a folder in another way than the
/// disk does.
///
/// Each name is composed (NFC) and in lower case, then in upper case, then
/// composed and in lower case again. The way through upper case gives the
/// full case folding of Unicode, which one step to lower case does not:
/// `straße` and `STRASSE` share a key, and so do the two small sigmas. A
/// volume can keep such names apart, so a shared key decides nothing: the
/// disk says which spellings are one folder ([`names_the_folder`]).
fn lookup_key(path: &Path) -> PathBuf {
    crate::name_collision::folded_path(path)
        .components()
        .map(|component| match component.as_os_str().to_str() {
            Some(name) => crate::name_collision::fold(&name.to_uppercase()).into(),
            None => component.as_os_str().to_os_string(),
        })
        .collect()
}

/// How the reason ends of a folder whose ignore file cannot be read.
const UNREAD_IGNORE_FILE_END: &str = "; its folder syncs when Vapor can read it";
/// How the reason ends of a folder that cannot be listed.
const UNLISTED_FOLDER_END: &str = "; it syncs when Vapor can list it";

/// Why the ignore rules of a folder are not known: the folder holds an
/// ignore file that cannot be read, or it cannot be listed, so an ignore
/// file in it stays unseen. Nothing in the folder syncs until they are
/// known: a copy that went to the cloud against a rule cannot be taken
/// back, and a wait can end.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnknownRules {
    /// The folder.
    pub folder: PathBuf,
    /// The ignore file; `None` when the folder cannot be listed.
    pub ignore_file: Option<PathBuf>,
    /// What stopped the read.
    pub cause: String,
}

impl UnknownRules {
    /// `folder` cannot be listed for `error`.
    pub fn refused_listing(folder: &Path, error: &std::io::Error) -> Self {
        Self::unlisted_folder(folder, cause_of(error))
    }

    pub(crate) fn unlisted_folder(folder: &Path, cause: String) -> Self {
        Self {
            folder: folder.to_path_buf(),
            ignore_file: None,
            cause,
        }
    }

    /// The ignore file, or the folder when it cannot be listed.
    pub fn path(&self) -> &Path {
        self.ignore_file.as_deref().unwrap_or(&self.folder)
    }

    /// Why nothing in the folder syncs, for a user to act on.
    pub fn reason(&self) -> String {
        match &self.ignore_file {
            Some(file) => format!(
                "{}{}: {}{UNREAD_IGNORE_FILE_END}",
                constants::engine::UNREAD_IGNORE_FILE_PREFIX,
                file.display(),
                self.cause
            ),
            None => format!(
                "{}{}: {}{UNLISTED_FOLDER_END}",
                constants::engine::UNLISTED_FOLDER_PREFIX,
                self.folder.display(),
                self.cause
            ),
        }
    }

    /// Where the path of a [`Self::reason`] in `text` starts and ends: a
    /// path can hold spaces, so its words do not say it. `None` for a
    /// text with no such reason.
    pub fn path_in_reason(text: &str) -> Option<(usize, usize)> {
        let start = [
            constants::engine::UNREAD_IGNORE_FILE_PREFIX,
            constants::engine::UNLISTED_FOLDER_PREFIX,
        ]
        .into_iter()
        .find_map(|prefix| text.find(prefix).map(|at| at + prefix.len()))?;
        let rest = &text[start..];
        // The cause is between the path and the end, after a colon. A
        // reason that was cut can end inside its path.
        let path = [UNREAD_IGNORE_FILE_END, UNLISTED_FOLDER_END]
            .into_iter()
            .filter_map(|end| rest.rfind(end))
            .max()
            .and_then(|end| rest[..end].rfind(": "))
            .unwrap_or(rest.len());
        Some((start, start + path))
    }

    /// Whether what stopped the read is over: the file can be read or is
    /// gone, the folder can be listed or is gone. Reads the file, so it
    /// runs on a worker.
    pub(crate) fn can_be_known_now(&self) -> bool {
        match &self.ignore_file {
            Some(file) => !matches!(read_ignore_file(file), IgnoreFileRead::Refused(_)),
            None => !matches!(list_folder(&self.folder), Listed::Refused(_)),
        }
    }
}

/// Whether a look at a path failed because nothing is at it: nothing has
/// the name, or a file has the name of a folder above it.
pub(crate) fn nothing_is_there(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// `error` in words for a user.
pub(crate) fn cause_of(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => "permission denied".to_string(),
        _ => error.to_string(),
    }
}

/// What tells one version of an ignore file from the next: its
/// modification time and its size.
pub(crate) type IgnoreFileState = (Option<std::time::SystemTime>, u64);

/// The state of the ignore file at `path`; `None` when none is there. A
/// link counts by the file that it names, and one that names no file is
/// an ignore file that cannot be read. A folder with the name is none.
pub(crate) fn ignore_file_state(path: &Path) -> Option<IgnoreFileState> {
    let entry = fs::symlink_metadata(path).ok()?;
    let read = if entry.file_type().is_symlink() {
        match fs::metadata(path) {
            Ok(target) if target.is_file() => target,
            _ => return Some((None, 0)),
        }
    } else {
        entry
    };
    read.is_file().then(|| (read.modified().ok(), read.len()))
}

/// What a read of an ignore file gave.
enum IgnoreFileRead {
    Read(Vec<u8>),
    /// No ignore file is there.
    Gone,
    Refused(String),
}

fn read_ignore_file(path: &Path) -> IgnoreFileRead {
    let is_link = match fs::symlink_metadata(path) {
        Ok(entry) if entry.file_type().is_symlink() => true,
        Ok(entry) if entry.is_file() => false,
        Ok(_) => return IgnoreFileRead::Gone,
        Err(error) if nothing_is_there(&error) => return IgnoreFileRead::Gone,
        Err(error) => return IgnoreFileRead::Refused(cause_of(&error)),
    };
    // Only a file is opened: a read of a pipe that a link leads to does
    // not end.
    let read = fs::metadata(path).and_then(|target| match target.is_file() {
        true => fs::read(path).map(Some),
        false => Ok(None),
    });
    match read {
        Ok(Some(bytes)) => IgnoreFileRead::Read(bytes),
        Ok(None) => {
            IgnoreFileRead::Refused("it is a link to something that is no file".to_string())
        }
        Err(error) if nothing_is_there(&error) && is_link => {
            IgnoreFileRead::Refused("it is a link to nothing".to_string())
        }
        Err(error) if nothing_is_there(&error) => IgnoreFileRead::Gone,
        Err(error) => IgnoreFileRead::Refused(cause_of(&error)),
    }
}

/// What a listing of a folder gave.
enum Listed {
    Entries(Vec<(PathBuf, fs::FileType)>),
    Gone,
    Refused(String),
}

/// The entries of `folder` with the kind of each. A listing that ends in
/// the middle is refused as a whole: what it left out can be an ignore
/// file.
fn list_folder(folder: &Path) -> Listed {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if nothing_is_there(&error) => return Listed::Gone,
        Err(error) => return Listed::Refused(cause_of(&error)),
    };
    let mut listed = Vec::new();
    for entry in entries {
        match entry.and_then(|entry| Ok((entry.path(), entry.file_type()?))) {
            Ok(entry) => listed.push(entry),
            Err(error) if nothing_is_there(&error) => {}
            Err(error) => return Listed::Refused(cause_of(&error)),
        }
    }
    Listed::Entries(listed)
}

/// The most globs in one automaton. A set of globs compiles into one
/// automaton, and past a size the regex engine refuses to build it, so
/// a filter with more globs holds several sets.
const GLOBS_PER_SET: usize = 4096;

/// How much of a rule that is left out the log shows.
const LOGGED_PATTERN_CHARS: usize = 80;

/// Every rule glob, compiled into sets that are matched on the fs-watch
/// callback thread. Each glob keeps the rule it came from, so the last
/// rule that matches wins over all the sets as it does in one.
#[derive(Debug)]
struct RuleMatcher {
    sets: Vec<(GlobSet, Vec<GlobOwner>)>,
}

/// The last rules that match one path.
#[derive(Clone, Copy, Debug, Default)]
struct LastMatches {
    /// The last rule that names the path when it is a file.
    as_file: Option<usize>,
    /// The last rule that names the path when it is a folder.
    as_folder: Option<usize>,
    /// The last ignore rule that names a folder above the path.
    hides_above: Option<usize>,
    /// The last `!` rule that names a folder above the path.
    shows_above: Option<usize>,
}

impl RuleMatcher {
    /// The sets for `rules`, at most `globs_per_set` globs each, and the
    /// rules left out: those with a glob that does not build even in a
    /// set of its own. A rule is left out whole, so none applies in part.
    fn build(rules: &[CompiledRule], globs_per_set: usize) -> (Self, Vec<usize>) {
        Self::build_with(rules, globs_per_set, build_glob_set)
    }

    fn build_with(
        rules: &[CompiledRule],
        globs_per_set: usize,
        build_set: SetBuilder,
    ) -> (Self, Vec<usize>) {
        let mut left_out = std::collections::BTreeSet::new();
        loop {
            let globs: Vec<(&Glob, GlobOwner)> = rules
                .iter()
                .enumerate()
                .filter(|(rule, _)| !left_out.contains(rule))
                .flat_map(|(rule, compiled)| {
                    compiled.globs.iter().map(move |rule_glob| {
                        let owner = GlobOwner {
                            rule,
                            action: compiled.action,
                            reach: rule_glob.reach,
                        };
                        (&rule_glob.glob, owner)
                    })
                })
                .collect();
            let mut sets = Vec::new();
            let mut failed = Vec::new();
            for chunk in globs.chunks(globs_per_set.max(1)) {
                build_sets(chunk, build_set, &mut sets, &mut failed);
            }
            if failed.is_empty() {
                return (Self { sets }, left_out.into_iter().collect());
            }
            left_out.extend(failed);
        }
    }

    fn last_matches(&self, normalized: &str) -> LastMatches {
        let mut last = LastMatches::default();
        let candidate = Candidate::new(normalized);
        for (set, owners) in &self.sets {
            for glob_index in set.matches_candidate(&candidate) {
                let owner = owners[glob_index];
                let rule = Some(owner.rule);
                match owner.reach {
                    GlobReach::Path => {
                        last.as_file = last.as_file.max(rule);
                        last.as_folder = last.as_folder.max(rule);
                    }
                    GlobReach::Folder => last.as_folder = last.as_folder.max(rule),
                    GlobReach::Below => match owner.action {
                        RuleAction::Ignore => last.hides_above = last.hides_above.max(rule),
                        RuleAction::Allow => last.shows_above = last.shows_above.max(rule),
                    },
                }
            }
        }
        last
    }
}

/// Builds one set of globs; `None` when the set does not build.
type SetBuilder = fn(&[(&Glob, GlobOwner)]) -> Option<GlobSet>;

fn build_glob_set(globs: &[(&Glob, GlobOwner)]) -> Option<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for (glob, _) in globs {
        builder.add((*glob).clone());
    }
    builder.build().ok()
}

/// `globs` as one set or, when that does not build, as two halves, down
/// to one glob. The rule of a glob that does not build alone goes to
/// `failed`.
fn build_sets(
    globs: &[(&Glob, GlobOwner)],
    build_set: SetBuilder,
    sets: &mut Vec<(GlobSet, Vec<GlobOwner>)>,
    failed: &mut Vec<usize>,
) {
    match build_set(globs) {
        Some(set) => sets.push((set, globs.iter().map(|(_, owner)| *owner).collect())),
        None if globs.len() > 1 => {
            let (first, second) = globs.split_at(globs.len() / 2);
            build_sets(first, build_set, sets, failed);
            build_sets(second, build_set, sets, failed);
        }
        None => failed.extend(globs.iter().map(|(_, owner)| owner.rule)),
    }
}

/// The rule that takes the path `normalized` (relative to the watch
/// root) out of scope, or `None` when the path is in scope. `is_folder`
/// is asked only when the kind of the path decides.
///
/// The rules mean what they mean in git. The last rule that names a path
/// decides it, and a path under a hidden folder is hidden, whatever
/// names it. The watcher and the reconcile walk both decide here, so a
/// file is in scope for both or for neither.
fn ignoring_rule(
    rules: &[CompiledRule],
    matcher: &RuleMatcher,
    normalized: &str,
    is_folder: &dyn Fn() -> bool,
) -> Option<usize> {
    let hides = |rule: &usize| rules[*rule].action == RuleAction::Ignore;
    let own = matcher.last_matches(normalized);
    if own.hides_above.is_some() {
        // One look at the whole path is enough, unless a later `!` rule
        // names a folder above it too. Then it can be the same folder, and
        // the folders are asked one by one.
        if own.hides_above > own.shows_above {
            return own.hides_above;
        }
        let hidden_above = normalized.match_indices('/').find_map(|(end, _)| {
            matcher
                .last_matches(&normalized[..end])
                .as_folder
                .filter(hides)
        });
        if hidden_above.is_some() {
            return hidden_above;
        }
    }
    let named_by = if own.as_file != own.as_folder && is_folder() {
        own.as_folder
    } else {
        own.as_file
    };
    named_by.filter(hides)
}

impl EventPathFilter {
    pub fn for_watch_root(watch_root: &Path, options: &EventPathFilterOptions) -> Self {
        Self::build(watch_root, options, true)
    }

    /// The rules `vapor.json` gives, with no ignore file read: what is
    /// in force until the walk for the ignore files of the tree is
    /// done.
    pub(crate) fn without_ignore_files(
        watch_root: &Path,
        options: &EventPathFilterOptions,
    ) -> Self {
        Self::build(watch_root, options, false)
    }

    fn build(watch_root: &Path, options: &EventPathFilterOptions, read_ignore_files: bool) -> Self {
        Self::build_in_sets(watch_root, options, read_ignore_files, GLOBS_PER_SET)
    }

    fn build_in_sets(
        watch_root: &Path,
        options: &EventPathFilterOptions,
        read_ignore_files: bool,
        globs_per_set: usize,
    ) -> Self {
        let first = RuleSet::of_user_rules(&options.pre_user_rules, globs_per_set);
        let last = RuleSet::of_user_rules(&options.post_user_rules, globs_per_set);
        let mut found = if read_ignore_files {
            FoundIgnoreFiles::under(watch_root, options, &first, &last, globs_per_set)
        } else {
            FoundIgnoreFiles::default()
        };
        let rules = found.take_rules(first, last);
        let files_named = |file_name: &str| {
            let is_one = |path: &&PathBuf| path.file_name().is_some_and(|name| name == file_name);
            found.states.keys().filter(is_one).count().to_string()
        };

        logging::info(
            "Initialized filesystem path filter",
            &[
                ("watch_root", watch_root.display().to_string()),
                ("ignore_files_read", read_ignore_files.to_string()),
                ("rule_count", rules.len().to_string()),
                ("use_gitignore", options.use_gitignore.to_string()),
                ("use_vaporignore", options.use_vaporignore.to_string()),
                (
                    "pre_user_rule_count",
                    options.pre_user_rules.len().to_string(),
                ),
                (
                    "post_user_rule_count",
                    options.post_user_rules.len().to_string(),
                ),
                (
                    "gitignore_file_count",
                    files_named(constants::filtering::GIT_IGNORE_FILE_NAME),
                ),
                (
                    "vaporignore_file_count",
                    files_named(constants::filtering::VAPOR_IGNORE_FILE_NAME),
                ),
                ("folders_listed", found.folders_listed.to_string()),
            ],
        );

        let (matcher, left_out) = RuleMatcher::build(&rules, globs_per_set);
        if !left_out.is_empty() {
            let named: Vec<String> = left_out
                .iter()
                .map(|index| {
                    let rule = &rules[*index];
                    // Only a rule of hundreds of kilobytes is left out: the
                    // log names it by its start.
                    let start: String = rule.pattern.chars().take(LOGGED_PATTERN_CHARS).collect();
                    match &rule.origin {
                        Some((path, line)) => format!("{}:{line}: {start}", path.display()),
                        None => format!("vapor.json: {start}"),
                    }
                })
                .collect();
            logging::warning(
                "Skipping ignore rules that are too large to match",
                &[
                    ("watch_root", watch_root.display().to_string()),
                    ("count", left_out.len().to_string()),
                    ("rules", named.join("; ")),
                ],
            );
        }
        let folded = folded_ignore_matcher(&rules, &left_out, globs_per_set, build_glob_set);
        Self {
            watch_root: watch_root.to_path_buf(),
            rules,
            matcher,
            folded,
            ignore_files: found.states,
            unknown_rules: found.unknown_rules,
        }
    }

    /// Whether the rules of some folder are not known.
    pub(crate) fn has_unknown_rules(&self) -> bool {
        !self.unknown_rules.is_empty()
    }

    /// Each ignore file that could not be read, and each folder that
    /// could not be listed for its ignore files.
    pub fn unknown_rules(&self) -> impl Iterator<Item = &UnknownRules> {
        self.unknown_rules.values().flatten()
    }

    /// The folders whose rules are not known. A folder in another one
    /// is left out: that one stands for it.
    pub(crate) fn folders_with_unknown_rules(&self) -> Vec<&UnknownRules> {
        let mut folders = Vec::new();
        for here in self.unknown_rules.values() {
            for (index, why) in here.iter().enumerate() {
                if here[..index].iter().all(|known| known.folder != why.folder)
                    && self.unknown_rules_above(&why.folder).is_none()
                {
                    folders.push(why);
                }
            }
        }
        folders
    }

    /// The folder above `path` whose rules are not known: the one
    /// nearest to the root. A folder does not count for its own path,
    /// because the rules of the folder above it decide for its name.
    pub(crate) fn unknown_rules_above(&self, path: &Path) -> Option<&UnknownRules> {
        self.outermost_unknown(path, 1)
    }

    /// [`Self::unknown_rules_above`], with `folder` itself.
    pub(crate) fn unknown_rules_at_or_above(&self, folder: &Path) -> Option<&UnknownRules> {
        self.outermost_unknown(folder, 0)
    }

    /// `levels_up` says how many names at the end of `path` are left out.
    fn outermost_unknown(&self, path: &Path, levels_up: usize) -> Option<&UnknownRules> {
        if self.unknown_rules.is_empty() {
            return None;
        }
        let folded = lookup_key(path);
        path.ancestors()
            .zip(folded.ancestors())
            .skip(levels_up)
            .filter_map(|(spelled, folded)| {
                self.unknown_rules
                    .get(folded)?
                    .iter()
                    .find(|why| names_the_folder(spelled, &why.folder))
            })
            .last()
    }

    /// The entry at `old` is at `new` now. Each folder at `old` or under it
    /// whose rules are not known is known by its new path from now on.
    /// `false` when there is none.
    ///
    /// Nothing is at `old` any more, so the disk cannot say whether a
    /// folder that is known by another spelling was in it. One that is
    /// gone from its path was.
    pub(crate) fn move_unknown_rules(&mut self, old: &Path, new: &Path) -> bool {
        let depth = old.components().count();
        let key = lookup_key(old);
        let mut moved = Vec::new();
        self.unknown_rules.retain(|folder, here| {
            if folder.starts_with(&key) {
                here.retain(|why| {
                    let went_along = why.folder.starts_with(old)
                        || fs::symlink_metadata(&why.folder)
                            .is_err_and(|error| nothing_is_there(&error));
                    if went_along {
                        moved.push(why.clone());
                    }
                    !went_along
                });
            }
            !here.is_empty()
        });
        if moved.is_empty() {
            return false;
        }
        let at_its_new_path = |path: &Path| {
            path.components()
                .skip(depth)
                .fold(new.to_path_buf(), |path, name| path.join(name))
        };
        for why in moved {
            let why = UnknownRules {
                folder: at_its_new_path(&why.folder),
                ignore_file: why.ignore_file.as_deref().map(at_its_new_path),
                cause: why.cause,
            };
            self.unknown_rules
                .entry(lookup_key(&why.folder))
                .or_default()
                .push(why);
        }
        true
    }

    /// The folders at `path` or under it whose rules are not known.
    pub(crate) fn unknown_rules_at_or_under(&self, path: &Path) -> Vec<&UnknownRules> {
        if self.unknown_rules.is_empty() {
            return Vec::new();
        }
        let folded = lookup_key(path);
        self.unknown_rules
            .range::<Path, _>((
                std::ops::Bound::Included(folded.as_path()),
                std::ops::Bound::Unbounded,
            ))
            .take_while(|(folder, _)| folder.starts_with(&folded))
            .flat_map(|(folder, here)| {
                let below = folder.components().count() - folded.components().count();
                here.iter().filter(move |why| {
                    why.folder
                        .ancestors()
                        .nth(below)
                        .is_some_and(|above| names_the_folder(path, above))
                })
            })
            .collect()
    }

    /// Whether these rules were read from the ignore file at `path` in
    /// the state it has now.
    pub(crate) fn has_loaded(&self, path: &Path, state: IgnoreFileState) -> bool {
        self.ignore_files.get(path) == Some(&state)
    }

    /// Whether `path` is out of scope. For a path whose kind the caller
    /// does not know: the filesystem is asked whether it is a folder,
    /// and only when a folder rule (`build/`) names the path itself. A
    /// path that is not there counts as a file.
    pub fn should_ignore(&self, path: &Path) -> bool {
        self.ignores(path, &|| {
            fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
        })
    }

    /// [`Self::should_ignore`] for a path whose kind the caller knows:
    /// a directory entry it just listed, a cloud entry.
    pub fn should_ignore_kind(&self, path: &Path, is_folder: bool) -> bool {
        self.ignores(path, &|| is_folder)
    }

    fn ignores(&self, path: &Path, is_folder: &dyn Fn() -> bool) -> bool {
        self.is_internal(path) || self.deciding_rule(path, is_folder).is_some()
    }

    /// Engine-internal artifacts (atomic-write temp files, op-id
    /// side-files) and Vapor's own directories, each with everything
    /// under it. They are unconditionally invisible: loop prevention
    /// depends on them never becoming intents, so no user rule may
    /// re-include them. A folder that has the name of an artifact
    /// takes what it holds with it: the walk does not enter it, so the
    /// watcher must not send what is inside either.
    fn is_internal(&self, path: &Path) -> bool {
        if is_internal_artifact(path) {
            return true;
        }
        let Ok(relative_path) = path.strip_prefix(&self.watch_root) else {
            return false;
        };
        relative_path
            .components()
            .any(|component| component.as_os_str().to_str().is_some_and(is_internal_name))
    }

    fn deciding_rule(&self, path: &Path, is_folder: &dyn Fn() -> bool) -> Option<usize> {
        let relative_path = path.strip_prefix(&self.watch_root).ok()?;
        let normalized_relative_path = normalize_relative_path(relative_path);
        if normalized_relative_path.is_empty() {
            return None;
        }
        ignoring_rule(
            &self.rules,
            &self.matcher,
            &normalized_relative_path,
            is_folder,
        )
    }

    /// Whether a rule or one of Vapor's own names may hide `path` under
    /// another spelling of its names: a glob of an ignore rule matches
    /// it with a compare that folds ASCII capitals, or a name of it folds
    /// to one of Vapor's own. The globs fold no other letter and no
    /// Unicode form, so a path with a name that is not ASCII may always
    /// be hidden. A check in memory, so that only such a path costs a
    /// look at how the disk spells it. A negation can only take a path
    /// back, so it is left out: the answer is `true` for every path that
    /// is hidden under some spelling.
    pub fn may_hide_another_spelling_of(&self, path: &Path) -> bool {
        let Ok(relative_path) = path.strip_prefix(&self.watch_root) else {
            return false;
        };
        if !relative_path.as_os_str().is_ascii() {
            return true;
        }
        if relative_path.components().any(|component| {
            component
                .as_os_str()
                .to_str()
                .is_some_and(|name| is_internal_name(&vapor_shared::paths::fold_name(name)))
        }) {
            return true;
        }
        let Some(folded) = &self.folded else {
            return true;
        };
        let normalized = normalize_relative_path(relative_path);
        !normalized.is_empty() && folded.sets.iter().any(|(set, _)| set.is_match(&normalized))
    }

    /// The rule, as it was written, that keeps `path` out of sync:
    /// `build/`, `*.log`. `None` for a path that syncs, and for one of
    /// Vapor's own files, which no rule decides and no user misses.
    pub fn ignored_by_rule(&self, path: &Path, is_folder: bool) -> Option<&str> {
        if self.is_internal(path) {
            return None;
        }
        self.deciding_rule(path, &|| is_folder)
            .map(|index| self.rules[index].pattern.as_str())
    }

    /// The rules in the order they apply, as text. Two filters with the
    /// same signature decide every path the same way.
    pub fn signature(&self) -> Vec<String> {
        self.rules
            .iter()
            .flat_map(|rule| {
                rule.globs.iter().map(move |rule_glob| {
                    format!(
                        "{}{}{}",
                        match rule.action {
                            RuleAction::Ignore => '-',
                            RuleAction::Allow => '+',
                        },
                        match rule_glob.reach {
                            GlobReach::Path => ":",
                            GlobReach::Folder => "d:",
                            GlobReach::Below => "b:",
                        },
                        rule_glob.glob.glob()
                    )
                })
            })
            .collect()
    }
}

/// Whether `spelled` is the path of `folder`, a folder of this device
/// with the same [`lookup_key`]. The disk is asked only when the two are
/// not equal as they are: a volume that keeps capitals apart can hold
/// both, and a link can lead from one to the other.
fn names_the_folder(spelled: &Path, folder: &Path) -> bool {
    let on_the_disk = |path: &Path| {
        fs::symlink_metadata(path)
            .is_ok_and(|entry| entry.is_dir())
            .then(|| vapor_shared::paths::canonicalize(path).ok())
            .flatten()
    };
    spelled == folder
        || on_the_disk(spelled).is_some_and(|spelled| on_the_disk(folder) == Some(spelled))
}

/// Whether the disk spells the folder at `path`, or a folder above it up
/// to `root`, in another way than `path` does. `false` for a path where
/// nothing is, and for one behind a link.
pub(crate) fn has_another_spelling(root: &Path, path: &Path) -> bool {
    let Ok(below) = path.strip_prefix(root) else {
        return false;
    };
    let on_the_disk = |path: &Path| vapor_shared::paths::canonicalize(path).ok();
    match (on_the_disk(root), on_the_disk(path)) {
        (Some(root), Some(path)) => path
            .strip_prefix(&root)
            .is_ok_and(|stored| stored != below && lookup_key(stored) == lookup_key(below)),
        _ => false,
    }
}

/// Whether the file name marks a Vapor-internal artifact
/// (`constants::filtering::INTERNAL_IGNORE_FILE_*`).
fn is_internal_artifact(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_internal_name)
}

pub(crate) fn is_internal_name(name: &str) -> bool {
    constants::filtering::INTERNAL_IGNORE_FILE_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || constants::filtering::INTERNAL_IGNORE_FILE_SUFFIXES
            .iter()
            .any(|suffix| name.ends_with(suffix))
        || constants::filtering::INTERNAL_IGNORE_FILE_NAMES.contains(&name)
        || constants::filtering::INTERNAL_IGNORE_DIRECTORY_NAMES.contains(&name)
}

/// Rules that stand together: those of one ignore file, or one list of
/// `vapor.json`.
struct RuleSet {
    rules: Vec<CompiledRule>,
    globs_per_set: usize,
    /// Built at the first question: most ignore files are in a folder
    /// with no folder to ask about.
    matcher: std::cell::OnceCell<RuleMatcher>,
}

impl RuleSet {
    fn new(rules: Vec<CompiledRule>, globs_per_set: usize) -> Self {
        Self {
            rules,
            globs_per_set,
            matcher: Default::default(),
        }
    }

    fn of_user_rules(user_rules: &[String], globs_per_set: usize) -> Self {
        let mut rules = Vec::new();
        append_user_rules(&mut rules, user_rules);
        Self::new(rules, globs_per_set)
    }

    /// What the last of these rules that names `normalized`, a folder or a
    /// file, does with it; `None` when none names it.
    fn decides(&self, normalized: &str, is_folder: bool) -> Option<RuleAction> {
        if self.rules.is_empty() {
            return None;
        }
        // A rule left out here is left out of the filter too, which says
        // so.
        let matcher = self
            .matcher
            .get_or_init(|| RuleMatcher::build(&self.rules, self.globs_per_set).0);
        let last = matcher.last_matches(normalized);
        let named_by = if is_folder {
            last.as_folder
        } else {
            last.as_file
        };
        Some(self.rules[named_by?].action)
    }
}

/// The rules that the ignore files of one folder give.
struct FolderRules {
    folder: PathBuf,
    /// The nearest folder above that gives rules, as its place in
    /// [`FoundIgnoreFiles::folders`].
    above: Option<usize>,
    gitignore: RuleSet,
    vaporignore: RuleSet,
}

/// What a read of the ignore files of a tree found.
#[derive(Default)]
struct FoundIgnoreFiles {
    /// The folders that give rules.
    folders: Vec<FolderRules>,
    /// Each ignore file with the state it had before its read: one that
    /// changes during the read then differs from what is recorded, and
    /// is read again.
    states: std::collections::BTreeMap<PathBuf, IgnoreFileState>,
    unknown_rules: UnknownRulesByFolder,
    folders_listed: usize,
}

impl FoundIgnoreFiles {
    /// Reads the ignore files under `watch_root` from the top down, and
    /// enters only the folders that sync. The rules that can name a
    /// folder are the ones of `vapor.json` (`first` and `last`) and those
    /// of the ignore files above it, so all of them are known when the
    /// folder is judged. A hidden folder costs nothing, however large it
    /// is, and a package in it cannot bring its own files back.
    fn under(
        watch_root: &Path,
        options: &EventPathFilterOptions,
        first: &RuleSet,
        last: &RuleSet,
        globs_per_set: usize,
    ) -> Self {
        let mut found = Self::default();
        let mut pending = vec![(watch_root.to_path_buf(), None)];
        while let Some((folder, above)) = pending.pop() {
            found.folders_listed += 1;
            let entries = match list_folder(&folder) {
                Listed::Entries(entries) => entries,
                Listed::Gone => continue,
                Listed::Refused(cause) => {
                    found.add_unknown(UnknownRules::unlisted_folder(&folder, cause));
                    continue;
                }
            };
            let is_there = |file_name: &str| {
                entries.iter().any(|(path, file_type)| {
                    path.file_name().is_some_and(|name| name == file_name)
                        && (file_type.is_file() || file_type.is_symlink())
                })
            };
            let nearest = found.enter(watch_root, options, folder, above, &is_there, globs_per_set);
            for (path, file_type) in entries {
                if file_type.is_dir()
                    && !is_git_folder(&path)
                    && !is_internal_artifact(&path)
                    && found.let_sync(watch_root, &path, true, nearest, first, last)
                {
                    pending.push((path, nearest));
                }
            }
        }
        found
    }

    /// Reads the ignore files of `folder`, by the names that `is_there`
    /// finds in it. `above` is the nearest folder above it that gives
    /// rules, as its place in [`Self::folders`]. Returns that place for
    /// what is in the folder.
    fn enter(
        &mut self,
        watch_root: &Path,
        options: &EventPathFilterOptions,
        folder: PathBuf,
        above: Option<usize>,
        is_there: &dyn Fn(&str) -> bool,
        globs_per_set: usize,
    ) -> Option<usize> {
        let mut rules_of = |used: bool, file_name: &str| match used && is_there(file_name) {
            true => self.read(watch_root, &folder, folder.join(file_name)),
            false => Vec::new(),
        };
        let gitignore = rules_of(
            options.use_gitignore,
            constants::filtering::GIT_IGNORE_FILE_NAME,
        );
        let vaporignore = rules_of(
            options.use_vaporignore,
            constants::filtering::VAPOR_IGNORE_FILE_NAME,
        );
        if gitignore.is_empty() && vaporignore.is_empty() {
            return above;
        }
        self.folders.push(FolderRules {
            folder,
            above,
            gitignore: RuleSet::new(gitignore, globs_per_set),
            vaporignore: RuleSet::new(vaporignore, globs_per_set),
        });
        Some(self.folders.len() - 1)
    }

    /// The rules of the ignore file at `path` in `folder`.
    fn read(&mut self, watch_root: &Path, folder: &Path, path: PathBuf) -> Vec<CompiledRule> {
        let mut rules = Vec::new();
        let state = ignore_file_state(&path);
        let read = read_ignore_file(&path);
        // No rule was read from a file that left before its read, and one
        // that is put back can have the state that this one had.
        if let Some(state) = state
            && !matches!(read, IgnoreFileRead::Gone)
        {
            self.states.insert(path.clone(), state);
        }
        match read {
            IgnoreFileRead::Read(bytes) => {
                append_rules_from_bytes(&mut rules, watch_root, &path, &bytes);
            }
            IgnoreFileRead::Gone => {}
            IgnoreFileRead::Refused(cause) => self.add_unknown(UnknownRules {
                folder: folder.to_path_buf(),
                ignore_file: Some(path),
                cause,
            }),
        }
        rules
    }

    /// Whether the rules let `path`, a folder or a file, sync, in a folder
    /// that syncs itself. `nearest` is the place in [`Self::folders`] of the
    /// nearest folder above it that gives rules. The rules are asked from
    /// the last one to the first, in the order in which
    /// [`Self::take_rules`] puts them.
    fn let_sync(
        &self,
        watch_root: &Path,
        path: &Path,
        is_folder: bool,
        nearest: Option<usize>,
        first: &RuleSet,
        last: &RuleSet,
    ) -> bool {
        let Ok(relative_path) = path.strip_prefix(watch_root) else {
            return true;
        };
        let normalized = normalize_relative_path(relative_path);
        let folders_above = || {
            std::iter::successors(nearest, |place| self.folders[*place].above)
                .map(|place| &self.folders[place])
        };
        let decision = std::iter::once(last)
            .chain(folders_above().map(|folder| &folder.vaporignore))
            .chain(folders_above().map(|folder| &folder.gitignore))
            .chain(std::iter::once(first))
            .find_map(|rules| rules.decides(&normalized, is_folder));
        decision != Some(RuleAction::Ignore)
    }

    /// All rules in the order in which they apply: `first`, each
    /// `.gitignore`, each `.vaporignore`, `last`. The file of a folder
    /// comes before those of the folders in it.
    fn take_rules(&mut self, first: RuleSet, last: RuleSet) -> Vec<CompiledRule> {
        let mut folders = std::mem::take(&mut self.folders);
        folders.sort_by_cached_key(|rules| {
            (
                rules.folder.components().count(),
                rules.folder.as_os_str().to_os_string(),
            )
        });
        let (gitignore, vaporignore): (Vec<_>, Vec<_>) = folders
            .into_iter()
            .map(|folder| (folder.gitignore.rules, folder.vaporignore.rules))
            .unzip();
        std::iter::once(first.rules)
            .chain(gitignore)
            .chain(vaporignore)
            .chain(std::iter::once(last.rules))
            .flatten()
            .collect()
    }

    fn add_unknown(&mut self, why: UnknownRules) {
        self.unknown_rules
            .entry(lookup_key(&why.folder))
            .or_default()
            .push(why);
    }
}

/// The rules of a tree, read folder by folder on the way down, for a walk
/// that ends early. It judges as the filter of the whole tree does.
pub(crate) struct RulesOnTheWay<'a> {
    watch_root: &'a Path,
    options: &'a EventPathFilterOptions,
    first: RuleSet,
    last: RuleSet,
    found: FoundIgnoreFiles,
}

/// A folder that the walk entered, for what is in it.
#[derive(Clone, Copy, Default)]
pub(crate) struct Entered(Option<usize>);

impl<'a> RulesOnTheWay<'a> {
    pub(crate) fn new(watch_root: &'a Path, options: &'a EventPathFilterOptions) -> Self {
        Self {
            watch_root,
            options,
            first: RuleSet::of_user_rules(&options.pre_user_rules, GLOBS_PER_SET),
            last: RuleSet::of_user_rules(&options.post_user_rules, GLOBS_PER_SET),
            found: FoundIgnoreFiles::default(),
        }
    }

    /// Reads the ignore files of `folder`, which is in `above`. `None` when
    /// one of them cannot be read, or when the system does not show the
    /// folder or say if one is in it: nothing in the folder syncs then. A
    /// folder that is not there has none.
    pub(crate) fn enter(&mut self, folder: &Path, above: Entered) -> Option<Entered> {
        let is_known = std::cell::Cell::new(true);
        let is_there = |file_name: &str| match fs::symlink_metadata(folder.join(file_name)) {
            Ok(found) => !found.is_dir(),
            Err(error) => {
                is_known.set(is_known.get() && nothing_is_there(&error));
                false
            }
        };
        let nearest = self.found.enter(
            self.watch_root,
            self.options,
            folder.to_path_buf(),
            above.0,
            &is_there,
            GLOBS_PER_SET,
        );
        let is_shown = match fs::read_dir(folder) {
            Ok(_) => true,
            Err(error) => nothing_is_there(&error),
        };
        let is_known = is_shown
            && is_known.get()
            && !self.found.unknown_rules.contains_key(&lookup_key(folder));
        is_known.then_some(Entered(nearest))
    }

    /// Whether the rules let `path` sync, which is in the folder `entered`.
    pub(crate) fn let_sync(&self, path: &Path, is_folder: bool, entered: Entered) -> bool {
        self.found.let_sync(
            self.watch_root,
            path,
            is_folder,
            entered.0,
            &self.first,
            &self.last,
        )
    }
}

/// Whether `path` names the folder of a git repository. It syncs, and it
/// has many folders and no ignore file of the user, so none is looked
/// for in it.
pub(crate) fn is_git_folder(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == ".git")
}

fn append_rules_from_bytes(
    rules: &mut Vec<CompiledRule>,
    watch_root: &Path,
    path: &Path,
    bytes: &[u8],
) {
    let relative_parent = path
        .parent()
        .and_then(|parent| parent.strip_prefix(watch_root).ok())
        .unwrap_or_else(|| Path::new(""));

    // An editor's byte-order mark at the start of the file is not a part
    // of the first rule, as in git.
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);

    // A byte that is not UTF-8 is no character of a name that Vapor
    // syncs. It becomes a NUL, which no name holds, so it matches
    // nothing, and the rest of its rule holds: `[e\xE9]tude.txt` still
    // hides `etude.txt`, as in git.
    let mut lines_not_text = 0usize;
    for (index, line) in text.split(|byte| *byte == b'\n').enumerate() {
        // The end of a line that Windows writes.
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        // git ends a rule at a NUL, which a damaged file can hold.
        let line = line.split(|byte| *byte == 0).next().unwrap_or(line);
        let mut rule = String::with_capacity(line.len());
        for chunk in line.utf8_chunks() {
            rule.push_str(chunk.valid());
            if !chunk.invalid().is_empty() {
                rule.push('\0');
            }
        }
        if rule.contains('\0') {
            lines_not_text += 1;
        }
        append_rule_line(
            rules,
            &rule,
            "file",
            Some(path),
            Some(index + 1),
            Some(relative_parent),
        );
    }
    if lines_not_text > 0 {
        logging::info(
            "Ignore rule lines hold bytes that are not UTF-8 text, which match no name",
            &[
                ("path", path.display().to_string()),
                ("lines", lines_not_text.to_string()),
            ],
        );
    }
}

fn append_user_rules(rules: &mut Vec<CompiledRule>, user_rules: &[String]) {
    for rule in user_rules {
        append_rule_line(rules, rule, "user", None, None, None);
    }
}

fn append_rule_line(
    rules: &mut Vec<CompiledRule>,
    raw_line: &str,
    source: &str,
    source_path: Option<&Path>,
    line_number: Option<usize>,
    base_directory: Option<&Path>,
) {
    let rule = trim_rule(raw_line).and_then(|rule| {
        parse_rule_line(rule)
            .map(|(action, pattern)| compile_rule(action, &pattern, base_directory))
            .transpose()
    });
    match rule {
        Ok(None) => {}
        Ok(Some(mut rule)) => {
            rule.origin = source_path.map(Path::to_path_buf).zip(line_number);
            rules.push(rule);
        }
        Err(error) => {
            let mut metadata = vec![
                ("source", source.to_string()),
                ("pattern", raw_line.to_string()),
                ("error", error),
            ];
            if let Some(path) = source_path {
                metadata.push(("path", path.display().to_string()));
            }
            if let Some(line_number) = line_number {
                metadata.push(("line", line_number.to_string()));
            }
            if let Some(base_directory) = base_directory {
                metadata.push(("base_directory", base_directory.display().to_string()));
            }

            logging::warning("Skipping invalid ignore rule", &metadata);
        }
    }
}

/// `line` without the white space around its rule. As in git, a space at
/// the end is a part of the rule when a `\` stands before it. So is a
/// carriage return, which ends the name of the file with the icon of a
/// folder on a Mac.
///
/// An error for a `!` rule in a form in which git reads another name: with
/// other white space around it, or with `//` at an end. An ignore rule in
/// such a form still hides what it seems to name, so in doubt a file
/// stays hidden.
fn trim_rule(line: &str) -> Result<&str, String> {
    let from_the_rule = line.trim_start();
    let end = from_the_rule.trim_end_matches(|sign: char| sign.is_whitespace() && sign != '\r');
    let escapes = end.len() - end.trim_end_matches('\\').len();
    let after = &from_the_rule[end.len()..];
    let rule = match after.chars().next() {
        Some(space) if escapes % 2 == 1 => &from_the_rule[..end.len() + space.len_utf8()],
        _ => end,
    };
    let Some(shown) = rule.strip_prefix('!') else {
        return Ok(rule);
    };
    let names_another_path_in_git = from_the_rule.len() < line.len()
        || after.chars().any(|sign| sign != ' ')
        || shown.starts_with(char::is_whitespace)
        || shown.starts_with("//")
        || shown.ends_with("//");
    if names_another_path_in_git {
        return Err("a `!` rule with white space or `//` at an end shows nothing".to_string());
    }
    Ok(rule)
}

/// The rule in `trimmed`, a line after [`trim_rule`]; `None` for a line
/// with no rule.
fn parse_rule_line(trimmed: &str) -> Option<(RuleAction, String)> {
    if trimmed.is_empty() {
        return None;
    }

    if let Some(pattern) = trimmed.strip_prefix("\\!") {
        return Some((RuleAction::Ignore, format!("!{pattern}")));
    }

    if let Some(pattern) = trimmed.strip_prefix("\\#") {
        return Some((RuleAction::Ignore, format!("#{pattern}")));
    }

    if trimmed.starts_with('#') {
        return None;
    }

    if let Some(unignore_pattern) = trimmed.strip_prefix('!') {
        if unignore_pattern.is_empty() {
            return None;
        }
        return Some((RuleAction::Allow, unignore_pattern.to_string()));
    }

    Some((RuleAction::Ignore, trimmed.to_string()))
}

/// The globs of the ignore rules in `rules`, built again to compare
/// with ASCII capitals folded. The rules in `left_out` apply to no path,
/// so they are left out here too. `None` when one of the others does
/// not build: then any path may be hidden under another spelling.
fn folded_ignore_matcher(
    rules: &[CompiledRule],
    left_out: &[usize],
    globs_per_set: usize,
    build_set: SetBuilder,
) -> Option<RuleMatcher> {
    let mut folded = Vec::new();
    for rule in rules
        .iter()
        .enumerate()
        .filter(|(index, rule)| rule.action == RuleAction::Ignore && !left_out.contains(index))
        .map(|(_, rule)| rule)
    {
        let mut globs = Vec::with_capacity(rule.globs.len());
        for rule_glob in &rule.globs {
            let glob = GlobBuilder::new(rule_glob.glob.glob())
                .literal_separator(true)
                .backslash_escape(true)
                .case_insensitive(true)
                .build()
                .ok()?;
            globs.push(RuleGlob {
                glob,
                reach: rule_glob.reach,
            });
        }
        folded.push(CompiledRule {
            action: RuleAction::Ignore,
            globs,
            pattern: String::new(),
            origin: None,
        });
    }
    let (matcher, left_out) = RuleMatcher::build_with(&folded, globs_per_set, build_set);
    left_out.is_empty().then_some(matcher)
}

fn compile_rule(
    action: RuleAction,
    raw_pattern: &str,
    base_directory: Option<&Path>,
) -> Result<CompiledRule, String> {
    let patterns = expand_glob_patterns(raw_pattern, base_directory)?;
    let mut globs = Vec::with_capacity(patterns.len());

    for (pattern, reach) in patterns {
        let glob = GlobBuilder::new(&pattern)
            .literal_separator(true)
            .backslash_escape(true)
            .build()
            .map_err(|error| error.to_string())?;
        globs.push(RuleGlob { glob, reach });
    }

    Ok(CompiledRule {
        action,
        globs,
        pattern: match action {
            RuleAction::Ignore => raw_pattern.to_string(),
            RuleAction::Allow => format!("!{raw_pattern}"),
        },
        origin: None,
    })
}

/// The glob patterns of one rule, each with its reach. A rule with no `/`
/// at its end can name a folder too (`target`, `/build`).
fn expand_glob_patterns(
    raw_pattern: &str,
    base_directory: Option<&Path>,
) -> Result<Vec<(String, GlobReach)>, String> {
    let anchored = raw_pattern.starts_with('/');
    let directory_only = raw_pattern.ends_with('/');

    let mut body = raw_pattern;
    if anchored {
        body = body.trim_start_matches('/');
    }
    if directory_only {
        body = body.trim_end_matches('/');
    }

    if body.is_empty() {
        return Err("ignore pattern is empty".to_string());
    }

    let has_separator = body.contains('/');
    let body = crate::rule_glob::glob_of(body)?;

    let mut stems = if anchored || has_separator {
        vec![body]
    } else {
        vec![format!("**/{body}"), body]
    };
    stems.sort();
    stems.dedup();

    let mut patterns = Vec::new();
    for stem in stems {
        let mut resolved = stem.clone();
        if let Some(base_directory) = base_directory {
            let base_directory = normalize_relative_path(base_directory);
            if !base_directory.is_empty() {
                // The folder is a name, not a pattern: `[draft]` and
                // `*` in it match themselves.
                resolved = format!("{}/{resolved}", escape_glob(&base_directory));
            }
        }

        patterns.push((below(&resolved), GlobReach::Below));
        let reach = if directory_only {
            GlobReach::Folder
        } else {
            GlobReach::Path
        };
        patterns.push((resolved, reach));
    }

    patterns.sort();
    patterns.dedup();
    Ok(patterns)
}

/// The glob for what is under each path that `glob` names.
fn below(glob: &str) -> String {
    match glob.strip_suffix("**") {
        // `logs/**` names each path under `logs` itself. With one more
        // `/**` it would still match those.
        Some(start) if start.is_empty() || start.ends_with('/') => format!("{start}*/**"),
        _ => format!("{glob}/**"),
    }
}

/// `path` with `/` between its names, the separator of the rules. A
/// `\` separates names on Windows only; on macOS and Linux it is a
/// character of a name.
fn normalize_relative_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// `text` as a glob that matches it and nothing else.
fn escape_glob(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, '\\' | '*' | '?' | '[' | ']' | '{' | '}') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use tempfile::TempDir;

    #[test]
    fn defaults_ignore_common_cache_and_build_paths() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        let filter =
            EventPathFilter::for_watch_root(&watch_root, &EventPathFilterOptions::default());

        assert!(filter.should_ignore(&watch_root.join("node_modules/pkg/index.js")));
        assert!(filter.should_ignore(&watch_root.join("coverage/unit.json")));
        assert!(filter.should_ignore(&watch_root.join("target/debug/app")));
        assert!(filter.should_ignore(&watch_root.join("src/__pycache__/mod.pyc")));
        assert!(!filter.should_ignore(&watch_root.join("src/main.rs")));
        // Repositories and dotenv files sync whole by default.
        assert!(!filter.should_ignore(&watch_root.join(".git/config")));
        assert!(!filter.should_ignore(&watch_root.join(".env.local")));
    }

    /// The folder of each entry of [`EventPathFilter::unknown_rules`],
    /// below `root`, with its reason.
    fn unknown_in(filter: &EventPathFilter, root: &Path) -> Vec<(String, String)> {
        filter
            .unknown_rules()
            .map(|unknown| {
                let below = unknown.folder.strip_prefix(root).expect("below the root");
                (below.display().to_string(), unknown.cause.clone())
            })
            .collect()
    }

    /// A folder with the name of an ignore file is no ignore file, as in
    /// git. An empty ignore file was read, and has no rule.
    #[test]
    fn a_folder_and_an_empty_file_with_the_name_leave_no_rule_unknown() {
        let (_guard, root) = create_test_directory();
        fs::create_dir_all(root.join("a/.gitignore")).expect("folder");
        fs::create_dir_all(root.join("b")).expect("folder");
        fs::write(root.join("b/.gitignore"), "").expect("empty file");
        let filter = EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());
        assert_eq!(unknown_in(&filter, &root), vec![]);
        assert_eq!(ignore_file_state(&root.join("a/.gitignore")), None);
        assert!(ignore_file_state(&root.join("b/.gitignore")).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_ignore_file_gives_the_rules_of_its_target_or_none_that_are_known() {
        use std::os::unix::fs::symlink;
        let (_guard, root) = create_test_directory();
        let shared = root.join("rules/shared");
        fs::create_dir_all(root.join("rules")).expect("folder");
        fs::write(&shared, "*.env\n").expect("rules");
        for folder in ["good", "nothing", "loop", "folder", "device"] {
            fs::create_dir_all(root.join(folder)).expect("folder");
        }
        let link = |target: &Path, folder: &str| {
            symlink(target, root.join(folder).join(".gitignore")).expect("link");
        };
        link(&shared, "good");
        link(&root.join("rules/gone"), "nothing");
        link(&root.join("loop/.gitignore"), "loop");
        link(&root.join("rules"), "folder");
        // A read of it would never end.
        link(Path::new("/dev/zero"), "device");

        let filter = EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());
        assert!(filter.should_ignore(&root.join("good/app/.env")));
        assert!(filter.should_ignore(&root.join("good/x.env")));
        assert!(!filter.should_ignore(&root.join("rules/x.env")));
        let unknown = unknown_in(&filter, &root);
        let cause = |folder: &str| {
            unknown
                .iter()
                .find(|(found, _)| found == folder)
                .map(|(_, cause)| cause.as_str())
        };
        assert_eq!(cause("good"), None);
        assert_eq!(cause("nothing"), Some("it is a link to nothing"));
        assert!(cause("loop").is_some());
        let no_file = Some("it is a link to something that is no file");
        assert_eq!((cause("folder"), cause("device")), (no_file, no_file));
        assert_eq!(unknown.len(), 4);

        // The state of a link is the state of its target.
        assert_eq!(
            ignore_file_state(&root.join("good/.gitignore")),
            ignore_file_state(&shared)
        );
        assert!(ignore_file_state(&root.join("nothing/.gitignore")).is_some());
    }

    /// The outermost folder stands for the ones in it. A folder with the
    /// same start of its name is another folder.
    #[cfg(unix)]
    #[test]
    fn unknown_rules_are_found_from_each_path_that_they_concern() {
        let (_guard, root) = create_test_directory();
        let root = vapor_shared::paths::canonicalize(&root).expect("canonical");
        for folder in [
            "top/project/inner",
            "top/project-two",
            "hidden/project",
            "straße/οδος",
        ] {
            fs::create_dir_all(root.join(folder)).expect("folder");
        }
        for folder in [
            "top/project",
            "top/project/inner",
            "hidden/project",
            "straße/οδος",
        ] {
            std::os::unix::fs::symlink("gone", root.join(folder).join(".gitignore"))
                .expect("a link to nothing");
        }
        // The rules of a folder that a later rule hides decide nothing.
        fs::write(root.join(".vaporignore"), "hidden/\n").expect("rules");
        let filter = EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());
        let folder = |found: Option<&UnknownRules>| {
            found.map(|unknown| {
                let below = unknown.folder.strip_prefix(&root).expect("below");
                below.to_string_lossy().replace('\\', "/")
            })
        };
        let project = Some("top/project".to_string());
        let above = |path: &str| folder(filter.unknown_rules_above(&root.join(path)));
        assert_eq!(above("top/project/inner/x.txt"), project);
        assert_eq!(above("top/project/x.txt"), project);
        assert_eq!(above("top/project"), None);
        assert_eq!(above("top/project-two/x.txt"), None);
        assert_eq!(above("hidden/project/x.txt"), None);
        let at_or_above = |path: &str| folder(filter.unknown_rules_at_or_above(&root.join(path)));
        assert_eq!(at_or_above("top/project"), project);
        assert_eq!(at_or_above("top"), None);
        let at_or_under = |path: &str| {
            let found = filter.unknown_rules_at_or_under(&root.join(path));
            folder(found.first().copied())
        };
        assert_eq!(at_or_under("top"), project);
        assert_eq!(at_or_under("top/project"), project);
        assert_eq!(filter.unknown_rules_at_or_under(&root).len(), 3);
        // A folder can be named by other capitals. It is the same folder
        // only where the disk says so.
        let same = |found: Option<String>| match crate::name_collision::folds_case_at(&root) {
            true => found,
            false => None,
        };
        assert_eq!(above("TOP/Project/x.txt"), same(project.clone()));
        assert_eq!(at_or_above("top/PROJECT"), same(project.clone()));
        assert_eq!(at_or_under("Top"), same(project.clone()));
        assert_eq!(at_or_under("top/PROJECT"), same(project.clone()));
        assert_eq!(at_or_under("top/PROJECT-two"), None);
        // A volume can fold more than the capitals of one letter, also in
        // the name of a folder above. The volume of the test says if two
        // spellings are one folder there, and the keys are equal on each.
        for spelled in ["STRASSE/ΟΔΟΣ", "straße/ΟΔΟΣ", "STRASSE/οδος"] {
            assert_eq!(
                lookup_key(Path::new(spelled)),
                lookup_key(Path::new("straße/οδος"))
            );
            let held = root
                .join(spelled)
                .exists()
                .then(|| "straße/οδος".to_string());
            assert_eq!(above(&format!("{spelled}/x.txt")), held, "{spelled}");
            assert_eq!(at_or_under(spelled), held, "{spelled}");
        }
        // One letter with two marks, and its capital as three characters.
        assert_eq!(
            lookup_key(Path::new("\u{390}")),
            lookup_key(Path::new("\u{399}\u{308}\u{301}"))
        );
        assert_eq!(at_or_under("top/project-two"), None);
        assert_eq!(at_or_under("hidden"), None);
        assert_eq!(filter.folders_with_unknown_rules().len(), 2);
        assert_eq!(filter.unknown_rules().count(), 3);
    }

    /// The local folder itself gets other capitals while the daemon runs.
    /// The daemon goes on with the spelling that it holds, and a folder
    /// that waits is still found by another spelling of its own name.
    #[cfg(unix)]
    #[test]
    fn unknown_rules_are_found_when_the_root_got_other_capitals() {
        let (_guard, base) = create_test_directory();
        let base = vapor_shared::paths::canonicalize(&base).expect("canonical");
        let root = base.join("Vapor");
        fs::create_dir_all(root.join("project")).expect("folder");
        std::os::unix::fs::symlink("gone", root.join("project/.gitignore"))
            .expect("a link to nothing");
        let filter = EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());
        fs::rename(&root, base.join("VAPOR")).expect("other capitals");
        let found = filter.unknown_rules_above(&root.join("PROJECT/x.txt"));
        assert_eq!(found.is_some(), root.join("PROJECT").exists());
    }

    /// The daemon renames a folder above the one that waits: it waits
    /// under its new path, and the reason names the new path.
    #[cfg(unix)]
    #[test]
    fn unknown_rules_go_along_with_a_rename() {
        let (_guard, root) = create_test_directory();
        let root = vapor_shared::paths::canonicalize(&root).expect("canonical");
        for folder in ["top/project", "top/other"] {
            fs::create_dir_all(root.join(folder)).expect("folder");
            std::os::unix::fs::symlink("gone", root.join(folder).join(".gitignore"))
                .expect("a link to nothing");
        }
        let mut filter = EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());
        let old_and_new = |filter: &EventPathFilter| {
            ["top/project/x.txt", "office/project/x.txt"]
                .map(|path| filter.unknown_rules_above(&root.join(path)).is_some())
        };
        assert_eq!(old_and_new(&filter), [true, false]);
        assert!(filter.move_unknown_rules(&root.join("top"), &root.join("office")));
        assert_eq!(old_and_new(&filter), [false, true]);
        assert_eq!(filter.unknown_rules().count(), 2);
        // The folder itself, alone.
        assert!(filter.move_unknown_rules(&root.join("office/project"), &root.join("office/app")));
        let moved = filter
            .unknown_rules_at_or_above(&root.join("office/app"))
            .expect("waits");
        assert_eq!(
            (moved.folder.clone(), moved.ignore_file.clone()),
            (
                root.join("office/app"),
                Some(root.join("office/app/.gitignore"))
            )
        );
        assert!(moved.reason().contains("office/app/.gitignore: "));
        assert!(!filter.move_unknown_rules(&root.join("top"), &root.join("else")));

        // The rename named the folder by other capitals than the disk had,
        // and nothing is at either spelling any more.
        fs::remove_dir_all(root.join("top")).expect("it is elsewhere now");
        assert!(filter.move_unknown_rules(&root.join("OFFICE"), &root.join("last")));
        assert!(
            filter
                .unknown_rules_above(&root.join("last/app/x.txt"))
                .is_some()
        );
    }

    /// A link next to a folder that waits is another entry, also when it
    /// leads to that folder and differs from it in capitals only.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_with_unknown_rules_is_not_that_folder() {
        let (_guard, root) = create_test_directory();
        if crate::name_collision::folds_case_at(&root) {
            // The two names are one entry on this volume.
            return;
        }
        fs::create_dir_all(root.join("project")).expect("folder");
        std::os::unix::fs::symlink("gone", root.join("project/.gitignore"))
            .expect("a link to nothing");
        std::os::unix::fs::symlink("project", root.join("PROJECT")).expect("a link");
        let filter = EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());
        assert!(
            filter
                .unknown_rules_at_or_above(&root.join("project"))
                .is_some()
        );
        assert!(
            filter
                .unknown_rules_at_or_above(&root.join("PROJECT"))
                .is_none()
        );
    }

    /// The disk says how it spells a folder below the root, whatever a
    /// name folds to, and whatever the root itself is called by now.
    #[test]
    fn another_spelling_is_seen_in_a_folder_above_and_not_in_the_root() {
        let (_guard, base) = create_test_directory();
        let base = vapor_shared::paths::canonicalize(&base).expect("canonical");
        let root = base.join("Vapor");
        fs::create_dir_all(root.join("οδος/project")).expect("folder");
        let is_one_name = root.join("ΟΔΟΣ").exists();
        for (path, other) in [
            ("οδος/project", false),
            ("ΟΔΟΣ/project", is_one_name),
            ("οδος/PROJECT", root.join("οδος/PROJECT").exists()),
            ("missing", false),
        ] {
            assert_eq!(
                has_another_spelling(&root, &root.join(path)),
                other,
                "{path}"
            );
        }
        fs::rename(&root, base.join("VAPOR")).expect("other capitals");
        assert!(!has_another_spelling(&root, &root.join("οδος/project")));
    }

    /// The folder of an unread ignore file left, and a file has the name
    /// of a folder above it now. Nothing is there to wait for.
    #[cfg(unix)]
    #[test]
    fn rules_below_a_name_that_is_a_file_now_can_be_known() {
        let (_guard, root) = create_test_directory();
        let project = root.join("top/project");
        fs::create_dir_all(&project).expect("folder");
        std::os::unix::fs::symlink("gone", project.join(".gitignore")).expect("a link to nothing");
        let filter = EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());
        let can_be_known = || filter.unknown_rules().any(UnknownRules::can_be_known_now);
        assert!(!can_be_known());
        fs::remove_dir_all(root.join("top")).expect("the folder leaves");
        fs::write(root.join("top"), b"a file now").expect("file");
        assert!(can_be_known());
    }

    #[cfg(unix)]
    #[test]
    fn each_error_but_no_such_file_leaves_the_rules_unknown() {
        use std::os::unix::fs::PermissionsExt;
        let (_guard, root) = create_test_directory();
        for folder in ["file", "folder"] {
            fs::create_dir_all(root.join(folder)).expect("folder");
        }
        let rules = root.join("file/.vaporignore");
        fs::write(&rules, "*.env\n").expect("rules");
        let set_mode = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("mode");
        };
        set_mode(&rules, 0o000);
        set_mode(&root.join("folder"), 0o000);
        // As root nothing is refused.
        let refused = fs::read(&rules).is_err();
        let read = |options: &EventPathFilterOptions| {
            unknown_in(&EventPathFilter::for_watch_root(&root, options), &root)
        };
        let both = read(&EventPathFilterOptions::default());
        let no_vaporignore = read(&EventPathFilterOptions {
            use_vaporignore: false,
            ..EventPathFilterOptions::default()
        });
        let filter = EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());
        let known_before = filter.unknown_rules().any(UnknownRules::can_be_known_now);
        set_mode(&rules, 0o644);
        let known_after = filter.unknown_rules().any(UnknownRules::can_be_known_now);
        set_mode(&root.join("folder"), 0o755);
        if !refused {
            return;
        }
        let denied = |folder: &str| (folder.to_string(), "permission denied".to_string());
        assert_eq!(both, vec![denied("file"), denied("folder")]);
        assert_eq!(
            no_vaporignore,
            vec![denied("folder")],
            "a kind that is turned off is not read"
        );
        assert_eq!((known_before, known_after), (false, true));
        assert_eq!(read(&EventPathFilterOptions::default()), vec![]);
    }

    #[test]
    fn internal_artifacts_are_ignored_unconditionally() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        // Even an explicit user re-include cannot surface engine
        // internals: loop prevention depends on it.
        let options = EventPathFilterOptions {
            pre_user_rules: vec![
                "!.vapor-tmp-*".to_string(),
                "!*.vapor-meta.json".to_string(),
            ],
            ..EventPathFilterOptions::default()
        };
        let filter = EventPathFilter::for_watch_root(&watch_root, &options);

        assert!(filter.should_ignore(&watch_root.join(".vapor-tmp-dl-op42")));
        assert!(filter.should_ignore(&watch_root.join("docs/.vapor-tmp-upload")));
        assert!(filter.should_ignore(&watch_root.join("docs/report.md.vapor-meta.json")));
        assert!(!filter.should_ignore(&watch_root.join("docs/report.md")));
    }

    #[test]
    fn a_folder_named_like_an_artifact_hides_what_it_holds() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        let filter =
            EventPathFilter::for_watch_root(&watch_root, &EventPathFilterOptions::default());

        // The walk never enters such a folder, so the watcher must not
        // send what it holds either.
        for folder in [".vapor-tmp-upload", "notes.vapor-meta.json"] {
            assert!(filter.should_ignore_kind(&watch_root.join(folder), true));
            assert!(filter.should_ignore(&watch_root.join(folder).join("draft.txt")));
        }
    }

    #[test]
    fn a_vapor_directory_is_invisible_with_everything_under_it() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        let options = EventPathFilterOptions {
            pre_user_rules: vec!["!.vapor".to_string(), "!.vapor/**".to_string()],
            ..EventPathFilterOptions::default()
        };
        let filter = EventPathFilter::for_watch_root(&watch_root, &options);

        // The runtime directory or a volume's trash inside the root,
        // at any depth, files included.
        assert!(filter.should_ignore(&watch_root.join(".vapor")));
        assert!(filter.should_ignore(&watch_root.join(".vapor/trash/default/1-0000/keep.txt")));
        assert!(filter.should_ignore(&watch_root.join("projects/app/.vapor/logs/vapord.log")));
        // The user's ignore file is a different name and still syncs.
        assert!(!filter.should_ignore(&watch_root.join(".vaporignore")));
        assert!(!filter.should_ignore(&watch_root.join("docs/.vapor-notes.md")));
    }

    #[test]
    fn gitignore_rules_can_be_disabled() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        fs::write(watch_root.join(".gitignore"), "generated/\n")
            .expect("failed to write .gitignore");

        let filter_with_gitignore =
            EventPathFilter::for_watch_root(&watch_root, &EventPathFilterOptions::default());
        assert!(filter_with_gitignore.should_ignore(&watch_root.join("generated/file.txt")));

        let filter_without_gitignore = EventPathFilter::for_watch_root(
            &watch_root,
            &EventPathFilterOptions {
                use_gitignore: false,
                ..EventPathFilterOptions::default()
            },
        );
        assert!(!filter_without_gitignore.should_ignore(&watch_root.join("generated/file.txt")));
    }

    #[test]
    fn vaporignore_rules_can_be_disabled() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        fs::write(watch_root.join(".vaporignore"), "scratch/\n")
            .expect("failed to write .vaporignore");

        let filter_with_vaporignore =
            EventPathFilter::for_watch_root(&watch_root, &EventPathFilterOptions::default());
        assert!(filter_with_vaporignore.should_ignore(&watch_root.join("scratch/file.txt")));

        let filter_without_vaporignore = EventPathFilter::for_watch_root(
            &watch_root,
            &EventPathFilterOptions {
                use_vaporignore: false,
                ..EventPathFilterOptions::default()
            },
        );
        assert!(!filter_without_vaporignore.should_ignore(&watch_root.join("scratch/file.txt")));
    }

    #[test]
    fn vaporignore_overrides_gitignore_and_pre_user_rules() {
        let (_watch_root_guard, watch_root) = create_test_directory();

        fs::write(
            watch_root.join(".gitignore"),
            "!coverage/from-gitignore.txt\n",
        )
        .expect("failed to write .gitignore");
        fs::write(
            watch_root.join(".vaporignore"),
            "coverage/*\n!coverage/from-vaporignore.txt\n",
        )
        .expect("failed to write .vaporignore");

        let filter = EventPathFilter::for_watch_root(
            &watch_root,
            &EventPathFilterOptions {
                use_gitignore: true,
                pre_user_rules: vec![
                    "!coverage/from-user-rule.txt".to_string(),
                    "coverage/from-vaporignore.txt".to_string(),
                ],
                post_user_rules: Vec::new(),
                ..EventPathFilterOptions::default()
            },
        );

        assert!(filter.should_ignore(&watch_root.join("coverage/regular.txt")));
        assert!(filter.should_ignore(&watch_root.join("coverage/from-gitignore.txt")));
        assert!(!filter.should_ignore(&watch_root.join("coverage/from-vaporignore.txt")));
        assert!(filter.should_ignore(&watch_root.join("coverage/from-user-rule.txt")));
    }

    #[test]
    fn post_user_rules_override_vaporignore_rules() {
        let (_watch_root_guard, watch_root) = create_test_directory();

        fs::write(
            watch_root.join(".vaporignore"),
            "coverage/\n!coverage/keep.txt\n",
        )
        .expect("failed to write .vaporignore");

        let filter = EventPathFilter::for_watch_root(
            &watch_root,
            &EventPathFilterOptions {
                use_gitignore: false,
                pre_user_rules: vec!["!coverage/keep.txt".to_string()],
                post_user_rules: vec!["coverage/keep.txt".to_string()],
                ..EventPathFilterOptions::default()
            },
        );

        assert!(filter.should_ignore(&watch_root.join("coverage/keep.txt")));
    }

    /// Writes each file, with the folders above it.
    fn write_files(root: &Path, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("a folder")).expect("create folders");
            fs::write(path, text).expect("write a file");
        }
    }

    fn rules(rules: &[&str]) -> Vec<String> {
        rules.iter().map(|rule| rule.to_string()).collect()
    }

    /// A rule that lets a folder with a hidden name sync can stand in each
    /// place that holds rules, also in one that is read after the ignore
    /// file of that folder would have its turn.
    #[test]
    fn an_ignore_file_counts_in_each_folder_that_the_rules_let_sync() {
        for folder in ["build", "node_modules", "vendor", "app/target"] {
            let name = folder.rsplit('/').next().expect("a name");
            let show = format!("!{name}/\n");
            for place in [".gitignore", ".vaporignore", "vapor.json"] {
                let (_guard, root) = create_test_directory();
                write_files(
                    &root,
                    &[
                        (&format!("{folder}/.gitignore"), "secret.env\n"),
                        (&format!("{folder}/pkg/.vaporignore"), "*.key\n"),
                    ],
                );
                let mut options = EventPathFilterOptions::default();
                if place == "vapor.json" {
                    options.post_user_rules = vec![show.trim().to_string()];
                } else {
                    write_files(&root, &[(place, &show)]);
                }
                let hides = |options: &EventPathFilterOptions, path: &str| {
                    EventPathFilter::for_watch_root(&root, options)
                        .should_ignore_kind(&root.join(folder).join(path), false)
                };
                let told = format!("{folder}, shown by {place}");
                assert!(!hides(&options, "app.js"), "{told}");
                assert!(hides(&options, "secret.env"), "{told}");
                assert!(hides(&options, "pkg/secret.env"), "{told}");
                assert!(hides(&options, "pkg/id.key"), "{told}");
                assert!(!hides(&options, "id.key"), "{told}");

                // An ignore file of a kind that is turned off gives nothing.
                options.use_vaporignore = false;
                if place != ".vaporignore" {
                    assert!(hides(&options, "secret.env"), "{told}");
                    assert!(!hides(&options, "pkg/id.key"), "{told}");
                }
            }
        }
    }

    /// An ignore file that cannot be read holds its folder when the folder
    /// syncs, whatever its name, and holds nothing when it is hidden.
    #[cfg(unix)]
    #[test]
    fn an_ignore_file_that_cannot_be_read_counts_only_where_its_folder_syncs() {
        let (_guard, root) = create_test_directory();
        for folder in ["build", "dist", ".git"] {
            fs::create_dir(root.join(folder)).expect("create a folder");
            std::os::unix::fs::symlink("nowhere", root.join(folder).join(".gitignore"))
                .expect("a link to nothing");
        }
        let options = EventPathFilterOptions {
            post_user_rules: rules(&["!build/"]),
            ..EventPathFilterOptions::default()
        };
        let held = |options| {
            let filter = EventPathFilter::for_watch_root(&root, options);
            unknown_in(&filter, &root)
                .into_iter()
                .map(|(folder, _)| folder)
                .collect::<Vec<_>>()
        };
        assert_eq!(held(&options), ["build"]);
        assert_eq!(held(&EventPathFilterOptions::default()), [""; 0]);
    }

    /// The look for ignore files lists no folder under a hidden one,
    /// whichever rule hides it, and none in the folder of a repository.
    #[test]
    fn a_hidden_folder_costs_the_look_for_ignore_files_nothing() {
        let (_guard, root) = create_test_directory();
        write_files(
            &root,
            &[
                (".gitignore", "by-git/\n"),
                (".vaporignore", "by-vapor/\n"),
                (".git/objects/aa/.gitignore", "*\n"),
                (".vapor/trash/day/.gitignore", "*\n"),
            ],
        );
        for project in 0..20 {
            for hidden in [
                "node_modules/pkg/lib",
                "build/obj",
                "by-git/a",
                "by-vapor/a",
                "by-config/a",
            ] {
                write_files(
                    &root,
                    &[(&format!("project-{project}/{hidden}/.gitignore"), "*\n")],
                );
            }
        }
        let options = EventPathFilterOptions {
            post_user_rules: rules(&["by-config/"]),
            ..EventPathFilterOptions::default()
        };
        let first = RuleSet::of_user_rules(&options.pre_user_rules, GLOBS_PER_SET);
        let last = RuleSet::of_user_rules(&options.post_user_rules, GLOBS_PER_SET);
        let listed = |last: &RuleSet| {
            FoundIgnoreFiles::under(&root, &options, &first, last, GLOBS_PER_SET).folders_listed
        };

        assert_eq!(listed(&last), 1 + 20, "the root and each project");
        // A rule that shows one of those folders costs that folder only.
        let one = rules(&["by-config/", "!/project-7/node_modules/"]);
        assert_eq!(
            listed(&RuleSet::of_user_rules(&one, GLOBS_PER_SET)),
            1 + 20 + 3,
            "and node_modules, pkg, and lib of one project"
        );
    }

    /// A `!` rule names a folder, not what is in it: a file there that
    /// another rule hides stays hidden, also when the `!` rule comes last.
    #[test]
    fn a_rule_that_shows_a_folder_shows_no_file_that_another_rule_hides() {
        let (_guard, root) = create_test_directory();
        for show in ["!build/", "!build"] {
            let filter = filter_with_rules(&root, &["build/", "*.log", "app/build/a.txt", show]);
            let hides = |path: &str| filter.should_ignore_kind(&root.join(path), false);
            assert!(
                !filter.should_ignore_kind(&root.join("app/build"), true),
                "{show}"
            );
            assert!(!hides("build/b.txt"), "{show}");
            assert!(!hides("app/build/deep/b.txt"), "{show}");
            assert!(hides("build/today.log"), "{show}");
            assert!(hides("app/build/a.txt"), "{show}");
        }
        // The way to show all of it, but not the folder that a rule hides.
        let all = filter_with_rules(&root, &["build/", "*.log", "!build/", "!build/**"]);
        assert!(!all.should_ignore_kind(&root.join("build/deep/today.log"), false));
        let hidden = filter_with_rules(&root, &["build/", "!build/**"]);
        assert!(hidden.should_ignore_kind(&root.join("build/b.txt"), false));
    }

    /// A rule that ends in `**/` names folders only, at each depth.
    #[test]
    fn a_rule_for_all_folders_in_a_folder_names_no_file_of_it() {
        let (_guard, root) = create_test_directory();
        for rules in [&["logs/**/"][..], &["logs/**/", "!other"]] {
            let filter = filter_with_rules(&root, rules);
            assert!(!filter.should_ignore_kind(&root.join("logs"), true));
            assert!(!filter.should_ignore_kind(&root.join("logs/a.txt"), false));
            assert!(filter.should_ignore_kind(&root.join("logs/old"), true));
            assert!(filter.should_ignore_kind(&root.join("logs/old/a.txt"), false));
        }
    }

    /// White space at the ends of a line, read as git reads it.
    #[test]
    fn the_end_of_a_line_is_a_part_of_the_rule_only_where_it_is_in_git() {
        let (_guard, root) = create_test_directory();
        fs::write(
            root.join(".gitignore"),
            "one.txt  \r\ntwo\\ \nIcon\r\r\n!  \n\r\n!kept\\ \n",
        )
        .expect("write .gitignore");
        let mut options = files_only();
        options.post_user_rules = vec!["three\\  ".to_string(), "  ".to_string()];
        let filter = EventPathFilter::for_watch_root(&root, &options);
        let hides = |name: &str| filter.should_ignore_kind(&root.join(name), false);
        for hidden in ["one.txt", "two ", "Icon\r", "three "] {
            assert!(hides(hidden), "{hidden:?}");
        }
        for synced in ["one.txt  ", "two", "Icon", "three", "\r", "notes.txt"] {
            assert!(!hides(synced), "{synced:?}");
        }
    }

    /// In git each of these `!` rules names another path or none, so none
    /// of them shows the file. The ignore rules of the same forms hide.
    #[test]
    fn a_rule_that_shows_needs_the_form_of_git() {
        let (_guard, root) = create_test_directory();
        for form in [
            " !logs",
            "\t!logs",
            "! logs",
            "!logs\t",
            "!logs \t ",
            "!logs//",
            "!//logs",
        ] {
            let filter = filter_with_rules(&root, &["logs", form]);
            assert!(
                filter.should_ignore_kind(&root.join("logs"), true),
                "{form:?}"
            );
            // The same rule from `vapor.json`, which is read one time more.
            let config = vapor_shared::config::VaporConfig {
                pre_ignore_rules: vec!["logs".into()],
                post_ignore_rules: vec![form.into()],
                ..vapor_shared::config::VaporConfig::default()
            };
            let options = EventPathFilterOptions::from_config(&config);
            let filter = EventPathFilter::for_watch_root(&root, &options);
            assert!(
                filter.should_ignore_kind(&root.join("logs"), true),
                "{form:?}"
            );
        }
        for form in ["!logs", "!logs  ", "!logs/", "!/logs"] {
            let filter = filter_with_rules(&root, &["logs", form]);
            assert!(
                !filter.should_ignore_kind(&root.join("logs"), true),
                "{form:?}"
            );
        }
        for form in [" logs", "logs\t", "logs//", "//logs"] {
            let filter = filter_with_rules(&root, &[form]);
            assert!(
                filter.should_ignore_kind(&root.join("logs"), true),
                "{form:?}"
            );
        }
    }

    /// Braces are plain characters in every place that holds rules.
    #[test]
    fn a_rule_with_braces_names_what_is_written() {
        let (_guard, root) = create_test_directory();
        write_files(&root, &[(".gitignore", "{{cookiecutter.name}}/.env\n")]);
        write_files(&root, &[(".vaporignore", "*.{jpg,png}\n")]);
        let options = EventPathFilterOptions {
            pre_user_rules: rules(&["{a}/"]),
            post_user_rules: rules(&["!b.{jpg,png}", "x}"]),
            ..files_only()
        };
        let filter = EventPathFilter::for_watch_root(&root, &options);
        let hides = |name: &str| filter.should_ignore_kind(&root.join(name), false);
        for hidden in ["{{cookiecutter.name}}/.env", "a.{jpg,png}", "{a}/x", "x}"] {
            assert!(hides(hidden), "{hidden}");
        }
        for synced in ["cookiecutter.name/.env", "a.jpg", "a/x", "b.{jpg,png}", "x"] {
            assert!(!hides(synced), "{synced}");
        }
    }

    /// The rule of [`an_ignore_file_is_read_exactly_where_its_folder_syncs`]:
    /// few names, so that rules often name one folder.
    fn overlapping_rules() -> impl Strategy<Value = Vec<String>> {
        let rule = proptest::sample::select(vec![
            "a/", "!a/", "a", "!a", "b/", "!b/", "/a/b/", "!/a/b/", "*/", "!*/", "b/*", "!b/*",
            "!b/a/", "c/**", "!c/**", "!c",
        ]);
        proptest::collection::vec(rule.prop_map(str::to_string), 0..4)
    }

    proptest! {
        /// The look for ignore files judges a folder before it read the
        /// whole tree, and comes to what the finished rules say.
        #[test]
        fn an_ignore_file_is_read_exactly_where_its_folder_syncs(
            pre_user_rules in overlapping_rules(),
            post_user_rules in overlapping_rules(),
            files in proptest::collection::btree_map(
                (
                    proptest::collection::vec(proptest::sample::select(vec!["a", "b", "c"]), 0..4),
                    any::<bool>(),
                ),
                overlapping_rules(),
                1..7,
            ),
        ) {
            let (_guard, root) = create_test_directory();
            let mut written = Vec::new();
            for ((folder, is_gitignore), rules) in &files {
                let name = if *is_gitignore { ".gitignore" } else { ".vaporignore" };
                let folder = folder.iter().fold(root.clone(), |path, name| path.join(name));
                fs::create_dir_all(&folder).expect("create folders");
                fs::write(folder.join(name), rules.join("\n")).expect("write rules");
                written.push(folder.join(name));
            }
            let filter = EventPathFilter::for_watch_root(
                &root,
                &EventPathFilterOptions {
                    pre_user_rules,
                    post_user_rules,
                    ..EventPathFilterOptions::default()
                },
            );
            for file in &written {
                let folder = file.parent().expect("a folder");
                prop_assert_eq!(
                    filter.ignore_files.contains_key(file),
                    folder == root || !filter.should_ignore_kind(folder, true),
                    "{}", file.display()
                );
            }
        }
    }

    #[test]
    fn recursively_loads_nested_gitignore_files() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        fs::create_dir_all(watch_root.join("apps/web")).expect("failed to create nested directory");
        fs::write(watch_root.join("apps/web/.gitignore"), "generated/\n")
            .expect("failed to write nested .gitignore");

        let filter = EventPathFilter::for_watch_root(
            &watch_root,
            &EventPathFilterOptions {
                use_vaporignore: false,
                pre_user_rules: Vec::new(),
                post_user_rules: Vec::new(),
                ..EventPathFilterOptions::default()
            },
        );

        assert!(filter.should_ignore(&watch_root.join("apps/web/generated/app.js")));
        assert!(!filter.should_ignore(&watch_root.join("generated/app.js")));
    }

    /// Only the ignore files of the tree, none of the defaults.
    fn files_only() -> EventPathFilterOptions {
        EventPathFilterOptions {
            pre_user_rules: Vec::new(),
            post_user_rules: Vec::new(),
            ..EventPathFilterOptions::default()
        }
    }

    /// Windows refuses `*` and `?` in a name, so it tests the others.
    #[test]
    fn a_nested_ignore_file_applies_under_a_folder_with_each_glob_character() {
        let characters: &[char] = if cfg!(windows) {
            &['[', ']', '{', '}']
        } else {
            &['[', ']', '*', '?', '{', '}']
        };
        for character in characters {
            let (_watch_root_guard, watch_root) = create_test_directory();
            let folder = format!("Photos {character}2024");
            fs::create_dir_all(watch_root.join(&folder)).expect("nested dir");
            fs::write(watch_root.join(&folder).join(".gitignore"), "*.tmp\n")
                .expect("nested rules");
            // A folder that the name would match if it were a pattern.
            fs::create_dir_all(watch_root.join("Photos x2024")).expect("look-alike dir");

            let filter = EventPathFilter::for_watch_root(&watch_root, &files_only());

            assert!(
                filter.should_ignore(&watch_root.join(&folder).join("scan.tmp")),
                "the rules under {folder:?} do not apply"
            );
            assert!(
                !filter.should_ignore(&watch_root.join("Photos x2024/scan.tmp")),
                "the rules under {folder:?} apply to another folder"
            );
        }
    }

    #[test]
    fn a_backslash_in_a_rule_escapes_the_next_character() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        fs::write(watch_root.join(".gitignore"), "/report\\[1\\].txt\n").expect("rules");

        let filter = EventPathFilter::for_watch_root(&watch_root, &files_only());

        assert!(filter.should_ignore(&watch_root.join("report[1].txt")));
        assert!(!filter.should_ignore(&watch_root.join("report1.txt")));
    }

    #[cfg(windows)]
    #[test]
    fn a_backslash_separates_names_on_windows() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        fs::write(watch_root.join(".gitignore"), "logs/\n").expect("rules");

        let filter = EventPathFilter::for_watch_root(&watch_root, &files_only());

        assert!(filter.should_ignore(&watch_root.join("logs\\today.txt")));
    }

    #[cfg(unix)]
    #[test]
    fn a_backslash_is_part_of_a_name_where_it_does_not_separate_names() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        fs::write(
            watch_root.join(".gitignore"),
            "/notes\\\\draft.txt\nlogs/\n",
        )
        .expect("rules");

        let filter = EventPathFilter::for_watch_root(&watch_root, &files_only());

        assert!(filter.should_ignore(&watch_root.join("notes\\draft.txt")));
        // `logs\today.txt` is one file at the root, not a file in `logs`.
        assert!(!filter.should_ignore(&watch_root.join("logs\\today.txt")));
        assert!(filter.should_ignore(&watch_root.join("logs/today.txt")));
    }

    #[test]
    fn a_byte_that_is_not_utf8_matches_no_character_of_a_name() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        fs::write(
            watch_root.join(".gitignore"),
            b"# caf\xe9 menu, saved as Latin-1\n.env\n*.k\0ey\n*.key\nnotes\xff.txt\n\
              [e\xe9]tude.txt\n[a-\xe9]*.bak\nx[\xe9-z]y\ncut.env\0\0\n",
        )
        .expect("rules");

        let filter = EventPathFilter::for_watch_root(&watch_root, &files_only());

        assert!(filter.should_ignore(&watch_root.join(".env")));
        assert!(filter.should_ignore(&watch_root.join("certs/server.key")));
        // A lossy read would make the line a rule for this name.
        assert!(!filter.should_ignore(&watch_root.join("notes\u{fffd}.txt")));
        // The rest of a line with such a byte still holds.
        assert!(filter.should_ignore(&watch_root.join("etude.txt")));
        // Such a byte comes after `z`, also in a range.
        assert!(filter.should_ignore(&watch_root.join("b.bak")));
        assert!(!filter.should_ignore(&watch_root.join("B.bak")));
        assert!(!filter.should_ignore(&watch_root.join("xay")));
        // A NUL ends a rule, as in git.
        assert!(filter.should_ignore(&watch_root.join("cut.env")));
        assert!(filter.should_ignore(&watch_root.join("server.k")));
    }

    #[test]
    fn a_byte_order_mark_at_the_start_of_an_ignore_file_is_not_a_part_of_the_first_rule() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        fs::write(
            watch_root.join(".gitignore"),
            b"\xEF\xBB\xBF.env\n*.key\n\xEF\xBB\xBFnotes.txt\n",
        )
        .expect("rules");

        let filter = EventPathFilter::for_watch_root(&watch_root, &files_only());

        assert!(filter.should_ignore(&watch_root.join(".env")));
        assert!(filter.should_ignore(&watch_root.join("x.key")));
        // Only the mark at the start goes: a later one is a character of
        // its rule.
        assert!(!filter.should_ignore(&watch_root.join("notes.txt")));
        assert!(filter.should_ignore(&watch_root.join("\u{feff}notes.txt")));
    }

    #[test]
    fn ignore_files_inside_user_excluded_directories_do_not_leak_negations() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        // A vendored package ships its own .gitignore with a re-include.
        fs::create_dir_all(watch_root.join("vendor/pkg")).expect("nested dir");
        fs::write(watch_root.join("vendor/pkg/.gitignore"), "!important.txt\n")
            .expect("vendored .gitignore");

        let filter = EventPathFilter::for_watch_root(
            &watch_root,
            &EventPathFilterOptions {
                use_gitignore: true,
                use_vaporignore: false,
                // The user explicitly excludes the whole vendor tree.
                pre_user_rules: vec!["vendor/".to_string()],
                post_user_rules: Vec::new(),
            },
        );

        // The vendored negation must not re-include content under the
        // user-excluded directory: git never reads ignore files there.
        assert!(filter.should_ignore(&watch_root.join("vendor/pkg/important.txt")));
        assert!(filter.should_ignore(&watch_root.join("vendor/pkg/other.txt")));
    }

    #[test]
    fn recursively_loads_nested_vaporignore_files() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        fs::create_dir_all(watch_root.join("apps/desktop"))
            .expect("failed to create nested directory");
        fs::write(watch_root.join("apps/desktop/.vaporignore"), "scratch/\n")
            .expect("failed to write nested .vaporignore");

        let filter = EventPathFilter::for_watch_root(
            &watch_root,
            &EventPathFilterOptions {
                use_gitignore: false,
                pre_user_rules: Vec::new(),
                post_user_rules: Vec::new(),
                ..EventPathFilterOptions::default()
            },
        );

        assert!(filter.should_ignore(&watch_root.join("apps/desktop/scratch/file.txt")));
        assert!(!filter.should_ignore(&watch_root.join("scratch/file.txt")));
    }

    #[test]
    fn pre_user_rules_accept_gitignore_style_comments_and_unignore() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        let filter = EventPathFilter::for_watch_root(
            &watch_root,
            &EventPathFilterOptions {
                use_gitignore: false,
                use_vaporignore: false,
                pre_user_rules: vec![
                    "# comment".to_string(),
                    "tmp/*".to_string(),
                    "!tmp/keep.txt".to_string(),
                    "\\#literal-file".to_string(),
                ],
                post_user_rules: Vec::new(),
            },
        );

        assert!(filter.should_ignore(&watch_root.join("tmp/a.txt")));
        assert!(!filter.should_ignore(&watch_root.join("tmp/keep.txt")));
        assert!(filter.should_ignore(&watch_root.join("#literal-file")));
    }

    fn filter_with_rules(watch_root: &Path, rules: &[&str]) -> EventPathFilter {
        EventPathFilter::for_watch_root(
            watch_root,
            &EventPathFilterOptions {
                use_gitignore: false,
                use_vaporignore: false,
                pre_user_rules: rules.iter().map(|rule| rule.to_string()).collect(),
                post_user_rules: Vec::new(),
            },
        )
    }

    #[test]
    fn a_file_under_an_excluded_folder_cannot_be_included_again() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        let filter = filter_with_rules(
            &watch_root,
            &[
                "vendor/",
                "!vendor/keep.txt",
                "logs/*",
                "!logs/keep.txt",
                "cache/",
                "!cache/",
                "!cache/kept/note.txt",
            ],
        );
        // Git's rule: the folder is excluded, so nothing under it comes
        // back. The reconcile walk never enters the folder, and the
        // watcher has to agree with it.
        assert!(filter.should_ignore_kind(&watch_root.join("vendor"), true));
        assert!(filter.should_ignore(&watch_root.join("vendor/keep.txt")));
        assert!(filter.should_ignore(&watch_root.join("vendor/lib/deep/keep.txt")));
        // The way to keep one file: exclude what is in the folder, not
        // the folder.
        assert!(!filter.should_ignore_kind(&watch_root.join("logs"), true));
        assert!(filter.should_ignore(&watch_root.join("logs/today.log")));
        assert!(!filter.should_ignore(&watch_root.join("logs/keep.txt")));
        // A folder that a later rule includes again is not excluded.
        assert!(!filter.should_ignore_kind(&watch_root.join("cache"), true));
        assert!(!filter.should_ignore(&watch_root.join("cache/kept/note.txt")));
    }

    #[test]
    fn a_folder_rule_hides_folders_and_not_a_file_of_that_name() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        fs::create_dir_all(watch_root.join("build")).expect("folder");
        fs::create_dir_all(watch_root.join("notes")).expect("folder");
        fs::write(watch_root.join("notes/build"), b"a file named build").expect("file");
        let filter = filter_with_rules(&watch_root, &["build/", "target"]);

        // The caller that knows the kind says it.
        assert!(filter.should_ignore_kind(&watch_root.join("src/build"), true));
        assert!(!filter.should_ignore_kind(&watch_root.join("src/build"), false));
        // The caller that does not know gets the answer from the disk,
        // and a path that is not there counts as a file.
        assert!(filter.should_ignore(&watch_root.join("build")));
        assert!(!filter.should_ignore(&watch_root.join("notes/build")));
        assert!(!filter.should_ignore(&watch_root.join("gone/build")));
        // What lies under the folder is hidden whatever its kind.
        assert!(filter.should_ignore(&watch_root.join("build/out/app.o")));
        assert!(filter.should_ignore_kind(&watch_root.join("pkg/build/app.o"), false));
        // A rule with no trailing slash names files and folders.
        assert!(filter.should_ignore_kind(&watch_root.join("target"), false));
        assert!(filter.should_ignore_kind(&watch_root.join("target"), true));
    }

    #[test]
    fn the_root_marker_is_hidden_by_its_whole_name_only() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        let filter = filter_with_rules(&watch_root, &[]);
        assert!(filter.should_ignore(&watch_root.join(".vapor-root")));
        assert!(filter.should_ignore(&watch_root.join("volume/.vapor-root")));
        // A file of the user's whose name only starts like the marker.
        assert!(!filter.should_ignore(&watch_root.join(".vapor-roots.txt")));
        assert!(!filter.should_ignore(&watch_root.join("notes/.vapor-rootless")));
    }

    #[test]
    fn the_rule_that_hides_a_path_is_named_as_it_was_written() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        let filter =
            filter_with_rules(&watch_root, &["build/", "*.log", "vendor/", "!vendor/keep"]);
        let rule = |path: &str, is_folder: bool| {
            filter
                .ignored_by_rule(&watch_root.join(path), is_folder)
                .map(str::to_string)
        };
        assert_eq!(rule("build", true).as_deref(), Some("build/"));
        assert_eq!(rule("app/build/out.o", false).as_deref(), Some("build/"));
        assert_eq!(rule("notes/today.log", false).as_deref(), Some("*.log"));
        // Under an excluded folder, the folder's rule is the one.
        assert_eq!(rule("vendor/keep", false).as_deref(), Some("vendor/"));
        assert_eq!(rule("notes/today.txt", false), None, "in scope");
        assert_eq!(rule("build", false), None, "a file named build syncs");
        // Vapor's own files are hidden by no rule.
        assert_eq!(rule(".vapor-tmp-upload", false), None);
        assert!(filter.should_ignore(&watch_root.join(".vapor-tmp-upload")));
    }

    #[test]
    fn two_filters_with_the_same_rules_have_the_same_signature() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        let rules = ["build/", "!build/keep", "*.log"];
        let first = filter_with_rules(&watch_root, &rules);
        assert_eq!(
            first.signature(),
            filter_with_rules(&watch_root, &rules).signature()
        );
        assert_ne!(
            first.signature(),
            filter_with_rules(&watch_root, &["build", "!build/keep", "*.log"]).signature(),
            "`build` and `build/` decide a file named build two ways"
        );
    }

    #[test]
    fn bare_directory_pattern_ignores_the_directory_subtree() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        let filter = EventPathFilter::for_watch_root(
            &watch_root,
            &EventPathFilterOptions {
                use_gitignore: false,
                use_vaporignore: false,
                // Bare (no trailing slash) directory rules, git-style.
                pre_user_rules: vec!["target".to_string(), "/build".to_string()],
                post_user_rules: Vec::new(),
            },
        );

        // The directory entry itself and its whole subtree are ignored.
        assert!(filter.should_ignore(&watch_root.join("target")));
        assert!(filter.should_ignore(&watch_root.join("target/debug/app.o")));
        assert!(filter.should_ignore(&watch_root.join("crate/target/debug/x.rlib")));
        assert!(filter.should_ignore(&watch_root.join("build/out.bin")));
        // An anchored `build` rule does not match a nested build dir.
        assert!(!filter.should_ignore(&watch_root.join("sub/build/out.bin")));
        assert!(!filter.should_ignore(&watch_root.join("src/main.rs")));
    }

    #[test]
    fn empty_pre_user_rules_disable_default_ignore_set() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        let filter = EventPathFilter::for_watch_root(
            &watch_root,
            &EventPathFilterOptions {
                use_gitignore: false,
                pre_user_rules: Vec::new(),
                post_user_rules: Vec::new(),
                ..EventPathFilterOptions::default()
            },
        );

        assert!(!filter.should_ignore(&watch_root.join("node_modules/pkg/index.js")));
    }

    #[test]
    fn options_come_from_the_config() {
        let config = vapor_shared::config::VaporConfig {
            use_gitignore: false,
            use_vaporignore: true,
            pre_ignore_rules: vec!["tmp/".into(), " *.cache".into(), String::new()],
            post_ignore_rules: vec!["keep-out/".into()],
            ..vapor_shared::config::VaporConfig::default()
        };

        let options = EventPathFilterOptions::from_config(&config);

        assert!(!options.use_gitignore);
        assert!(options.use_vaporignore);
        assert_eq!(options.pre_user_rules, vec!["tmp/", "*.cache"]);
        assert_eq!(options.post_user_rules, vec!["keep-out/"]);
    }

    #[test]
    fn default_config_yields_the_compiled_default_rule_set() {
        let options =
            EventPathFilterOptions::from_config(&vapor_shared::config::VaporConfig::default());
        assert!(options.use_gitignore);
        assert!(options.use_vaporignore);
        assert!(
            options
                .pre_user_rules
                .iter()
                .any(|rule| rule == "node_modules/")
        );
        assert!(options.post_user_rules.is_empty());
    }

    /// Owns the `TempDir` guard so the directory lives for the test and
    /// is removed automatically afterwards, per the testing-strategy
    /// mandate that every integration-style test uses its own
    /// `tempfile::TempDir`.
    fn create_test_directory() -> (TempDir, PathBuf) {
        let guard = TempDir::new().expect("failed to create test directory");
        let root = guard.path().to_path_buf();
        (guard, root)
    }

    /// The common `.gitignore` of a Node project.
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

    /// More globs than one automaton holds: every rule still applies.
    #[test]
    fn a_tree_with_more_rules_than_one_set_holds_keeps_every_rule() {
        let temp = TempDir::new().expect("tempdir");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical root");
        let folders = 160;
        for index in 0..folders {
            let project = root.join(format!("project-{index}"));
            fs::create_dir(&project).expect("create a project");
            fs::write(project.join(".gitignore"), NODE_GITIGNORE).expect("write .gitignore");
        }

        let filter = EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());

        for index in [0, folders - 1] {
            let project = root.join(format!("project-{index}"));
            assert!(
                filter.should_ignore_kind(&project.join(".env"), false),
                "project-{index}/.env syncs"
            );
            assert!(
                !filter.should_ignore_kind(&project.join("index.js"), false),
                "project-{index}/index.js is ignored"
            );
        }
    }

    /// Rules in sets of a few globs decide each path as one set does: the
    /// last rule that matches wins across the border of two sets, also
    /// for a `!` rule and for the rules of a nested ignore file.
    #[test]
    fn rules_in_several_sets_decide_as_one_set_does() {
        let temp = TempDir::new().expect("tempdir");
        let root = vapor_shared::paths::canonicalize(temp.path()).expect("canonical root");
        fs::create_dir_all(root.join("app/logs")).expect("create folders");
        // Ignore files inside excluded folders, which the walk must not
        // read with either filter.
        fs::create_dir_all(root.join("cache")).expect("create folders");
        fs::create_dir_all(root.join("logs")).expect("create folders");
        fs::write(root.join("cache/.vaporignore"), "!x\n").expect("write");
        fs::write(root.join("logs/.gitignore"), "!x.txt\n").expect("write");
        fs::write(
            root.join(".gitignore"),
            "*.log\n!keep.log\nlogs/\n!app/logs/\n",
        )
        .expect("write");
        fs::write(
            root.join("app/.vaporignore"),
            "!*.log\nsecret.*\n!secret.txt\n*.tmp\n",
        )
        .expect("write");
        let options = EventPathFilterOptions {
            use_gitignore: true,
            use_vaporignore: true,
            pre_user_rules: vec!["*.tmp".into(), "!a.tmp".into(), "cache/".into()],
            post_user_rules: vec!["!app/b.tmp".into(), "app/keep.log".into()],
        };
        let paths = [
            "a.log",
            "keep.log",
            "app/a.log",
            "app/keep.log",
            "logs",
            "logs/x.txt",
            "app/logs",
            "app/logs/x.log",
            "app/secret.env",
            "app/secret.txt",
            "a.tmp",
            "b.tmp",
            "app/a.tmp",
            "app/b.tmp",
            "cache",
            "cache/x",
            "app/cache/x",
            "notes.txt",
        ];
        let one = EventPathFilter::build_in_sets(&root, &options, true, usize::MAX);
        assert_eq!(one.matcher.sets.len(), 1);
        for globs_per_set in 1..=5 {
            let split = EventPathFilter::build_in_sets(&root, &options, true, globs_per_set);
            assert!(
                split.matcher.sets.len() > 1,
                "{globs_per_set} globs per set"
            );
            assert_eq!(
                split.signature(),
                one.signature(),
                "the walk read other files"
            );
            for path in paths {
                for is_folder in [false, true] {
                    let path = root.join(path);
                    assert_eq!(
                        split.ignored_by_rule(&path, is_folder),
                        one.ignored_by_rule(&path, is_folder),
                        "{} (folder: {is_folder}) in sets of {globs_per_set}",
                        path.display()
                    );
                }
            }
        }
    }

    /// A builder that refuses each set that holds a glob of the rule
    /// `huge`, as a rule of hundreds of kilobytes is refused.
    fn refuse_one_glob(globs: &[(&Glob, GlobOwner)]) -> Option<GlobSet> {
        if globs.iter().any(|(glob, _)| glob.glob() == "**/huge/**") {
            return None;
        }
        build_glob_set(globs)
    }

    /// A glob that does not build even alone takes its whole rule out, and
    /// every other rule still applies.
    #[test]
    fn a_rule_with_a_glob_that_does_not_build_is_left_out_whole() {
        let mut rules = Vec::new();
        append_user_rules(&mut rules, &["*.key".into(), "huge".into(), ".env".into()]);

        let (matcher, left_out) = RuleMatcher::build_with(&rules, 2, refuse_one_glob);

        assert_eq!(left_out, vec![1]);
        let decide = |path: &str| ignoring_rule(&rules, &matcher, path, &|| false);
        assert_eq!(decide("id.key"), Some(0));
        assert_eq!(decide(".env"), Some(2));
        // The globs of the rule that did build are left out with it.
        assert_eq!(decide("huge"), None);
        assert_eq!(decide("a/huge"), None);
    }

    /// A rule that is left out hides no path, so the check of other
    /// capitals leaves it out too: the other rules still say which paths
    /// a rule may hide under other capitals, and the rest costs no look
    /// at the disk.
    #[test]
    fn a_rule_left_out_is_left_out_of_the_check_of_capitals() {
        let mut rules = Vec::new();
        append_user_rules(&mut rules, &["*.key".into(), "huge".into(), ".env".into()]);
        let (_, left_out) = RuleMatcher::build_with(&rules, 2, refuse_one_glob);

        let folded = folded_ignore_matcher(&rules, &left_out, 2, refuse_one_glob)
            .expect("the rules that apply build with case folded");

        let may_hide = |path: &str| folded.sets.iter().any(|(set, _)| set.is_match(path));
        assert!(may_hide("ID.KEY"));
        assert!(may_hide("App/.ENV"));
        assert!(!may_hide("Huge"));
        assert!(!may_hide("notes.txt"));
    }
}
