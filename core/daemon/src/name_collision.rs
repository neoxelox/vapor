//! Name collisions between two remote objects and one local file.
//!
//! A cloud can hold `Readme.md` and `readme.md` side by side, or
//! `café` spelled with a precomposed `é` next to `café` spelled with
//! `e` plus a combining accent; a local filesystem that folds case or
//! normalizes names (APFS does both) cannot. Applying the second object
//! to its lexical local path would land on the first one's file, so
//! the engine refuses to map a remote name whose exact spelling is
//! absent locally while a spelling the filesystem treats as the same
//! name is present. The object stays untouched in the cloud, the local
//! file stays untouched, and the collision is reported so the user can
//! rename one side.
//!
//! Detection is a property of the directory, not of the OS: the exact
//! name is looked up in the parent's listing, and a sibling that folds
//! to the same key only counts when the filesystem resolves the target
//! onto it.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

pub use vapor_shared::paths::StoredSpelling as LocalSpelling;

/// How the local filesystem spells the entry that `path` resolves to.
pub fn local_spelling(path: &Path) -> LocalSpelling {
    #[cfg(test)]
    SPELLING_READS.with(|reads| reads.set(reads.get() + 1));
    vapor_shared::paths::stored_spelling(path)
}

#[cfg(test)]
thread_local! {
    static SPELLING_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many spellings this thread read so far.
#[cfg(test)]
pub(crate) fn spelling_reads_of_this_thread() -> usize {
    SPELLING_READS.with(std::cell::Cell::get)
}

/// Whether `path` is on this device under exactly this spelling.
pub fn exactly_present(path: &Path) -> bool {
    local_spelling(path) == LocalSpelling::Exact
}

/// Whether the first name in which `one` and `other` differ can be the same
/// name in two spellings ([`widest_fold`]), and is the name of a folder of
/// both.
pub fn are_in_two_spellings_of_a_folder(one: &Path, other: &Path) -> bool {
    let (Some(one), Some(other)) = (one.parent(), other.parent()) else {
        return false;
    };
    one.components()
        .zip(other.components())
        .find(|(one, other)| one != other)
        .is_some_and(|(one, other)| {
            let folded =
                |name: std::path::Component<'_>| widest_fold(&name.as_os_str().to_string_lossy());
            folded(one) == folded(other)
        })
}

/// The existing local file `target` would alias, if any: the entry is
/// there under another spelling of its own name. A parent folder that
/// is spelled differently is not an alias of the file.
pub fn colliding_local_path(target: &Path) -> Option<PathBuf> {
    match local_spelling(target) {
        LocalSpelling::Other(stored) if stored.file_name() != target.file_name() => {
            Some(target.with_file_name(stored.file_name()?))
        }
        _ => None,
    }
}

/// The key of two names that each volume that folds case takes for one.
pub fn fold(name: &str) -> String {
    vapor_shared::paths::fold_name(name)
}

/// The key of two names that some volume takes for one: `Strasse` and
/// `Straße` too, which exFAT holds side by side. An equal key is a doubt. It
/// is enough to wait, or to look at one more name. Before two names are
/// taken for one, the disk is asked.
pub fn widest_fold(name: &str) -> String {
    vapor_shared::paths::fold_name_fully(name)
}

/// `path` with [`widest_fold`] on each of its names: the key of a path for
/// work that waits for other work.
pub fn folded_path(path: &Path) -> PathBuf {
    path.components()
        .map(|component| match component {
            std::path::Component::Normal(name) => {
                std::ffi::OsString::from(widest_fold(&name.to_string_lossy()))
            }
            other => other.as_os_str().to_os_string(),
        })
        .collect()
}

/// Whether the volume that holds `directory` treats differently-cased
/// spellings as one name. The volume answers where the OS can say (a
/// case-sensitive volume on macOS holds `Readme.md` and `readme.md`
/// side by side); the host default answers otherwise, and for a
/// directory that is not there yet.
pub fn folds_case_at(directory: &Path) -> bool {
    use vapor_platform::fs_caps::{
        CaseSensitivity, FilesystemCapabilities, NativeFilesystemCapabilities,
    };
    NativeFilesystemCapabilities::for_current_host().case_sensitivity_at(directory)
        == CaseSensitivity::Insensitive
}

/// Whether the volume that holds `directory` can take two spellings of a
/// name for one: other capitals, or the other Unicode form. A volume that
/// keeps capitals apart can still fold the forms.
pub fn folds_names_at(directory: &Path) -> bool {
    use vapor_platform::fs_caps::{FilesystemCapabilities, NativeFilesystemCapabilities};
    NativeFilesystemCapabilities::for_current_host().folds_unicode_forms_at(directory)
        || folds_case_at(directory)
}

/// How a volume takes two spellings of a name for one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NameFold {
    /// Each spelling is a name of its own.
    Nothing,
    /// The two Unicode forms of a name are one name.
    Forms,
    /// So are capitals and small letters.
    FormsAndCapitals,
}

impl NameFold {
    /// The answer of the volume that holds `directory`, and that of the
    /// OS by default when the volume gives none.
    pub(crate) fn at(directory: &Path) -> Self {
        if folds_case_at(directory) {
            Self::FormsAndCapitals
        } else if folds_names_at(directory) {
            Self::Forms
        } else {
            Self::Nothing
        }
    }

    /// The key of each spelling that such a volume can take for `name`, or
    /// for a path of names with `/` between them.
    /// Not each volume takes all of them: exFAT holds `Maße` and `Masse`
    /// side by side. So an equal key is a doubt, and no proof.
    pub(crate) fn widest(self, name: &str) -> Cow<'_, str> {
        self.key(name, vapor_shared::paths::fold_name_fully)
    }

    /// The key of the spellings that each such volume takes for `name`.
    pub(crate) fn surest(self, name: &str) -> Cow<'_, str> {
        self.key(name, vapor_shared::paths::fold_name)
    }

    /// `path` with `fold` on each of its names. Most names are ASCII, and
    /// those need no table.
    fn key(self, path: &str, fold: fn(&str) -> String) -> Cow<'_, str> {
        let folds_capitals = self == Self::FormsAndCapitals;
        let stays = |path: &str| {
            path.is_ascii() && !(folds_capitals && path.bytes().any(|b| b.is_ascii_uppercase()))
        };
        if self == Self::Nothing || stays(path) {
            return path.into();
        }
        let mut key = String::with_capacity(path.len());
        for (index, name) in path.split('/').enumerate() {
            if index > 0 {
                key.push('/');
            }
            match (name.is_ascii(), folds_capitals) {
                (true, true) => key.extend(name.chars().map(|letter| letter.to_ascii_lowercase())),
                (true, false) => key.push_str(name),
                (false, true) => key.push_str(&fold(name)),
                (false, false) => key.push_str(&vapor_shared::paths::compose_name(name)),
            }
        }
        key.into()
    }

    /// Whether the volume finds an entry with the name `stored` when it is
    /// asked for `wanted`, an ASCII name of small letters.
    pub(crate) fn finds(self, stored: &std::ffi::OsStr, wanted: &str) -> bool {
        match self {
            Self::FormsAndCapitals => stored.eq_ignore_ascii_case(wanted),
            Self::Nothing | Self::Forms => stored == wanted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn the_stored_spelling_is_reported_where_the_volume_folds_names() {
        let dir = TempDir::new().expect("dir");
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        fs::create_dir(root.join("Photos")).expect("dir");
        let stored = root.join("Photos/Report.txt");
        fs::write(&stored, b"x").expect("seed");

        assert_eq!(local_spelling(&stored), LocalSpelling::Exact);
        assert_eq!(
            local_spelling(&root.join("Photos/missing.txt")),
            LocalSpelling::Absent
        );
        for other in [
            "Photos/report.txt",
            "photos/Report.txt",
            "PHOTOS/REPORT.TXT",
        ] {
            let other = root.join(other);
            // A volume that keeps the spellings apart has no such entry.
            let expected = if fs::symlink_metadata(&other).is_ok() {
                LocalSpelling::Other(stored.clone())
            } else {
                LocalSpelling::Absent
            };
            assert_eq!(local_spelling(&other), expected, "{}", other.display());
        }
    }

    #[test]
    fn a_respelled_folder_above_the_sync_root_says_nothing_about_a_file_below_it() {
        let dir = TempDir::new().expect("dir");
        let base = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        let root = base.join("vapor");
        fs::create_dir(&root).expect("dir");
        fs::create_dir(root.join("Photos")).expect("dir");
        fs::write(root.join("Photos/a.txt"), b"x").expect("seed");
        let _root = vapor_shared::paths::claim_sync_root(&root);

        fs::rename(&root, base.join("Vapor")).expect("respell");
        if fs::symlink_metadata(&root).is_err() {
            // This volume keeps the two spellings apart: the root moved.
            return;
        }
        assert_eq!(
            local_spelling(&root.join("Photos/a.txt")),
            LocalSpelling::Exact
        );
        // Below the root a spelling still counts, and the stored path
        // keeps the root as the process holds it.
        for other in ["Photos/A.txt", "photos/a.txt"] {
            assert_eq!(
                local_spelling(&root.join(other)),
                LocalSpelling::Other(root.join("Photos/a.txt")),
                "{other}"
            );
        }
    }

    #[test]
    fn a_name_the_volume_folds_by_a_rule_of_its_own_is_another_spelling() {
        let dir = TempDir::new().expect("dir");
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        // A final sigma and a capital sigma fold together on a volume
        // that folds by the full Unicode rules; a lowercase of each
        // character does not make them equal.
        let stored = root.join("\u{03bf}\u{03b4}\u{03bf}\u{03c2}.txt");
        fs::write(&stored, b"x").expect("seed");
        let other = root.join("\u{039f}\u{0394}\u{039f}\u{03a3}.txt");
        if fs::symlink_metadata(&other).is_err() {
            // This volume keeps the two names apart.
            return;
        }
        assert_eq!(local_spelling(&other), LocalSpelling::Other(stored));
    }

    #[test]
    fn a_folder_spelled_differently_is_not_an_alias_of_the_file() {
        let dir = TempDir::new().expect("dir");
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        fs::create_dir(root.join("Photos")).expect("dir");
        fs::write(root.join("Photos/a.jpg"), b"x").expect("seed");
        assert_eq!(colliding_local_path(&root.join("photos/a.jpg")), None);
    }

    #[test]
    fn a_symlinked_parent_does_not_read_as_another_spelling() {
        let dir = TempDir::new().expect("dir");
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        fs::create_dir(root.join("real")).expect("dir");
        fs::write(root.join("real/a.txt"), b"x").expect("seed");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("real"), root.join("link")).expect("symlink");
            assert_eq!(
                local_spelling(&root.join("link/a.txt")),
                LocalSpelling::Exact
            );
        }
    }

    #[test]
    fn exact_spelling_present_is_not_a_collision() {
        let dir = TempDir::new().expect("dir");
        fs::write(dir.path().join("Readme.md"), b"x").expect("seed");
        assert_eq!(colliding_local_path(&dir.path().join("Readme.md")), None);
    }

    #[test]
    fn absent_name_with_no_sibling_is_not_a_collision() {
        let dir = TempDir::new().expect("dir");
        fs::write(dir.path().join("other.md"), b"x").expect("seed");
        assert_eq!(colliding_local_path(&dir.path().join("readme.md")), None);
    }

    #[test]
    fn a_differently_normalized_sibling_collides_only_where_the_volume_aliases_it() {
        let dir = TempDir::new().expect("dir");
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        let composed = root.join("caf\u{e9}.txt");
        let decomposed = root.join("cafe\u{301}.txt");
        fs::write(&composed, b"x").expect("seed");
        // APFS resolves either spelling onto the same file; ext4 keeps
        // them apart, and then both may exist.
        let expected = if fs::symlink_metadata(&decomposed).is_ok() {
            Some(composed.clone())
        } else {
            None
        };
        assert_eq!(colliding_local_path(&decomposed), expected);
        assert_eq!(fold("Caf\u{e9}.TXT"), fold("cafe\u{301}.txt"));
    }

    #[test]
    fn differently_cased_sibling_collides_only_where_the_volume_aliases_it() {
        let dir = TempDir::new().expect("dir");
        let root = vapor_shared::paths::canonicalize(dir.path()).expect("canonical");
        let existing = root.join("Readme.md");
        fs::write(&existing, b"x").expect("seed");
        let target = root.join("readme.md");
        let expected = if fs::symlink_metadata(&target).is_ok() {
            Some(existing)
        } else {
            None
        };
        assert_eq!(colliding_local_path(&target), expected);
    }
}
