//! Filesystem path helpers shared by every crate that canonicalizes a
//! path a user or another component can see.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};

/// `fs::canonicalize` that returns the plain Win32 spelling on Windows.
///
/// `fs::canonicalize` on Windows yields verbatim paths (`\\?\C:\…`,
/// `\\?\UNC\server\share\…`). Those spellings reach logs, status output,
/// the IPC socket location hash, and path comparisons between components,
/// and several Win32 consumers reject them. Every canonicalization of a
/// visible path goes through here so the whole runtime agrees on one
/// spelling. Identical to `fs::canonicalize` on every other OS.
#[allow(clippy::disallowed_methods)] // the one sanctioned call site
pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(path).map(strip_verbatim_prefix)
}

/// Rewrites a Windows verbatim path (`\\?\C:\…`, `\\?\UNC\server\share\…`)
/// into its plain form. No-op for every other path and on every other OS.
pub fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return path;
    };
    let mut simplified = match prefix.kind() {
        Prefix::VerbatimDisk(letter) => {
            let letter = letter as char;
            PathBuf::from(format!("{letter}:\\"))
        }
        Prefix::VerbatimUNC(server, share) => {
            let mut root = OsString::from(r"\\");
            root.push(server);
            root.push(r"\");
            root.push(share);
            root.push(r"\");
            PathBuf::from(root)
        }
        _ => return path,
    };
    for component in components {
        if !matches!(component, Component::RootDir) {
            simplified.push(component.as_os_str());
        }
    }
    simplified
}

/// How a filesystem spells the entry that a path resolves to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StoredSpelling {
    /// Nothing is there under any spelling.
    Absent,
    /// The entry is there, spelled exactly as the path spells it.
    Exact,
    /// The filesystem resolves the path onto an entry it stores under
    /// another spelling (a different case, or a different Unicode
    /// normalization): the path as stored.
    Other(PathBuf),
}

/// The folders below which names are compared: each local sync root,
/// as the process holds it. See [`note_sync_root`].
static SYNC_ROOTS: std::sync::RwLock<Vec<PathBuf>> = std::sync::RwLock::new(Vec::new());

/// Declares `root` a sync root of this process. [`stored_spelling`]
/// then compares only what lies below it. Without this, a folder above
/// the root whose spelling changed (the root itself renamed from
/// `vapor` to `Vapor`) would make every file below read as stored under
/// another spelling: the spelling of a parent outside the sync scope is
/// not a fact about the file.
pub fn note_sync_root(root: &Path) {
    let mut roots = SYNC_ROOTS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !roots.iter().any(|known| known == root) {
        roots.push(root.to_path_buf());
    }
}

/// The deepest declared sync root that holds `path`.
fn sync_root_of(path: &Path) -> Option<PathBuf> {
    SYNC_ROOTS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .filter(|root| path.starts_with(root))
        .max_by_key(|root| root.components().count())
        .cloned()
}

/// Asks the filesystem for the stored spelling of `path`. A name is
/// one entry on a volume that folds it, so `report.txt` answers for
/// `Report.txt` there. Sync state is keyed by the exact spelling and
/// has to tell the two apart. A symlink at `path` counts as exact: it
/// is outside the sync contract and is never resolved.
///
/// Below a declared sync root only the components below that root are
/// compared. Elsewhere every component is.
pub fn stored_spelling(path: &Path) -> StoredSpelling {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return StoredSpelling::Absent;
    };
    if metadata.file_type().is_symlink() {
        return StoredSpelling::Exact;
    }
    let Ok(stored) = canonicalize(path) else {
        return StoredSpelling::Exact;
    };
    let root = sync_root_of(path);
    let depth = root
        .as_deref()
        .and_then(|root| path.strip_prefix(root).ok())
        .map(|below| below.components().count());
    // Compare from the last component upward for as long as the two
    // paths name the same thing. The entry itself is not a link, so any
    // difference in its own name is spelling: no table of what a volume
    // folds has to agree with the volume. A parent that differs in more
    // than spelling is a symlink the canonical form resolved (`/tmp`),
    // and says nothing about the entry.
    let mut differs = false;
    let pairs = path.components().rev().zip(stored.components().rev());
    for (compared, (wanted, found)) in pairs.enumerate() {
        if depth.is_some_and(|depth| compared >= depth) {
            break;
        }
        let own_name = compared == 0;
        if wanted == found {
            continue;
        }
        if own_name {
            differs = true;
            continue;
        }
        match (wanted.as_os_str().to_str(), found.as_os_str().to_str()) {
            (Some(wanted), Some(found)) if fold_name(wanted) == fold_name(found) => differs = true,
            _ => break,
        }
    }
    if !differs {
        return StoredSpelling::Exact;
    }
    // Below a sync root, the stored path keeps the root as the process
    // holds it, and takes the stored names below it.
    match (root, depth) {
        (Some(root), Some(depth)) => {
            let below: Vec<_> = stored.components().rev().take(depth).collect();
            StoredSpelling::Other(
                below
                    .into_iter()
                    .rev()
                    .fold(root, |path, component| path.join(component)),
            )
        }
        _ => StoredSpelling::Other(stored),
    }
}

/// Whether a link on the way takes `path` out of `root`. Links are no
/// part of a sync: with a link at `root/a`, the path `root/a/x` names
/// an item of another folder. The nearest entry above the path that
/// exists decides, with every link on the way to it followed. A folder
/// that is missing is passed, and so is a name under an entry that is
/// no folder: a path under a file names no item. A link that leads
/// nowhere takes the path out too. A root that cannot be read is an
/// error.
pub fn leaves_through_a_link(root: &Path, path: &Path) -> io::Result<bool> {
    let root = canonicalize(root)?;
    for folder in path.ancestors().skip(1) {
        match fs::symlink_metadata(folder) {
            Ok(_) => {
                return match canonicalize(folder) {
                    Ok(real) => Ok(!real.starts_with(&root)),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
                    Err(error) => Err(error),
                };
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(error),
        }
    }
    // Nothing above the path exists: it is a path of no folder.
    Ok(true)
}

/// The canonical form `path` has when it comes to exist: the deepest
/// folder on the way that exists, canonical, with the rest of the path
/// joined on. For a path that exists this is [`canonicalize`]. A surface
/// that names a folder before the daemon creates it uses this, so both
/// hold the same spelling of the path.
pub fn canonicalize_ahead(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut current = path;
    loop {
        if let Ok(canonical) = canonicalize(current) {
            return missing
                .iter()
                .rev()
                .fold(canonical, |path, name| path.join(name));
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                current = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The key that two spellings of one name share: composed (NFC) and
/// case-folded, so `Readme.md` and `readme.md` fold together, and so
/// do the precomposed and the decomposed spelling of `café`.
pub fn fold_name(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.nfc().flat_map(char::to_lowercase).collect()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn verbatim_prefixes_are_simplified_to_plain_win32_paths() {
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\vapor\.vapor")),
            PathBuf::from(r"C:\Users\vapor\.vapor")
        );
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\?\UNC\server\share\vapor")),
            PathBuf::from(r"\\server\share\vapor")
        );
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"C:\plain")),
            PathBuf::from(r"C:\plain")
        );
    }

    #[test]
    fn canonicalize_never_returns_a_verbatim_path() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let canonical = canonicalize(temp.path()).expect("canonicalize");
        assert!(canonical.is_absolute());
        assert!(
            !canonical.to_string_lossy().starts_with(r"\\?\"),
            "{canonical:?}"
        );
    }
}

#[cfg(test)]
mod link_tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    enum Answer {
        Stays,
        Leaves,
        Error,
    }

    fn answer(root: &Path, names: &[&str]) -> Answer {
        let path = names
            .iter()
            .fold(root.to_path_buf(), |path, name| path.join(name));
        match leaves_through_a_link(root, &path) {
            Ok(false) => Answer::Stays,
            Ok(true) => Answer::Leaves,
            Err(_) => Answer::Error,
        }
    }

    #[test]
    fn the_nearest_entry_on_the_way_decides_whether_a_path_leaves_the_root() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let base = canonicalize(temp.path()).expect("canonical temp dir");
        let (root, outside) = (base.join("root"), base.join("outside"));
        fs::create_dir_all(root.join("d")).expect("root");
        fs::create_dir_all(&outside).expect("outside");
        fs::write(root.join("Top"), b"a file").expect("file");
        fs::write(root.join("d").join("Top"), b"a file").expect("file");

        let rows: Vec<(&[&str], Answer)> = vec![
            // Missing folders only.
            (&["a", "b", "x"], Answer::Stays),
            // A file in the root, one, two, and three levels above.
            (&["Top", "x"], Answer::Stays),
            (&["Top", "f0", "x"], Answer::Stays),
            (&["Top", "g", "h", "x"], Answer::Stays),
            (&["d", "Top", "f0", "x"], Answer::Stays),
            // A path that names a folder outside the root.
            (&["..", "outside", "x"], Answer::Leaves),
        ];
        for (names, expected) in rows {
            assert_eq!(answer(&root, names), expected, "{names:?}");
        }
        // A root that cannot be read.
        assert_eq!(answer(&base.join("no-root"), &["x"]), Answer::Error);

        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            fs::write(root.join("inside.txt"), b"").expect("file");
            fs::write(outside.join("file.txt"), b"").expect("file");
            fs::create_dir(outside.join("dir")).expect("folder");
            fs::write(outside.join("dir").join("Top"), b"").expect("file");
            symlink(root.join("inside.txt"), root.join("in-file")).expect("link");
            symlink(outside.join("file.txt"), root.join("out-file")).expect("link");
            symlink(outside.join("dir"), root.join("out-dir")).expect("link");
            symlink(base.join("nowhere"), root.join("dangling")).expect("link");
            symlink(root.join("loop-b"), root.join("loop-a")).expect("link");
            symlink(root.join("loop-a"), root.join("loop-b")).expect("link");

            let rows: Vec<(&[&str], Answer)> = vec![
                // A link to a file in the root, one and two levels above.
                (&["in-file", "x"], Answer::Stays),
                (&["in-file", "f0", "x"], Answer::Stays),
                // A link to a file outside, one and two levels above.
                (&["out-file", "x"], Answer::Leaves),
                (&["out-file", "f0", "x"], Answer::Leaves),
                // A file reached through a link to a folder outside.
                (&["out-dir", "Top", "f0", "x"], Answer::Leaves),
                // A link to a folder outside.
                (&["out-dir", "x"], Answer::Leaves),
                (&["out-dir", "new", "x"], Answer::Leaves),
                // A link that leads nowhere.
                (&["dangling", "x"], Answer::Leaves),
                (&["dangling", "f0", "x"], Answer::Leaves),
                // A loop of links.
                (&["loop-a", "x"], Answer::Error),
                (&["loop-a", "f0", "x"], Answer::Error),
            ];
            for (names, expected) in rows {
                assert_eq!(answer(&root, names), expected, "{names:?}");
            }

            // A folder that cannot be read, where the system enforces
            // that for this process.
            let locked = root.join("locked");
            fs::create_dir(&locked).expect("folder");
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("lock");
            if fs::read_dir(&locked).is_err() {
                assert_eq!(answer(&root, &["locked", "a", "x"]), Answer::Error);
            }
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("unlock");
        }
    }
}
