//! Op-id tagging with xattr-primary + side-file fallback.
//!
//! Semantics per `docs/architecture/data-flow.md §Loop prevention`:
//! writes attempt the platform metadata tag (xattr / ADS) first; when
//! the filesystem cannot hold one (`Unsupported`, `PermissionDenied`,
//! read-only), the fallback side-file `{path}.vapor-meta.json` is
//! written atomically next to the payload. Reads check the xattr first,
//! then the side-file; when both exist the xattr wins.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use vapor_platform::fs_caps::FilesystemCapabilities;
use vapor_shared::constants;

/// Where a tag write ended up.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpIdTagLocation {
    Xattr,
    SideFile,
}

/// Side-file wire shape. JSON so future fields (content hash, device
/// id) can be added without a format break.
#[derive(Debug, Serialize, Deserialize)]
struct SideFilePayload {
    #[serde(rename = "opId")]
    op_id: String,
}

/// The content of the side-file that [`OpIdTagStore::write_side_file`]
/// wrote over, when there was one.
#[derive(Debug)]
pub struct ReplacedSideFile(Option<String>);

#[derive(Clone)]
pub struct OpIdTagStore {
    caps: Arc<dyn FilesystemCapabilities>,
}

impl OpIdTagStore {
    pub fn new(caps: Arc<dyn FilesystemCapabilities>) -> Self {
        Self { caps }
    }

    /// The side-file path for `path`: `{path}.vapor-meta.json`.
    pub fn side_file_path(path: &Path) -> PathBuf {
        let mut file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        file_name.push_str(constants::provider::OP_ID_SIDE_FILE_SUFFIX);
        path.with_file_name(file_name)
    }

    /// Whether `path` names a Vapor op-id side-file. Providers hide
    /// these from enumeration and changes feeds.
    pub fn is_side_file(path: &Path) -> bool {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(constants::provider::OP_ID_SIDE_FILE_SUFFIX))
    }

    /// Writes the op-id tag for `path`, falling back to the side-file
    /// when the filesystem cannot hold an xattr.
    pub fn write_op_id(&self, path: &Path, op_id: &str) -> io::Result<OpIdTagLocation> {
        match self
            .caps
            .write_tag(path, constants::provider::OP_ID_XATTR_NAME, op_id)
        {
            Ok(()) => Ok(OpIdTagLocation::Xattr),
            Err(error) if xattr_fallback_applies(&error) => {
                self.write_side_file(path, op_id)?;
                Ok(OpIdTagLocation::SideFile)
            }
            Err(error) => Err(error),
        }
    }

    /// Reads the op-id tag for `path`. Xattr wins over the side-file;
    /// unreadable/absent tags read as `None` (loop prevention then
    /// falls back to content-hash correlation).
    pub fn read_op_id(&self, path: &Path) -> Option<String> {
        if let Ok(Some(value)) = self
            .caps
            .read_tag(path, constants::provider::OP_ID_XATTR_NAME)
            && !value.is_empty()
        {
            return Some(value);
        }
        Self::op_id_in(&Self::side_file_path(path)).filter(|op_id| !op_id.is_empty())
    }

    /// The tag that is in the file at `path` itself. A program that writes a new file in its place
    /// makes one without it, and a side file would stay.
    pub fn read_op_id_in_the_file(&self, path: &Path) -> Option<String> {
        let tag = self
            .caps
            .read_tag(path, constants::provider::OP_ID_XATTR_NAME);
        tag.ok().flatten().filter(|op_id| !op_id.is_empty())
    }

    /// Removes both tag locations. Best-effort: absent tags are fine,
    /// real I/O failures on the side-file surface as errors.
    pub fn remove(&self, path: &Path) -> io::Result<()> {
        // The xattr disappears with the file itself; removal only
        // matters when the file still exists.
        let _ = self
            .caps
            .remove_tag(path, constants::provider::OP_ID_XATTR_NAME);
        let side_file = Self::side_file_path(path);
        // Never delete a real user file that merely shares the reserved
        // suffix: only remove a path that actually parses as our metadata.
        if !Self::is_owned_side_file(&side_file) {
            return Ok(());
        }
        match fs::remove_file(&side_file) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Moves any side-file tag alongside a payload rename. The xattr
    /// travels with the file inode; the side-file does not, so renames
    /// must relocate it explicitly.
    pub fn relocate_side_file(&self, from: &Path, to: &Path) -> io::Result<()> {
        let source = Self::side_file_path(from);
        if !Self::is_owned_side_file(&source) {
            return Ok(());
        }
        let destination = Self::side_file_path(to);
        // Refuse to clobber a user file that happens to sit at the
        // destination's reserved-suffix path.
        if Self::collides_with_user_file(&destination) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "cannot relocate op-id side-file onto existing non-metadata file {}",
                    destination.display()
                ),
            ));
        }
        fs::rename(source, destination)
    }

    /// Undoes [`Self::write_side_file`] of `op_id` for an object that did
    /// not land: what the side-file held before stands there again.
    /// Another device can write the tag of its own object there in the
    /// meantime, so a side-file that does not hold `op_id` stays as it
    /// is. The xattr of whatever stands at `path` is left alone.
    pub fn undo_side_file(
        &self,
        path: &Path,
        op_id: &str,
        replaced: ReplacedSideFile,
    ) -> io::Result<()> {
        let side_file = Self::side_file_path(path);
        if Self::op_id_in(&side_file).as_deref() != Some(op_id) {
            return Ok(());
        }
        match replaced.0 {
            Some(before) => put_side_file(&side_file, op_id, &before),
            None => fs::remove_file(&side_file),
        }
    }

    /// Writes the side-file tag directly, for a payload that has not
    /// landed at `path` yet (the xattr needs the object; the side-file
    /// only needs its name). Gives what it wrote over, for
    /// [`Self::undo_side_file`].
    pub fn write_side_file(&self, path: &Path, op_id: &str) -> io::Result<ReplacedSideFile> {
        let side_file = Self::side_file_path(path);
        // The atomic rename below would overwrite whatever sits here; a
        // user file that merely shares the reserved suffix must not be
        // destroyed silently (keep-both / never-silent-overwrite policy).
        if Self::collides_with_user_file(&side_file) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "op-id side-file path {} is occupied by a non-metadata user file",
                    side_file.display()
                ),
            ));
        }
        let payload = serde_json::to_string(&SideFilePayload {
            op_id: op_id.to_string(),
        })
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let replaced = ReplacedSideFile(fs::read_to_string(&side_file).ok());
        put_side_file(&side_file, op_id, &payload)?;
        Ok(replaced)
    }

    /// The op-id in the side-file at `path`. `None` when no file is
    /// there, and when it is none of ours.
    fn op_id_in(path: &Path) -> Option<String> {
        let contents = fs::read_to_string(path).ok()?;
        let payload: SideFilePayload = serde_json::from_str(&contents).ok()?;
        Some(payload.op_id)
    }

    /// Whether `path` exists and parses as one of our side-file payloads
    /// (so it is safe to overwrite/delete as our own tag).
    fn is_owned_side_file(path: &Path) -> bool {
        Self::op_id_in(path).is_some()
    }

    /// Whether a real, non-metadata file occupies `path`, i.e. it exists
    /// but is not one of our side-file payloads.
    fn collides_with_user_file(path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok() && !Self::is_owned_side_file(path)
    }
}

/// Puts `payload` at `side_file` in one step, through a staged file of
/// the operation `op_id`. A failure leaves no staged file.
fn put_side_file(side_file: &Path, op_id: &str, payload: &str) -> io::Result<()> {
    // The staged file has a name of the reserved internal namespace
    // (TEMP_FILE_PREFIX): the filter hides the one that a crash leaves
    // with no rule of the user. The op-id in the name keeps two devices
    // that tag one path at the same time from writing one staged file.
    let staged = side_file.with_file_name(format!(
        "{}{}",
        crate::filesystem::temp_file_name(op_id),
        constants::provider::OP_ID_SIDE_FILE_SUFFIX
    ));
    let put = fs::write(&staged, payload).and_then(|()| fs::rename(&staged, side_file));
    if put.is_err() {
        let _ = fs::remove_file(&staged);
    }
    put
}

/// Errors that route a tag write onto the side-file fallback
/// (`ENOTSUP` / `EACCES` / `EROFS` per the data-flow contract).
fn xattr_fallback_applies(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Unsupported
            | io::ErrorKind::PermissionDenied
            | io::ErrorKind::ReadOnlyFilesystem
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_platform::fs_caps::{CaseSensitivity, InMemoryFilesystemCapabilities};

    fn store_with_xattr(supported: bool) -> OpIdTagStore {
        OpIdTagStore::new(Arc::new(InMemoryFilesystemCapabilities::new(
            supported,
            CaseSensitivity::Sensitive,
        )))
    }

    #[test]
    fn xattr_write_wins_when_supported() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"payload").expect("seed");

        let store = store_with_xattr(true);
        let location = store.write_op_id(&file, "op-1").expect("write");
        assert_eq!(location, OpIdTagLocation::Xattr);
        assert_eq!(store.read_op_id(&file), Some("op-1".to_string()));
        assert!(
            !OpIdTagStore::side_file_path(&file).exists(),
            "no side-file when xattr succeeded"
        );
    }

    #[test]
    fn side_file_fallback_when_xattr_unsupported() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"payload").expect("seed");

        let store = store_with_xattr(false);
        let location = store.write_op_id(&file, "op-2").expect("write");
        assert_eq!(location, OpIdTagLocation::SideFile);
        assert_eq!(store.read_op_id(&file), Some("op-2".to_string()));
        assert!(OpIdTagStore::side_file_path(&file).exists());
    }

    #[test]
    fn xattr_wins_over_side_file_when_both_present() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"payload").expect("seed");

        let caps = Arc::new(InMemoryFilesystemCapabilities::default());
        let store = OpIdTagStore::new(caps.clone());
        // Seed a stale side-file, then write a fresh xattr.
        caps.set_supports_xattr(false);
        store.write_op_id(&file, "stale-side").expect("side write");
        caps.set_supports_xattr(true);
        store
            .write_op_id(&file, "fresh-xattr")
            .expect("xattr write");

        assert_eq!(store.read_op_id(&file), Some("fresh-xattr".to_string()));
    }

    #[test]
    fn remove_clears_both_locations() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"payload").expect("seed");

        let caps = Arc::new(InMemoryFilesystemCapabilities::default());
        let store = OpIdTagStore::new(caps.clone());
        caps.set_supports_xattr(false);
        store.write_op_id(&file, "side").expect("side write");
        caps.set_supports_xattr(true);
        store.write_op_id(&file, "xattr").expect("xattr write");

        store.remove(&file).expect("remove");
        assert_eq!(store.read_op_id(&file), None);
    }

    #[test]
    fn a_side_file_that_cannot_be_put_in_place_leaves_no_staged_file() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        // No file takes the name of a folder: the write of the staged
        // file works, and the rename fails.
        let side_file = dir.path().join("a.txt.vapor-meta.json");
        std::fs::create_dir(&side_file).expect("a folder at the name");
        // Another device tags the same path now.
        let staged_there = side_file.with_file_name(format!(
            "{}{}",
            crate::filesystem::temp_file_name("op-theirs"),
            constants::provider::OP_ID_SIDE_FILE_SUFFIX
        ));
        std::fs::write(&staged_there, "theirs").expect("staged by another device");

        put_side_file(&side_file, "op-1", "payload").expect_err("the name is a folder");

        let mut left: Vec<_> = std::fs::read_dir(dir.path())
            .expect("the folder")
            .map(|entry| entry.expect("entry").path())
            .collect();
        left.sort();
        let mut expected = [side_file, staged_there];
        expected.sort();
        assert_eq!(left, expected);
    }

    #[test]
    fn an_undone_side_file_is_the_one_from_before() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("a.txt");
        let store = store_with_xattr(false);

        let nothing = store.write_side_file(&file, "op-1").expect("first write");
        let first = store.write_side_file(&file, "op-2").expect("second write");
        store.undo_side_file(&file, "op-2", first).expect("undo");
        assert_eq!(store.read_op_id(&file), Some("op-1".to_string()));
        store.undo_side_file(&file, "op-1", nothing).expect("undo");
        assert!(!OpIdTagStore::side_file_path(&file).exists());
    }

    #[test]
    fn an_undo_leaves_the_side_file_that_another_device_wrote_since() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("a.txt");
        let store = store_with_xattr(false);

        let replaced = store.write_side_file(&file, "op-ours").expect("our write");
        store
            .write_side_file(&file, "op-theirs")
            .expect("their write");
        store
            .undo_side_file(&file, "op-ours", replaced)
            .expect("undo");
        assert_eq!(store.read_op_id(&file), Some("op-theirs".to_string()));
    }

    #[test]
    fn relocate_side_file_follows_renames() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let from = dir.path().join("a.txt");
        let to = dir.path().join("b.txt");
        std::fs::write(&from, b"payload").expect("seed");

        let store = store_with_xattr(false);
        store.write_op_id(&from, "op-3").expect("write");
        std::fs::rename(&from, &to).expect("rename payload");
        store.relocate_side_file(&from, &to).expect("relocate");

        assert_eq!(store.read_op_id(&to), Some("op-3".to_string()));
        assert!(!OpIdTagStore::side_file_path(&from).exists());
    }

    #[test]
    fn write_refuses_to_clobber_a_user_file_sharing_the_reserved_suffix() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, b"payload").expect("seed");
        // A real user file legally named notes.txt.vapor-meta.json.
        let collision = OpIdTagStore::side_file_path(&file);
        std::fs::write(&collision, b"the user's important notes").expect("seed collision");

        let store = store_with_xattr(false);
        let error = store
            .write_op_id(&file, "op")
            .expect_err("must not overwrite the user's file");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read(&collision).expect("user file intact"),
            b"the user's important notes"
        );
    }

    #[test]
    fn remove_leaves_a_user_file_that_only_shares_the_suffix() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, b"payload").expect("seed");
        let collision = OpIdTagStore::side_file_path(&file);
        std::fs::write(&collision, b"not our metadata").expect("seed collision");

        let store = store_with_xattr(true);
        store.remove(&file).expect("remove is best-effort");
        assert!(
            collision.exists(),
            "a non-metadata user file must survive tag removal"
        );
    }

    #[test]
    fn side_file_detection_matches_suffix() {
        assert!(OpIdTagStore::is_side_file(Path::new(
            "/x/a.txt.vapor-meta.json"
        )));
        assert!(!OpIdTagStore::is_side_file(Path::new("/x/a.txt")));
    }
}
