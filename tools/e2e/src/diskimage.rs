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
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::Failure;

/// Scenarios run side by side, and their disks come and go one at a
/// time. The system gives the number of a detached disk to the next one,
/// and `hdiutil create` takes a number too. With this lock, a number that
/// was looked up is still the one of the same image when it is used.
static DISKS: Mutex<()> = Mutex::new(());

fn one_at_a_time() -> MutexGuard<'static, ()> {
    // It guards no data, so a scenario that panicked spoiled nothing.
    DISKS.lock().unwrap_or_else(PoisonError::into_inner)
}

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
        let turn = one_at_a_time();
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
        drop(turn);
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
            // The spelling that `hdiutil info` has for it.
            image_path: vapor_shared::paths::canonicalize(&image_path)?,
            mount_point,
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
        let _turn = one_at_a_time();
        std::fs::create_dir_all(&self.mount_point)?;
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
        // A daemon may still hold a file open for a moment; retry.
        for attempt in 0..=10 {
            let force = attempt == 10;
            match self.try_detach(force) {
                Ok(true) => break,
                Ok(false) => {}
                Err(error) => println!("[e2e]   {error}"),
            }
            if !force {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
        self.attached = false;
        let _ = std::fs::remove_dir(&self.mount_point);
    }

    /// Detaches the image one time, and says whether it is detached now.
    /// Between two tries another scenario can attach a disk, so each one
    /// looks up the device. The mount point would not do: a scenario that
    /// fails can leave it under another path.
    fn try_detach(&self, force: bool) -> Result<bool, Failure> {
        let _turn = one_at_a_time();
        let Some(device) = self.device()? else {
            return Ok(true);
        };
        let detach = Command::new("hdiutil")
            .args(["detach", "-quiet"])
            .args(force.then_some("-force"))
            .arg(device)
            .status()?;
        Ok(detach.success())
    }

    /// The device that the image has now (`/dev/disk8`), or `None` when
    /// it is not attached.
    fn device(&self) -> Result<Option<String>, Failure> {
        let info = Command::new("hdiutil").arg("info").output()?;
        if !info.status.success() {
            return Err(Failure::new(format!(
                "hdiutil info failed: {}",
                String::from_utf8_lossy(&info.stderr)
            )));
        }
        let info = String::from_utf8_lossy(&info.stdout);
        Ok(device_of(&info, &self.image_path))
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

/// The device of `image` in what `hdiutil info` prints: for each
/// attached image a line with its path, and after it one line for each
/// device, the whole disk first.
fn device_of(info: &str, image: &Path) -> Option<String> {
    let mut is_the_image = false;
    for line in info.lines() {
        if let Some((name, path)) = line.split_once(" : ")
            && name.trim() == "image-path"
        {
            is_the_image = Path::new(path) == image;
        } else if is_the_image && line.starts_with("/dev/disk") {
            return line.split_whitespace().next().map(str::to_owned);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_DISKS: &str = "\
framework       : 675
driver          : 27.0
================================================
image-path      : /sandbox/S95/other-card.dmg
image-alias     : /sandbox/S95/other-card.dmg
image-type      : read/write
writeable       : TRUE
/dev/disk4\tFDisk_partition_scheme\t
/dev/disk4s1\tWindows_NTFS\t/sandbox/S95/other-card-mnt
================================================
image-path      : /sandbox/S96/a : disk.dmg
image-type      : read/write
/dev/disk12\tGUID_partition_scheme\t
/dev/disk12s1\tApple_APFS\t
/dev/disk13\tEF57347C-0000-11AA-AA11-00306543ECAC\t
/dev/disk13s1\t41504653-0000-11AA-AA11-00306543ECAC\t/sandbox/S96/mnt
";

    #[test]
    fn a_disk_is_found_by_its_image_and_by_nothing_else() {
        let device = |image: &str| device_of(TWO_DISKS, Path::new(image));
        assert_eq!(
            device("/sandbox/S95/other-card.dmg").as_deref(),
            Some("/dev/disk4")
        );
        assert_eq!(
            device("/sandbox/S96/a : disk.dmg").as_deref(),
            Some("/dev/disk12")
        );
        // An image that is gone has no device, whoever has its number.
        assert_eq!(device("/sandbox/S95/card.dmg"), None);
        assert_eq!(device_of("", Path::new("/sandbox/S95/card.dmg")), None);
    }

    /// The system gives the number of a detached disk to the next one. On
    /// a machine that makes no disk image, the test above is what checks
    /// the lookup.
    #[test]
    fn a_detach_leaves_the_disk_that_got_the_number() {
        if DiskImage::blocker().is_some() {
            return;
        }
        let directory = tempfile::tempdir().expect("a temporary directory");
        let disk = |name: &str| {
            DiskImage::create(directory.path(), name, 16, ImageFs::ExFat).expect("a disk image")
        };
        let pair = |round: u32| {
            let first = disk(&format!("first-{round}"));
            let number = first.device().expect("a lookup");
            assert!(number.is_some(), "the first disk is attached");
            // Something else takes the first disk away.
            let gone = Command::new("hdiutil")
                .args(["detach", "-quiet"])
                .args(&number)
                .status()
                .expect("hdiutil");
            assert!(gone.success(), "the first disk is detached");
            let second = disk(&format!("second-{round}"));
            let same = second.device().expect("a lookup") == number;
            same.then_some((first, second, number))
        };
        // macOS attaches images of its own, and one of them can take the
        // number first. Then the pair shows nothing, and the next one can.
        let (mut first, second, number) = (0..5)
            .find_map(pair)
            .expect("a disk with the number of the one before it");
        first.disconnect();
        assert_eq!(second.device().expect("a lookup"), number);
    }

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
