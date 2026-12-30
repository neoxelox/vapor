//! The published versions that an update starts from, and their installers.
//!
//! `tools/vm/published.json` names each one with the SHA-256 of its
//! installer, which GitHub keeps for good (a published release does not
//! change). `--setup` downloads what is missing; a run only reads.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use vapor_e2e::{Failure, ensure};

use crate::scenario::INSTALLER;

const LIST: &str = include_str!("../published.json");
const RELEASES: &str = "https://github.com/neoxelox/vapor/releases/download";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct Published {
    pub version: String,
    pub sha256: String,
}

/// Each published version that syncs, the oldest first.
pub fn all() -> Vec<Published> {
    serde_json::from_str(LIST).expect("tools/vm/published.json is a list of versions")
}

impl Published {
    /// The name of its installer in the stage of a run.
    pub fn staged(&self) -> String {
        format!("Vapor-{}.pkg", self.version)
    }

    /// Where the installer of the version is in the folder of the tier.
    pub fn installer(&self, vm_root: &Path) -> PathBuf {
        vm_root
            .join("published")
            .join(&self.version)
            .join(INSTALLER)
    }

    /// The installer, when it is there and is the published one.
    pub fn checked(&self, vm_root: &Path) -> Result<PathBuf, Failure> {
        let path = self.installer(vm_root);
        ensure!(
            path.is_file(),
            "the installer of {} is not here. A run never downloads: get it with ./scripts/vm.sh --setup --installers",
            self.version
        );
        let found = sha256_of(&path)?;
        ensure!(
            found == self.sha256,
            "{} is not the published installer of {}: its SHA-256 is {found}. Remove it and run ./scripts/vm.sh --setup --installers",
            path.display(),
            self.version
        );
        Ok(path)
    }

    /// Downloads the installer when it is missing. It has its name only once
    /// it is whole and is the published one.
    pub fn fetch(&self, vm_root: &Path) -> Result<(), Failure> {
        if self.checked(vm_root).is_ok() {
            return Ok(());
        }
        let path = self.installer(vm_root);
        // Two of these at one time never write one file.
        let part = path.with_extension(format!("part-{}", std::process::id()));
        let whole = self
            .download(&part)
            .and_then(|()| Ok(fs::rename(&part, &path)?));
        if whole.is_err() {
            let _ = fs::remove_file(&part);
        }
        whole
    }

    fn download(&self, part: &Path) -> Result<(), Failure> {
        fs::create_dir_all(part.parent().unwrap_or(part))?;
        let address = format!("{RELEASES}/v{}/{INSTALLER}", self.version);
        println!("[vm] downloading the installer of {}", self.version);
        let done = Command::new("/usr/bin/curl")
            .args([
                "--fail",
                "--location",
                "--silent",
                "--show-error",
                "--connect-timeout",
                "20",
                "--max-time",
                "900",
                "--output",
            ])
            .arg(part)
            .arg(&address)
            .status()?;
        ensure!(done.success(), "{address} did not download: {done}");
        let found = sha256_of(part)?;
        ensure!(
            found == self.sha256,
            "{address} is not the installer that the list names: its SHA-256 is {found}"
        );
        Ok(())
    }
}

fn sha256_of(path: &Path) -> Result<String, Failure> {
    Ok(sha256_of_bytes(&fs::read(path)?))
}

fn sha256_of_bytes(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_names_each_version_one_time_with_a_whole_checksum() {
        let all = all();
        assert_eq!(all[0].version, "1.0.0-alpha.2", "the first one that syncs");
        for (at, published) in all.iter().enumerate() {
            let is_whole = published.sha256.len() == 64
                && (published.sha256.chars())
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c));
            assert!(is_whole, "{}", published.version);
            assert!(
                all[..at]
                    .iter()
                    .all(|other| other.version != published.version)
            );
        }
    }

    /// The state of each version is recorded for the tests of an update.
    #[test]
    fn each_version_of_the_list_has_its_recorded_state() {
        let recorded =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../core/daemon/tests/published");
        for published in all() {
            let folder = recorded.join(&published.version);
            assert!(
                folder.join("vapor-dir/vapor.json").is_file()
                    && folder.join("folders.json").is_file(),
                "the state of {0} is not recorded. Run `./scripts/vm.sh --setup --installers` and \
                 `./scripts/vm.sh --only V173`, read what it recorded, and copy the folder `recorded` of \
                 its evidence to core/daemon/tests/published/{0}",
                published.version
            );
        }
    }

    #[test]
    fn an_installer_that_is_not_the_published_one_is_refused() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let published = Published {
            version: "1.2.3".to_string(),
            sha256: sha256_of_bytes(b"the installer"),
        };
        let missing = published.checked(temp.path()).expect_err("no file");
        assert!(missing.message.contains("--setup"), "{missing}");
        let path = published.installer(temp.path());
        fs::create_dir_all(path.parent().expect("a folder")).expect("the folder");
        fs::write(&path, "another file").expect("a file");
        assert!(published.checked(temp.path()).is_err());
        fs::write(&path, "the installer").expect("a file");
        assert_eq!(published.checked(temp.path()).expect("the installer"), path);
    }
}
