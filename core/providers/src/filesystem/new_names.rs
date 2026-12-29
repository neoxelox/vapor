//! Other names for entries whose name one side cannot hold.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::PathBuf;

use super::taken_root::TakenRoot;
use super::{FilesystemProvider, hex_of};
use crate::{NewName, ProviderError, RemotePath, Renamed};
use vapor_shared::new_name::with_number;

impl FilesystemProvider {
    /// [`crate::Provider::rename_objects`]. The key of an entry is the bytes of
    /// its name, so one that has another name by now is not found. A folder of a
    /// listing has a key of its own, and its name is text. A name that text cannot
    /// show has the sign for that in it, and another entry can have just that name.
    pub(super) fn give_new_names(
        &self,
        taken: &TakenRoot,
        folder: &RemotePath,
        names: &[NewName],
        go_on: &dyn Fn() -> bool,
    ) -> Result<Vec<Renamed>, ProviderError> {
        let (resolved, root) = self.resolve_with_root(folder)?;
        let failed = |error: &io::Error| {
            ProviderError::transient(format!(
                "cannot rename in the cloud folder {folder}: {error}"
            ))
        };
        let mut here: HashMap<String, PathBuf> = HashMap::new();
        match fs::read_dir(&resolved) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry.map_err(|error| failed(&error))?;
                    here.insert(hex_of(entry.file_name().as_encoded_bytes()), entry.path());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(failed(&error)),
        }
        let edge = self.volume_edge(&root);
        let taken = taken.at(&root);
        let open = taken.open().map_err(|error| failed(&error))?;
        let mut renamed = Vec::with_capacity(names.len());
        for named in names {
            if !go_on() {
                renamed.resize(names.len(), Renamed::NotReached);
                break;
            }
            let by_name = || match named.name.contains(char::REPLACEMENT_CHARACTER) {
                true => None,
                false => here.get(&hex_of(named.name.as_bytes())),
            };
            let Some(place) = here.get(&named.id).or_else(by_name) else {
                renamed.push(Renamed::Elsewhere);
                continue;
            };
            if edge.mount_at_or_above(place).is_some() {
                renamed.push(Renamed::Refused("a disk is mounted there".to_string()));
                continue;
            }
            let mut number = 1;
            renamed.push(loop {
                let name = with_number(&named.new_name, number);
                number += 1;
                let to = place.with_file_name(&name);
                match open.rename_to_a_free_name(place, &to) {
                    Ok(()) => {
                        let _ = self.tags.relocate_side_file(place, &to);
                        break Renamed::To(name);
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        break Renamed::Elsewhere;
                    }
                    // The disk keeps this one as it is: the others go on.
                    Err(error) => break Renamed::Refused(error.to_string()),
                }
            });
        }
        Ok(renamed)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::Provider;

    /// A file has the bytes of its name for a key. A listing gives a folder a key of its
    /// own, and the folder is found by its name.
    #[test]
    fn an_entry_is_found_by_its_key_or_by_its_name() {
        let temp = tempfile::TempDir::new().expect("temp");
        let provider = FilesystemProvider::with_root(&temp.path().join("cloud")).expect("provider");
        let folder = temp.path().join("cloud/Plans");
        fs::create_dir_all(folder.join("next year")).expect("a folder");
        for name in ["1\\2", "3\\4", "3-4", "caf\u{fffd}.txt"] {
            fs::write(folder.join(name), name).expect("a file");
        }
        let named = |id: String, name: &str, new_name: &str| NewName {
            id,
            name: name.to_string(),
            new_name: new_name.to_string(),
        };
        let names = [
            named(hex_of(b"1\\2"), "1\\2", "1-2"),
            named("a key of a listing".to_string(), "next year", "2027"),
            named(hex_of(b"gone\\1"), "gone\\1", "gone-1"),
            named(hex_of(b"3\\4"), "3\\4", "3-4"),
            // The question showed `caf\xe9.txt` so, and that file is gone.
            named(hex_of(b"caf\xe9.txt"), "caf\u{fffd}.txt", "caf-.txt"),
        ];
        let path = RemotePath::new("Plans").expect("path");
        let rename = |go_on: bool| provider.rename_objects(&path, &names, &|| go_on);

        assert_eq!(rename(false).expect("a stop"), vec![Renamed::NotReached; 5]);
        let to = |name: &str| Renamed::To(name.to_string());
        assert_eq!(
            rename(true).expect("the renames"),
            [
                to("1-2"),
                to("2027"),
                Renamed::Elsewhere,
                to("3-4 (2)"),
                Renamed::Elsewhere
            ]
        );
        assert!(folder.join("2027").is_dir());
        let text = |name: &str| fs::read_to_string(folder.join(name)).expect(name);
        assert_eq!(
            [text("1-2"), text("3-4 (2)"), text("3-4")],
            ["1\\2", "3\\4", "3-4"]
        );
    }
}
