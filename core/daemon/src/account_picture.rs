//! The picture of the account that a profile is signed in to. The Mac app shows
//! it in place of the orb of the profile.
//!
//! It lies in the state directory of this device, for this user alone, and goes
//! with the sign-in and with the profile. No log and no report has it or names
//! it. The name of the file holds a mark of the picture, so another picture is
//! another file.

use std::io;
use std::path::{Path, PathBuf};

use vapor_shared::{constants, runtime_paths};

use crate::profiles::is_valid_profile_id;
use crate::trash::mark_of;

/// The end of the name for a picture that Vapor shows. Anything else that a
/// server gives is none.
fn kind_of(picture: &[u8]) -> Option<&'static str> {
    if picture.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if picture.starts_with(b"\xff\xd8\xff") {
        Some("jpg")
    } else {
        None
    }
}

/// The end of the name of the file that a look into the cloud makes, and that
/// goes with each sign-in and each sign-out of the profile.
const SIGN_IN: &str = "sign-in";

fn folder(state_directory: &Path) -> PathBuf {
    state_directory.join(constants::runtime::PICTURES_DIRECTORY_NAME)
}

/// Each file of the profile, also one that a stopped write left.
fn files_of(state_directory: &Path, profile_id: &str) -> impl Iterator<Item = PathBuf> + use<> {
    // No id of a profile has a dot in it.
    let start = format!("{profile_id}.");
    std::fs::read_dir(folder(state_directory))
        .into_iter()
        .flatten()
        .flatten()
        .filter(move |entry| entry.file_name().to_string_lossy().starts_with(&start))
        .map(|entry| entry.path())
}

/// Each of them but the mark of the sign-in, which is on its way under a longer
/// name at first.
fn pictures_of(state_directory: &Path, profile_id: &str) -> impl Iterator<Item = PathBuf> + use<> {
    let mark = format!("{profile_id}.{SIGN_IN}");
    files_of(state_directory, profile_id).filter(move |file| {
        file.file_name()
            .is_none_or(|name| !name.to_string_lossy().starts_with(&mark))
    })
}

pub fn of(state_directory: &Path, profile_id: &str) -> Option<PathBuf> {
    pictures_of(state_directory, profile_id).find(|file| {
        file.extension()
            .is_some_and(|end| end == "png" || end == "jpg")
    })
}

/// Which sign-in the profile has. An answer that comes after another sign-in is
/// about the account of before.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignInMark(Vec<u8>);

impl SignInMark {
    fn file(state_directory: &Path, profile_id: &str) -> PathBuf {
        folder(state_directory).join(format!("{profile_id}.{SIGN_IN}"))
    }

    fn read(state_directory: &Path, profile_id: &str) -> io::Result<Self> {
        std::fs::read(Self::file(state_directory, profile_id)).map(Self)
    }

    fn write(state_directory: &Path, profile_id: &str) -> io::Result<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let mark = format!("{} {}", now.as_nanos(), std::process::id());
        let file = Self::file(state_directory, profile_id);
        runtime_paths::write_private_bytes(&file, mark.as_bytes())
    }

    /// Whether the profile still has this sign-in.
    pub fn is_current(&self, state_directory: &Path, profile_id: &str) -> bool {
        Self::read(state_directory, profile_id).is_ok_and(|now| now == *self)
    }
}

/// The mark for a look into the cloud, which takes it before it asks. The first
/// look makes it: a sign-in alone writes nothing here.
pub fn begin_a_look(state_directory: &Path, profile_id: &str) -> io::Result<SignInMark> {
    SignInMark::read(state_directory, profile_id).or_else(|_| {
        SignInMark::write(state_directory, profile_id)?;
        SignInMark::read(state_directory, profile_id)
    })
}

/// Keeps `picture` as the one of the profile, and no other one. `None` when it
/// is no picture that Vapor shows, and the one of before stays then, or when the
/// sign-in is no longer the one of `mark`.
pub fn keep(
    state_directory: &Path,
    profile_id: &str,
    mark: &SignInMark,
    picture: &[u8],
) -> io::Result<Option<PathBuf>> {
    let Some(kind) = kind_of(picture).filter(|_| is_valid_profile_id(profile_id)) else {
        return Ok(None);
    };
    let is_current = || mark.is_current(state_directory, profile_id);
    if !is_current() {
        return Ok(None);
    }
    let name = format!("{profile_id}.{}.{kind}", mark_of(vec![picture.to_vec()]));
    let file = folder(state_directory).join(name);
    if !file.is_file() {
        runtime_paths::write_private_bytes(&file, picture)?;
    }
    // A sign-in between the look at the mark and the write removed nothing.
    if !is_current() {
        remove(std::iter::once(file))?;
        return Ok(None);
    }
    remove(pictures_of(state_directory, profile_id).filter(|other| *other != file))?;
    Ok(Some(file))
}

/// The profile gets another sign-in, or it is signed out, or it is gone. The
/// mark goes first: an answer that is on its way then keeps no picture.
pub fn forget(state_directory: &Path, profile_id: &str) -> io::Result<()> {
    let mark = SignInMark::file(state_directory, profile_id);
    let unmarked = remove(std::iter::once(mark));
    remove(files_of(state_directory, profile_id)).and(unmarked)
}

fn remove(files: impl Iterator<Item = PathBuf>) -> io::Result<()> {
    for file in files {
        match std::fs::remove_file(file) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n and more";
    const JPEG: &[u8] = b"\xff\xd8\xff and more";

    fn keep_now(state: &Path, profile_id: &str, picture: &[u8]) -> Option<PathBuf> {
        let mark = begin_a_look(state, profile_id).expect("a mark");
        keep(state, profile_id, &mark, picture).expect("keep")
    }

    #[test]
    fn a_profile_has_one_picture_and_a_sign_out_takes_that_one_alone() {
        let state = tempfile::TempDir::new().expect("temp");
        let state = state.path();
        assert_eq!(of(state, "work"), None);
        let first = keep_now(state, "work", PNG).expect("a picture");
        assert_eq!(std::fs::read(&first).expect("read"), PNG);
        assert_eq!(keep_now(state, "work", PNG), Some(first.clone()));
        let other = keep_now(state, "work-2", PNG);

        // An answer that is no picture takes nothing away.
        assert_eq!(keep_now(state, "work", b"<html>"), None);
        assert_eq!(keep_now(state, "../work", PNG), None);
        assert_eq!(of(state, "work"), Some(first.clone()));

        let next = keep_now(state, "work", JPEG);
        assert_ne!(next.as_ref(), Some(&first));
        assert_eq!(of(state, "work"), next);
        assert!(!first.exists());

        forget(state, "work").expect("forget");
        assert_eq!((of(state, "work"), of(state, "work-2")), (None, other));
        assert_eq!(files_of(state, "work").count(), 0);
    }

    #[test]
    fn a_picture_that_comes_after_another_sign_in_is_not_kept() {
        let state = tempfile::TempDir::new().expect("temp");
        let state = state.path();
        forget(state, "work").expect("a sign-in with no look");
        assert!(!folder(state).exists());
        for _ in 0..2 {
            let before = begin_a_look(state, "work").expect("a mark");
            forget(state, "work").expect("another sign-in");
            assert_eq!(keep(state, "work", &before, PNG).expect("keep"), None);
            assert_eq!(files_of(state, "work").count(), 0);
            let now = keep_now(state, "work", JPEG);
            assert_eq!(keep(state, "work", &before, PNG).expect("keep"), None);
            assert_eq!(of(state, "work"), now);
        }
        // The next mark is on its way.
        let next = folder(state).join("work.sign-in.vapor-tmp-1");
        std::fs::write(&next, b"2").expect("write");
        assert!(keep_now(state, "work", PNG).is_some() && next.is_file());
        forget(state, "work").expect("the profile is gone");
        assert_eq!(files_of(state, "work").count(), 0);
    }

    /// An answer that is on its way keeps nothing, whatever cannot go.
    #[test]
    fn a_sign_out_takes_the_mark_also_when_another_file_stays() {
        let state = tempfile::TempDir::new().expect("temp");
        let state = state.path();
        let before = begin_a_look(state, "work").expect("a mark");
        for name in ["work.a.png", "work.b.png", "work.c.png"] {
            std::fs::create_dir(folder(state).join(name)).expect("no file");
        }
        forget(state, "work").expect_err("a folder is no picture");
        assert_eq!(keep(state, "work", &before, PNG).expect("keep"), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_picture_is_for_this_user_alone() {
        use std::os::unix::fs::PermissionsExt;
        let state = tempfile::TempDir::new().expect("temp");
        let file = keep_now(state.path(), "work", PNG).expect("one");
        for (path, mode) in [
            (file.as_path(), 0o600),
            (file.parent().expect("folder"), 0o700),
        ] {
            let rights = std::fs::metadata(path).expect("metadata").permissions();
            assert_eq!(rights.mode() & 0o777, mode);
        }
    }
}
