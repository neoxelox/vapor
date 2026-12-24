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

/// The folders below which names are compared: each local sync root
/// in use, as the process holds it, once for each [`SyncRootClaim`].
static SYNC_ROOTS: std::sync::RwLock<Vec<PathBuf>> = std::sync::RwLock::new(Vec::new());

/// Declares `root` a sync root of this process until the claim drops.
/// [`stored_spelling`] then compares only what lies below it. Without
/// this, a folder above the root whose spelling changed (the root
/// itself renamed from `vapor` to `Vapor`) would make every file below
/// read as stored under another spelling: the spelling of a parent
/// outside the sync scope is not a fact about the file.
///
/// A root that no runtime uses must leave: a root above it would
/// otherwise never compare the names between the two.
pub fn claim_sync_root(root: &Path) -> SyncRootClaim {
    SYNC_ROOTS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(root.to_path_buf());
    SyncRootClaim {
        root: root.to_path_buf(),
    }
}

/// A sync root in use. Two holders can claim one root at the same time:
/// a drop removes one entry of the root, and the root stays while
/// another claim holds it.
#[must_use = "the root is a sync root only while the claim lives"]
pub struct SyncRootClaim {
    root: PathBuf,
}

impl Drop for SyncRootClaim {
    fn drop(&mut self) {
        let mut roots = SYNC_ROOTS
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(at) = roots.iter().position(|known| *known == self.root) {
            roots.swap_remove(at);
        }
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
/// has to tell the two apart. A link or a special file at `path` counts
/// as exact: it is outside the sync contract, so it is no entry that a
/// synced name could take the place of, and a link is never resolved.
///
/// Below a declared sync root only the components below that root are
/// compared. Elsewhere every component is.
pub fn stored_spelling(path: &Path) -> StoredSpelling {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return StoredSpelling::Absent;
    };
    if !metadata.is_dir() && !metadata.is_file() {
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
    // and says nothing about the entry. The widest key joins the two
    // spellings of a parent: with a narrow one, `Strasse/a.txt` would be
    // exact while the volume stores `Straße/a.txt`.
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
            (Some(wanted), Some(found)) if fold_name_fully(wanted) == fold_name_fully(found) => {
                differs = true;
            }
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

/// The first link on the way from `root` to `path`: an entry below the
/// root and above the path. Links are no part of a sync: with a link at
/// `root/a`, the path `root/a/x` names an item of another folder,
/// wherever the link leads, so no work reads, writes, or removes there.
/// The item at `path` can be a link itself: that one is an entry of the
/// folder it is in, and work that does not follow it stays in the root.
pub fn link_above(root: &Path, path: &Path) -> io::Result<Option<PathBuf>> {
    match path.parent() {
        Some(folder) if path != root => link_on_the_way(root, folder),
        _ => Ok(None),
    }
}

/// The first link among the names from `root` to `path`, the last name
/// included. A junction and a mount point of Windows are links too.
pub fn link_on_the_way(root: &Path, path: &Path) -> io::Result<Option<PathBuf>> {
    Ok(first_that_is_no_folder(root, path)?
        .filter(|(_, metadata)| metadata.file_type().is_symlink())
        .map(|(link, _)| link))
}

/// The first entry from `root` to `path`, the last name included, that
/// is no folder, with its metadata. Nothing of `root` is under it. Only
/// names below `root` count: the root itself can be reached through a
/// link. The look reads the metadata of each name and no content, and
/// follows no link. It ends at a name that is missing, as nothing is
/// under it. A root that cannot be read, and a path that is not written
/// below the root, are errors.
pub fn first_that_is_no_folder(
    root: &Path,
    path: &Path,
) -> io::Result<Option<(PathBuf, fs::Metadata)>> {
    let not_in_the_root = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not in {}", path.display(), root.display()),
        )
    };
    let below = path.strip_prefix(root).map_err(|_| not_in_the_root())?;
    if below
        .components()
        .any(|name| !matches!(name, Component::Normal(_)))
    {
        return Err(not_in_the_root());
    }
    fs::metadata(root)?;
    let mut at = root.to_path_buf();
    for name in below {
        at.push(name);
        match fs::symlink_metadata(&at) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(metadata) => return Ok(Some((at, metadata))),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(None)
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

/// `name` in the composed form (NFC): the key that the two Unicode forms of
/// a name share on a volume that keeps capitals apart.
pub fn compose_name(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.nfc().collect()
}

/// `name` in the other form (NFD), with each accent as a character of its
/// own.
pub fn take_name_apart(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.nfd().collect()
}

/// The key that two spellings of one name share on APFS, which folds more
/// than [`fold_name`]: the full case folding of Unicode. `straße` and
/// `STRASSE` share it, and so do the two small sigmas. Another volume folds
/// less and can hold two such names side by side. So this key says only that
/// two spellings can be one name, and the disk says whether they are.
pub fn fold_name_fully(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    if name.is_ascii() {
        return name.to_ascii_lowercase();
    }
    let upper = |letter: char| {
        // The one letter that folds to itself and has the capital of
        // another one, `i`.
        let stays = (letter == 'ı').then_some(letter);
        let capital = stays.is_none().then(|| letter.to_uppercase());
        stays.into_iter().chain(capital.into_iter().flatten())
    };
    // Taken apart first, as APFS does: the iota below `ῃ` is a mark there,
    // which comes after each other mark, and its capital is a letter. The
    // way through upper case gives the full folding.
    name.nfd()
        .flat_map(char::to_lowercase)
        .flat_map(upper)
        .flat_map(char::to_lowercase)
        .nfc()
        .collect()
}

/// Two stored names are the text that was asked for, each in a Unicode
/// form of its own. They look the same, so the message writes the
/// letters that differ as code points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TwoNames<'a>(pub &'a str, pub &'a str);

impl std::fmt::Display for TwoNames<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "`{}` and `{}` have names that differ only in their Unicode form",
            self.0.escape_default(),
            self.1.escape_default()
        )
    }
}

/// The name in `stored` that is the text `given`, in any Unicode form.
/// An argument can arrive in another form than the one it was read in:
/// on macOS an app decomposes the accents of each argument that it
/// gives to a process. So with two such names the one that is equal
/// byte for byte can be the wrong one, and neither is taken.
pub fn stored_name<'a>(
    given: &str,
    stored: impl IntoIterator<Item = &'a str>,
) -> Result<Option<&'a str>, TwoNames<'a>> {
    use unicode_normalization::UnicodeNormalization;
    let mut same = stored.into_iter().filter(|name| name.nfc().eq(given.nfc()));
    match (same.next(), same.next()) {
        (Some(first), Some(second)) => Err(TwoNames(first, second)),
        (first, _) => Ok(first),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A link to a folder: a symbolic link, and on Windows a junction,
    /// which needs no privilege.
    fn link_to_folder(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("a symbolic link");
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .expect("mklink");
            assert!(made.status.success(), "{made:?}");
        }
    }

    #[test]
    fn a_link_below_the_root_is_found_wherever_it_leads_and_one_above_it_is_not() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let base = canonicalize(temp.path()).expect("canonicalize");
        let root = base.join("root");
        let docs = root.join("docs");
        fs::create_dir_all(&docs).expect("folders");
        fs::create_dir_all(base.join("outside").join("sub")).expect("folders outside");
        fs::write(root.join("file.txt"), b"x").expect("file");
        link_to_folder(&docs, &root.join("inside"));
        link_to_folder(&base.join("outside"), &docs.join("away"));
        // A root on another disk is reached through a link like this.
        let alias = base.join("alias");
        link_to_folder(&root, &alias);

        for root in [&root, &alias] {
            let below = |names: &[&str]| {
                names
                    .iter()
                    .fold(root.clone(), |path, name| path.join(name))
            };
            // The names to look at, the first link of them, and whether
            // that link is above the last name.
            for (names, link, above) in [
                (&[][..], None, false),
                (&["docs", "a.txt"], None, false),
                (&["not", "there"], None, false),
                (&["file.txt", "under", "a file"], None, false),
                (&["inside"], Some(&["inside"][..]), false),
                (&["inside", "a.txt"], Some(&["inside"]), true),
                (&["docs", "away"], Some(&["docs", "away"]), false),
                (
                    &["docs", "away", "sub", "a.txt"],
                    Some(&["docs", "away"]),
                    true,
                ),
            ] {
                let path = below(names);
                let link = link.map(below);
                assert_eq!(
                    link_on_the_way(root, &path).expect("look"),
                    link,
                    "{names:?}"
                );
                assert_eq!(
                    link_above(root, &path).expect("look"),
                    link.filter(|_| above),
                    "{names:?}"
                );
            }
        }
        let (first, metadata) = first_that_is_no_folder(&root, &root.join("file.txt").join("a"))
            .expect("look")
            .expect("the file is on the way");
        assert_eq!(first, root.join("file.txt"));
        assert!(metadata.is_file());
    }

    #[test]
    fn a_stored_name_is_found_in_each_unicode_form_and_two_of_one_text_are_refused() {
        const COMPOSED: &str = "caf\u{e9}.txt";
        const DECOMPOSED: &str = "cafe\u{301}.txt";
        // A letter with two marks, in the two orders.
        const MARKS: [&str; 2] = ["q\u{307}\u{323}", "q\u{323}\u{307}"];
        for (given, stored, found) in [
            (COMPOSED, &["a.txt", COMPOSED][..], Ok(Some(COMPOSED))),
            (DECOMPOSED, &["a.txt", COMPOSED], Ok(Some(COMPOSED))),
            (COMPOSED, &[DECOMPOSED], Ok(Some(DECOMPOSED))),
            (MARKS[0], &[MARKS[1]], Ok(Some(MARKS[1]))),
            // The case of a letter is a part of the name.
            ("Caf\u{e9}.txt", &[COMPOSED], Ok(None)),
            ("cafe.txt", &[COMPOSED, DECOMPOSED], Ok(None)),
            (COMPOSED, &[], Ok(None)),
            (
                COMPOSED,
                &[COMPOSED, DECOMPOSED],
                Err(TwoNames(COMPOSED, DECOMPOSED)),
            ),
            (
                DECOMPOSED,
                &[COMPOSED, "a.txt", DECOMPOSED],
                Err(TwoNames(COMPOSED, DECOMPOSED)),
            ),
        ] {
            assert_eq!(
                stored_name(given, stored.iter().copied()),
                found,
                "{given:?} in {stored:?}"
            );
        }
        assert_eq!(
            TwoNames(COMPOSED, DECOMPOSED).to_string(),
            "`caf\\u{e9}.txt` and `cafe\\u{301}.txt` have names that differ only in their Unicode \
             form"
        );
    }

    /// The spellings that APFS takes for one name share a key, also
    /// where one step to lower case tells them apart.
    #[test]
    fn a_name_folds_by_the_full_case_folding_of_unicode() {
        for (one, other) in [
            ("Readme.MD", "readme.md"),
            ("caf\u{e9}", "CAFE\u{301}"),
            ("οδος", "ΟΔΟΣ"),
            ("straße", "STRASSE"),
            ("straße", "STRA\u{1e9e}E"),
            // One letter with two marks, and its capital as three
            // characters.
            ("\u{390}", "\u{399}\u{308}\u{301}"),
            ("\u{1fc3}\u{1df4}", "\u{397}\u{1df4}\u{399}"),
            // A ligature, the long s, and the sign for kelvin.
            ("\u{fb01}le", "FILE"),
            ("\u{17f}et", "SET"),
            ("300\u{212a}", "300k"),
        ] {
            assert_eq!(
                fold_name_fully(one),
                fold_name_fully(other),
                "{one} and {other}"
            );
        }
        for (one, other) in [("cafe", "caf\u{e9}"), ("strase", "straße"), ("ı", "i")] {
            assert_ne!(
                fold_name_fully(one),
                fold_name_fully(other),
                "{one} and {other}"
            );
        }
    }

    /// What does not sync has no spelling that a synced name differs
    /// from, so no synced name gets another name for it.
    #[cfg(unix)]
    #[test]
    fn a_link_and_a_pipe_count_as_spelled_exactly() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let base = canonicalize(temp.path()).expect("canonicalize");
        fs::write(base.join("File"), b"x").expect("file");
        if !base.join("FILE").exists() {
            return;
        }
        link_to_folder(&base, &base.join("Link"));
        let made = std::process::Command::new("mkfifo")
            .arg(base.join("Pipe"))
            .status()
            .expect("mkfifo");
        assert!(made.success());
        for (name, spelled) in [
            ("FILE", StoredSpelling::Other(base.join("File"))),
            ("LINK", StoredSpelling::Exact),
            ("PIPE", StoredSpelling::Exact),
        ] {
            assert_eq!(stored_spelling(&base.join(name)), spelled, "{name}");
        }
    }

    /// The name of a folder above the entry is compared by each spelling
    /// that a volume can take for it, also where no step to lower case
    /// joins the two.
    #[test]
    fn a_folder_above_is_another_spelling_whatever_the_volume_folds() {
        for (stored, asked) in [
            ("Photos", "photos"),
            ("Straße", "Strasse"),
            ("οδος", "ΟΔΟΣ"),
            ("ﬁnance", "finance"),
            ("Cafe\u{301}", "CAF\u{c9}"),
        ] {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let base = canonicalize(temp.path()).expect("canonicalize");
            let file = base.join(stored).join("sub/a.txt");
            fs::create_dir_all(base.join(stored).join("sub")).expect("folders");
            fs::write(&file, b"x").expect("file");
            if !base.join(asked).exists() {
                // This volume keeps the two names apart.
                continue;
            }
            assert_eq!(stored_spelling(&file), StoredSpelling::Exact, "{stored}");
            assert_eq!(
                stored_spelling(&base.join(asked).join("sub/a.txt")),
                StoredSpelling::Other(file),
                "{asked}"
            );
        }
    }

    #[test]
    fn a_root_leaves_with_its_last_claim_and_the_root_above_it_compares_its_name() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let base = canonicalize(temp.path()).expect("canonicalize");
        let vapor = base.join("Vapor");
        let work = vapor.join("Work");
        fs::create_dir_all(&work).expect("folders");
        fs::write(work.join("a.txt"), b"x").expect("file");
        fs::rename(&work, vapor.join("work")).expect("respell");
        if !work.exists() {
            // This volume keeps the two spellings apart.
            return;
        }
        let _above = claim_sync_root(&vapor);
        let first = claim_sync_root(&work);
        let second = claim_sync_root(&work);
        // The name of a root is not compared.
        assert_eq!(stored_spelling(&work.join("a.txt")), StoredSpelling::Exact);
        drop(first);
        assert_eq!(stored_spelling(&work.join("a.txt")), StoredSpelling::Exact);
        drop(second);
        assert_eq!(
            stored_spelling(&work.join("a.txt")),
            StoredSpelling::Other(vapor.join("work").join("a.txt"))
        );
        assert_eq!(
            stored_spelling(&work),
            StoredSpelling::Other(vapor.join("work"))
        );
    }

    #[test]
    fn a_path_that_is_not_below_a_root_that_is_there_is_an_error() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let root = temp.path().join("root");
        fs::create_dir(&root).expect("root");
        for (root, path) in [
            (&root, temp.path().join("other").join("a.txt")),
            (&root, root.join("docs").join("..").join("..").join("a.txt")),
            (
                &temp.path().join("gone"),
                temp.path().join("gone").join("a.txt"),
            ),
        ] {
            assert!(link_above(root, &path).is_err(), "{}", path.display());
        }
    }

    #[cfg(windows)]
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

    #[cfg(windows)]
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
        BehindALink,
        Error,
    }

    fn answer(root: &Path, names: &[&str]) -> Answer {
        let path = names
            .iter()
            .fold(root.to_path_buf(), |path, name| path.join(name));
        match link_above(root, &path) {
            Ok(None) => Answer::Stays,
            Ok(Some(_)) => Answer::BehindALink,
            Err(_) => Answer::Error,
        }
    }

    #[test]
    fn the_first_entry_that_is_no_folder_decides_whether_a_path_is_behind_a_link() {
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
            // A path that is not written below the root names nothing
            // of it, whatever it leads to.
            (&["..", "outside", "x"], Answer::Error),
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
                // A link to a file in the root, one and two levels
                // above: a link is refused wherever it leads, also to
                // another place in the root.
                (&["in-file", "x"], Answer::BehindALink),
                (&["in-file", "f0", "x"], Answer::BehindALink),
                // A link to a file outside, one and two levels above.
                (&["out-file", "x"], Answer::BehindALink),
                (&["out-file", "f0", "x"], Answer::BehindALink),
                // A file reached through a link to a folder outside.
                (&["out-dir", "Top", "f0", "x"], Answer::BehindALink),
                // A link to a folder outside.
                (&["out-dir", "x"], Answer::BehindALink),
                (&["out-dir", "new", "x"], Answer::BehindALink),
                // A link that leads nowhere.
                (&["dangling", "x"], Answer::BehindALink),
                (&["dangling", "f0", "x"], Answer::BehindALink),
                // A loop of links: the first link decides, and no link
                // is followed.
                (&["loop-a", "x"], Answer::BehindALink),
                (&["loop-a", "f0", "x"], Answer::BehindALink),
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
