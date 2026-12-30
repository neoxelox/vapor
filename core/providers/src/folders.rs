//! The folders of a cloud or of this device, one level at a time, for a
//! person who chooses the two folders of a profile.
//!
//! [`Provider`](crate::Provider) works inside the cloud folder of a
//! profile, and each path that it takes is under that folder. The
//! choice of the folder comes before, and looks at the whole account.
//! So it has a trait of its own, and the engine never calls it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use vapor_platform::fs_ops::Refusal;
use vapor_shared::constants::folders::LEVEL_MAX;
use vapor_shared::paths::stored_name;

use crate::ProviderError;
use crate::filesystem::{expand_cloud_directory, root_failure};

/// Looks at the folders that a profile can have as its root. Nothing
/// here writes: a folder that is not there yet is a path, and the
/// daemon makes it at the first contact of the profile.
pub trait FolderBrowser {
    /// The folders in the folder at `path`, files left out.
    fn folders_in(&self, path: &str) -> Result<FolderLevel, FolderError>;

    /// What is at `path`, letter for letter.
    fn look_at(&self, path: &str) -> Result<FolderState, FolderError>;

    /// The path that a person means by `typed`. A shell can give a
    /// letter with an accent in another Unicode form than the one that
    /// is stored, and where the two are two names the path would be a
    /// new folder. A name that no folder has stays as it was typed.
    fn as_stored(&self, typed: &str) -> Result<String, FolderError>;
}

/// One level of folders, sorted by name.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderLevel {
    /// The folder that was listed, as a full path.
    pub path: String,
    /// The folder around it. `None` at the top.
    pub parent: Option<String>,
    pub folders: Vec<ListedFolder>,
    /// The level has more folders than the list
    /// ([`LEVEL_MAX`]). A path that is typed reaches them.
    pub truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedFolder {
    pub name: String,
    /// The folder as a root of a profile. `None` when no path can name
    /// it: a `/` in a name of Google Drive, a name that is no text.
    pub path: Option<String>,
    /// How many folders of the level have this name. The path stands
    /// for one of them, the same one at each look and on each device.
    pub same_name: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FolderState {
    Exists,
    /// Nothing is there: the daemon makes the folder.
    New,
    /// A file is at the path, or on the way to it.
    NotAFolder,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FolderError {
    /// The folder to list is not there.
    Gone(String),
    /// A file is where the folder to list should be.
    NotAFolder(String),
    /// The system does not let this process look.
    Refused(String),
    /// Two folders have the text that was typed, each in a Unicode form
    /// of its own.
    TwoNames(String),
    /// The provider gave no answer.
    Provider(ProviderError),
}

impl Display for FolderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gone(message)
            | Self::NotAFolder(message)
            | Self::Refused(message)
            | Self::TwoNames(message) => f.write_str(message),
            Self::Provider(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for FolderError {}

impl From<ProviderError> for FolderError {
    fn from(error: ProviderError) -> Self {
        Self::Provider(error)
    }
}

/// `typed` with the letters of the one folder in `level` that is this
/// text in some Unicode form; as it was typed when there is none.
pub(crate) fn name_as_stored<'a>(
    typed: &str,
    level: impl IntoIterator<Item = &'a str>,
) -> Result<String, FolderError> {
    // Several folders of one name are one name.
    let level: BTreeSet<&str> = level.into_iter().collect();
    stored_name(typed, level)
        .map(|found| found.unwrap_or(typed).to_string())
        .map_err(|names| FolderError::TwoNames(format!("{names}; choose the folder from the list")))
}

/// A folder that was found, and the path that names it.
pub(crate) struct Found {
    pub name: String,
    pub path: Option<String>,
}

impl FolderLevel {
    /// One row for each name, sorted as a person reads them, and the
    /// first [`LEVEL_MAX`] of them. `more` says that the cloud holds
    /// folders that nobody asked it for.
    pub(crate) fn of(
        path: String,
        parent: Option<String>,
        found: impl IntoIterator<Item = Found>,
        more: bool,
    ) -> Self {
        let mut rows: BTreeMap<(String, String, Option<String>), usize> = BTreeMap::new();
        for Found { name, path } in found {
            *rows.entry((name.to_lowercase(), name, path)).or_default() += 1;
        }
        Self {
            path,
            parent,
            truncated: more || rows.len() > LEVEL_MAX,
            folders: rows
                .into_iter()
                .take(LEVEL_MAX)
                .map(|((_, name, path), same_name)| ListedFolder {
                    name,
                    path,
                    same_name,
                })
                .collect(),
        }
    }
}

/// The folders of the disks of this device, and of the shares that are
/// mounted on it: the local folder of a profile, and the cloud folder
/// of a `filesystem` profile.
pub struct DiskFolders;

impl FolderBrowser for DiskFolders {
    /// A link is left out, because the folder itself is in the list of
    /// its own level. So is a hidden folder, which holds the settings
    /// of a program as a rule. A path that is typed reaches both.
    fn folders_in(&self, path: &str) -> Result<FolderLevel, FolderError> {
        let folder = expand_cloud_directory(path)?;
        let mut found = Vec::new();
        for entry in fs::read_dir(&folder).map_err(|error| failed(&folder, &error))? {
            let entry = entry.map_err(|error| failed(&folder, &error))?;
            let name = entry.file_name();
            if name.as_encoded_bytes().starts_with(b".")
                || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                continue;
            }
            let at = entry.path();
            found.push(Found {
                name: name.to_string_lossy().into_owned(),
                path: at
                    .to_str()
                    .filter(|path| expand_cloud_directory(path).is_ok_and(|root| root == at))
                    .map(str::to_string),
            });
        }
        let parent = folder.parent().map(|parent| parent.display().to_string());
        let path = folder.display().to_string();
        Ok(FolderLevel::of(path, parent, found, false))
    }

    fn look_at(&self, path: &str) -> Result<FolderState, FolderError> {
        let folder = expand_cloud_directory(path)?;
        match fs::metadata(&folder) {
            // macOS shows a folder to a program that may not read it.
            Ok(metadata) if metadata.is_dir() => fs::read_dir(&folder)
                .map(|_| FolderState::Exists)
                .map_err(|error| failed(&folder, &error)),
            Ok(_) => Ok(FolderState::NotAFolder),
            Err(error) if error.kind() == io::ErrorKind::NotFound => room_for(&folder),
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {
                Ok(FolderState::NotAFolder)
            }
            Err(error) => Err(failed(&folder, &error)),
        }
    }

    fn as_stored(&self, typed: &str) -> Result<String, FolderError> {
        let typed = expand_cloud_directory(typed)?;
        let mut stored = PathBuf::new();
        for part in typed.components() {
            let name = match part {
                // Only a name with letters outside ASCII has two forms.
                Component::Normal(name) if !name.is_ascii() => name.to_str(),
                _ => None,
            };
            let (Some(name), Ok(level)) = (name, fs::read_dir(&stored)) else {
                stored.push(part);
                continue;
            };
            let level: Vec<String> = level
                .flatten()
                .filter_map(|entry| entry.file_name().into_string().ok())
                .collect();
            stored.push(name_as_stored(name, level.iter().map(String::as_str))?);
        }
        Ok(stored.display().to_string())
    }
}

/// Whether nothing is at `path` on this device. A look answers with a
/// refusal where nobody may make the folder, such as on a disk that is
/// not connected; for a folder that nobody is to make, that is a folder
/// that is missing.
pub fn nothing_is_at(path: &str) -> bool {
    expand_cloud_directory(path).is_ok_and(|folder| {
        fs::metadata(folder).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    })
}

/// Whether this process may make `folder`, which is not there, in the
/// nearest folder around it that is. A link that leads nowhere is a
/// file here: nothing can be made behind it.
fn room_for(folder: &Path) -> Result<FolderState, FolderError> {
    let Some(nearest) = folder
        .ancestors()
        .find(|path| fs::symlink_metadata(path).is_ok())
    else {
        return Ok(FolderState::New);
    };
    if !nearest.is_dir() {
        return Ok(FolderState::NotAFolder);
    }
    vapor_platform::fs_ops::may_make_an_entry_in(nearest)
        .map(|()| FolderState::New)
        .map_err(|error| failed_for(nearest, &error, Refusal::of_a_change(&error, nearest)))
}

/// `folder` could not be read.
fn failed(folder: &Path, error: &io::Error) -> FolderError {
    failed_for(folder, error, Refusal::of_a_read(error))
}

fn failed_for(folder: &Path, error: &io::Error, refusal: Option<Refusal>) -> FolderError {
    let at = folder.display();
    if let Some(refusal) = refusal {
        return FolderError::Refused(format!("cannot use {at}: {}", refusal.words()));
    }
    match error.kind() {
        io::ErrorKind::NotFound => FolderError::Gone(format!("there is no folder {at}")),
        io::ErrorKind::NotADirectory => FolderError::NotAFolder(format!("{at} is not a folder")),
        // A locked folder: no rule of macOS, and no permission.
        io::ErrorKind::PermissionDenied => {
            FolderError::Refused(format!("cannot use {at}: {error}"))
        }
        io::ErrorKind::ReadOnlyFilesystem => {
            FolderError::Refused(format!("cannot use {at}: the disk is read-only"))
        }
        _ => FolderError::Provider(root_failure(error, format!("cannot look at {at}: {error}"))),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// What each [`FolderBrowser`] does. `at` gives the path of the
    /// names below the top, where there are the folders `Caf\u{e9}` with
    /// `menu` in it, `empty`, and `Photos` with `2024` and `album`, and
    /// the files `notes.txt` and `Photos/a.jpg`.
    pub(crate) fn contract(browser: &dyn FolderBrowser, at: &dyn Fn(&[&str]) -> String) {
        let names = |level: &FolderLevel| -> Vec<String> {
            level
                .folders
                .iter()
                .map(|folder| folder.name.clone())
                .collect()
        };
        let top = browser.folders_in(&at(&[])).expect("the top");
        assert_eq!(names(&top), ["Caf\u{e9}", "empty", "Photos"]);
        assert!(!top.truncated);
        for folder in &top.folders {
            assert_eq!(folder.path.as_deref(), Some(&*at(&[&folder.name])));
            assert_eq!(folder.same_name, 1);
        }
        let photos = browser.folders_in(&at(&["Photos"])).expect("a folder");
        assert_eq!(photos.path, at(&["Photos"]));
        assert_eq!(photos.parent.as_deref(), Some(&*at(&[])));
        assert_eq!(names(&photos), ["2024", "album"]);
        let empty = browser.folders_in(&at(&["empty"])).expect("a folder");
        assert!(empty.folders.is_empty() && !empty.truncated);

        for (names, state) in [
            (&["Photos", "2024"][..], FolderState::Exists),
            (&["Photos", "new"], FolderState::New),
            (&["new", "in a new one"], FolderState::New),
            (&["notes.txt"], FolderState::NotAFolder),
            (&["Photos", "a.jpg", "new"], FolderState::NotAFolder),
        ] {
            assert_eq!(browser.look_at(&at(names)), Ok(state), "{names:?}");
        }
        let gone = browser.folders_in(&at(&["new"])).expect_err("no folder");
        assert!(matches!(gone, FolderError::Gone(_)), "{gone:?}");
        let file = browser.folders_in(&at(&["notes.txt"])).expect_err("a file");
        assert!(matches!(file, FolderError::NotAFolder(_)), "{file:?}");

        // A typed name takes the letters of the folder that is there,
        // and a name that no folder has keeps its own.
        for (typed, stored) in [
            (&["Cafe\u{301}", "menu"][..], &["Caf\u{e9}", "menu"][..]),
            (&["Cafe\u{301}", "the\u{301}"], &["Caf\u{e9}", "the\u{301}"]),
            (
                &["the\u{301}", "Cafe\u{301}"],
                &["the\u{301}", "Cafe\u{301}"],
            ),
            (&["Photos", "new"], &["Photos", "new"]),
        ] {
            assert_eq!(browser.as_stored(&at(typed)), Ok(at(stored)), "{typed:?}");
        }
    }

    fn disk() -> tempfile::TempDir {
        let disk = tempfile::TempDir::new().expect("temp");
        for folder in ["Caf\u{e9}/menu", "empty", "Photos/2024", "Photos/album"] {
            fs::create_dir_all(disk.path().join(folder)).expect("folder");
        }
        for file in ["notes.txt", "Photos/a.jpg"] {
            fs::write(disk.path().join(file), "text").expect("file");
        }
        disk
    }

    #[test]
    fn the_disks_of_this_device_keep_the_contract() {
        let disk = disk();
        contract(&DiskFolders, &|names| {
            let path: PathBuf = [disk.path()]
                .into_iter()
                .chain(names.iter().map(Path::new))
                .collect();
            path.display().to_string()
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_hidden_folder_and_a_link_are_reached_by_a_path_that_is_typed() {
        let disk = disk();
        let at = |name: &str| disk.path().join(name).display().to_string();
        fs::create_dir(at(".settings")).expect("folder");
        std::os::unix::fs::symlink(at("Photos"), at("link")).expect("link");
        std::os::unix::fs::symlink(at("nothing"), at("leads nowhere")).expect("link");
        let top = DiskFolders.folders_in(&at("")).expect("the top");
        assert_eq!(top.folders.len(), 3, "{top:?}");
        for (name, state) in [
            (".settings", FolderState::Exists),
            ("link", FolderState::Exists),
            ("leads nowhere", FolderState::NotAFolder),
            ("leads nowhere/new", FolderState::NotAFolder),
        ] {
            assert_eq!(DiskFolders.look_at(&at(name)), Ok(state), "{name}");
        }
    }

    /// A folder that no `cloudRoot` can mean is in the list, and cannot
    /// be taken.
    #[cfg(unix)]
    #[test]
    fn a_folder_with_a_space_at_its_end_has_no_path() {
        let disk = tempfile::TempDir::new().expect("temp");
        fs::create_dir(disk.path().join("Photos ")).expect("folder");
        let top = DiskFolders
            .folders_in(&disk.path().display().to_string())
            .expect("the top");
        assert_eq!(top.folders[0].name, "Photos ");
        assert_eq!(top.folders[0].path, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_the_system_refuses_says_so_and_names_what_to_do() {
        use std::os::unix::fs::PermissionsExt;
        let disk = disk();
        let at = |name: &str| disk.path().join(name).display().to_string();
        let mode = |name: &str, mode| {
            fs::set_permissions(at(name), fs::Permissions::from_mode(mode)).expect("mode");
        };
        mode("Photos", 0o000);
        mode("empty", 0o500);
        let refused = [
            DiskFolders.look_at(&at("Photos")),
            DiskFolders.look_at(&at("empty/new/in a new one")),
            DiskFolders
                .folders_in(&at("Photos"))
                .map(|_| FolderState::Exists),
        ];
        mode("Photos", 0o700);
        mode("empty", 0o700);
        for refused in refused {
            let Err(FolderError::Refused(message)) = &refused else {
                panic!("{refused:?}");
            };
            assert!(message.contains("permission denied"), "{message}");
        }
    }

    #[test]
    fn a_level_has_one_row_for_one_name_and_an_end() {
        let found = |name: &str| Found {
            name: name.to_string(),
            path: Some(format!("/{name}")),
        };
        let of = |names: &[String], more| {
            FolderLevel::of("/".to_string(), None, names.iter().map(|n| found(n)), more)
        };
        let level = of(&["b".into(), "A".into(), "b".into()], false);
        let rows: Vec<(&str, usize)> = level
            .folders
            .iter()
            .map(|folder| (folder.name.as_str(), folder.same_name))
            .collect();
        assert_eq!(rows, [("A", 1), ("b", 2)]);
        assert!(!level.truncated);

        let many: Vec<String> = (0..=LEVEL_MAX).map(|n| format!("{n:05}")).collect();
        let level = of(&many, false);
        assert!(level.truncated);
        assert_eq!(level.folders.len(), LEVEL_MAX);
        let level = of(&many[..LEVEL_MAX], false);
        assert!(!level.truncated);
        assert!(of(&many[..LEVEL_MAX], true).truncated);
    }
}
