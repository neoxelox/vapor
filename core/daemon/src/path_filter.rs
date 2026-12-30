use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use sha2::{Digest, Sha256};
use vapor_shared::constants;

use crate::logging;
use crate::name_collision::NameFold;
use crate::rule_glob::{self, PatternGlob, Wildcards};
use crate::rule_pattern::{ByteSet, RulePattern};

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

/// A rule. What it is matched with is in the [`Globs`] of its list.
#[derive(Debug)]
struct CompiledRule {
    action: RuleAction,
    /// The rule names only folders: it ends in `/`.
    is_for_folders: bool,
    /// The spelling that the rule is also matched with, next to the key.
    next_to_the_key: Option<Spelling>,
    of_a_repository: OfARepository,
    /// The rule as it was written (`build/`, `*.log`), for the list of
    /// what the rules hide.
    pattern: String,
}

impl CompiledRule {
    /// The globs of the rule as text, for an ignore file in `folder`. Each
    /// with the spelling that it is matched with and with its reach.
    fn globs(&self, folder: &RuleFolder, fold: NameFold) -> Vec<(Spelling, String, GlobReach)> {
        let pattern = match self.action {
            RuleAction::Ignore => &self.pattern,
            RuleAction::Allow => &self.pattern[1..],
        };
        let of_a_spelling = |spelling: Spelling| {
            let key = |text: &str| spelling.of_a_rule(self.action, fold, text);
            let folder = rule_glob::escape(folder.spelled(spelling, self.action));
            // It was read when the rule was compiled.
            let globs = expand_glob_patterns(pattern, &folder, &key).unwrap_or_default();
            globs
                .into_iter()
                .map(move |(glob, reach)| (spelling, glob, reach))
        };
        std::iter::once(Spelling::Key)
            .chain(self.next_to_the_key)
            .flat_map(of_a_spelling)
            .collect()
    }
}

/// The spelling of a path that a glob is matched with.
///
/// A key can lose what a wildcard counts: `ﬁ` is three bytes and its key
/// `fi` is two, and `[!a]` names `A` but not its key `a`. So a rule whose
/// wildcards can lose something ([`Wildcards`]) is also matched with the
/// path as it is written. An ignore rule hides what either of them names. A
/// `!` rule shows what both name. In doubt a file stays hidden.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Spelling {
    /// The key of the path ([`NameFold`]).
    Key,
    /// The path as it is written, when it is not ASCII. It is asked in both
    /// Unicode forms, so that each of them gets the same answer. A `!` rule
    /// is asked in the composed one, as in git.
    WrittenNotAscii,
    /// The path as it is written.
    Written,
}

impl Spelling {
    /// The spelling that a rule with `wildcards` is matched with next to
    /// the key; `None` when the key is enough.
    fn next_to_the_key(action: RuleAction, wildcards: Wildcards, fold: NameFold) -> Option<Self> {
        match (fold, action, wildcards) {
            (NameFold::Nothing, _, _) | (_, _, Wildcards::LoseNothing) => None,
            // What the key of a star names is the same name for sure.
            (_, RuleAction::Allow, Wildcards::TakeAnAccent) => None,
            (_, RuleAction::Ignore, Wildcards::LeaveOutALetter) => Some(Self::Written),
            _ => Some(Self::WrittenNotAscii),
        }
    }

    /// `text`, a part of a rule, as a path of this spelling has it. A `!`
    /// rule is asked with the composed form of a path alone, and the disk
    /// can spell the folder of its ignore file in the other one.
    fn of_a_rule(self, action: RuleAction, fold: NameFold, text: &str) -> String {
        match (self, action) {
            (Self::Key, RuleAction::Ignore) => fold.widest(text).into_owned(),
            (Self::Key, RuleAction::Allow) => fold.surest(text).into_owned(),
            (_, RuleAction::Ignore) => text.to_string(),
            (_, RuleAction::Allow) => vapor_shared::paths::compose_name(text),
        }
    }
}

/// A path with `/` between its names.
#[derive(Debug)]
struct Names<'p> {
    path: Cow<'p, str>,
    names: Vec<NameAt>,
}

/// A name in a path.
#[derive(Clone, Copy, Debug)]
struct NameAt {
    start: usize,
    end: usize,
    /// See [`mark_of`].
    mark: u8,
    first_byte: u8,
    last_byte: u8,
}

/// A byte that is the same for equal names, and most often another one for
/// two names that differ.
fn mark_of(name: &str) -> u8 {
    // The highest bits of a product depend on every bit before it, so names of
    // one or two letters get marks of their own too.
    let mix = |mixed: u64, byte: u8| {
        let factor = 0x9E37_79B9_7F4A_7C15;
        (mixed ^ u64::from(byte)).wrapping_mul(factor)
    };
    (name.bytes().fold(name.len() as u64, mix) >> 56) as u8
}

impl<'p> Names<'p> {
    fn of(path: Cow<'p, str>) -> Self {
        let mut start = 0;
        let name_at = |name: &str| {
            let (end, bytes) = (start + name.len(), name.as_bytes());
            let at = NameAt {
                start,
                end,
                mark: mark_of(name),
                first_byte: bytes.first().copied().unwrap_or_default(),
                last_byte: bytes.last().copied().unwrap_or_default(),
            };
            start = end + 1;
            at
        };
        let names = path.split('/').map(name_at).collect();
        Self { path, names }
    }

    /// What is below `folder`, which is empty or ends in `/`.
    fn below(&self, folder: &str) -> Option<NamesBelow<'_>> {
        let is_above = self.path.len() > folder.len() && self.path.starts_with(folder);
        is_above.then(|| {
            let first = (self.names).partition_point(|name| name.start < folder.len());
            NamesBelow {
                path: &self.path,
                names: &self.names[first..],
            }
        })
    }
}

/// The names of a path below one of its folders.
#[derive(Clone, Copy, Debug)]
struct NamesBelow<'p> {
    /// The whole path.
    path: &'p str,
    names: &'p [NameAt],
}

impl<'p> NamesBelow<'p> {
    fn as_path(&self) -> &'p str {
        &self.path[self.names[0].start..]
    }
}

/// A path that the rules are asked about, relative to the watch root and
/// with `/` between its names.
struct AskedPath<'p> {
    written: &'p str,
    is_ascii: bool,
    /// The key that an ignore rule is matched with: a rule hides each
    /// spelling that the volume can take for the name.
    hides: Names<'p>,
    /// See [`git_folder_above`].
    git_folder: Option<&'p str>,
    fold: NameFold,
    /// See [`Self::shows`]. Made at the first question of a `!` rule.
    shows: std::cell::OnceCell<Option<Names<'p>>>,
    /// See [`Self::forms`].
    forms: std::cell::OnceCell<Vec<Names<'p>>>,
}

impl<'p> AskedPath<'p> {
    fn new(written: &'p str, fold: NameFold) -> Self {
        let hides = Names::of(fold.widest(written));
        Self {
            written,
            is_ascii: written.is_ascii(),
            git_folder: git_folder_above(written, &hides.path),
            hides,
            fold,
            shows: Default::default(),
            forms: Default::default(),
        }
    }

    /// The key that a `!` rule is matched with: it shows only what is the
    /// same name for sure. `None` when it is the key of the ignore rules.
    fn shows(&self) -> Option<&Names<'p>> {
        let key = self.shows.get_or_init(|| {
            // The two keys differ only for a letter that is not ASCII.
            (!self.is_ascii)
                .then(|| self.fold.surest(self.written))
                .filter(|shows| *shows != self.hides.path)
                .map(Names::of)
        });
        key.as_ref()
    }

    /// The path as it is written, in each of its Unicode forms. The first
    /// one is the composed form. An ASCII path has one form.
    fn forms(&self) -> &[Names<'p>] {
        self.forms.get_or_init(|| {
            if self.is_ascii {
                return vec![Names::of(self.written.into())];
            }
            let composed = vapor_shared::paths::compose_name(self.written);
            let apart = vapor_shared::paths::take_name_apart(self.written);
            // A name can mix the two forms.
            let is_mixed = self.written != composed && self.written != apart;
            let mixed = is_mixed.then(|| self.written.into());
            [composed.into(), apart.into()]
                .into_iter()
                .chain(mixed)
                .map(Names::of)
                .collect()
        })
    }
}

/// The `.git` that `path` is in, the outermost one. `None` for a path in no
/// repository folder, and for a `.git` itself. `key` is the path under the
/// key of the ignore rules: on a volume that folds capitals, `.GIT` is that
/// folder too, as for git.
fn git_folder_above<'p>(path: &'p str, key: &str) -> Option<&'p str> {
    let folders = path.match_indices('/').map(|(end, _)| &path[..end]);
    folders
        .zip(key.split('/'))
        .find_map(|(folder, name)| (name == GIT_FOLDER_NAME).then_some(folder))
}

/// What a rule decides of a git repository.
///
/// git asks its rules about no `.git` and about no file in one, so a rule of
/// a project is not written for them: `logs/` would hide the reflogs,
/// `build/` a branch `build/x`, and `*` the repository.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OfARepository {
    /// Nothing: a rule of a `.gitignore` that does not name a `.git`.
    Nothing,
    /// The `.git` as a whole.
    TheFolder,
    /// What it names in the `.git`: `.git/hooks/`.
    WhatIsInIt,
}

impl OfARepository {
    /// For the rule `pattern`. `is_for_git` says that a `.gitignore` holds it.
    fn decided_by(pattern: &str, is_for_git: bool, fold: NameFold) -> Self {
        // `\.git` names a `.git` too.
        let plain = pattern.replace('\\', "");
        let key = fold.widest(plain.trim_end_matches('/'));
        let mut names = key.rsplit('/');
        let last = names.next();
        if names.any(|name| name == GIT_FOLDER_NAME) {
            Self::WhatIsInIt
        } else if is_for_git && last != Some(GIT_FOLDER_NAME) {
            Self::Nothing
        } else {
            Self::TheFolder
        }
    }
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

#[derive(Debug)]
pub struct EventPathFilter {
    watch_root: PathBuf,
    rules: RulesOfATree,
    digest: String,
    /// How the volume of the watch root folds names. The rules and the
    /// paths are compared by it.
    fold: NameFold,
    /// The ignore files these rules were read from, each with the
    /// state it had then. A walk that meets an ignore file in another
    /// state, or one that is not here, holds rules that are not in
    /// force yet.
    ignore_files: std::collections::BTreeMap<PathBuf, IgnoreFileState>,
    unknown_rules: UnknownRulesByFolder,
    /// What tells where other rules differ from these ([`Self::change_from`]);
    /// `None` when the ignore files were not read.
    origin: Option<RulesOrigin>,
}

/// Where the rules of a tree come from.
#[derive(Debug)]
struct RulesOrigin {
    options: EventPathFilterOptions,
    /// The list of the `.gitignore` and of the `.vaporignore` of each folder
    /// that has rules. Equal files share one list.
    lists: BTreeMap<PathBuf, [Option<Arc<RuleList>>; 2]>,
    /// See [`FoundIgnoreFiles::rules_reach_another_folder`].
    rules_reach_another_folder: bool,
}

/// Where two sets of rules can decide a path in another way.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RulesChange {
    /// Anywhere, or nobody can say where.
    Everywhere,
    /// Only in these folders. None of them is in another one.
    Under(BTreeSet<PathBuf>),
}

impl RulesChange {
    /// A change in `folders` of the tree at `watch_root`.
    fn under(watch_root: &Path, folders: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut outermost: BTreeSet<PathBuf> = BTreeSet::new();
        // The queue holds a path as text. For a folder whose name is none, the
        // nearest one above it counts.
        let is_text = |folder: &&Path| folder.to_str().is_some();
        let folders = folders.into_iter().filter_map(|folder| {
            let named = folder.ancestors().find(is_text);
            named.map(Path::to_path_buf)
        });
        // A folder comes right before what is in it.
        for folder in folders.collect::<BTreeSet<_>>() {
            if outermost
                .last()
                .is_none_or(|last| !folder.starts_with(last))
            {
                outermost.insert(folder);
            }
        }
        let is_everywhere = outermost.is_empty()
            || (outermost.iter()).any(|folder| watch_root.starts_with(folder))
            || outermost.len() > constants::engine::RULE_CHANGE_MAX_FOLDERS;
        match is_everywhere {
            true => Self::Everywhere,
            false => Self::Under(outermost),
        }
    }

    /// Whether this change can decide in another way at `path`.
    pub(crate) fn is_at(&self, path: &Path) -> bool {
        match self {
            Self::Everywhere => true,
            Self::Under(folders) => folders.iter().any(|folder| path.starts_with(folder)),
        }
    }

    /// Where this change or `other` can decide in another way.
    pub(crate) fn and(self, other: Self, watch_root: &Path) -> Self {
        match (self, other) {
            (Self::Under(here), Self::Under(there)) => {
                Self::under(watch_root, here.into_iter().chain(there))
            }
            _ => Self::Everywhere,
        }
    }
}

/// The folders whose rules are not known, by their [`lookup_key`].
type UnknownRulesByFolder = std::collections::BTreeMap<PathBuf, Vec<UnknownRules>>;

/// `path` under a key that it shares with each other spelling that a
/// volume can take for it ([`vapor_shared::paths::fold_name_fully`]): work
/// can name a folder in another way than the disk does. A volume can keep
/// two such names apart, so a shared key decides nothing: the disk says
/// which spellings are one folder ([`names_the_folder`]).
fn lookup_key(path: &Path) -> PathBuf {
    path.components()
        .map(|component| match component.as_os_str().to_str() {
            Some(name) => vapor_shared::paths::fold_name_fully(name).into(),
            None => component.as_os_str().to_os_string(),
        })
        .collect()
}

/// The folder in which git keeps a repository.
const GIT_FOLDER_NAME: &str = ".git";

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

/// Why a read failed, in words for a user.
pub(crate) fn cause_of(error: &std::io::Error) -> String {
    match vapor_platform::fs_ops::Refusal::of_a_read(error) {
        Some(refusal) => refusal.cause().to_string(),
        None => error.to_string(),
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

/// The globs of the rules of one list that are matched with one spelling of
/// a path. The path is relative to the folder of the list.
#[derive(Debug, Default)]
struct Globs {
    /// Each rule that is a name with no wildcard (`target`), by its name.
    /// Most rules are, so a path is asked with a search and not rule by rule.
    plain_names: Vec<(Box<str>, usize)>,
    /// The marks of the plain names ([`mark_of`]). Most names of a path are in
    /// no rule, and this says so with no search.
    marks: ByteSet,
    /// Each other rule that is a name (`*.log`).
    names: Vec<(RulePattern, usize)>,
    /// What one of those rules names starts with a byte of `first_bytes` or
    /// ends with a byte of `last_bytes`.
    first_bytes: ByteSet,
    last_bytes: ByteSet,
    /// Each rule with a `/` before its end (`/build`, `a/**/b`).
    paths: Vec<PathGlob>,
}

#[derive(Debug)]
struct PathGlob {
    itself: RulePattern,
    /// What is in the folder that the rule names.
    below: RulePattern,
    rule: usize,
}

impl Globs {
    fn is_empty(&self) -> bool {
        self.plain_names.is_empty() && self.names.is_empty() && self.paths.is_empty()
    }

    /// Adds `glob` of the rule at the place `rule`. After the last one the
    /// plain names need [`Self::sort`].
    fn add(&mut self, glob: RuleGlob, rule: usize) {
        match glob {
            RuleGlob::Name(name) => match name.as_plain_text() {
                Some(plain) => {
                    let mark = mark_of(plain);
                    self.marks.add(mark, mark);
                    self.plain_names.push((plain.into(), rule));
                }
                None => {
                    match (name.last_bytes(), name.first_bytes()) {
                        (Some(last), _) => self.last_bytes.add_all_of(last),
                        (None, Some(first)) => self.first_bytes.add_all_of(first),
                        (None, None) => self.last_bytes = ByteSet::ALL,
                    }
                    self.names.push((name, rule));
                }
            },
            RuleGlob::Path { itself, below } => self.paths.push(PathGlob {
                itself,
                below,
                rule,
            }),
        }
    }

    fn sort(&mut self) {
        self.plain_names.sort_unstable();
        self.plain_names.shrink_to_fit();
        self.names.shrink_to_fit();
        self.paths.shrink_to_fit();
    }

    /// Calls `found` with the place of each rule that names `path`, and with
    /// whether it names a folder above the path.
    fn each_match(&self, path: NamesBelow<'_>, mut found: impl FnMut(usize, bool)) {
        for (place, at) in path.names.iter().enumerate() {
            // Two looks at a set refuse most names, so they come first.
            let is_plain = self.marks.holds(at.mark);
            let is_like_a_rule =
                self.first_bytes.holds(at.first_byte) || self.last_bytes.holds(at.last_byte);
            if !is_plain && !is_like_a_rule {
                continue;
            }
            let name = &path.path[at.start..at.end];
            let is_above = place + 1 < path.names.len();
            if is_plain {
                let first = (self.plain_names).partition_point(|(plain, _)| **plain < *name);
                let of_the_name = self.plain_names[first..].iter();
                for (_, rule) in of_the_name.take_while(|(plain, _)| **plain == *name) {
                    found(*rule, is_above);
                }
            }
            if is_like_a_rule {
                for (pattern, rule) in &self.names {
                    if pattern.names(name) {
                        found(*rule, is_above);
                    }
                }
            }
        }
        let path = path.as_path();
        for glob in &self.paths {
            if glob.itself.names(path) {
                found(glob.rule, false);
            }
            if glob.below.names(path) {
                found(glob.rule, true);
            }
        }
    }
}

/// The rules of one ignore file, or one list of `vapor.json`. It does not
/// know its folder, so equal files share one.
///
/// It is matched on the fs-watch callback thread, and on many others. It
/// needs no lock and no memory for that.
#[derive(Debug)]
struct RuleList {
    fold: NameFold,
    rules: Vec<CompiledRule>,
    key: Globs,
    /// What only a path that is not ASCII is asked as it is written.
    written_not_ascii: Globs,
    /// What each path is asked as it is written.
    written: Globs,
    /// Whether one of the rules is a `!` rule.
    has_allow_rules: bool,
    /// Whether an ignore rule can name a spelling whose key is ASCII, and
    /// not the key ([`Wildcards::TakePartOfALetter`]).
    can_miss_an_ascii_path: bool,
    skipped: Vec<SkippedRule>,
    /// How many lines hold bytes that are not UTF-8.
    lines_not_text: usize,
}

/// A line that Vapor cannot read as a rule. It costs that rule only.
#[derive(Debug)]
struct SkippedRule {
    /// The place of the line, from 1.
    line: usize,
    text: String,
    error: String,
}

impl RuleList {
    /// The rules in `lines`. `is_for_git` says that they are those of a
    /// `.gitignore`.
    fn of_lines<'l>(
        lines: impl IntoIterator<Item = &'l str>,
        is_for_git: bool,
        fold: NameFold,
    ) -> Self {
        let mut list = Self {
            fold,
            rules: Vec::new(),
            key: Globs::default(),
            written_not_ascii: Globs::default(),
            written: Globs::default(),
            has_allow_rules: false,
            can_miss_an_ascii_path: false,
            skipped: Vec::new(),
            lines_not_text: 0,
        };
        for (index, line) in lines.into_iter().enumerate() {
            list.lines_not_text += usize::from(line.contains('\0'));
            let added = trim_rule(line).and_then(|rule| match parse_rule_line(rule) {
                Some((action, pattern)) => list.add(action, &pattern, is_for_git),
                None => Ok(()),
            });
            if let Err(error) = added {
                list.skipped.push(SkippedRule {
                    line: index + 1,
                    text: line.to_string(),
                    error,
                });
            }
        }
        list.rules.shrink_to_fit();
        for globs in [
            &mut list.key,
            &mut list.written_not_ascii,
            &mut list.written,
        ] {
            globs.sort();
        }
        list
    }

    /// The list of the ignore file that holds `bytes`. While a filter holds
    /// the list of an equal file, that one: many projects of one kind have
    /// the same ignore file, and a new read of a tree finds most files as they
    /// were.
    fn of_file(bytes: &[u8], is_for_git: bool, fold: NameFold) -> Arc<Self> {
        let content = (Sha256::digest(bytes).into(), is_for_git, fold as u8);
        if let Some(list) = lists_in_use().list(&content) {
            return list;
        }
        let lines = lines_of(bytes);
        let list = Self::of_lines(lines.iter().map(String::as_str), is_for_git, fold);
        let mut lists = lists_in_use();
        // Another thread can have compiled an equal file meanwhile.
        lists.list(&content).unwrap_or_else(|| {
            let list = Arc::new(list);
            lists.add(content, &list);
            list
        })
    }

    fn add(
        &mut self,
        action: RuleAction,
        raw_pattern: &str,
        is_for_git: bool,
    ) -> Result<(), String> {
        let fold = self.fold;
        let compile = |spelling: Spelling| {
            RuleGlob::of(raw_pattern, &|text| spelling.of_a_rule(action, fold, text))
        };
        let (glob, wildcards) = compile(Spelling::Key)?;
        let next_to_the_key = Spelling::next_to_the_key(action, wildcards, fold);
        let written = next_to_the_key.map(compile).transpose()?;

        let place = self.rules.len();
        self.key.add(glob, place);
        if let Some((glob, _)) = written {
            match next_to_the_key {
                Some(Spelling::Written) => self.written.add(glob, place),
                _ => self.written_not_ascii.add(glob, place),
            }
        }
        self.has_allow_rules |= action == RuleAction::Allow;
        self.can_miss_an_ascii_path |=
            action == RuleAction::Ignore && wildcards == Wildcards::TakePartOfALetter;
        self.rules.push(CompiledRule {
            action,
            is_for_folders: raw_pattern.ends_with('/'),
            next_to_the_key,
            of_a_repository: OfARepository::decided_by(raw_pattern, is_for_git, fold),
            pattern: match action {
                RuleAction::Ignore => raw_pattern.to_string(),
                RuleAction::Allow => format!("!{raw_pattern}"),
            },
        });
        Ok(())
    }
}

/// What an ignore file holds: the hash of its bytes, whether it is one for
/// git, and how the volume folds names.
type Content = ([u8; 32], bool, u8);

/// The lists of ignore files that something still holds.
#[derive(Debug)]
struct ListsInUse {
    by_content: BTreeMap<Content, Weak<RuleList>>,
    /// How many entries fit before those of dropped lists have to go.
    room: usize,
}

impl ListsInUse {
    const LEAST_ROOM: usize = 64;

    const fn new() -> Self {
        Self {
            by_content: BTreeMap::new(),
            room: Self::LEAST_ROOM,
        }
    }

    fn list(&self, content: &Content) -> Option<Arc<RuleList>> {
        self.by_content.get(content).and_then(Weak::upgrade)
    }

    fn add(&mut self, content: Content, list: &Arc<RuleList>) {
        if self.by_content.len() >= self.room {
            self.by_content.retain(|_, list| list.strong_count() > 0);
            // Twice what is in use, so the next look at all of them is far.
            self.room = Self::LEAST_ROOM.max(self.by_content.len() * 2);
        }
        self.by_content.insert(content, Arc::downgrade(list));
    }
}

fn lists_in_use() -> std::sync::MutexGuard<'static, ListsInUse> {
    static LISTS: std::sync::Mutex<ListsInUse> = std::sync::Mutex::new(ListsInUse::new());
    LISTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The folder of a list of rules, relative to the watch root: empty for the
/// root itself, and with a `/` at its end for each other one. In each
/// spelling in which the path of an entry can start with it.
#[derive(Debug)]
struct RuleFolder {
    /// The key of [`AskedPath::hides`].
    hides: String,
    /// The key of [`AskedPath::shows`].
    shows: String,
    written: String,
    composed: String,
}

impl RuleFolder {
    fn new(relative_path: &Path, fold: NameFold) -> Self {
        let mut folder = normalize_relative_path(relative_path);
        if !folder.is_empty() {
            folder.push('/');
        }
        let spelled =
            |spelling: Spelling, action| spelling.of_a_rule(action, fold, folder.as_str());
        Self {
            hides: spelled(Spelling::Key, RuleAction::Ignore),
            shows: spelled(Spelling::Key, RuleAction::Allow),
            written: spelled(Spelling::Written, RuleAction::Ignore),
            composed: spelled(Spelling::Written, RuleAction::Allow),
        }
    }

    /// The text that a path of `spelling` starts with for a rule of `action`.
    fn spelled(&self, spelling: Spelling, action: RuleAction) -> &str {
        match (spelling, action) {
            (Spelling::Key, RuleAction::Ignore) => &self.hides,
            (Spelling::Key, RuleAction::Allow) => &self.shows,
            (_, RuleAction::Ignore) => &self.written,
            (_, RuleAction::Allow) => &self.composed,
        }
    }
}

/// A list of rules in its folder.
#[derive(Debug)]
struct PlacedRules {
    folder: RuleFolder,
    list: Arc<RuleList>,
    /// How many rules of the tree come before these.
    before: usize,
}

impl PlacedRules {
    fn new(relative_path: &Path, list: Arc<RuleList>) -> Self {
        Self {
            folder: RuleFolder::new(relative_path, list.fold),
            list,
            before: 0,
        }
    }

    fn of_user_rules(user_rules: &[String], fold: NameFold) -> Self {
        let list = RuleList::of_lines(user_rules.iter().map(String::as_str), false, fold);
        for skipped in &list.skipped {
            skipped.log("user", Vec::new());
        }
        Self::new(Path::new(""), Arc::new(list))
    }

    /// Adds to `last` what these rules say about `path`.
    fn add_matches(&self, path: &AskedPath<'_>, last: &mut LastMatches) {
        let list = &*self.list;
        let is_ascii = path.is_ascii;
        let mut shown_as_written = Vec::new();
        let asked_as_written = [
            (!list.written.is_empty()).then_some(&list.written),
            (!is_ascii && !list.written_not_ascii.is_empty()).then_some(&list.written_not_ascii),
        ];
        for globs in asked_as_written.into_iter().flatten() {
            for (form, names) in path.forms().iter().enumerate() {
                if let Some(names) = names.below(&self.folder.written) {
                    globs.each_match(names, |rule, is_above| {
                        if list.rules[rule].action == RuleAction::Ignore {
                            last.add(&list.rules[rule], self.before + rule, is_above);
                        }
                    });
                }
                if form == 0
                    && list.has_allow_rules
                    && let Some(names) = names.below(&self.folder.composed)
                {
                    globs.each_match(names, |rule, is_above| {
                        if list.rules[rule].action == RuleAction::Allow && !is_above {
                            shown_as_written.push(rule);
                        }
                    });
                }
            }
        }
        // A rule that may show a folder above only makes the filter ask that
        // folder for itself, with no name below it that can hold an accent.
        let is_sure = |rule: usize, is_above: bool| {
            is_ascii
                || is_above
                || list.rules[rule].next_to_the_key.is_none()
                || shown_as_written.contains(&rule)
        };
        // Most often the two keys are equal, and one look is enough.
        let is_one_key = !list.has_allow_rules
            || (path.shows().is_none() && self.folder.shows == self.folder.hides);
        if let Some(names) = path.hides.below(&self.folder.hides) {
            list.key.each_match(names, |rule, is_above| {
                let counts = match list.rules[rule].action {
                    RuleAction::Ignore => true,
                    RuleAction::Allow => is_one_key && is_sure(rule, is_above),
                };
                if counts {
                    last.add(&list.rules[rule], self.before + rule, is_above);
                }
            });
        }
        let shows = path.shows().unwrap_or(&path.hides);
        if !is_one_key && let Some(names) = shows.below(&self.folder.shows) {
            list.key.each_match(names, |rule, is_above| {
                if list.rules[rule].action == RuleAction::Allow && is_sure(rule, is_above) {
                    last.add(&list.rules[rule], self.before + rule, is_above);
                }
            });
        }
    }

    /// What the last of these rules that names `path`, a folder or a file,
    /// does with it; `None` when none names it.
    fn decides(&self, path: &AskedPath<'_>, is_folder: bool) -> Option<RuleAction> {
        let mut last = LastMatches::of(path);
        self.add_matches(path, &mut last);
        let named_by = if is_folder {
            last.as_folder
        } else {
            last.as_file
        };
        Some(self.list.rules[named_by? - self.before].action)
    }
}

/// Every rule of a tree.
#[derive(Debug)]
struct RulesOfATree {
    /// In the order in which they apply. The place of a rule counts through
    /// all of them.
    lists: Vec<PlacedRules>,
    /// The places in `lists` of the lists of a folder, by
    /// [`RuleFolder::hides`]. Two folders can share it.
    by_folder: HashMap<String, Vec<usize>>,
    /// Whether a rule can tell two spellings of an ASCII path apart, and of
    /// another path ([`EventPathFilter::may_hide_another_spelling_of`]).
    tells_ascii_apart: bool,
    tells_others_apart: bool,
    /// Whether one of the rules is a `!` rule.
    has_allow_rules: bool,
}

impl RulesOfATree {
    fn new(mut lists: Vec<PlacedRules>) -> Self {
        let mut by_folder: HashMap<String, Vec<usize>> = HashMap::new();
        let mut before = 0;
        for (place, rules) in lists.iter_mut().enumerate() {
            rules.before = before;
            before += rules.list.rules.len();
            match by_folder.get_mut(&rules.folder.hides) {
                Some(places) => places.push(place),
                None => {
                    by_folder.insert(rules.folder.hides.clone(), vec![place]);
                }
            }
        }
        let is_one = |list: &dyn Fn(&RuleList) -> bool| lists.iter().any(|rules| list(&rules.list));
        Self {
            tells_ascii_apart: is_one(&|list| {
                !list.written.is_empty() || list.can_miss_an_ascii_path
            }),
            tells_others_apart: is_one(&|list| {
                !list.written.is_empty() || !list.written_not_ascii.is_empty()
            }),
            has_allow_rules: is_one(&|list| list.has_allow_rules),
            lists,
            by_folder,
        }
    }

    /// How many rules there are.
    fn len(&self) -> usize {
        let last = self.lists.last();
        last.map_or(0, |last| last.before + last.list.rules.len())
    }

    /// The rule at `place`.
    fn rule(&self, place: usize) -> &CompiledRule {
        let after = self.lists.partition_point(|rules| rules.before <= place);
        let rules = &self.lists[after - 1];
        &rules.list.rules[place - rules.before]
    }

    /// The lists of the folders that `path` is in. No other rule can name it.
    fn above<'a>(&'a self, path: &'a AskedPath<'_>) -> impl Iterator<Item = &'a PlacedRules> {
        // With the rules of the root alone, no other folder is asked.
        let folders = if self.by_folder.len() > 1 {
            &path.hides.names[..]
        } else {
            &path.hides.names[..1]
        };
        folders
            .iter()
            .filter_map(|name| self.by_folder.get(&path.hides.path[..name.start]))
            .flatten()
            .map(|place| &self.lists[*place])
    }

    fn last_matches(&self, path: &AskedPath<'_>) -> LastMatches {
        let mut last = LastMatches::of(path);
        for rules in self.above(path) {
            rules.add_matches(path, &mut last);
        }
        last
    }

    /// The rules in the order they apply, as text. The first line says how
    /// the volume folds names.
    fn as_text(&self, fold: NameFold) -> Vec<String> {
        let rules = self.lists.iter().flat_map(|placed| {
            placed.list.rules.iter().flat_map(|rule| {
                let globs = rule.globs(&placed.folder, fold).into_iter();
                globs.map(|(spelling, glob, reach)| {
                    format!(
                        "{:?}{spelling:?}{}{}{glob}",
                        rule.of_a_repository,
                        match rule.action {
                            RuleAction::Ignore => '-',
                            RuleAction::Allow => '+',
                        },
                        match reach {
                            GlobReach::Path => ":",
                            GlobReach::Folder => "d:",
                            GlobReach::Below => "b:",
                        },
                    )
                })
            })
        });
        std::iter::once(format!("{fold:?}")).chain(rules).collect()
    }
}

fn digest_of(rules: &[String]) -> String {
    let mut digest = Sha256::new();
    for rule in rules {
        digest.update(rule.as_bytes());
        digest.update([0]);
    }
    format!("{:x}", digest.finalize())
}

/// The last rules that match one path, each by its place.
#[derive(Clone, Copy, Debug, Default)]
struct LastMatches {
    /// The path is in a `.git`.
    is_in_git: bool,
    /// The path is a `.git`.
    is_git: bool,
    /// The last rule that names the path when it is a file.
    as_file: Option<usize>,
    /// The last rule that names the path when it is a folder.
    as_folder: Option<usize>,
    /// The last ignore rule that names a folder above the path.
    hides_above: Option<usize>,
    /// The last `!` rule that names a folder above the path.
    shows_above: Option<usize>,
}

impl LastMatches {
    /// With no rule yet.
    fn of(path: &AskedPath<'_>) -> Self {
        Self {
            is_in_git: path.git_folder.is_some(),
            is_git: path.hides.path.rsplit('/').next() == Some(GIT_FOLDER_NAME),
            ..Default::default()
        }
    }

    /// `rule`, which has the place `place`, names the path or a folder above
    /// it.
    fn add(&mut self, rule: &CompiledRule, place: usize, is_above: bool) {
        let counts = match rule.of_a_repository {
            OfARepository::WhatIsInIt => true,
            OfARepository::TheFolder => !self.is_in_git,
            // A hidden folder hides the repository in it too.
            OfARepository::Nothing => !self.is_in_git && (!self.is_git || is_above),
        };
        if !counts {
            return;
        }
        let place = Some(place);
        if is_above {
            match rule.action {
                RuleAction::Ignore => self.hides_above = self.hides_above.max(place),
                RuleAction::Allow => self.shows_above = self.shows_above.max(place),
            }
            return;
        }
        self.as_folder = self.as_folder.max(place);
        if !rule.is_for_folders {
            self.as_file = self.as_file.max(place);
        }
    }
}

/// The rule that takes `path` out of scope, or `None` when the path is in
/// scope. `is_folder` is asked only when the kind of the path decides.
///
/// The rules mean what they mean in git. The last rule that names a path
/// decides it, and a path under a hidden folder is hidden, whatever
/// names it. The watcher and the reconcile walk both decide here, so a
/// file is in scope for both or for neither.
fn ignoring_rule(
    rules: &RulesOfATree,
    fold: NameFold,
    path: &AskedPath<'_>,
    is_folder: &dyn Fn() -> bool,
) -> Option<usize> {
    // A `.git` that is hidden, or that is in a hidden folder.
    if let Some(git_folder) = path.git_folder {
        let git_folder = AskedPath::new(git_folder, fold);
        let hidden = ignoring_rule(rules, fold, &git_folder, &|| true);
        if hidden.is_some() {
            return hidden;
        }
    }
    let hides = |place: &usize| rules.rule(*place).action == RuleAction::Ignore;
    let own = rules.last_matches(path);
    if own.hides_above.is_some() {
        // One look at the whole path is enough, unless a later `!` rule
        // names a folder above it too. Then it can be the same folder, and
        // the folders are asked one by one.
        if own.hides_above > own.shows_above {
            return own.hides_above;
        }
        let hidden_above = path.written.match_indices('/').find_map(|(end, _)| {
            let above = AskedPath::new(&path.written[..end], fold);
            rules.last_matches(&above).as_folder.filter(hides)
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
        Self::build(watch_root, options, true, NameFold::at(watch_root))
    }

    /// The rules `vapor.json` gives, with no ignore file read: what is
    /// in force until the walk for the ignore files of the tree is
    /// done.
    pub(crate) fn without_ignore_files(
        watch_root: &Path,
        options: &EventPathFilterOptions,
    ) -> Self {
        Self::build(watch_root, options, false, NameFold::at(watch_root))
    }

    /// [`Self::for_watch_root`] on a volume that folds names by `fold`,
    /// whatever the volume of the test does.
    #[cfg(test)]
    pub(crate) fn on_a_volume(
        watch_root: &Path,
        options: &EventPathFilterOptions,
        fold: NameFold,
    ) -> Self {
        Self::build(watch_root, options, true, fold)
    }

    fn build(
        watch_root: &Path,
        options: &EventPathFilterOptions,
        read_ignore_files: bool,
        fold: NameFold,
    ) -> Self {
        let first = PlacedRules::of_user_rules(&options.pre_user_rules, fold);
        let last = PlacedRules::of_user_rules(&options.post_user_rules, fold);
        let mut found = if read_ignore_files {
            FoundIgnoreFiles::under(watch_root, options, &first, &last)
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
                ("names_folded", format!("{fold:?}")),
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

        // Made here, on the thread that read the rules: the text of the ones of
        // hundreds of ignore files takes some milliseconds.
        let digest = digest_of(&rules.as_text(fold));
        let origin = read_ignore_files.then(|| RulesOrigin {
            options: options.clone(),
            lists: found.lists,
            rules_reach_another_folder: found.rules_reach_another_folder,
        });
        Self {
            watch_root: watch_root.to_path_buf(),
            rules,
            digest,
            fold,
            ignore_files: found.states,
            unknown_rules: found.unknown_rules,
            origin,
        }
    }

    /// Where these rules can decide a path in another way than the rules
    /// `before` them did. A list of an ignore file is asked about paths in its
    /// folder only. The answer is [`RulesChange::Everywhere`] in every doubt.
    pub(crate) fn change_from(&self, before: &Self) -> RulesChange {
        let (Some(here), Some(there)) = (&self.origin, &before.origin) else {
            return RulesChange::Everywhere;
        };
        if self.watch_root != before.watch_root
            || self.fold != before.fold
            || here.options != there.options
            || here.rules_reach_another_folder
            || there.rules_reach_another_folder
        {
            return RulesChange::Everywhere;
        }
        let is_one_list =
            |one: &Option<Arc<RuleList>>, other: &Option<Arc<RuleList>>| match (one, other) {
                (Some(one), Some(other)) => Arc::ptr_eq(one, other),
                (one, other) => one.is_none() && other.is_none(),
            };
        let differs = |folder: &&PathBuf| {
            let (Some(here), Some(there)) = (here.lists.get(*folder), there.lists.get(*folder))
            else {
                return true;
            };
            !(here.iter().zip(there)).all(|(one, other)| is_one_list(one, other))
        };
        let folders = here.lists.keys().chain(there.lists.keys());
        RulesChange::under(&self.watch_root, folders.filter(differs).cloned())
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
        self.ignore_files.get(&self.ignore_file_as_named(path)) == Some(&state)
    }

    /// The path of an ignore file with the name that git gives it. On a
    /// volume that folds capitals, `.GitIgnore` is that file too.
    pub(crate) fn ignore_file_as_named(&self, path: &Path) -> PathBuf {
        [
            constants::filtering::GIT_IGNORE_FILE_NAME,
            constants::filtering::VAPOR_IGNORE_FILE_NAME,
        ]
        .into_iter()
        .find(|name| self.is_named(path, name))
        .map_or_else(|| path.to_path_buf(), |name| path.with_file_name(name))
    }

    /// See [`is_git_folder`].
    pub(crate) fn is_git_folder(&self, path: &Path) -> bool {
        is_git_folder(path, self.fold)
    }

    /// Whether the entry at `path` is the one that the volume finds under
    /// the name `wanted` of an ignore file.
    pub(crate) fn is_named(&self, path: &Path, wanted: &str) -> bool {
        path.file_name()
            .is_some_and(|name| self.fold.finds(name, wanted))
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
        let Some(normalized) = self.below_the_root(path) else {
            return is_internal_artifact(path);
        };
        let path = AskedPath::new(&normalized, self.fold);
        is_internal(&path)
            || waits_for_a_name(&normalized)
            || self.deciding_rule(&path, is_folder).is_some()
    }

    /// `path` relative to the watch root, as the rules read it. `None` for
    /// the root itself and for a path outside it.
    fn below_the_root(&self, path: &Path) -> Option<String> {
        let normalized = normalize_relative_path(path.strip_prefix(&self.watch_root).ok()?);
        (!normalized.is_empty()).then_some(normalized)
    }

    fn deciding_rule(&self, path: &AskedPath<'_>, is_folder: &dyn Fn() -> bool) -> Option<usize> {
        let ignored = |path: &AskedPath<'_>| ignoring_rule(&self.rules, self.fold, path, is_folder);
        ignored(path).or_else(|| {
            with_the_names_of_originals(path.written)
                .iter()
                .find_map(|path| ignored(&AskedPath::new(path, self.fold)))
        })
    }

    /// Whether the rules can hide `path` under another spelling of its names
    /// and not as it is written. Two kinds of rule tell the spellings of one
    /// name apart, and no built-in rule is one of them:
    ///
    /// - one with a wildcard that is asked with the path as it is written
    ///   ([`Spelling`]);
    /// - a `!` rule, which takes the narrow key. With `/*` and `!/Strasse/`,
    ///   `Strasse` is shown and `Straße` is hidden. An ignore rule names both
    ///   then: each spelling has the same wide key.
    ///
    /// A check in memory, so that only such rules cost a look at how the disk
    /// spells a path.
    pub fn may_hide_another_spelling_of(&self, path: &Path) -> bool {
        let Some(normalized) = self.below_the_root(path) else {
            return false;
        };
        std::iter::once(&normalized)
            .chain(&with_the_names_of_originals(&normalized))
            .any(|path| self.may_hide_a_spelling_of(path))
    }

    fn may_hide_a_spelling_of(&self, normalized: &str) -> bool {
        let is_asked_as_written = match normalized.is_ascii() {
            true => self.rules.tells_ascii_apart,
            false => self.rules.tells_others_apart,
        };
        if is_asked_as_written || !self.rules.has_allow_rules {
            return is_asked_as_written;
        }
        let path = AskedPath::new(normalized, self.fold);
        let mut an_ignore_rule_names_it = false;
        for rules in self.rules.above(&path) {
            if let Some(names) = path.hides.below(&rules.folder.hides) {
                rules.list.key.each_match(names, |rule, _| {
                    an_ignore_rule_names_it |= rules.list.rules[rule].action == RuleAction::Ignore;
                });
            }
        }
        an_ignore_rule_names_it
    }

    /// The rule, as it was written, that keeps `path` out of sync:
    /// `build/`, `*.log`. `None` for a path that syncs, and for one of
    /// Vapor's own files, which no rule decides and no user misses. A file
    /// that waits for a name gives a rule that no user wrote.
    pub fn ignored_by_rule(&self, path: &Path, is_folder: bool) -> Option<&str> {
        let normalized = self.below_the_root(path)?;
        let path = AskedPath::new(&normalized, self.fold);
        if is_internal(&path) {
            return None;
        }
        if waits_for_a_name(&normalized) {
            return Some(constants::conflict::UNKNOWN_ORIGINAL_RULE);
        }
        self.deciding_rule(&path, &|| is_folder)
            .map(|place| self.rules.rule(place).pattern.as_str())
    }

    /// What tells these rules from other ones, as one short text. Two filters
    /// with the same one decide every path the same way. The state database
    /// keeps it.
    pub fn digest(&self) -> &str {
        &self.digest
    }
}

/// Whether `path` is a recovered file with an unknown name, or in such a
/// folder. A rule can hide the file that it was, and an upload of a hidden
/// file cannot be undone. So it stays on this device until the user gives it
/// a name. No rule changes that.
///
/// The name is not read as the one of a copy: the user names the device, and
/// that name can look like a time and an extension. A recovered file has no
/// extension, and its name ends with a number.
fn waits_for_a_name(path: &str) -> bool {
    let is_unknown = |name: &str| {
        name.strip_prefix(constants::conflict::UNKNOWN_ORIGINAL)
            .and_then(|rest| rest.strip_prefix(constants::conflict::COPY_MARKER))
            .and_then(|rest| rest.rsplit('-').next())
            .is_some_and(|last| !last.is_empty() && last.bytes().all(|byte| byte.is_ascii_digit()))
    };
    path.contains(constants::conflict::UNKNOWN_ORIGINAL) && path.split('/').any(is_unknown)
}

/// `path` with the names of originals in place of the names of conflict
/// copies in it, in each combination: `a~C/b~C.txt` gives `a~C/b.txt`,
/// `a/b~C.txt`, and `a/b.txt`, where `~C` is the part that marks a copy.
/// Empty for a path with no such name.
///
/// A copy holds what its original held, so a rule that hides the original
/// hides the copy, whatever the copy is called. A `!` rule for the copy
/// changes nothing: `!*.txt` before `secret.txt` names each copy of that file
/// and was not written for one.
fn with_the_names_of_originals(path: &str) -> Vec<String> {
    /// Ten names of copies in one path. A name has room for seven.
    const MOST_COMBINATIONS: usize = 1024;
    if !path.contains(constants::conflict::COPY_MARKER) {
        return Vec::new();
    }
    let mut found = vec![String::new()];
    let mut originals = Vec::new();
    for name in path.split('/') {
        let mut forms = vec![name.to_string()];
        // A copy of a copy has two originals, and one name can be read as
        // the copy of two files.
        let mut asked = 0;
        while let Some(form) = forms.get(asked) {
            let more: Vec<String> = crate::conflict::readings_of_a_copy_name(form)
                .map(|copy| copy.canonical_file_name)
                .collect();
            forms.extend(more);
            asked += 1;
        }
        originals.extend(forms.last().cloned());
        found = (found.iter())
            .flat_map(|above| {
                forms.iter().map(move |form| match above.is_empty() {
                    true => form.clone(),
                    false => format!("{above}/{form}"),
                })
            })
            .take(MOST_COMBINATIONS)
            .collect();
    }
    // The first one is the path as it is written. The one with no copy in it
    // is there also when the list is cut.
    let mut found = found.split_off(1);
    found.push(originals.join("/"));
    found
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

/// Engine-internal artifacts (atomic-write temp files, op-id
/// side-files) and Vapor's own directories, each with everything
/// under it. They are unconditionally invisible: loop prevention
/// depends on them never becoming intents, so no user rule may
/// re-include them. A folder that has the name of an artifact
/// takes what it holds with it: the walk does not enter it, so the
/// watcher must not send what is inside either.
fn is_internal(path: &AskedPath<'_>) -> bool {
    path.hides.path.split('/').any(is_internal_name)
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

/// The rules that the ignore files of one folder give.
struct FolderRules {
    folder: PathBuf,
    /// The nearest folder above that gives rules, as its place in
    /// [`FoundIgnoreFiles::folders`].
    above: Option<usize>,
    gitignore: Option<PlacedRules>,
    vaporignore: Option<PlacedRules>,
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
    /// See [`RulesOrigin`].
    lists: BTreeMap<PathBuf, [Option<Arc<RuleList>>; 2]>,
    /// Whether the rules of one folder can decide what is in another one next to
    /// it: a folder has the name of a conflict copy, and the rules of the original
    /// decide there too, or a volume can take the names of two folders for one.
    rules_reach_another_folder: bool,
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
        first: &PlacedRules,
        last: &PlacedRules,
    ) -> Self {
        let mut found = Self::default();
        let fold = first.list.fold;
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
            let ignore_file = |file_name: &str| {
                let is_the_file = |(path, file_type): &&(PathBuf, fs::FileType)| {
                    path.file_name()
                        .is_some_and(|name| fold.finds(name, file_name))
                        && (file_type.is_file() || file_type.is_symlink())
                };
                entries
                    .iter()
                    .find(is_the_file)
                    .map(|(path, _)| path.clone())
            };
            let nearest = found.enter(watch_root, options, folder, above, &ignore_file, fold);
            let mut names = std::collections::HashSet::new();
            for (path, file_type) in entries {
                if file_type.is_dir() {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    found.rules_reach_another_folder |= name
                        .contains(constants::conflict::COPY_MARKER)
                        || !names.insert(fold.widest(&name).into_owned());
                }
                if file_type.is_dir()
                    && !is_git_folder(&path, fold)
                    && found.let_sync(watch_root, &path, true, nearest, first, last)
                {
                    pending.push((path, nearest));
                }
            }
        }
        found
    }

    /// Reads the ignore files of `folder`: those that `ignore_file` finds in
    /// it by the name that git gives such a file. `above` is the nearest
    /// folder above it that gives rules, as its place in [`Self::folders`].
    /// Returns the place for what is in the folder.
    fn enter(
        &mut self,
        watch_root: &Path,
        options: &EventPathFilterOptions,
        folder: PathBuf,
        above: Option<usize>,
        ignore_file: &dyn Fn(&str) -> Option<PathBuf>,
        fold: NameFold,
    ) -> Option<usize> {
        let mut rules_of = |used: bool, file_name: &str| {
            let path = used.then(|| ignore_file(file_name)).flatten()?;
            self.read(watch_root, &folder, &path, folder.join(file_name), fold)
        };
        let gitignore = rules_of(
            options.use_gitignore,
            constants::filtering::GIT_IGNORE_FILE_NAME,
        );
        let vaporignore = rules_of(
            options.use_vaporignore,
            constants::filtering::VAPOR_IGNORE_FILE_NAME,
        );
        if gitignore.is_none() && vaporignore.is_none() {
            return above;
        }
        self.folders.push(FolderRules {
            folder,
            above,
            gitignore,
            vaporignore,
        });
        Some(self.folders.len() - 1)
    }

    /// The rules of the ignore file at `path` in `folder`; `None` when it has
    /// none. `named` is the path with the name that git gives such a file.
    fn read(
        &mut self,
        watch_root: &Path,
        folder: &Path,
        path: &Path,
        named: PathBuf,
        fold: NameFold,
    ) -> Option<PlacedRules> {
        let state = ignore_file_state(path);
        let read = read_ignore_file(path);
        // No rule was read from a file that left before its read, and one
        // that is put back can have the state that this one had.
        if let Some(state) = state
            && !matches!(read, IgnoreFileRead::Gone)
        {
            self.states.insert(named, state);
        }
        match read {
            IgnoreFileRead::Read(bytes) => {
                let below = folder.strip_prefix(watch_root).unwrap_or(Path::new(""));
                let list = list_of_ignore_file(path, below, &bytes, fold);
                (!list.rules.is_empty()).then(|| PlacedRules::new(below, list))
            }
            IgnoreFileRead::Gone => None,
            IgnoreFileRead::Refused(cause) => {
                self.add_unknown(UnknownRules {
                    folder: folder.to_path_buf(),
                    ignore_file: Some(path.to_path_buf()),
                    cause,
                });
                None
            }
        }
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
        first: &PlacedRules,
        last: &PlacedRules,
    ) -> bool {
        let Ok(relative_path) = path.strip_prefix(watch_root) else {
            return true;
        };
        let normalized = normalize_relative_path(relative_path);
        let fold = first.list.fold;
        if is_internal(&AskedPath::new(&normalized, fold)) || waits_for_a_name(&normalized) {
            return false;
        }
        let folders_above = || {
            std::iter::successors(nearest, |place| self.folders[*place].above)
                .map(|place| &self.folders[place])
        };
        let is_ignored = |path: &String| {
            let path = AskedPath::new(path, fold);
            let decision = std::iter::once(last)
                .chain(folders_above().filter_map(|folder| folder.vaporignore.as_ref()))
                .chain(folders_above().filter_map(|folder| folder.gitignore.as_ref()))
                .chain(std::iter::once(first))
                .find_map(|rules| rules.decides(&path, is_folder));
            decision == Some(RuleAction::Ignore)
        };
        !is_ignored(&normalized)
            && !with_the_names_of_originals(&normalized)
                .iter()
                .any(is_ignored)
    }

    /// All rules in the order in which they apply: `first`, each
    /// `.gitignore`, each `.vaporignore`, `last`. The file of a folder
    /// comes before those of the folders in it.
    fn take_rules(&mut self, first: PlacedRules, last: PlacedRules) -> RulesOfATree {
        let mut folders = std::mem::take(&mut self.folders);
        folders.sort_by_cached_key(|rules| {
            (
                rules.folder.components().count(),
                rules.folder.as_os_str().to_os_string(),
            )
        });
        self.lists = (folders.iter())
            .map(|rules| {
                let files = [&rules.gitignore, &rules.vaporignore];
                let lists = files.map(|file| file.as_ref().map(|rules| rules.list.clone()));
                (rules.folder.clone(), lists)
            })
            .collect();
        let (gitignore, vaporignore): (Vec<_>, Vec<_>) = folders
            .into_iter()
            .map(|folder| (folder.gitignore, folder.vaporignore))
            .unzip();
        let of_files = gitignore.into_iter().chain(vaporignore).flatten();
        let lists = std::iter::once(first).chain(of_files);
        RulesOfATree::new(lists.chain(std::iter::once(last)).collect())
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
    first: PlacedRules,
    last: PlacedRules,
    found: FoundIgnoreFiles,
}

/// A folder that the walk entered, for what is in it.
#[derive(Clone, Copy, Default)]
pub(crate) struct Entered(Option<usize>);

impl<'a> RulesOnTheWay<'a> {
    pub(crate) fn new(watch_root: &'a Path, options: &'a EventPathFilterOptions) -> Self {
        Self::on_a_volume(watch_root, options, NameFold::at(watch_root))
    }

    /// [`Self::new`] on a volume that folds names by `fold`.
    fn on_a_volume(
        watch_root: &'a Path,
        options: &'a EventPathFilterOptions,
        fold: NameFold,
    ) -> Self {
        Self {
            watch_root,
            options,
            first: PlacedRules::of_user_rules(&options.pre_user_rules, fold),
            last: PlacedRules::of_user_rules(&options.post_user_rules, fold),
            found: FoundIgnoreFiles::default(),
        }
    }

    /// Reads the ignore files of `folder`, which is in `above`. `None` when
    /// one of them cannot be read, or when the system does not show the
    /// folder or say if one is in it: nothing in the folder syncs then. A
    /// folder that is not there has none.
    pub(crate) fn enter(&mut self, folder: &Path, above: Entered) -> Option<Entered> {
        let is_known = std::cell::Cell::new(true);
        let fold = self.first.list.fold;
        let is_in_git = folder
            .strip_prefix(self.watch_root)
            .is_ok_and(|below| (below.ancestors()).any(|above| is_git_folder(above, fold)));
        // The disk finds the file under each name that it takes for this one.
        let ignore_file = |file_name: &str| {
            if is_in_git {
                return None;
            }
            let path = folder.join(file_name);
            match fs::symlink_metadata(&path) {
                Ok(found) => (!found.is_dir()).then_some(path),
                Err(error) => {
                    is_known.set(is_known.get() && nothing_is_there(&error));
                    None
                }
            }
        };
        let nearest = self.found.enter(
            self.watch_root,
            self.options,
            folder.to_path_buf(),
            above.0,
            &ignore_file,
            fold,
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
fn is_git_folder(path: &Path, fold: NameFold) -> bool {
    path.file_name()
        .is_some_and(|name| fold.finds(name, GIT_FOLDER_NAME))
}

/// The lines of an ignore file that holds `bytes`.
fn lines_of(bytes: &[u8]) -> Vec<String> {
    // An editor's byte-order mark at the start of the file is not a part
    // of the first rule, as in git.
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let line_of = |line: &[u8]| {
        // The end of a line that Windows writes.
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        // git ends a rule at a NUL, which a damaged file can hold.
        let line = line.split(|byte| *byte == 0).next().unwrap_or(line);
        // A byte that is not UTF-8 is no character of a name that Vapor
        // syncs. It becomes a NUL, which no name holds, so it matches
        // nothing, and the rest of its rule holds: `[e\xE9]tude.txt` still
        // hides `etude.txt`, as in git.
        let mut rule = String::with_capacity(line.len());
        for chunk in line.utf8_chunks() {
            rule.push_str(chunk.valid());
            if !chunk.invalid().is_empty() {
                rule.push('\0');
            }
        }
        rule
    };
    text.split(|byte| *byte == b'\n').map(line_of).collect()
}

/// The list of the ignore file at `path`, which holds `bytes`. `folder` is
/// its folder below the watch root. Logs what the file holds and gives no
/// rule.
fn list_of_ignore_file(path: &Path, folder: &Path, bytes: &[u8], fold: NameFold) -> Arc<RuleList> {
    let is_for_git = path
        .file_name()
        .is_some_and(|name| fold.finds(name, constants::filtering::GIT_IGNORE_FILE_NAME));
    let list = RuleList::of_file(bytes, is_for_git, fold);
    for skipped in &list.skipped {
        let place = vec![
            ("path", path.display().to_string()),
            ("line", skipped.line.to_string()),
            ("base_directory", folder.display().to_string()),
        ];
        skipped.log("file", place);
    }
    if list.lines_not_text > 0 {
        logging::info(
            "Ignore rule lines hold bytes that are not UTF-8 text, which match no name",
            &[
                ("path", path.display().to_string()),
                ("lines", list.lines_not_text.to_string()),
            ],
        );
    }
    list
}

impl SkippedRule {
    /// `place` says where the rule stands.
    fn log(&self, source: &str, place: Vec<(&str, String)>) {
        let mut metadata = vec![
            ("source", source.to_string()),
            ("pattern", self.text.clone()),
            ("error", self.error.clone()),
        ];
        metadata.extend(place);
        logging::warning("Skipping invalid ignore rule", &metadata);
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

/// A pattern of a rule by its parts.
struct RuleText<'r> {
    /// Without the `/` at its ends.
    body: &'r str,
    /// The rule names a path from the folder of its ignore file on. Each
    /// other one is one name, at any depth.
    is_a_path: bool,
}

impl<'r> RuleText<'r> {
    fn of(raw_pattern: &'r str) -> Result<Self, String> {
        let body = raw_pattern.trim_start_matches('/').trim_end_matches('/');
        if body.is_empty() {
            return Err("ignore pattern is empty".to_string());
        }
        Ok(Self {
            body,
            is_a_path: raw_pattern.starts_with('/') || body.contains('/'),
        })
    }
}

/// The glob of a rule in one spelling, relative to the folder of its list.
enum RuleGlob {
    /// One name. It is compared with each name of a path.
    Name(RulePattern),
    /// It is compared with the whole path.
    Path {
        itself: RulePattern,
        below: RulePattern,
    },
}

impl RuleGlob {
    /// The glob of `raw_pattern`, and its wildcards. `key` is the one of
    /// [`rule_glob::glob_of`].
    fn of(raw_pattern: &str, key: &dyn Fn(&str) -> String) -> Result<(Self, Wildcards), String> {
        let text = RuleText::of(raw_pattern)?;
        let PatternGlob { glob, wildcards } = rule_glob::glob_of(text.body, key)?;
        let itself = RulePattern::new(&glob)?;
        let glob = match text.is_a_path {
            false => Self::Name(itself),
            true => Self::Path {
                itself,
                below: RulePattern::new(&below(&glob))?,
            },
        };
        Ok((glob, wildcards))
    }
}

/// The globs of one rule as text, each with its reach. `folder` is the glob
/// of the folder of its ignore file, and `key` is the one of
/// [`rule_glob::glob_of`].
fn expand_glob_patterns(
    raw_pattern: &str,
    folder: &str,
    key: &dyn Fn(&str) -> String,
) -> Result<Vec<(String, GlobReach)>, String> {
    let text = RuleText::of(raw_pattern)?;
    let glob = rule_glob::glob_of(text.body, key)?.glob;
    let reach = match raw_pattern.ends_with('/') {
        true => GlobReach::Folder,
        false => GlobReach::Path,
    };
    let at_any_depth = (!text.is_a_path).then(|| format!("**/{glob}"));
    let mut patterns = Vec::new();
    for stem in at_any_depth.into_iter().chain([glob]) {
        let glob = format!("{folder}{stem}");
        patterns.push((below(&glob), GlobReach::Below));
        patterns.push((glob, reach));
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
                "!._*".to_string(),
            ],
            ..EventPathFilterOptions::default()
        };
        let filter = EventPathFilter::for_watch_root(&watch_root, &options);

        assert!(filter.should_ignore(&watch_root.join(".vapor-tmp-dl-op42")));
        assert!(filter.should_ignore(&watch_root.join("docs/.vapor-tmp-upload")));
        assert!(filter.should_ignore(&watch_root.join("docs/._.vapor-tmp-upload")));
        assert!(!filter.should_ignore(&watch_root.join("docs/._report.md")));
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
        for folder in ["build", "node_modules", "Pods", "app/target"] {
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
        fs::create_dir(root.join(".git/pkg")).expect("create a folder");
        std::os::unix::fs::symlink("nowhere", root.join(".git/pkg/.gitignore"))
            .expect("a link to nothing");
        let mut walk = RulesOnTheWay::new(&root, &options);
        for (folder, is_known) in [("build", false), (".git", true), (".git/pkg", true)] {
            let entered = walk.enter(&root.join(folder), Entered::default());
            assert_eq!(entered.is_some(), is_known, "{folder}");
        }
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
        let fold = NameFold::at(&root);
        let first = PlacedRules::of_user_rules(&options.pre_user_rules, fold);
        let last = PlacedRules::of_user_rules(&options.post_user_rules, fold);
        let listed = |last: &PlacedRules| {
            FoundIgnoreFiles::under(&root, &options, &first, last).folders_listed
        };

        assert_eq!(listed(&last), 1 + 20, "the root and each project");
        // A rule that shows one of those folders costs that folder only.
        let one = rules(&["by-config/", "!/project-7/node_modules/"]);
        assert_eq!(
            listed(&PlacedRules::of_user_rules(&one, fold)),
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

    /// The rule that hides `path`, by the filter of the whole tree. A walk
    /// that reads the rules on its way must give the same answer.
    fn hidden_by(root: &Path, options: &EventPathFilterOptions, path: &str) -> Option<String> {
        let filter = EventPathFilter::for_watch_root(root, options);
        let (above, _) = path.rsplit_once('/').expect("a file in a folder");
        let mut walk = RulesOnTheWay::new(root, options);
        let mut entered = walk.enter(root, Entered::default()).expect("known rules");
        let mut way = root.to_path_buf();
        let comes_to_it = above.split('/').all(|name| {
            way.push(name);
            let syncs = walk.let_sync(&way, true, entered);
            entered = walk.enter(&way, entered).expect("known rules");
            syncs
        }) && walk.let_sync(&root.join(path), false, entered);
        let rule = filter.ignored_by_rule(&root.join(path), false);
        assert_eq!(comes_to_it, rule.is_none(), "{path}: the walk and {rule:?}");
        rule.map(str::to_string)
    }

    /// git asks its rules about no file of `.git`. A rule for the logs, the
    /// build output, or the scratch files of a project would take the
    /// reflogs, a branch, or a submodule out of the copy of the repository.
    #[test]
    fn only_a_rule_that_names_what_is_in_git_hides_a_part_of_a_repository() {
        let (_guard, root) = create_test_directory();
        write_files(
            &root,
            &[
                ("app/.gitignore", "logs/\nlocal_*\n"),
                ("app/.vaporignore", "*.pack\n.git/hooks/\n\\.git/lfs-2/\n"),
                ("private/.vaporignore", ".git\n"),
                ("other/.vaporignore", ".git/\n"),
            ],
        );
        let options = EventPathFilterOptions {
            post_user_rules: rules(&["info", "**/.git/lfs/"]),
            ..EventPathFilterOptions::default()
        };
        #[rustfmt::skip]
        let cases = [
            // A rule for a folder, one with a wildcard, two built-in ones, one
            // of a `.vaporignore`, and one of the settings.
            ("app/.git/logs/refs/heads/main", None),
            ("app/.git/refs/heads/local_try", None),
            ("app/.git/refs/heads/build/first", None),
            ("app/.git/modules/target/library/HEAD", None),
            ("app/.git/objects/pack/a.pack", None),
            ("app/.git/info/exclude", None),
            // The same rules in the project.
            ("app/logs/today.txt", Some("logs/")),
            ("app/local_notes.txt", Some("local_*")),
            ("app/build/program", Some("build/")),
            ("app/a.pack", Some("*.pack")),
            // Rules that name what is in `.git`.
            ("app/.git/hooks/pre-push", Some(".git/hooks/")),
            ("app/.git/lfs/objects/a", Some("**/.git/lfs/")),
            ("app/.git/lfs-2/a", Some(r"\.git/lfs-2/")),
            // A `.git` that is left out, and one in a hidden folder.
            ("private/.git/HEAD", Some(".git")),
            ("other/.git/logs/HEAD", Some(".git/")),
            ("app/target/tool/.git/HEAD", Some("target/")),
        ];
        for (path, rule) in cases {
            assert_eq!(hidden_by(&root, &options, path).as_deref(), rule, "{path}");
        }
    }

    /// With `*` in a `.gitignore`, git shows no file that is not asked for, and
    /// the repository is there. In the places that are for the sync, such a
    /// rule leaves the repository out.
    #[test]
    fn a_gitignore_hides_a_repository_only_when_it_names_it() {
        for rule in [
            "*", "/*", ".*", ".g*", "*/", ".git", ".git/", "/.git", "**/.git/", r"\.git",
        ] {
            let names_it = rule.trim_end_matches('/').ends_with(".git");
            for (place, hides) in [(".gitignore", names_it), (".vaporignore", true)] {
                let (_guard, root) = create_test_directory();
                write_files(&root, &[(&format!("app/{place}"), rule)]);
                for path in ["app/.git/HEAD", "app/.git/logs/HEAD"] {
                    let hidden = hidden_by(&root, &EventPathFilterOptions::default(), path);
                    assert_eq!(hidden.is_some(), hides, "{path} with {rule} in {place}");
                }
                // The `.git` of a submodule or of a linked worktree is a file.
                let filter =
                    EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());
                assert_eq!(
                    filter.should_ignore_kind(&root.join("app/.git"), false),
                    hides && !rule.ends_with('/'),
                    "a file, with {rule} in {place}"
                );
            }
        }
        // The rule hides the folder that the repository is in.
        for rule in ["*", "lib/", "/app/*"] {
            let (_guard, root) = create_test_directory();
            write_files(&root, &[(".gitignore", rule)]);
            let hidden = hidden_by(
                &root,
                &EventPathFilterOptions::default(),
                "app/lib/.git/HEAD",
            );
            assert_eq!(hidden.as_deref(), Some(rule));
        }
    }

    /// A rule with a `/` inside names only the folder at the top of the sync
    /// folder, unless it starts with `**/`.
    #[test]
    fn a_built_in_rule_counts_at_each_depth() {
        let (_guard, root) = create_test_directory();
        for rule in constants::filtering::DEFAULT_PRE_IGNORE_RULES {
            let is_folder = rule.ends_with('/');
            let name = rule.trim_start_matches("**/").trim_end_matches('/');
            let name = name.replace("/**/", "/x/").replace('*', "x");
            let filter = filter_with_rules(&root, &[rule]);
            for above in ["", "a/", "a/b/c/"] {
                let path = root.join(format!("{above}{name}"));
                assert!(
                    filter.should_ignore_kind(&path, is_folder),
                    "{rule}: {path:?}"
                );
                assert!(
                    filter.should_ignore_kind(&path.join("file"), false),
                    "{rule}: in {path:?}"
                );
            }
        }
    }

    /// The names as git and the tools write them.
    #[test]
    fn what_only_this_device_can_use_in_a_repository_is_hidden() {
        let (_guard, root) = create_test_directory();
        for path in [
            "app/.claude/worktrees/one/main.rs",
            "app/.crush/crush.db",
            "app/.aider.tags.cache.v4/cache.db",
            "app/.playwright-mcp/page.yml",
            "app/.git/index.lock",
            "app/.git/worktrees/wt/index.lock",
            "app/.git/modules/libs/one/index.lock",
            "app/.git/modules/one/refs/heads/main.lock",
            "app/.git/refs/heads/main.lock",
            "app/.git/rr-cache/aa/preimage",
            "app/.git/objects/tmp_objdir-bulk-fsync-a1b2c3/aa/bb",
            "app/.git/objects/ab/tmp_obj_x1Y2z3",
            "app/.git/objects/pack/tmp_pack_x1Y2z3",
            "app/.git/objects/pack/tmp_idx_x1Y2z3",
            // It names packs that another device can lack, and then git fails there.
            "app/.git/objects/pack/multi-pack-index",
            "app/.git/objects/pack/multi-pack-index.d/multi-pack-index-chain",
            "app/.git/objects/pack/multi-pack-index-a1b2c3.bitmap",
            "app/.git/modules/one/objects/pack/multi-pack-index",
            "app/.git/modules/libs/one/objects/ab/tmp_obj_x1Y2z3",
            "app/.git/modules/one/objects/pack/tmp_pack_x1Y2z3",
            "app/.git/t3-checkpoint-indexes/aa/index.bb",
            "app/.git/t3-checkpoint-index-aa",
            "app/.git/cursor/crepe/aa/index.bin",
        ] {
            let hidden = hidden_by(&root, &EventPathFilterOptions::default(), path);
            assert!(hidden.is_some(), "{path}");
        }
    }

    /// The built-in list hides no name that a person gives to a folder or a
    /// file of their own, and no part of a repository that another device
    /// needs.
    #[test]
    fn the_built_in_rules_let_the_names_of_a_person_sync() {
        let (_guard, root) = create_test_directory();
        for path in [
            "vendor/lib/lib.go",
            "Lib/a.py",
            "db/schema.sql",
            "Debug/notes.txt",
            "cache/a.txt",
            "chair.obj",
            "Cargo.lock",
            "yarn/cache/a.txt",
            "worktrees/notes.txt",
            ".claude/settings.json",
            ".aider.conf.yml",
            ".aider.chat.history.md",
            "crush.json",
            ".cursor/worktrees.json",
            ".vscode/settings.json",
            "app/.git/HEAD",
            "app/.git/index",
            "app/.git/packed-refs",
            "app/.git/refs/heads/worktrees/one",
            "app/.git/refs/heads/t3/one",
            "app/.git/refs/heads/cursor/one",
            "app/.git/logs/refs/heads/conductor-one/two",
            "app/.git/objects/aa/bb",
            "app/.git/modules/cursor/HEAD",
            "app/.git/refs/heads/objects/ab/tmp_obj_1",
            "app/.git/modules/objects/tmp_one/HEAD",
            "app/.git/modules/dep.lock/HEAD",
            "app/.git/modules/dep.lock/refs/heads/main",
            "app/.git/worktrees/one.lock/HEAD",
            // What names an object: with one of these hidden, git on another
            // device throws the object away.
            "app/.git/refs/t3/checkpoints/one",
            "app/.git/logs/refs/t3/checkpoints/one",
            "app/.git/refs/conductor-checkpoints/one",
            "app/.git/worktrees/one/HEAD",
            "app/.bare/worktrees/one/HEAD",
            "app/.repo/worktrees/one.git/HEAD",
        ] {
            let hidden = hidden_by(
                &root,
                &EventPathFilterOptions::default(),
                &format!("a/{path}"),
            );
            assert_eq!(hidden, None, "{path}");
        }
    }

    /// What an OS writes into a folder by itself stays here in a `.git` too:
    /// git takes such a file in `refs` for a branch with a broken name.
    #[test]
    fn a_file_of_an_os_is_hidden_in_git_at_each_depth() {
        use constants::filtering::{OS_FILES_IN_GIT_RULES, OS_FOLDER_FILES};
        let (_guard, root) = create_test_directory();
        let options = EventPathFilterOptions::default();
        let names = OS_FOLDER_FILES.iter().chain(&["._HEAD"]);
        for (name, rule) in names.zip(OS_FILES_IN_GIT_RULES) {
            for folder in [".git", "app/.git", "a/b/app/.git/refs/heads"] {
                let path = format!("{folder}/{name}");
                let hidden = hidden_by(&root, &options, &path);
                assert_eq!(hidden.as_deref(), Some(*rule), "{path}");
            }
        }
        assert_eq!(OS_FILES_IN_GIT_RULES.len(), OS_FOLDER_FILES.len() + 1);
    }

    /// A `!` rule brings back a part of `.git` that another rule hides only
    /// when it names what is in `.git` too.
    #[test]
    fn a_rule_that_shows_counts_in_git_as_one_that_hides() {
        let (_guard, root) = create_test_directory();
        let hidden_with = |show: &str| {
            let options = EventPathFilterOptions {
                pre_user_rules: rules(&["**/.git/hooks/", show]),
                ..EventPathFilterOptions::default()
            };
            hidden_by(&root, &options, "app/.git/hooks/pre-push").is_some()
        };
        for show in ["!hooks/", "!*", "!.git/"] {
            assert!(hidden_with(show), "{show}");
        }
        assert!(!hidden_with("!**/.git/hooks/"));
        // A `!` rule for the folder brings all of it back.
        let options = EventPathFilterOptions {
            pre_user_rules: rules(&[".git/", "!/app/.git/"]),
            ..EventPathFilterOptions::default()
        };
        assert_eq!(hidden_by(&root, &options, "app/.git/HEAD"), None);
        assert_eq!(
            hidden_by(&root, &options, "lib/.git/HEAD").as_deref(),
            Some(".git/")
        );
    }

    /// On a volume that folds capitals, `.GIT` is the folder of a repository
    /// too, for git and for a rule. A file `.git` has nothing in it.
    #[test]
    fn the_folder_of_a_repository_is_known_as_the_volume_finds_it() {
        let (_guard, root) = create_test_directory();
        let rules = ["logs/", "**/.GIT/hooks/"];
        for (fold, is_a_repository) in [
            (NameFold::Nothing, false),
            (NameFold::Forms, false),
            (NameFold::FormsAndCapitals, true),
        ] {
            let filter = on_a_volume(&root, &rules, fold);
            let hides = |path: &str| filter.should_ignore_kind(&root.join(path), false);
            assert_eq!(!hides("app/.GIT/logs/HEAD"), is_a_repository, "{fold:?}");
            assert_eq!(hides("app/.git/hooks/pre-push"), is_a_repository);
            assert!(!hides("app/.git/logs/HEAD"), "{fold:?}");
            assert!(hides("app/.github/logs/a"), "{fold:?}");
        }
        // Vapor looks for no ignore file in such a folder.
        write_files(&root, &[("lib/.GIT/pkg/.vaporignore", "a.txt\n")]);
        for (fold, is_read) in [
            (NameFold::Nothing, true),
            (NameFold::FormsAndCapitals, false),
        ] {
            let filter = on_a_volume(&root, &[], fold);
            assert_eq!(!filter.ignore_files.is_empty(), is_read, "{fold:?}");
        }
        assert!(
            !on_a_volume(&root, &["*.log"], NameFold::Nothing)
                .should_ignore_kind(&root.join("module/.git"), false)
        );
    }

    /// The rules as `vapor.json` gives them, on a volume that folds names
    /// by `fold`.
    fn on_a_volume(root: &Path, user_rules: &[&str], fold: NameFold) -> EventPathFilter {
        let options = EventPathFilterOptions {
            pre_user_rules: rules(user_rules),
            ..files_only()
        };
        EventPathFilter::on_a_volume(root, &options, fold)
    }

    /// Whether a walk that reads the rules on its way does not come to
    /// `path`, or leaves it out.
    fn a_walk_leaves_out(
        root: &Path,
        user_rules: &[&str],
        fold: NameFold,
        path: &Path,
        is_folder: bool,
    ) -> bool {
        let options = EventPathFilterOptions {
            pre_user_rules: rules(user_rules),
            ..files_only()
        };
        let mut walk = RulesOnTheWay::on_a_volume(root, &options, fold);
        let mut entered = walk.enter(root, Entered::default()).expect("known rules");
        let mut way = root.to_path_buf();
        let names: Vec<_> = path.components().collect();
        for (index, name) in names.iter().enumerate() {
            way.push(name);
            let is_on_the_way = index + 1 < names.len();
            if !walk.let_sync(&way, is_on_the_way || is_folder, entered) {
                return true;
            }
            if is_on_the_way {
                entered = walk.enter(&way, entered).expect("known rules");
            }
        }
        false
    }

    /// One row for each case: the rules, a path, whether it is a folder,
    /// and whether it is hidden on a volume that folds nothing, one that
    /// folds the Unicode forms, and one that folds capitals too. The filter
    /// and a walk that reads the rules on its way give the same answer.
    #[test]
    fn a_rule_takes_each_spelling_that_the_volume_takes_for_one_name() {
        const NO: bool = false;
        const YES: bool = true;
        type Row = (&'static [&'static str], &'static str, bool, [bool; 3]);
        #[rustfmt::skip]
        let rows: &[Row] = &[
            (&["archive/"], "Archive/b.txt", NO, [NO, NO, YES]),
            (&["archive/*"], "Archive/b.txt", NO, [NO, NO, YES]),
            (&["archive/sub/"], "Archive/sub", YES, [NO, NO, YES]),
            (&["archive/sub/"], "Archive/sub", NO, [NO, NO, NO]),
            (&["*.LOG"], "app.log", NO, [NO, NO, YES]),
            (&["caf\u{e9}/"], "cafe\u{301}/b.txt", NO, [NO, YES, YES]),
            (&["cafe\u{301}/"], "caf\u{e9}/b.txt", NO, [NO, YES, YES]),
            (&["\u{e9}cole/"], "\u{c9}cole/b.txt", NO, [NO, NO, YES]),
            (&["οδος/"], "ΟΔΟΣ/a.txt", NO, [NO, NO, YES]),
            (&["straße/"], "STRASSE/a.txt", NO, [NO, NO, YES]),
            (&["STRASSE/"], "straße/a.txt", NO, [NO, NO, YES]),
            // A class takes no notice of capitals either.
            (&["[A-C]x"], "bx", NO, [NO, NO, YES]),
            (&["[a-c]x"], "Bx", NO, [NO, NO, YES]),
            (&["[[:upper:]]x"], "bx", NO, [NO, NO, YES]),
            (&["[A]x"], "ax", NO, [NO, NO, YES]),
            // What a wildcard names as it is written, and not in the key.
            (&["[!a]x"], "Ax", NO, [YES, YES, YES]),
            (&["???le.txt"], "\u{fb01}le.txt", NO, [YES, YES, YES]),
            (&["??et.txt"], "\u{17f}et.txt", NO, [YES, YES, YES]),
            (&["Cafe*/"], "Cafe\u{301} Photos/a.txt", NO, [YES, YES, YES]),
            (&["Cafe*/"], "Caf\u{e9} Photos/a.txt", NO, [NO, YES, YES]),
            // A `!` rule shows the name under each spelling that is the
            // same name on each such volume.
            (&["build/", "!Build/"], "build", YES, [YES, YES, NO]),
            (&["build/", "!build/"], "Build", YES, [NO, NO, NO]),
            (&["\u{e9}tude/", "!\u{c9}tude/"], "\u{e9}tude", YES, [YES, YES, NO]),
            (&["*.log", "!*.LOG"], "\u{e9}t\u{e9}.log", NO, [YES, YES, NO]),
            (&["*.txt", "!caf??.txt"], "caf\u{e9}.txt", NO, [NO, NO, NO]),
            (&["*.txt", "!caf??.txt"], "cafe\u{301}.txt", NO, [YES, NO, NO]),
            // `Maße` and `Masse` are two folders on exFAT.
            (&["masse/", "!Masse/"], "Maße", YES, [NO, NO, YES]),
            (&["*.txt", "!strass?.txt"], "straße.txt", NO, [YES, YES, YES]),
            (&["archive/", "!archive/keep.txt"], "Archive/keep.txt", NO, [NO, NO, YES]),
            (&["archive/*", "!archive/keep.txt"], "Archive/Keep.txt", NO, [NO, NO, NO]),
            // A `!` rule that names a folder is asked about the folder: an
            // accent below it is no matter.
            (&["build/", "!Buil?/"], "build/a.txt", NO, [YES, YES, NO]),
            (&["build/", "!Buil?/"], "build/caf\u{e9}.txt", NO, [YES, YES, NO]),
            // The key of the Kelvin sign is the letter `K`.
            (&["[!\u{212a}]x"], "Kx", NO, [YES, YES, YES]),
            (&["*x", "![!\u{212a}]x"], "\u{212a}x", NO, [YES, YES, YES]),
            // Vapor's own names.
            (&["!.vapor"], ".vapor/b.txt", NO, [YES, YES, YES]),
            (&["!.vapor"], ".Vapor/b.txt", NO, [NO, NO, YES]),
            (&[], ".VAPOR-ROOT", NO, [NO, NO, YES]),
        ];
        let (_guard, root) = create_test_directory();
        for (user_rules, path, is_folder, hidden) in rows {
            let folds = [
                NameFold::Nothing,
                NameFold::Forms,
                NameFold::FormsAndCapitals,
            ];
            for (fold, hidden) in folds.into_iter().zip(hidden) {
                let filter = on_a_volume(&root, user_rules, fold);
                let answers = [
                    filter.should_ignore_kind(&root.join(path), *is_folder),
                    a_walk_leaves_out(&root, user_rules, fold, Path::new(path), *is_folder),
                ];
                assert_eq!(
                    answers,
                    [*hidden; 2],
                    "{user_rules:?} and {} on a volume that folds {fold:?}",
                    path.escape_default()
                );
            }
        }
        let on_each = [
            NameFold::Nothing,
            NameFold::Forms,
            NameFold::FormsAndCapitals,
        ]
        .map(|fold| on_a_volume(&root, &["*.log"], fold).digest);
        assert!(
            on_each[0] != on_each[1] && on_each[1] != on_each[2],
            "filters that decide in two ways have two digests"
        );
        let filter = on_a_volume(&root, &["Build/"], NameFold::FormsAndCapitals);
        assert_eq!(
            filter.ignored_by_rule(&root.join("build/a.o"), false),
            Some("Build/"),
            "the rule is named as it was written"
        );
    }

    /// The disk spells the folder of an ignore file with each accent as a
    /// character of its own, as programs of macOS do. A `!` rule in it that
    /// counts bytes shows what it names, under both forms of the folder.
    #[test]
    fn a_rule_shows_names_in_a_folder_of_the_other_unicode_form() {
        let (_guard, root) = create_test_directory();
        let rules_in_it = "*.log\n!note?.log\nbuild/\n![Bb]uild/\n";
        write_files(&root, &[("Disen\u{303}o/.gitignore", rules_in_it)]);
        for fold in [NameFold::Forms, NameFold::FormsAndCapitals] {
            let filter = on_a_volume(&root, &[], fold);
            for folder in ["Disen\u{303}o", "Dise\u{f1}o"] {
                let hides = |name: &str| filter.should_ignore(&root.join(folder).join(name));
                assert!(!hides("note1.log"), "{} {fold:?}", folder.escape_default());
                assert!(!hides("build/a.o"), "{} {fold:?}", folder.escape_default());
                assert!(hides("today.log"), "{} {fold:?}", folder.escape_default());
            }
        }
    }

    /// Only rules that take two spellings of a name for two names make the
    /// caller look at the disk, and no built-in rule does.
    #[test]
    fn no_built_in_rule_asks_for_a_look_at_the_disk() {
        let (_guard, root) = create_test_directory();
        let asks = |rules: &[&str], path: &str| {
            on_a_volume(&root, rules, NameFold::FormsAndCapitals)
                .may_hide_another_spelling_of(&root.join(path))
        };
        let built_in = constants::filtering::DEFAULT_PRE_IGNORE_RULES;
        for path in ["photos/a.txt", "caf\u{e9}/a.txt"] {
            assert!(!asks(built_in, path), "{path}");
        }
        assert!(asks(&["[!a-z]*/"], "photos/a.txt"));
        assert!(asks(&["Cafe*/"], "CAF\u{c9}/a.txt"));
        for rule in ["Cafe*/", "[Dd]ebug/", "*.py[cod]", "npm-debug.log*"] {
            assert!(!asks(&[rule], "photos/a.txt"), "{rule}");
        }
        for rule in ["???nance/", "*[\u{e9}\u{e8}]*"] {
            assert!(asks(&[rule], "finance/a.txt"), "{rule}");
        }
        assert!(asks(&["/*", "!/ΟΔΟΣ/"], "ΟΔΟΣ/a.txt"));
        assert!(asks(&["/*", "!/Strasse/"], "Strasse/a.txt"));
        assert!(!asks(&["build/", "!Strasse/"], "Strasse/a.txt"));
        // A conflict copy asks as its original does.
        let copy = "Strasse~conflict-mac-1766000000000.txt";
        assert!(asks(&["Strasse.txt", "!/Strasse.txt"], copy));
    }

    /// The folder of an ignore file is that folder under each spelling, and
    /// the file has each name that the volume finds it by.
    #[test]
    fn an_ignore_file_counts_under_each_name_that_the_volume_finds_it_by() {
        let (_guard, root) = create_test_directory();
        write_files(
            &root,
            &[
                (".GitIgnore", "secret.env\n"),
                ("Docs/.VAPORIGNORE", "/a.txt\n"),
            ],
        );
        for (fold, counts) in [
            (NameFold::Nothing, false),
            (NameFold::Forms, false),
            (NameFold::FormsAndCapitals, true),
        ] {
            let filter = on_a_volume(&root, &[], fold);
            let hides = |path: &str| filter.should_ignore_kind(&root.join(path), false);
            assert_eq!(hides("secret.env"), counts, "{fold:?}");
            assert_eq!(hides("docs/A.txt"), counts, "{fold:?}");
            assert!(!hides("a.txt"), "{fold:?}");
            let state = ignore_file_state(&root.join(".GitIgnore")).expect("a state");
            for name in [".gitignore", ".GitIgnore"] {
                assert_eq!(filter.has_loaded(&root.join(name), state), counts, "{name}");
            }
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

    /// The name of a conflict copy of the folder `a`.
    const COPY_OF_A: &str = "a~conflict-dev-1750000000000";

    /// Some ignore files of a tree: the folder of each one, whether it is a
    /// `.gitignore`, and its rules.
    type IgnoreFiles = std::collections::BTreeMap<(Vec<&'static str>, bool), Vec<String>>;

    fn ignore_files() -> impl Strategy<Value = IgnoreFiles> {
        let name = prop_oneof![
            12 => proptest::sample::select(vec!["a", "b", "c"]),
            1 => Just(COPY_OF_A),
        ];
        let folder = proptest::collection::vec(name, 0..4);
        proptest::collection::btree_map((folder, any::<bool>()), overlapping_rules(), 1..6)
    }

    /// Makes `files` the ignore files of the tree at `root`, and reads them.
    fn rules_of(root: &Path, before: &IgnoreFiles, files: &IgnoreFiles) -> EventPathFilter {
        let path = |(folder, is_gitignore): &(Vec<&str>, bool)| {
            let name = if *is_gitignore {
                ".gitignore"
            } else {
                ".vaporignore"
            };
            folder
                .iter()
                .fold(root.to_path_buf(), |path, name| path.join(name))
                .join(name)
        };
        for gone in before.keys().filter(|file| !files.contains_key(*file)) {
            fs::remove_file(path(gone)).expect("the file goes");
        }
        for (file, rules) in files {
            let file = path(file);
            fs::create_dir_all(file.parent().expect("a folder")).expect("create folders");
            fs::write(file, rules.join("\n")).expect("write rules");
        }
        EventPathFilter::for_watch_root(root, &files_only())
    }

    proptest! {
        /// Outside of the folders that a change names, the rules before and after
        /// it decide each path the same way.
        #[test]
        fn a_change_names_each_folder_where_the_rules_decide_in_another_way(
            before in ignore_files(),
            changed in ignore_files(),
            stay in proptest::collection::vec(any::<bool>(), 6),
        ) {
            let (_guard, root) = create_test_directory();
            let mut after = changed;
            after.extend(before.clone().into_iter().zip(&stay).filter_map(
                |(file, stays)| stays.then_some(file),
            ));
            let old = rules_of(&root, &IgnoreFiles::new(), &before);
            let new = rules_of(&root, &before, &after);
            let RulesChange::Under(folders) = new.change_from(&old) else {
                return Ok(());
            };
            let mut paths = vec![root.clone()];
            for _ in 0..5 {
                let below = |path: &PathBuf| ["a", "b", "c"].map(|name| path.join(name));
                paths.extend(paths.clone().iter().flat_map(below));
                paths.sort();
                paths.dedup();
            }
            for path in paths {
                if folders.iter().any(|folder| path.starts_with(folder)) {
                    continue;
                }
                for is_folder in [false, true] {
                    prop_assert_eq!(
                        new.should_ignore_kind(&path, is_folder),
                        old.should_ignore_kind(&path, is_folder),
                        "{} is outside of {:?}", path.display(), folders
                    );
                }
            }
        }
    }

    #[test]
    fn a_change_names_the_folders_of_the_ignore_files_that_came_went_or_changed() {
        let (_guard, root) = create_test_directory();
        let all = [
            "stays/.gitignore",
            "changes/.gitignore",
            "changes/deep/.gitignore",
            "goes/below/.vaporignore",
        ];
        write_files(&root, &all.map(|file| (file, "*.tmp\n")));
        let read = || EventPathFilter::for_watch_root(&root, &files_only());
        let old = read();
        write_files(
            &root,
            &[
                ("changes/.gitignore", "*.log\n"),
                ("comes/.gitignore", "x\n"),
            ],
        );
        write_files(&root, &[("changes/deep/.gitignore", "*.log\n")]);
        fs::remove_file(root.join("goes/below/.vaporignore")).expect("it goes");
        let new = read();
        let folders = ["changes", "comes", "goes/below"].map(|folder| root.join(folder));
        let wanted = RulesChange::Under(folders.into());
        assert_eq!(
            new.change_from(&old),
            wanted,
            "a folder stands for what is in it"
        );
        assert_eq!(old.change_from(&new), wanted, "and the other way round");
        let again = read();
        let is_one = |one: &RulesChange| *one == RulesChange::Under([root.join("stays")].into());
        write_files(&root, &[("stays/.gitignore", "*.log\n")]);
        assert!(is_one(&read().change_from(&again)));
    }

    /// The queue holds a path as text. A folder with another name gets no row there, and
    /// the nearest folder above it that has a text gets the scan.
    #[cfg(unix)]
    #[test]
    fn a_folder_whose_name_is_no_text_counts_as_the_one_above_it() {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"caf\xe9");
        let root = Path::new("/sync");
        let under = |folder: PathBuf| RulesChange::under(root, [folder]);
        let above = || RulesChange::Under([root.join("menus")].into());
        assert_eq!(under(root.join("menus").join(name)), above());
        assert_eq!(under(root.join("menus").join(name).join("old")), above());
        assert_eq!(under(root.join(name)), RulesChange::Everywhere);
        let root = Path::new("/").join(name);
        let change = RulesChange::under(&root, [root.join("menus")]);
        assert_eq!(change, RulesChange::Everywhere);
    }

    /// Nobody can say where such a change ends, so it is one of everything.
    #[test]
    fn a_change_that_no_folder_holds_is_one_of_everything() {
        let (_guard, root) = create_test_directory();
        write_files(
            &root,
            &[("a/.gitignore", "*.tmp\n"), ("b/.gitignore", "*.tmp\n")],
        );
        let options = files_only();
        let read =
            |options: &EventPathFilterOptions| EventPathFilter::for_watch_root(&root, options);
        let old = read(&options);
        write_files(&root, &[("a/.gitignore", "*.log\n")]);
        assert_ne!(read(&options).change_from(&old), RulesChange::Everywhere);

        let everywhere = |what: &str, new: &EventPathFilter, old: &EventPathFilter| {
            assert_eq!(new.change_from(old), RulesChange::Everywhere, "{what}");
        };
        let others = [
            EventPathFilterOptions {
                pre_user_rules: rules(&["*.log"]),
                ..files_only()
            },
            EventPathFilterOptions {
                post_user_rules: rules(&["*.log"]),
                ..files_only()
            },
            EventPathFilterOptions {
                use_vaporignore: false,
                ..files_only()
            },
        ];
        for other in &others {
            everywhere("the rules of `vapor.json`", &read(other), &old);
        }
        let folds = [NameFold::Nothing, NameFold::FormsAndCapitals];
        let [apart, joined] = folds.map(|fold| EventPathFilter::on_a_volume(&root, &options, fold));
        everywhere("another fold of names", &joined, &apart);
        let unread = EventPathFilter::without_ignore_files(&root, &options);
        everywhere("no ignore file was read", &read(&options), &unread);
        everywhere("the same rules", &read(&options), &read(&options));
        write_files(&root, &[(".gitignore", "*.log\n")]);
        everywhere("a file at the top", &read(&options), &old);
        fs::remove_file(root.join(".gitignore")).expect("it goes");

        // The rules of `a` decide what is in the copy of `a` too.
        write_files(&root, &[(format!("{COPY_OF_A}/x.log").as_str(), "text")]);
        let new = read(&options);
        let in_the_copy = root.join(COPY_OF_A).join("x.log");
        assert_ne!(
            new.should_ignore(&in_the_copy),
            old.should_ignore(&in_the_copy)
        );
        everywhere("a copy of the folder", &new, &old);
        fs::remove_dir_all(root.join(COPY_OF_A)).expect("it goes");

        // A Mac disk takes these two names for one folder. An exFAT disk has both.
        for name in ["Masse", "Ma\u{df}e"] {
            write_files(&root, &[(format!("{name}/.gitignore").as_str(), "*.tmp\n")]);
        }
        let read = || EventPathFilter::on_a_volume(&root, &options, NameFold::FormsAndCapitals);
        let old = read();
        write_files(&root, &[("Masse/.gitignore", "*.log\n")]);
        let has_both = fs::read_dir(&root).expect("folders").count() == 4;
        if has_both {
            everywhere("two folders that a volume can take for one", &read(), &old);
        } else {
            assert_ne!(read().change_from(&old), RulesChange::Everywhere);
        }
        for name in ["Masse", "Ma\u{df}e"] {
            let _ = fs::remove_dir_all(root.join(name));
        }
        let read =
            |options: &EventPathFilterOptions| EventPathFilter::for_watch_root(&root, options);

        let folder = |number: usize| format!("many/{number}/.gitignore");
        for number in 0..constants::engine::RULE_CHANGE_MAX_FOLDERS {
            write_files(&root, &[(folder(number).as_str(), "*.log\n")]);
        }
        let old = read(&options);
        for number in 0..constants::engine::RULE_CHANGE_MAX_FOLDERS {
            write_files(&root, &[(folder(number).as_str(), "*.tmp\n")]);
        }
        assert_ne!(read(&options).change_from(&old), RulesChange::Everywhere);
        write_files(&root, &[("a/.gitignore", "one folder more\n")]);
        everywhere("many folders", &read(&options), &old);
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
        assert!(!filter.should_ignore(&watch_root.join("1.bak")));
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
    fn a_deep_path_of_copies_is_asked_about_as_its_original() {
        let copy = "in~conflict-mac-mini-2-1766000000000/".repeat(12);
        let path = format!("{copy}secret~conflict-mac-1766000000000.txt");

        let asked = with_the_names_of_originals(&path);

        assert!(asked.len() < 2_000, "{}", asked.len());
        let original = format!("{}secret.txt", "in/".repeat(12));
        assert!(asked.contains(&original));
    }

    #[test]
    fn a_recovered_file_with_no_name_stays_here_whatever_the_rules_say() {
        const COPY: &str = "recovered-file~conflict-mac-mini-2-1766000000000";
        let (_guard, root) = create_test_directory();
        fs::write(root.join(".vaporignore"), "!*\n!recovered-file*\n").expect("rules");
        let options = EventPathFilterOptions::default();
        let filter = EventPathFilter::for_watch_root(&root, &options);
        let mut walk = RulesOnTheWay::new(&root, &options);
        let entered = walk.enter(&root, Entered::default()).expect("known rules");
        for (path, waits) in [
            (COPY.to_string(), true),
            (format!("{COPY}-2"), true),
            (format!("docs/{COPY}/in.txt"), true),
            (format!("{COPY}~conflict-mac-1766000000001"), true),
            // The name of the device looks like a time and an extension.
            (
                "recovered-file~conflict-nas-001132123456.local-1766000000000".into(),
                true,
            ),
            // The clock of the device was not set.
            ("recovered-file~conflict-mac-86400000".into(), true),
            // The user gave it a name, or has a file of that name.
            ("plan.txt".into(), false),
            ("recovered-file".into(), false),
            (
                "recovered-file~conflict-mac-1766000000000.mp4".into(),
                false,
            ),
            (
                "recovered-file.txt~conflict-mac-1766000000000".into(),
                false,
            ),
        ] {
            let path = root.join(path);
            let case = path.display();
            assert_eq!(filter.should_ignore_kind(&path, false), waits, "{case}");
            let rule = waits.then_some(constants::conflict::UNKNOWN_ORIGINAL_RULE);
            assert_eq!(filter.ignored_by_rule(&path, false), rule, "{case}");
            if path.parent() == Some(&root) {
                assert_eq!(walk.let_sync(&path, false, entered), !waits, "{case}");
            }
        }
    }

    /// A copy holds what its original held, so it is hidden with it.
    #[test]
    fn a_rule_that_hides_a_file_hides_its_conflict_copies() {
        const COPY: &str = "~conflict-mac-mini-2-1766000000000";
        // The rules, a path, and whether it is hidden.
        let cases = [
            ("secret.txt", format!("secret{COPY}.txt"), true),
            ("secret.txt", format!("docs/secret{COPY}-2.txt"), true),
            ("/secret.txt", format!("docs/secret{COPY}.txt"), false),
            (".env", format!(".env{COPY}"), true),
            // A copy of a copy.
            ("secret.txt", format!("secret{COPY}{COPY}.txt"), true),
            // A wildcard that names the original and not the copy.
            ("report.*", format!("report{COPY}.md"), true),
            ("???.txt", format!("abc{COPY}.txt"), true),
            ("???.txt", format!("abcd{COPY}.txt"), false),
            // One that names the copy only.
            ("*-1766*", format!("report{COPY}.md"), true),
            // The `!` rule was not written for the copy.
            ("*\n!*.txt\nsecret.txt", format!("secret{COPY}.txt"), true),
            ("*\n!*.txt\nsecret.txt", format!("public{COPY}.txt"), false),
            ("*.txt\n!public*.txt", format!("public{COPY}.txt"), false),
            // A folder gets such a name when it clashed with a file.
            ("build/", format!("build{COPY}/out.o"), true),
            ("build/", format!("build{COPY}"), false),
            ("src/gen.rs", format!("src{COPY}/gen{COPY}.rs"), true),
            // A rule for copies in a folder that is a copy itself now.
            (
                "docs/*~conflict-*",
                format!("docs{COPY}/plan{COPY}.txt"),
                true,
            ),
            ("docs/*~conflict-*", format!("docs{COPY}/plan.txt"), false),
            // The user gave the device this id.
            (
                ".env",
                ".env~conflict-studio.local-1766000000000".into(),
                true,
            ),
            // The id of the device holds what looks like a time.
            (
                ".env",
                ".env~conflict-nas-202412241200.local-1766000000000".into(),
                true,
            ),
            // An extension that looks like a time.
            (
                "dump.sql-202412241200",
                "dump~conflict-mac-1766000000000.sql-202412241200".into(),
                true,
            ),
            // The user gave these names.
            ("secret.txt", "secret~conflict-notes.txt".to_string(), false),
            ("secret.txt", "secret-copy.txt".to_string(), false),
        ];
        for (rules, path, is_hidden) in cases {
            let (_guard, root) = create_test_directory();
            fs::write(root.join(".vaporignore"), rules).expect("rules");
            let filter = EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());
            let path = root.join(path);

            assert_eq!(
                filter.should_ignore_kind(&path, false),
                is_hidden,
                "{rules:?}: {}",
                path.display()
            );
            assert_eq!(filter.ignored_by_rule(&path, false).is_some(), is_hidden);
            if path.parent() == Some(&root) {
                let options = EventPathFilterOptions::default();
                let mut walk = RulesOnTheWay::new(&root, &options);
                let entered = walk.enter(&root, Entered::default()).expect("known rules");
                assert_eq!(
                    walk.let_sync(&path, false, entered),
                    !is_hidden,
                    "{rules:?}: {} on the way",
                    path.display()
                );
            }
        }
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
    fn two_filters_with_the_same_rules_have_the_same_digest() {
        let (_watch_root_guard, watch_root) = create_test_directory();
        let rules = ["build/", "!build/keep", "*.log"];
        let first = filter_with_rules(&watch_root, &rules);
        assert_eq!(first.digest, filter_with_rules(&watch_root, &rules).digest);
        assert_ne!(
            first.digest,
            filter_with_rules(&watch_root, &["build", "!build/keep", "*.log"]).digest,
            "`build` and `build/` decide a file named build two ways"
        );
        // `*` hides a `.git` in one of the two files only.
        let digest_with = |place: &str| {
            let (_guard, root) = create_test_directory();
            write_files(&root, &[(place, "*\n")]);
            EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default()).digest
        };
        assert_ne!(digest_with(".gitignore"), digest_with(".vaporignore"));
    }

    /// The state database holds a mark of this text. With another text for
    /// the same rules, the first start after an update takes them for new
    /// ones, and a file that was removed while Vapor was off comes back.
    #[test]
    fn the_text_of_the_rules_stays_as_it_is() {
        let (_guard, root) = create_test_directory();
        write_files(&root, &[("[Lib]/.gitignore", "*.log\n")]);
        let filter = on_a_volume(
            &root,
            &["build/", "!Caf?", "/a/[!b]"],
            NameFold::FormsAndCapitals,
        );
        let expected = [
            "FormsAndCapitals",
            "TheFolderKey-d:**/build",
            "TheFolderKey-b:**/build/**",
            "TheFolderKey-d:build",
            "TheFolderKey-b:build/**",
            "TheFolderKey+:**/caf?",
            "TheFolderKey+b:**/caf?/**",
            "TheFolderKey+:caf?",
            "TheFolderKey+b:caf?/**",
            "TheFolderWrittenNotAscii+:**/Caf?",
            "TheFolderWrittenNotAscii+b:**/Caf?/**",
            "TheFolderWrittenNotAscii+:Caf?",
            "TheFolderWrittenNotAscii+b:Caf?/**",
            "TheFolderKey-:a/[!b/]",
            "TheFolderKey-b:a/[!b/]/**",
            "TheFolderWritten-:a/[!b/]",
            "TheFolderWritten-b:a/[!b/]/**",
            "NothingKey-:\\[lib\\]/**/*.log",
            "NothingKey-b:\\[lib\\]/**/*.log/**",
            "NothingKey-:\\[lib\\]/*.log",
            "NothingKey-b:\\[lib\\]/*.log/**",
        ];
        assert_eq!(filter.rules.as_text(filter.fold), expected);
        assert_eq!(
            filter.digest,
            "416575f22a3e3272134ff38acece63e42b1fd58192ba2e873ea3a9548dbd3acd"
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

    /// The lists of the ignore files of `filter`, by the name of their folder.
    fn lists_by_folder(filter: &EventPathFilter) -> BTreeMap<String, Arc<RuleList>> {
        let of_files = filter.rules.lists.iter();
        of_files
            .filter(|rules| !rules.folder.written.is_empty())
            .map(|rules| (rules.folder.written.clone(), rules.list.clone()))
            .collect()
    }

    /// Equal files share one list, and a change of one file makes one list
    /// new. The daemon of a person with hundreds of projects lives on this:
    /// it reads all their ignore files again after each change of one.
    #[test]
    fn equal_ignore_files_share_a_list_and_a_change_makes_one_new() {
        let (_guard, root) = create_test_directory();
        let project = |index: usize| root.join(format!("project-{index}"));
        for index in 0..160 {
            fs::create_dir(project(index)).expect("create a project");
            fs::write(project(index).join(".gitignore"), NODE_GITIGNORE).expect("write rules");
        }
        let read = || EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());

        let before = read();
        for index in [0, 159] {
            assert!(before.should_ignore_kind(&project(index).join(".env"), false));
            assert!(!before.should_ignore_kind(&project(index).join("index.js"), false));
        }
        let lists = lists_by_folder(&before);
        assert_eq!(lists.len(), 160);
        let shared = &lists["project-0/"];
        assert!(lists.values().all(|list| Arc::ptr_eq(list, shared)));

        fs::write(project(7).join(".gitignore"), "index.js\n").expect("write rules");
        let after = read();
        assert!(!after.should_ignore_kind(&project(7).join(".env"), false));
        assert!(after.should_ignore_kind(&project(7).join("index.js"), false));
        let mut lists = lists_by_folder(&after);
        assert!(!Arc::ptr_eq(
            &lists.remove("project-7/").expect("rules"),
            shared
        ));
        assert_eq!(lists.len(), 159);
        assert!(lists.values().all(|list| Arc::ptr_eq(list, shared)));
    }

    /// A mark that many names share lets no name be refused without a search.
    #[test]
    fn short_names_have_marks_of_their_own() {
        let one_letter: BTreeSet<u8> = ('a'..='z')
            .map(|letter| mark_of(&letter.to_string()))
            .collect();
        assert_eq!(one_letter.len(), 26);
        let names = [
            "src", "lib", "bin", "app", "out", "tmp", "env", "doc", "api", "web", "img", "css",
            "dist", "docs", "test", "build",
        ];
        let marks: BTreeSet<u8> = names.iter().map(|name| mark_of(name)).collect();
        assert!(marks.len() >= 14, "{marks:?}");
    }

    /// The entry of a list that nobody holds any more goes, also when no
    /// filter is built: a walk that reads the rules on its way builds none.
    #[test]
    fn the_entries_of_dropped_lists_go() {
        let list = || Arc::new(RuleList::of_lines([], true, NameFold::Nothing));
        let content = |number: u32| {
            let mut hash = [0; 32];
            hash[..4].copy_from_slice(&number.to_le_bytes());
            (hash, true, 0)
        };
        let mut lists = ListsInUse::new();
        let held = list();
        lists.add(content(0), &held);
        for number in 1..1_000 {
            lists.add(content(number), &list());
        }
        assert!(lists.by_content.len() <= ListsInUse::LEAST_ROOM);
        let found = lists.list(&content(0)).expect("the list in use");
        assert!(Arc::ptr_eq(&found, &held));
        assert!(lists.list(&content(999)).is_none());
    }

    /// One bad rule costs that rule only, in an ignore file, in another one
    /// with the same bytes, and in a list of `vapor.json`. Each file keeps
    /// what the log says about it.
    #[test]
    fn a_rule_that_cannot_be_read_costs_that_rule_only() {
        let (_guard, root) = create_test_directory();
        let file = "*.key\n[a\n.env\n";
        write_files(&root, &[("a/.gitignore", file), ("b/.gitignore", file)]);
        let filter = on_a_volume(&root, &["*.pem", "[b", "*.crt"], NameFold::Nothing);
        for path in [
            "a/id.key", "a/.env", "b/id.key", "b/.env", "id.pem", "id.crt",
        ] {
            assert!(filter.should_ignore(&root.join(path)), "{path}");
        }
        for path in ["a/[a", "b/[a", "[b", "id.key"] {
            assert!(!filter.should_ignore(&root.join(path)), "{path}");
        }
        for (folder, list) in lists_by_folder(&filter) {
            let skipped = list.skipped.iter();
            let skipped: Vec<_> = skipped.map(|rule| (rule.line, &*rule.text)).collect();
            assert_eq!(skipped, [(2, "[a")], "{folder}");
        }
    }

    /// A `.gitignore` and a `.vaporignore` with the same bytes share no list:
    /// only the one for git leaves a repository alone.
    #[test]
    fn equal_files_for_git_and_for_vapor_keep_their_own_meaning() {
        let (_guard, root) = create_test_directory();
        write_files(&root, &[("a/.gitignore", "*\n"), ("b/.vaporignore", "*\n")]);
        let filter = EventPathFilter::for_watch_root(&root, &EventPathFilterOptions::default());
        let hides = |path: &str| filter.should_ignore_kind(&root.join(path), true);
        assert_eq!((hides("a/src"), hides("b/src")), (true, true));
        assert_eq!((hides("a/.git"), hides("b/.git")), (false, true));
    }

    /// The last rule that names a path decides, whichever list holds it: the
    /// rules of `vapor.json` that come first, a `.gitignore`, a `.vaporignore`
    /// of a folder in it, and the rules that come last.
    #[test]
    fn the_last_rule_of_all_lists_decides() {
        let (_guard, root) = create_test_directory();
        write_files(
            &root,
            &[
                // Ignore files in hidden folders, which nobody reads.
                ("cache/.vaporignore", "!x\n"),
                ("logs/.gitignore", "!x.txt\n"),
                (".gitignore", "*.log\n!keep.log\nlogs/\n!app/logs/\n"),
                ("app/.vaporignore", "!*.log\nsecret.*\n!secret.txt\n*.tmp\n"),
            ],
        );
        fs::create_dir_all(root.join("app/logs")).expect("create folders");
        let options = EventPathFilterOptions {
            pre_user_rules: rules(&["*.tmp", "!a.tmp", "cache/"]),
            post_user_rules: rules(&["!app/b.tmp", "app/keep.log"]),
            ..EventPathFilterOptions::default()
        };
        let filter = EventPathFilter::for_watch_root(&root, &options);
        let table = [
            ("a.log", Some("*.log"), Some("*.log")),
            ("keep.log", None, None),
            ("app/a.log", None, None),
            ("app/keep.log", Some("app/keep.log"), Some("app/keep.log")),
            ("logs", None, Some("logs/")),
            ("logs/x.txt", Some("logs/"), Some("logs/")),
            ("app/logs", None, None),
            ("app/logs/x.log", None, None),
            ("app/secret.env", Some("secret.*"), Some("secret.*")),
            ("app/secret.txt", None, None),
            ("a.tmp", None, None),
            ("b.tmp", Some("*.tmp"), Some("*.tmp")),
            ("app/a.tmp", Some("*.tmp"), Some("*.tmp")),
            ("app/b.tmp", None, None),
            ("cache", None, Some("cache/")),
            ("cache/x", Some("cache/"), Some("cache/")),
            ("app/cache/x", Some("cache/"), Some("cache/")),
            ("notes.txt", None, None),
        ];
        for (path, as_file, as_folder) in table {
            let rule = |is_folder| filter.ignored_by_rule(&root.join(path), is_folder);
            assert_eq!((rule(false), rule(true)), (as_file, as_folder), "{path}");
        }
    }
}
