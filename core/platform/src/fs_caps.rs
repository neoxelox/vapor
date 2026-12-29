//! Filesystem capabilities trait + per-OS native implementation.
//!
//! See `docs/architecture/platform-abstractions.md` §`FilesystemCapabilities`.
//! The trait ships with an in-memory fake plus the metadata-tag API
//! (xattr on macOS/Linux; ADS on Windows once its native support
//! lands) that op-id tagging and the self-write cache consume.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use vapor_shared::new_name;

use crate::fs_ops::{VolumeId, volume_of};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaseSensitivity {
    /// Filesystem distinguishes between `Foo.txt` and `foo.txt`.
    Sensitive,
    /// Filesystem treats both as the same path.
    Insensitive,
}

pub trait FilesystemCapabilities: Send + Sync {
    /// Whether the filesystem supports extended attributes (xattr on
    /// macOS / Linux, ADS on Windows). When `false`, callers fall back
    /// to side-files for op-id metadata.
    fn supports_xattr(&self) -> bool;

    /// Filesystem case-sensitivity default. Loop-prevention and
    /// conflict-path derivation must respect this.
    fn case_sensitivity(&self) -> CaseSensitivity;

    /// Case sensitivity of the volume that holds `path`, which must
    /// exist. The host default answers for the volumes an OS formats by
    /// default; a case-sensitive volume on macOS and a case-folding
    /// one elsewhere answer for themselves where the OS can say. When
    /// it cannot, the host default stands.
    fn case_sensitivity_at(&self, _path: &Path) -> CaseSensitivity {
        self.case_sensitivity()
    }

    /// Whether the volume that holds `path` can take the composed and
    /// the decomposed Unicode form of a name (`café`) for one name. It is
    /// apart from case: a case-sensitive APFS volume keeps capitals
    /// apart and folds the forms. A yes is no proof for a volume that the
    /// OS does not format by default: the disk says it for each name.
    fn folds_unicode_forms_at(&self, path: &Path) -> bool;

    /// Whether the volume of the folder `folder`, which must exist, refuses
    /// `name` for a file or a folder: the name is too long, or it has a
    /// letter that the system does not know yet. The length costs one look.
    /// A letter is tried with an empty file in a folder of Vapor's own, only
    /// one that can be unknown ([`new_name::can_be_unknown`]), and one time.
    /// `false` when the volume gives another answer: the caller then tries the
    /// file itself.
    fn refuses_name(&self, folder: &Path, name: &str) -> bool;

    /// Reads a metadata tag from `path`. `Ok(None)` when the tag is
    /// absent; `Err` when the filesystem cannot answer (unsupported,
    /// permission, missing file).
    fn read_tag(&self, path: &Path, name: &str) -> io::Result<Option<String>>;

    /// Writes a metadata tag onto `path`. Callers treat
    /// `Unsupported` / `PermissionDenied` / read-only errors as the
    /// signal to fall back to a side-file (`data-flow.md §Loop
    /// prevention`).
    fn write_tag(&self, path: &Path, name: &str, value: &str) -> io::Result<()>;

    /// Removes a metadata tag; removing an absent tag is `Ok`.
    fn remove_tag(&self, path: &Path, name: &str) -> io::Result<()>;
}

/// In-memory `FilesystemCapabilities` for tests. Defaults: xattr
/// supported, case-sensitive: matches the typical Linux ext4 / xfs
/// default, which keeps the Unicode forms of a name apart too. Tests
/// override either toggle to assert per-OS behavior;
/// flipping `supports_xattr` off makes every tag write fail with
/// `Unsupported` so side-file fallback paths are exercisable.
#[derive(Debug)]
pub struct InMemoryFilesystemCapabilities {
    inner: Mutex<InMemoryFilesystemCapabilitiesInner>,
}

#[derive(Debug)]
struct InMemoryFilesystemCapabilitiesInner {
    supports_xattr: bool,
    case_sensitivity: CaseSensitivity,
    unknown_letters: Vec<char>,
    tags: BTreeMap<(PathBuf, String), String>,
}

impl Default for InMemoryFilesystemCapabilities {
    fn default() -> Self {
        Self::new(true, CaseSensitivity::Sensitive)
    }
}

impl InMemoryFilesystemCapabilities {
    pub fn new(supports_xattr: bool, case_sensitivity: CaseSensitivity) -> Self {
        Self {
            inner: Mutex::new(InMemoryFilesystemCapabilitiesInner {
                supports_xattr,
                case_sensitivity,
                unknown_letters: Vec::new(),
                tags: BTreeMap::new(),
            }),
        }
    }

    pub fn set_supports_xattr(&self, supports_xattr: bool) {
        self.lock().supports_xattr = supports_xattr;
    }

    pub fn set_case_sensitivity(&self, case_sensitivity: CaseSensitivity) {
        self.lock().case_sensitivity = case_sensitivity;
    }

    /// The letters that the volume refuses in a name.
    pub fn set_unknown_letters(&self, letters: impl IntoIterator<Item = char>) {
        self.lock().unknown_letters = letters.into_iter().collect();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, InMemoryFilesystemCapabilitiesInner> {
        self.inner
            .lock()
            .expect("InMemoryFilesystemCapabilities mutex poisoned")
    }
}

impl FilesystemCapabilities for InMemoryFilesystemCapabilities {
    fn supports_xattr(&self) -> bool {
        self.lock().supports_xattr
    }

    fn case_sensitivity(&self) -> CaseSensitivity {
        self.lock().case_sensitivity
    }

    fn folds_unicode_forms_at(&self, _path: &Path) -> bool {
        false
    }

    fn refuses_name(&self, _folder: &Path, name: &str) -> bool {
        let unknown = &self.lock().unknown_letters;
        name.encode_utf16().count() > new_name::LONGEST_ON_A_DISK
            || name.chars().any(|letter| unknown.contains(&letter))
    }

    fn read_tag(&self, path: &Path, name: &str) -> io::Result<Option<String>> {
        let inner = self.lock();
        if !inner.supports_xattr {
            return Err(unsupported_tag_error());
        }
        Ok(inner
            .tags
            .get(&(path.to_path_buf(), name.to_string()))
            .cloned())
    }

    fn write_tag(&self, path: &Path, name: &str, value: &str) -> io::Result<()> {
        let mut inner = self.lock();
        if !inner.supports_xattr {
            return Err(unsupported_tag_error());
        }
        inner
            .tags
            .insert((path.to_path_buf(), name.to_string()), value.to_string());
        Ok(())
    }

    fn remove_tag(&self, path: &Path, name: &str) -> io::Result<()> {
        let mut inner = self.lock();
        if !inner.supports_xattr {
            return Err(unsupported_tag_error());
        }
        inner.tags.remove(&(path.to_path_buf(), name.to_string()));
        Ok(())
    }
}

fn unsupported_tag_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "filesystem does not support metadata tags",
    )
}

/// Native `FilesystemCapabilities`. Compile-time default for the
/// current host, with the Unix xattr bridge live; the Windows ADS
/// bridge is not implemented yet, until then Windows reports no
/// xattr support and every tag call returns `Unsupported`, which routes
/// callers onto the side-file fallback.
///
/// Per-OS defaults reflect the documented matrix in
/// `docs/architecture/platform-abstractions.md`:
///
/// | OS | xattr | case | Unicode forms |
/// |---|---|---|---|
/// | macOS | yes | insensitive (APFS / HFS+ default) | folded (each APFS and HFS+ volume) |
/// | Linux | yes (ext4/xfs/btrfs typical) | sensitive | kept apart |
/// | Windows | no (ADS lands later) | insensitive | kept apart (NTFS) |
#[derive(Debug)]
pub struct NativeFilesystemCapabilities {
    supports_xattr: bool,
    case_sensitivity: CaseSensitivity,
}

impl Default for NativeFilesystemCapabilities {
    fn default() -> Self {
        Self::for_current_host()
    }
}

impl NativeFilesystemCapabilities {
    #[cfg(target_os = "macos")]
    pub fn for_current_host() -> Self {
        Self {
            supports_xattr: true,
            case_sensitivity: CaseSensitivity::Insensitive,
        }
    }

    #[cfg(target_os = "linux")]
    pub fn for_current_host() -> Self {
        Self {
            supports_xattr: true,
            case_sensitivity: CaseSensitivity::Sensitive,
        }
    }

    #[cfg(target_os = "windows")]
    pub fn for_current_host() -> Self {
        Self {
            supports_xattr: false,
            case_sensitivity: CaseSensitivity::Insensitive,
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    pub fn for_current_host() -> Self {
        Self {
            supports_xattr: false,
            case_sensitivity: CaseSensitivity::Sensitive,
        }
    }
}

impl FilesystemCapabilities for NativeFilesystemCapabilities {
    fn supports_xattr(&self) -> bool {
        self.supports_xattr
    }

    fn case_sensitivity(&self) -> CaseSensitivity {
        self.case_sensitivity
    }

    #[cfg(target_os = "macos")]
    fn case_sensitivity_at(&self, path: &Path) -> CaseSensitivity {
        volume_case_sensitivity(path).unwrap_or(self.case_sensitivity)
    }

    /// No call of macOS says it for a volume, so a volume of another kind
    /// than APFS and HFS+ gets a yes too. After a wrong yes the caller
    /// only reads the disk for nothing. After a wrong no, a cloud file
    /// could land in a folder that a rule hides.
    fn folds_unicode_forms_at(&self, _path: &Path) -> bool {
        cfg!(target_os = "macos")
    }

    fn refuses_name(&self, folder: &Path, name: &str) -> bool {
        static LETTERS: Letters = Letters(Mutex::new(BTreeMap::new()));
        match std::fs::symlink_metadata(folder.join(name)) {
            Ok(_) => false,
            Err(error) if is_about_the_name(&error) => true,
            Err(_) => (name.chars())
                .filter(|letter| new_name::can_be_unknown(*letter))
                .any(|letter| {
                    volume_of(folder).is_ok_and(|volume| {
                        LETTERS.refuse(letter, folder, volume, || {
                            refuses_a_new_file(folder, &letter.to_string())
                        })
                    })
                }),
        }
    }

    #[cfg(unix)]
    fn read_tag(&self, path: &Path, name: &str) -> io::Result<Option<String>> {
        match xattr::get(path, native_tag_name(name).as_ref()) {
            Ok(Some(bytes)) => Ok(Some(String::from_utf8(bytes).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "metadata tag is not UTF-8")
            })?)),
            Ok(None) => Ok(None),
            Err(error) => Err(error),
        }
    }

    #[cfg(unix)]
    fn write_tag(&self, path: &Path, name: &str, value: &str) -> io::Result<()> {
        xattr::set(path, native_tag_name(name).as_ref(), value.as_bytes())
    }

    #[cfg(unix)]
    fn remove_tag(&self, path: &Path, name: &str) -> io::Result<()> {
        match xattr::remove(path, native_tag_name(name).as_ref()) {
            Ok(()) => Ok(()),
            // Removing an absent tag is convergence, not failure,
            // including on filesystems that cannot hold tags at all
            // (there is definitionally nothing to remove).
            Err(error) if error.raw_os_error() == Some(NO_ATTR_ERRNO) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Unsupported => Ok(()),
            Err(error) => Err(error),
        }
    }

    #[cfg(not(unix))]
    fn read_tag(&self, _path: &Path, _name: &str) -> io::Result<Option<String>> {
        Err(unsupported_tag_error())
    }

    #[cfg(not(unix))]
    fn write_tag(&self, _path: &Path, _name: &str, _value: &str) -> io::Result<()> {
        Err(unsupported_tag_error())
    }

    #[cfg(not(unix))]
    fn remove_tag(&self, _path: &Path, _name: &str) -> io::Result<()> {
        Err(unsupported_tag_error())
    }
}

/// Whether a call failed because no entry can have the name that it was asked
/// for.
fn is_about_the_name(error: &io::Error) -> bool {
    #[cfg(unix)]
    let is_no_text_for_it = error.raw_os_error() == Some(libc::EILSEQ);
    #[cfg(not(unix))]
    let is_no_text_for_it = false;
    is_no_text_for_it
        || matches!(
            error.kind(),
            io::ErrorKind::InvalidFilename | io::ErrorKind::InvalidInput
        )
}

/// What the volume of a folder says of each letter that was tried there. No letter
/// is tried a second time, so a folder of names with one emoji costs one file and
/// not thousands.
struct Letters(Mutex<BTreeMap<(char, PathBuf), (VolumeId, bool)>>);

impl Letters {
    /// Whether `volume`, the one of `folder`, refuses `letter`, which `tries` finds
    /// out. An error is no answer, and the letter is tried again.
    fn refuse(
        &self,
        letter: char,
        folder: &Path,
        volume: VolumeId,
        tries: impl FnOnce() -> io::Result<bool>,
    ) -> bool {
        let known = || self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let key = (letter, folder.to_path_buf());
        if let Some((of, refused)) = known().get(&key)
            && *of == volume
        {
            return *refused;
        }
        let answer = tries();
        if let Ok(refused) = answer {
            known().insert(key, (volume, refused));
        }
        answer.unwrap_or(false)
    }
}

/// Tries an empty file named `name` in a folder of Vapor's own inside `folder`,
/// which goes again. APFS refuses a letter that it does not know only for a new
/// entry, and a look at the name says that nothing is there.
fn refuses_a_new_file(folder: &Path, name: &str) -> io::Result<bool> {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let own = folder.join(format!(
        "{}name-{}-{}",
        vapor_shared::constants::provider::TEMP_FILE_PREFIX,
        std::process::id(),
        COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir(&own)?;
    let tried = own.join(name);
    let answer = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tried);
    if answer.is_ok() {
        let _ = std::fs::remove_file(&tried);
    }
    let _ = crate::fs_ops::remove_empty_folder(&own);
    match answer {
        Ok(_) => Ok(false),
        Err(error) if is_about_the_name(&error) => Ok(true),
        Err(error) => Err(error),
    }
}

/// What the volume of `path` says about case, through `pathconf`.
/// `None` when the call fails (the path is gone, the filesystem does
/// not answer).
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn volume_case_sensitivity(path: &Path) -> Option<CaseSensitivity> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c_path` is a NUL-terminated string that outlives the
    // call, and `pathconf` only reads it.
    let answer = unsafe { libc::pathconf(c_path.as_ptr(), libc::_PC_CASE_SENSITIVE) };
    match answer {
        0 => Some(CaseSensitivity::Insensitive),
        1 => Some(CaseSensitivity::Sensitive),
        _ => None,
    }
}

/// Linux user-space extended attributes require the `user.` namespace
/// prefix: an un-namespaced name is rejected by the kernel with
/// `EOPNOTSUPP` regardless of filesystem support. macOS accepts
/// arbitrary reverse-DNS names directly. The trait-level tag name stays
/// portable (`sh.arn.vapor.op-id`); the prefix is a Linux storage
/// detail.
#[cfg(all(unix, not(target_os = "macos")))]
fn native_tag_name(name: &str) -> std::borrow::Cow<'_, str> {
    std::borrow::Cow::Owned(format!("user.{name}"))
}
#[cfg(target_os = "macos")]
fn native_tag_name(name: &str) -> std::borrow::Cow<'_, str> {
    std::borrow::Cow::Borrowed(name)
}

/// `ENOATTR` on macOS (93); Linux reports absent attributes as `ENODATA`
/// (61). Both mean "tag was not there", which `remove_tag` treats as
/// success.
#[cfg(target_os = "macos")]
const NO_ATTR_ERRNO: i32 = 93;
#[cfg(all(unix, not(target_os = "macos")))]
const NO_ATTR_ERRNO: i32 = 61;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_volume_answers_for_its_own_case_sensitivity() {
        let temp = tempfile::TempDir::new().expect("temp");
        std::fs::write(temp.path().join("Name.txt"), b"x").expect("seed");
        // What the volume does: the other spelling reaches the file, or
        // it does not.
        let folds = temp.path().join("name.txt").exists();
        let native = NativeFilesystemCapabilities::for_current_host();
        let answered = native.case_sensitivity_at(temp.path());
        if cfg!(target_os = "macos") {
            let expected = if folds {
                CaseSensitivity::Insensitive
            } else {
                CaseSensitivity::Sensitive
            };
            assert_eq!(answered, expected, "the probe reads the volume");
        } else {
            assert_eq!(
                answered,
                native.case_sensitivity(),
                "the host default stands"
            );
        }
        // A path that is gone gets the host default, never a guess.
        assert_eq!(
            native.case_sensitivity_at(&temp.path().join("missing/deeper")),
            native.case_sensitivity()
        );
    }

    #[test]
    fn the_answer_about_unicode_forms_is_what_the_volume_does() {
        let temp = tempfile::TempDir::new().expect("temp");
        std::fs::write(temp.path().join("caf\u{e9}"), b"x").expect("seed");
        assert_eq!(
            NativeFilesystemCapabilities::for_current_host().folds_unicode_forms_at(temp.path()),
            temp.path().join("cafe\u{301}").exists()
        );
    }

    /// What each implementation holds to for a name that the volume refuses, and
    /// that nothing of the question stays in the folder.
    fn exercise_name_contract(caps: &dyn FilesystemCapabilities, folder: &Path, unknown: bool) {
        let refused = |name: &str| caps.refuses_name(folder, name);
        for name in [
            "a.txt",
            "caf\u{e9}.txt",
            "cafe\u{301}.txt",
            "\u{1f600}.txt",
            " ",
            "a:b?",
        ] {
            assert!(cfg!(windows) || !refused(name), "{name:?}");
        }
        assert!(!refused(&"a".repeat(255)));
        assert!(refused(&"a".repeat(256)));
        assert_eq!(refused("a\u{378}.txt"), unknown);
        let left = std::fs::read_dir(folder).expect("the folder").count();
        assert_eq!(left, 0, "the question leaves nothing");
    }

    #[test]
    fn the_volume_says_which_names_it_refuses() {
        let temp = tempfile::TempDir::new().expect("temp");
        let caps = InMemoryFilesystemCapabilities::default();
        exercise_name_contract(&caps, temp.path(), false);
        caps.set_unknown_letters(['\u{378}']);
        exercise_name_contract(&caps, temp.path(), true);
        // The disk is asked for the letter: APFS does not know it, and other
        // disks do not look.
        let takes_it = std::fs::write(temp.path().join("a\u{378}.txt"), b"").is_ok();
        let _ = std::fs::remove_file(temp.path().join("a\u{378}.txt"));
        let native = NativeFilesystemCapabilities::for_current_host();
        exercise_name_contract(&native, temp.path(), !takes_it);
    }

    #[test]
    fn a_letter_is_tried_one_time_for_each_folder() {
        let letters = Letters(Mutex::default());
        let ask = |letter: char, folder: &str, tries: fn() -> io::Result<bool>| {
            let volume = volume_of(Path::new(".")).expect("the volume");
            letters.refuse(letter, Path::new(folder), volume, tries)
        };
        assert!(!ask('a', "x", || Err(
            io::ErrorKind::PermissionDenied.into()
        )));
        assert!(ask('a', "x", || Ok(true)), "an error was no answer");
        assert!(!ask('b', "x", || Ok(false)));
        assert!(ask('a', "x", || panic!("the volume refused it")));
        assert!(!ask('b', "x", || panic!("the volume took it")));
        assert!(ask('b', "y", || Ok(true)), "another disk can be there");
    }

    #[test]
    fn in_memory_caps_default_matches_typical_linux_ext4() {
        let caps = InMemoryFilesystemCapabilities::default();
        assert!(caps.supports_xattr());
        assert_eq!(caps.case_sensitivity(), CaseSensitivity::Sensitive);
    }

    #[test]
    fn in_memory_caps_setters_round_trip() {
        let caps = InMemoryFilesystemCapabilities::default();
        caps.set_supports_xattr(false);
        caps.set_case_sensitivity(CaseSensitivity::Insensitive);
        assert!(!caps.supports_xattr());
        assert_eq!(caps.case_sensitivity(), CaseSensitivity::Insensitive);
    }

    /// What every implementation holds to for the tags of a file that
    /// exists. A volume with no room for a tag refuses the first write
    /// with `Unsupported` or `PermissionDenied`, and the caller then
    /// keeps the tag in a side-file: nothing more is asked of it here.
    fn exercise_tag_contract(caps: &dyn FilesystemCapabilities, file: &Path) {
        let tag = "sh.arn.vapor.contract";
        let other = "sh.arn.vapor.contract-other";
        match caps.write_tag(file, tag, "op-1") {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
                ) =>
            {
                return;
            }
            Err(error) => panic!("unexpected failure of a tag write: {error}"),
        }
        assert_eq!(
            caps.read_tag(file, tag).expect("read"),
            Some("op-1".to_string())
        );
        // A second write replaces the value, and a tag of another name
        // is another tag.
        caps.write_tag(file, tag, "op-2 \u{2713}")
            .expect("overwrite");
        assert_eq!(
            caps.read_tag(file, tag).expect("read"),
            Some("op-2 \u{2713}".to_string())
        );
        assert_eq!(caps.read_tag(file, other).expect("read"), None);
        caps.write_tag(file, other, "kept").expect("write");
        caps.remove_tag(file, tag).expect("remove");
        assert_eq!(caps.read_tag(file, tag).expect("read"), None);
        assert_eq!(
            caps.read_tag(file, other).expect("read"),
            Some("kept".to_string())
        );
        // Removing a tag that is not there is convergence.
        caps.remove_tag(file, tag).expect("remove again");
        caps.remove_tag(file, other).expect("cleanup");
    }

    #[test]
    fn the_fake_tags_satisfy_the_contract() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("tagged.txt");
        std::fs::write(&file, b"payload").expect("seed file");
        exercise_tag_contract(&InMemoryFilesystemCapabilities::default(), &file);
    }

    #[test]
    fn the_native_tags_satisfy_the_contract() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("tagged.txt");
        std::fs::write(&file, b"payload").expect("seed file");
        exercise_tag_contract(&NativeFilesystemCapabilities::for_current_host(), &file);
    }

    #[test]
    fn in_memory_tags_fail_as_unsupported_when_xattr_disabled() {
        let caps = InMemoryFilesystemCapabilities::new(false, CaseSensitivity::Sensitive);
        let path = Path::new("/tmp/file.txt");
        let error = caps
            .write_tag(path, "op-id", "abc123")
            .expect_err("must reject");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_caps_on_macos_default_to_insensitive_with_xattr_support() {
        let caps = NativeFilesystemCapabilities::for_current_host();
        assert!(caps.supports_xattr());
        assert_eq!(caps.case_sensitivity(), CaseSensitivity::Insensitive);
    }
}
