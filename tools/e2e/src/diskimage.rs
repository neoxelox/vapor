//! Throwaway disk images (macOS `hdiutil`). A scenario or a soak phase
//! mounts one to get a filesystem with different rules from the
//! sandbox's own: case-sensitive APFS for collision tests, a tiny
//! volume for disk-full tests, exFAT for no-xattr and coarse-mtime
//! tests, FAT32 and exFAT for a top folder with no creation time, as on
//! a card. The image is detached and deleted on drop.
//!
//! An attach changes the machine outside the sandbox, so it happens in a
//! virtual machine only, and never on the Mac of a contributor.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Failure;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageFs {
    /// Case-sensitive APFS.
    ApfsCaseSensitive,
    /// Default (case-insensitive) APFS.
    Apfs,
    /// exFAT: no extended attributes, 2 s mtime granularity, no
    /// creation time for the top folder.
    ExFat,
    /// FAT32: as exFAT, with no file over 4 GiB.
    Fat32,
    /// FAT32 with no serial number: nothing on the disk tells its top
    /// folder from the one of another disk.
    Fat32NoSerial,
}

impl ImageFs {
    fn hdiutil_name(self) -> &'static str {
        match self {
            ImageFs::ApfsCaseSensitive => "Case-sensitive APFS",
            ImageFs::Apfs => "APFS",
            ImageFs::ExFat => "ExFAT",
            ImageFs::Fat32 | ImageFs::Fat32NoSerial => "MS-DOS FAT32",
        }
    }
}

#[derive(Debug)]
pub struct DiskImage {
    pub image_path: PathBuf,
    pub mount_point: PathBuf,
    /// The device of the image (`/dev/disk8`). The image is detached
    /// by it: the mount point can have moved, when the folder above it
    /// got another name or went to a trash.
    device: Option<String>,
    attached: bool,
}

impl DiskImage {
    /// Why no disk image is attached on this machine, or `None` where
    /// one can be.
    pub fn blocker() -> Option<String> {
        if !cfg!(target_os = "macos") {
            return Some("only macOS has `hdiutil`".to_string());
        }
        if let Some(refusal) = Self::refusal() {
            return Some(refusal);
        }
        let works = Command::new("hdiutil")
            .arg("info")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        (!works).then(|| "`hdiutil info` does not work here".to_string())
    }

    /// The rule behind [`Self::blocker`], which starts no `hdiutil`.
    fn refusal() -> Option<String> {
        vapor_virtual_mac::refusal().map(|reason| {
            format!("a disk image is attached in a virtual machine only, and {reason}")
        })
    }

    /// Creates a `size_mb` image under `directory` and mounts it at
    /// `<directory>/<name>-mnt`, hidden from Finder.
    pub fn create(
        directory: &Path,
        name: &str,
        size_mb: u32,
        fs: ImageFs,
    ) -> Result<Self, Failure> {
        Self::create_at(
            &directory.join(format!("{name}.dmg")),
            &directory.join(format!("{name}-mnt")),
            name,
            size_mb,
            fs,
        )
    }

    /// Creates a `size_mb` image at `image_path` and mounts it at
    /// `mount_point`, hidden from Finder. A folder that is there
    /// already is mounted over: what it holds is out of sight until
    /// the image is detached.
    pub fn create_at(
        image_path: &Path,
        mount_point: &Path,
        name: &str,
        size_mb: u32,
        fs: ImageFs,
    ) -> Result<Self, Failure> {
        // Here too, for a caller that did not ask for the need.
        if let Some(refusal) = Self::refusal() {
            return Err(Failure::new(refusal));
        }
        let image_path = image_path.to_path_buf();
        let mount_point = mount_point.to_path_buf();
        std::fs::create_dir_all(&mount_point)?;
        let create = Command::new("hdiutil")
            .args([
                "create",
                "-quiet",
                "-size",
                &format!("{size_mb}m"),
                "-fs",
                fs.hdiutil_name(),
                "-volname",
                name,
            ])
            .arg(&image_path)
            .output()?;
        if !create.status.success() {
            return Err(Failure::new(format!(
                "hdiutil create failed: {}",
                String::from_utf8_lossy(&create.stderr)
            )));
        }
        if fs == ImageFs::Fat32NoSerial
            && let Err(failure) = clear_fat32_serial(&image_path)
        {
            let _ = std::fs::remove_file(&image_path);
            return Err(failure);
        }
        let mut image = Self {
            image_path,
            mount_point,
            device: None,
            attached: false,
        };
        if let Err(failure) = image.connect() {
            let _ = std::fs::remove_file(&image.image_path);
            return Err(failure);
        }
        Ok(image)
    }

    /// Mounts the image at its mount point, as a disk that the user
    /// connects.
    pub fn connect(&mut self) -> Result<(), Failure> {
        self.attach(false)
    }

    /// Mounts the image at its mount point as a disk that takes no
    /// write: a card with its lock switch on.
    pub fn connect_read_only(&mut self) -> Result<(), Failure> {
        self.attach(true)
    }

    fn attach(&mut self, read_only: bool) -> Result<(), Failure> {
        std::fs::create_dir_all(&self.mount_point)?;
        // Not quiet: the output names the device of the image.
        let attach = Command::new("hdiutil")
            .args(["attach", "-nobrowse", "-noautoopen"])
            .args(read_only.then_some("-readonly"))
            .arg("-mountpoint")
            .arg(&self.mount_point)
            .arg(&self.image_path)
            .output()?;
        if !attach.status.success() {
            return Err(Failure::new(format!(
                "hdiutil attach failed: {}",
                String::from_utf8_lossy(&attach.stderr)
            )));
        }
        self.device = String::from_utf8_lossy(&attach.stdout)
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .find(|word| word.starts_with("/dev/disk"))
            .map(str::to_owned);
        self.attached = true;
        Ok(())
    }

    /// Detaches the image and deletes it.
    pub fn detach(&mut self) {
        self.disconnect();
        let _ = std::fs::remove_file(&self.image_path);
    }

    /// Detaches the image and keeps it, so that [`Self::connect`] mounts
    /// the same disk again.
    pub fn disconnect(&mut self) {
        if !self.attached {
            return;
        }
        // By the device when it is known: a scenario that fails can
        // leave the mount point under another path, and the image must
        // not stay mounted then.
        let target = self
            .device
            .as_ref()
            .map_or(self.mount_point.as_os_str(), |device| device.as_ref());
        // A daemon may still hold a file open for a moment; retry.
        let mut detached = false;
        for _ in 0..10 {
            detached = Command::new("hdiutil")
                .args(["detach", "-quiet"])
                .arg(target)
                .status()
                .map(|status| status.success())
                .unwrap_or(false);
            if detached {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        // Only for an image that is still attached. After a detach the
        // system gives the number of the device to the next disk, and
        // a forced detach would then eject that one.
        if !detached {
            let _ = Command::new("hdiutil")
                .args(["detach", "-quiet", "-force"])
                .arg(target)
                .status();
        }
        self.attached = false;
        let _ = std::fs::remove_dir(&self.mount_point);
    }
}

/// Clears the serial number in the two boot sectors of the first
/// partition of a raw FAT32 image. No tool of macOS formats a disk
/// without one.
fn clear_fat32_serial(image_path: &Path) -> Result<(), Failure> {
    use std::io::{Read, Seek, SeekFrom, Write};

    const SECTOR: u64 = 512;
    let mut image = std::fs::File::options()
        .read(true)
        .write(true)
        .open(image_path)?;
    let mut sector = [0u8; SECTOR as usize];
    image.read_exact(&mut sector)?;
    let mut first = [0u8; 4];
    first.copy_from_slice(&sector[454..458]);
    let partition = u64::from(u32::from_le_bytes(first));
    image.seek(SeekFrom::Start(partition * SECTOR))?;
    image.read_exact(&mut sector)?;
    if &sector[82..90] != b"FAT32   " {
        return Err(Failure::new("the disk image holds no FAT32 volume"));
    }
    let backup = u64::from(u16::from_le_bytes([sector[50], sector[51]]));
    for boot_sector in [partition, partition + backup] {
        image.seek(SeekFrom::Start(boot_sector * SECTOR + 67))?;
        image.write_all(&[0; 4])?;
    }
    Ok(())
}

impl Drop for DiskImage {
    fn drop(&mut self) {
        self.detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_that_is_no_virtual_mac_makes_no_disk_image() {
        if vapor_virtual_mac::refusal().is_none() {
            // A CI runner is a virtual Mac: the scenarios attach there.
            return;
        }
        let directory = tempfile::tempdir().expect("a temporary directory");
        let failure = DiskImage::create(directory.path(), "disk", 16, ImageFs::Apfs)
            .expect_err("no disk image");
        assert!(
            failure.message.contains("in a virtual machine only"),
            "{failure}"
        );
        let left = std::fs::read_dir(directory.path()).expect("it lists");
        assert_eq!(left.count(), 0, "it made a file or a folder");
        assert!(DiskImage::blocker().is_some());
    }
}
