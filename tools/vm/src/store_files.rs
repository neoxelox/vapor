//! Tart's store, read from its files.
//!
//! `tart list` and `tart get` print the size of a disk, and for that
//! they attach the disk image of each VM that does not run, on the Mac
//! of the contributor. A look at the store needs only names and states,
//! and those are in the files: a directory for each VM, with a
//! configuration on which the `tart run` of the VM holds a lock, and
//! with a saved state when the VM was saved to disk.

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::tart::Vm;

/// The variable of Tart that moves its directory from `~/.tart`.
const HOME_ENV: &str = "TART_HOME";
const CONFIGURATION: &str = "config.json";
const SAVED_STATE: &str = "state.vzvmsave";

pub struct StoreFiles {
    home: PathBuf,
}

impl StoreFiles {
    pub fn of_this_user() -> Self {
        let home = std::env::var_os(HOME_ENV)
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|home| home.join(".tart")))
            .unwrap_or_default();
        Self { home }
    }

    /// The VMs of the user, without the images that were pulled. A
    /// directory with no configuration is a VM that is made or deleted
    /// right now.
    pub fn vms(&self) -> Result<Vec<Vm>, String> {
        let directory = self.home.join("vms");
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("cannot read {}: {error}", directory.display())),
        };
        let mut vms = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|error| format!("cannot read {}: {error}", directory.display()))?
                .path();
            let Some(state) = state(&path)? else {
                continue;
            };
            vms.push(Vm {
                name: path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                source: "local".to_string(),
                state: state.to_string(),
            });
        }
        vms.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(vms)
    }

    /// The system that the VM `name` runs, as Tart writes it.
    pub fn system(&self, name: &str) -> Option<String> {
        let text = fs::read(self.home.join("vms").join(name).join(CONFIGURATION)).ok()?;
        let configuration: serde_json::Value = serde_json::from_slice(&text).ok()?;
        configuration["os"].as_str().map(str::to_string)
    }

    pub fn has_image(&self, repository: &str, digest: &str) -> bool {
        self.home
            .join("cache/OCIs")
            .join(repository)
            .join(digest)
            .join(CONFIGURATION)
            .is_file()
    }
}

/// The state of the VM in `directory`, in the words of Tart, or `None`
/// for a directory that holds no VM.
fn state(directory: &Path) -> Result<Option<&'static str>, String> {
    let configuration = directory.join(CONFIGURATION);
    let file = match File::open(&configuration) {
        Ok(file) => file,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(error) => return Err(format!("cannot read {}: {error}", configuration.display())),
    };
    let locked = is_locked(&file).map_err(|error| {
        format!(
            "cannot ask for the lock of {}: {error}",
            configuration.display()
        )
    })?;
    Ok(Some(if locked {
        "running"
    } else if directory.join(SAVED_STATE).exists() {
        "suspended"
    } else {
        "stopped"
    }))
}

/// Whether another process has the lock that `tart run` takes. It asks
/// only, so it never keeps a VM from its start.
#[cfg(unix)]
fn is_locked(file: &File) -> std::io::Result<bool> {
    use rustix::process::{Flock, FlockType, fcntl_getlk};
    Ok(fcntl_getlk(file, &Flock::from(FlockType::WriteLock))?.is_some())
}

#[cfg(not(unix))]
fn is_locked(_file: &File) -> std::io::Result<bool> {
    Ok(false)
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};

    use super::*;

    /// Tells the child of the test below which file it locks.
    const LOCK_FILE: &str = "STORE_FILES_TEST_LOCK";

    /// The `tart run` of the test below. The kernel does not report a
    /// lock to the process that holds it, so another one must.
    #[test]
    #[ignore = "a child process that the next test starts"]
    fn holds_the_lock_of_a_vm() {
        let Some(path) = std::env::var_os(LOCK_FILE) else {
            return;
        };
        let file = File::options().write(true).open(path).expect("opens");
        rustix::fs::fcntl_lock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
            .expect("locks");
        println!("locked");
        // Until the parent closes the pipe.
        let _ = std::io::stdin().read(&mut [0]);
    }

    #[test]
    fn the_files_of_the_store_say_what_each_vm_does() {
        let home = tempfile::tempdir().expect("a temporary directory");
        let store = StoreFiles {
            home: home.path().to_path_buf(),
        };
        assert_eq!(store.vms(), Ok(Vec::new()), "a store with no VM yet");

        let vm = |name: &str, system: &str| {
            let directory = home.path().join("vms").join(name);
            fs::create_dir_all(&directory).expect("a directory");
            let configuration = directory.join(CONFIGURATION);
            let text = format!(r#"{{"version":1,"os":"{system}"}}"#);
            fs::write(&configuration, text).expect("a configuration");
            configuration
        };
        let runs = vm("vapor-vm-1-shared", "darwin");
        let saved = vm("vapor-vm-prepared-1", "darwin");
        fs::write(saved.with_file_name(SAVED_STATE), "state").expect("a saved state");
        vm("my-own-vm", "linux");
        // A VM that is made right now, and a file of the Finder.
        fs::create_dir(home.path().join("vms/half")).expect("a directory");
        fs::write(home.path().join("vms/.DS_Store"), "x").expect("a file");

        let mut tart_run = Command::new(std::env::current_exe().expect("this program"))
            .args(["--ignored", "--exact", "--nocapture"])
            .arg("store_files::tests::holds_the_lock_of_a_vm")
            .env(LOCK_FILE, &runs)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("the child starts");
        // Open until the child ended, which prints its result there.
        let mut output = BufReader::new(tart_run.stdout.take().expect("its output")).lines();
        assert!(
            output.any(|line| line.is_ok_and(|line| line.contains("locked"))),
            "the child took no lock"
        );
        let states = |store: &StoreFiles| -> Vec<(String, String)> {
            let vms = store.vms().expect("a look");
            vms.into_iter().map(|vm| (vm.name, vm.state)).collect()
        };
        let expected = |shared: &str| {
            [
                ("my-own-vm", "stopped"),
                ("vapor-vm-1-shared", shared),
                ("vapor-vm-prepared-1", "suspended"),
            ]
            .map(|(name, state)| (name.to_string(), state.to_string()))
        };
        assert_eq!(states(&store), expected("running"));

        drop(tart_run.stdin.take().map(|mut pipe| pipe.write_all(b"\n")));
        assert!(output.last().is_some_and(|line| line.is_ok()));
        assert!(tart_run.wait().expect("the child ends").success());
        assert_eq!(states(&store), expected("stopped"));

        assert_eq!(store.system("my-own-vm").as_deref(), Some("linux"));
        assert_eq!(store.system("half"), None);
    }

    #[test]
    fn an_image_is_there_only_under_its_digest() {
        let home = tempfile::tempdir().expect("a temporary directory");
        let store = StoreFiles {
            home: home.path().to_path_buf(),
        };
        let image = home.path().join("cache/OCIs/ghcr.io/x/y/sha256:1");
        fs::create_dir_all(&image).expect("a directory");
        assert!(!store.has_image("ghcr.io/x/y", "sha256:1"), "half pulled");
        fs::write(image.join(CONFIGURATION), "{}").expect("a configuration");
        assert!(store.has_image("ghcr.io/x/y", "sha256:1"));
        assert!(!store.has_image("ghcr.io/x/y", "sha256:2"));
    }
}
