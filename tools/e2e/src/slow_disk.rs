//! A disk that is busy, for one daemon: the calls that wait for it take long,
//! and nothing else on the machine changes. A small library in the process of
//! the daemon does it. The C compiler that links the harness builds it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Failure;
use crate::sandbox::Home;

pub struct SlowDisk {
    folder: PathBuf,
}

impl SlowDisk {
    /// Every process of `home` that starts from now on can get a slow disk.
    pub fn for_home(root: &Path, home: &mut Home) -> Result<Self, Failure> {
        let folder = root.join("slow-disk");
        fs::create_dir_all(&folder)?;
        let (source, library) = (folder.join("slow_disk.c"), folder.join("library"));
        fs::write(&source, include_str!("slow_disk.c"))?;
        let (kind, preload): (&[&str], _) = if cfg!(target_os = "macos") {
            (&["-dynamiclib"], "DYLD_INSERT_LIBRARIES")
        } else {
            (&["-shared", "-fPIC"], "LD_PRELOAD")
        };
        crate::diskimage::run(
            Command::new("cc")
                .args(kind)
                .arg("-o")
                .arg(&library)
                .arg(&source),
        )?;
        for (name, value) in [(preload, &library), ("SLOW_DISK", &folder)] {
            home.extra_env
                .insert(name.to_string(), value.display().to_string());
        }
        Ok(Self { folder })
    }

    pub fn begin(&self) -> Result<(), Failure> {
        Ok(fs::write(self.folder.join("slow"), "")?)
    }

    /// Ends it, and gives each wait for the disk since the begin.
    pub fn end(&self) -> Result<Vec<String>, Failure> {
        fs::remove_file(self.folder.join("slow"))?;
        let waits = self.folder.join("waits");
        if !waits.exists() {
            return Ok(Vec::new());
        }
        let text = fs::read_to_string(&waits)?;
        fs::remove_file(&waits)?;
        Ok(text.lines().map(str::to_string).collect())
    }
}
