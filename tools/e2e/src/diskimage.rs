//! Throwaway disk images. A scenario or a soak phase mounts one to get a
//! filesystem with different rules from the sandbox's own: case-sensitive
//! APFS for collision tests, a tiny volume for disk-full tests, exFAT for
//! no-xattr and coarse-mtime tests, FAT32 and exFAT for a top folder with
//! no creation time, as on a card. The image is detached and deleted on
//! drop.
//!
//! macOS has `hdiutil` for all of them. Linux makes a plain disk (ext4)
//! and btrfs, on a loop device that `sudo` mounts.
//!
//! An attach changes the machine outside the sandbox, so it happens in a
//! virtual machine only, and never on the machine of a contributor.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::Failure;
use crate::process::InTurn;

/// Scenarios run side by side, and their disks come and go one at a
/// time. The system gives the number of a detached disk to the next one,
/// and `hdiutil create` takes a number too. With this lock, a number that
/// was looked up is still the one of the same image when it is used.
static DISKS: Mutex<()> = Mutex::new(());

/// How often [`DiskImage::create_at`] asks macOS that is busy, a second apart.
const CREATE_TRIES: u32 = 10;

fn one_at_a_time() -> MutexGuard<'static, ()> {
    // It guards no data, so a scenario that panicked spoiled nothing.
    DISKS.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageFs {
    /// What the system puts on a disk by default: APFS on macOS, ext4 on
    /// Linux. For a scenario about a disk, whatever is on it.
    Plain,
    /// btrfs, whose subvolumes have no mount point. Linux only.
    Btrfs,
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
    fn hdiutil_name(self) -> Option<&'static str> {
        match self {
            ImageFs::ApfsCaseSensitive => Some("Case-sensitive APFS"),
            ImageFs::Apfs | ImageFs::Plain => Some("APFS"),
            ImageFs::ExFat => Some("ExFAT"),
            ImageFs::Fat32 | ImageFs::Fat32NoSerial => Some("MS-DOS FAT32"),
            ImageFs::Btrfs => None,
        }
    }

    /// The program that makes the filesystem in a file on Linux.
    fn linux_mkfs(self) -> Option<&'static str> {
        match self {
            ImageFs::Plain => Some("mkfs.ext4"),
            ImageFs::Btrfs => Some("mkfs.btrfs"),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct DiskImage {
    pub image_path: PathBuf,
    pub mount_point: PathBuf,
    attached: bool,
    /// The number that the system gives the volume at the mount point.
    volume: Option<u64>,
}

impl DiskImage {
    /// Why no disk with `fs` is mounted on this machine, or `None` where
    /// one can be.
    pub fn blocker_of(fs: ImageFs) -> Option<String> {
        if !cfg!(target_os = "linux") {
            return match fs.hdiutil_name() {
                None => Some("only Linux has btrfs".to_string()),
                Some(_) => Self::blocker(),
            };
        }
        if let Some(refusal) = Self::refusal() {
            return Some(refusal);
        }
        let Some(mkfs) = fs.linux_mkfs() else {
            return Some(format!("Linux makes no disk with {fs:?} here"));
        };
        let there = Command::new(mkfs)
            .arg("-V")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok();
        (!there).then(|| format!("`{mkfs}` is not installed"))
    }

    /// Why this machine attaches no image of the kinds that `hdiutil`
    /// makes, or `None` where it does.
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

    /// The rule behind both, which mounts nothing and makes no file.
    fn refusal() -> Option<String> {
        refusal_on(
            std::env::consts::OS,
            vapor_virtual_mac::machine_refusal(),
            SUDO,
        )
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
        if cfg!(target_os = "linux") {
            return Self::create_on_linux(image_path, mount_point, size_mb, fs);
        }
        let hdiutil_name = fs
            .hdiutil_name()
            .ok_or_else(|| Failure::new(format!("hdiutil makes no {fs:?}")))?;
        // The spelling that `hdiutil info` has for it.
        let image_path = match (image_path.parent(), image_path.file_name()) {
            (Some(folder), Some(name)) => vapor_shared::paths::canonicalize(folder)?.join(name),
            _ => image_path,
        };
        // Another program of macOS can hold the disk of the new image for a
        // moment, as for a detach. Any other refusal is an error at once.
        for attempt in 1.. {
            let turn = one_at_a_time();
            let create = Command::new("hdiutil")
                .args([
                    "create",
                    "-size",
                    &format!("{size_mb}m"),
                    "-fs",
                    hdiutil_name,
                    "-volname",
                    name,
                ])
                .arg(&image_path)
                .output_in_turn()?;
            drop(turn);
            if create.status.success() {
                break;
            }
            let refusal = String::from_utf8_lossy(&create.stderr).into_owned();
            // The refused try can leave its disk attached, and the image of
            // the next one has the same path.
            Self::take_away(&image_path);
            if attempt == CREATE_TRIES || !refusal.contains("Resource busy") {
                return Err(Failure::new(format!("hdiutil create failed: {refusal}")));
            }
            println!("[e2e]   hdiutil create {name}: resource busy, try {attempt}");
            let _ = std::fs::remove_file(&image_path);
            std::thread::sleep(std::time::Duration::from_secs(1));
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
            attached: false,
            volume: None,
        };
        if let Err(failure) = image.connect() {
            let _ = std::fs::remove_file(&image.image_path);
            return Err(failure);
        }
        Ok(image)
    }

    /// The image is a file in the sandbox, and the user of the run owns
    /// what is on it.
    fn create_on_linux(
        image_path: PathBuf,
        mount_point: PathBuf,
        size_mb: u32,
        fs: ImageFs,
    ) -> Result<Self, Failure> {
        let mkfs = fs
            .linux_mkfs()
            .ok_or_else(|| Failure::new(format!("Linux makes no disk with {fs:?} here")))?;
        std::fs::File::create_new(&image_path)?.set_len(u64::from(size_mb) * 1024 * 1024)?;
        let mut image = Self {
            image_path: vapor_shared::paths::canonicalize(&image_path)?,
            mount_point,
            attached: false,
            volume: None,
        };
        let made = (|| -> Result<(), Failure> {
            run(Command::new(mkfs).arg("-q").arg(&image.image_path))?;
            image.connect()?;
            let mount_point = image.mount_point.display().to_string();
            let owner = format!(
                "--reference={}",
                image
                    .image_path
                    .parent()
                    .unwrap_or(&image.image_path)
                    .display()
            );
            sudo(&["chown", &owner, &mount_point])?;
            // ext4 makes this folder for its repair tool. It is root's,
            // and a scenario looks for files that nobody put on the disk.
            if fs == ImageFs::Plain {
                sudo(&["rmdir", &format!("{mount_point}/lost+found")])?;
            }
            Ok(())
        })();
        // On a failure the drop detaches the image and removes it.
        made.map(|()| image)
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
        if cfg!(target_os = "linux") {
            sudo(&[
                "mount",
                "-o",
                if read_only { "loop,ro" } else { "loop" },
                &self.image_path.display().to_string(),
                &self.mount_point.display().to_string(),
            ])?;
            self.attached = true;
            self.volume = volume_at(&self.mount_point);
            return Ok(());
        }
        let attach = Command::new("hdiutil")
            .args(["attach", "-nobrowse", "-noautoopen"])
            .args(read_only.then_some("-readonly"))
            .arg("-mountpoint")
            .arg(&self.mount_point)
            .arg(&self.image_path)
            .output_in_turn()?;
        if !attach.status.success() {
            // The disk can be there with no volume that mounts.
            Self::take_away(&self.image_path);
            return Err(Failure::new(format!(
                "hdiutil attach failed: {}",
                String::from_utf8_lossy(&attach.stderr)
            )));
        }
        self.attached = true;
        self.volume = volume_at(&self.mount_point);
        // A detach looks the image up by its path. With the image under
        // another spelling there, it would find no device, say nothing,
        // and leave the disk attached. The mount point is still the one
        // of this attach, so it takes the disk away here.
        if Self::device(&self.image_path)?.is_none() {
            run(Command::new("hdiutil")
                .args(["detach", "-force"])
                .arg(&self.mount_point))?;
            self.attached = false;
            return Err(Failure::new(format!(
                "hdiutil info does not list {} under that path",
                self.image_path.display()
            )));
        }
        Ok(())
    }

    /// Detaches the image and deletes it.
    pub fn detach(&mut self) -> Result<(), Failure> {
        self.disconnect()?;
        let _ = std::fs::remove_file(&self.image_path);
        Ok(())
    }

    /// Detaches the image and keeps it, so that [`Self::connect`] mounts
    /// the same disk again. An error when its volume is still at the mount
    /// point: a scenario that goes on would wait for a folder that the disk
    /// covers.
    pub fn disconnect(&mut self) -> Result<(), Failure> {
        if !self.attached {
            return Ok(());
        }
        let is_gone = Self::take_away(&self.image_path);
        if let Some(volume) = self.volume {
            let covers = || volume_at(&self.mount_point) == Some(volume);
            // The system can list no disk for the image and still have it at
            // the mount point. A forced detach can take the volume away and
            // fail for its disk, which is busy for a moment. The disk keeps its
            // number until a detach works, so the next try goes by that.
            let mut disk = None;
            for _ in 0..10 {
                if covers() {
                    disk = self.disk_at_the_mount_point();
                } else if disk.is_none() {
                    break;
                }
                if self.take_by_force(disk.as_deref()) {
                    disk = None;
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
            }
            if covers() || disk.is_some() {
                return Err(Failure::new(format!(
                    "the disk of {} did not leave {}: the system lists no disk for that image or \
                     refuses to detach it",
                    self.image_path.display(),
                    self.mount_point.display()
                )));
            }
        }
        // What took the mount away can have taken the disk with it.
        if !is_gone && Self::device(&self.image_path)?.is_some() {
            return Err(Failure::new(format!(
                "the disk of {} is still attached: the system refuses to detach it",
                self.image_path.display()
            )));
        }
        (self.attached, self.volume) = (false, None);
        let _ = vapor_platform::fs_ops::remove_empty_folder(&self.mount_point);
        Ok(())
    }

    /// The disk of the volume at the mount point, as `/dev/disk4s1`, from the
    /// table of mounts of macOS. It has the disk also when `hdiutil` lists none
    /// for the image.
    fn disk_at_the_mount_point(&self) -> Option<String> {
        if cfg!(target_os = "linux") {
            return None;
        }
        let mut df = Command::new("df");
        let table = df.arg("-P").arg(&self.mount_point).output_in_turn().ok()?;
        let table = String::from_utf8_lossy(&table.stdout).into_owned();
        let disk = table.lines().nth(1)?.split_whitespace().next()?;
        disk.starts_with("/dev/disk").then(|| disk.to_string())
    }

    /// Takes `disk` away, or what is at the mount point, and says whether that
    /// worked.
    fn take_by_force(&self, disk: Option<&str>) -> bool {
        let _turn = one_at_a_time();
        let mount_point = self.mount_point.display().to_string();
        let done = if cfg!(target_os = "linux") {
            sudo(&["umount", "--lazy", &mount_point]).map(drop)
        } else {
            let disk = disk.unwrap_or(&mount_point);
            run(Command::new("hdiutil").args(["detach", "-force", disk])).map(drop)
        };
        if let Err(error) = &done {
            println!("[e2e]   {error}");
        }
        done.is_ok()
    }

    /// Detaches each disk that has the image `image`, and says whether none
    /// is left.
    fn take_away(image: &Path) -> bool {
        // A daemon may still hold a file open for a moment; retry.
        for attempt in 0..=10 {
            let force = attempt == 10;
            match Self::try_detach(image, force) {
                Ok(true) => return true,
                Ok(false) => {}
                Err(error) => println!("[e2e]   {error}"),
            }
            if !force {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
        false
    }

    /// Detaches one disk of the image, and says whether none is left.
    /// Between two tries another scenario can attach a disk, so each one
    /// looks up the device. The mount point would not do: a scenario that
    /// fails can leave it under another path.
    fn try_detach(image: &Path, force: bool) -> Result<bool, Failure> {
        let _turn = one_at_a_time();
        let Some(device) = Self::device(image)? else {
            return Ok(true);
        };
        if cfg!(target_os = "linux") {
            // Forced, the mount leaves at once, and the kernel lets go of
            // the disk when its last file is closed.
            let force = if force { "--lazy" } else { "--quiet" };
            return Ok(sudo(&["umount", force, &device]).is_ok());
        }
        let detach = Command::new("hdiutil")
            .arg("detach")
            .args(force.then_some("-force"))
            .arg(device)
            .output_in_turn()?;
        if !detach.status.success() {
            let refusal = String::from_utf8_lossy(&detach.stderr);
            println!("[e2e]   hdiutil detach: {}", refusal.trim());
            return Ok(false);
        }
        Ok(Self::device(image)?.is_none())
    }

    /// The device that the image has now (`/dev/disk8`, `/dev/loop8`), or
    /// `None` when it is not attached.
    fn device(image: &Path) -> Result<Option<String>, Failure> {
        if cfg!(target_os = "linux") {
            let devices = run(Command::new("losetup")
                .args(["--noheadings", "--output", "NAME", "--associated"])
                .arg(image))?;
            return Ok(devices.lines().next().map(|name| name.trim().to_owned()));
        }
        let info = Command::new("hdiutil").arg("info").output_in_turn()?;
        if !info.status.success() {
            return Err(Failure::new(format!(
                "hdiutil info failed: {}",
                String::from_utf8_lossy(&info.stderr)
            )));
        }
        let info = String::from_utf8_lossy(&info.stdout);
        Ok(device_of(&info, image))
    }
}

/// Why no disk is mounted on this machine: `machine` says why it is no
/// virtual one. A mount on Linux needs the rights of root, which `sudo`
/// has to give with no password.
fn refusal_on(os: &str, machine: Option<String>, sudo: &str) -> Option<String> {
    if let Some(reason) = machine {
        return Some(format!(
            "a disk image is attached in a virtual machine only, and {reason}"
        ));
    }
    (os == "linux" && as_root(sudo, &["true"]).is_err())
        .then(|| "a mount needs `sudo`, and `sudo` asks for a password here".to_string())
}

const SUDO: &str = "sudo";

/// Runs a command as root, and never asks for a password.
pub(crate) fn sudo(command: &[&str]) -> Result<String, Failure> {
    as_root(SUDO, command)
}

fn as_root(sudo: &str, command: &[&str]) -> Result<String, Failure> {
    run(Command::new(sudo).arg("--non-interactive").args(command))
}

/// What the command prints, or why it failed.
pub(crate) fn run(command: &mut Command) -> Result<String, Failure> {
    let output = command.output_in_turn()?;
    if !output.status.success() {
        return Err(Failure::new(format!(
            "{command:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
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
        if let Err(error) = self.detach() {
            println!("[e2e]   {error}");
        }
    }
}

/// The volume that `path` is on. Only Unix has disk images here.
fn volume_at(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|found| found.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// The device of `image` in what `hdiutil info` prints: for each
/// attached image a line of `=`, a line with its path, and after it one
/// line for each device, the whole disk first.
fn device_of(info: &str, image: &Path) -> Option<String> {
    let mut is_the_image = false;
    for line in info.lines() {
        if let Some((name, path)) = line.split_once(" : ")
            && name.trim() == "image-path"
        {
            is_the_image = Path::new(path) == image;
        } else if line.starts_with("====") {
            is_the_image = false;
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

    #[test]
    fn a_disk_of_the_next_image_is_not_the_one_of_this_image() {
        // The first image has no device yet, and the second one no line
        // with a path that this parser knows.
        let info = "\
================================================
image-path      : /private/sandbox/S95/card.dmg
image-type      : read/write
================================================
image-alias     : /sandbox/S96/disk.dmg
/dev/disk4\tFDisk_partition_scheme\t
";
        assert_eq!(
            device_of(info, Path::new("/private/sandbox/S95/card.dmg")),
            None
        );
        // Another spelling of a path is not found: an attach fails then.
        assert_eq!(
            device_of(
                &TWO_DISKS.replace("/sandbox", "/private/sandbox"),
                Path::new("/sandbox/S95/other-card.dmg")
            ),
            None
        );
    }

    /// The system gives the number of a detached disk to the next one. On
    /// a machine that makes no disk image, the test above is what checks
    /// the lookup.
    #[test]
    fn a_detach_leaves_the_disk_that_got_the_number() {
        if DiskImage::blocker().is_some() {
            return;
        }
        // Next to this program: macOS attaches no image that lies on a volume in memory,
        // and the temporary folder can be on one.
        let program = std::env::current_exe().expect("this program");
        let on_a_disk = program.parent().expect("its folder");
        let directory = tempfile::tempdir_in(on_a_disk).expect("a temporary directory");
        let disk = |name: &str| {
            DiskImage::create(directory.path(), name, 16, ImageFs::ExFat).expect("a disk image")
        };
        let pair = |round: u32| {
            let first = disk(&format!("first-{round}"));
            let number = device(&first);
            assert!(number.is_some(), "the first disk is attached");
            // Something else takes the first disk away. macOS can refuse a new
            // disk for a moment, so one try is not enough.
            let is_gone = DiskImage::take_away(&first.image_path);
            assert!(is_gone, "the first disk is detached");
            let second = disk(&format!("second-{round}"));
            let same = device(&second) == number;
            same.then_some((first, second, number))
        };
        // macOS attaches images of its own, and one of them can take the
        // number first. Then the pair shows nothing, and the next one can.
        let (mut first, second, number) = (0..5)
            .find_map(pair)
            .expect("a disk with the number of the one before it");
        first.disconnect().expect("the disk leaves");
        assert_eq!(device(&second), number);
    }

    /// A try to make an image that macOS refused can leave its disk attached,
    /// and the next image has the same path.
    #[test]
    fn a_detach_takes_every_disk_of_the_image() {
        if DiskImage::blocker().is_some() {
            return;
        }
        let program = std::env::current_exe().expect("this program");
        let on_a_disk = program.parent().expect("its folder");
        let directory = tempfile::tempdir_in(on_a_disk).expect("a temporary directory");
        let make = || {
            DiskImage::create(directory.path(), "card", 16, ImageFs::ExFat).expect("a disk image")
        };
        let mut refused = make();
        refused.disconnect().expect("the disk leaves");
        let left = Command::new("hdiutil")
            .args(["attach", "-nomount"])
            .arg(&refused.image_path)
            .output_in_turn()
            .expect("hdiutil");
        let refusal = String::from_utf8_lossy(&left.stderr);
        assert!(
            left.status.success(),
            "the disk of the refused try is attached: {refusal}"
        );
        std::fs::remove_file(&refused.image_path).expect("the image goes");
        assert!(device(&refused).is_some(), "its disk stays");

        let mut image = make();
        image.disconnect().expect("the disk leaves");
        assert_eq!(device(&image), None);
    }

    #[test]
    fn a_disk_that_the_system_does_not_list_leaves_by_its_mount_point() {
        if DiskImage::blocker().is_some() {
            return;
        }
        let program = std::env::current_exe().expect("this program");
        let on_a_disk = program.parent().expect("its folder");
        let directory = tempfile::tempdir_in(on_a_disk).expect("a temporary directory");
        let mut image =
            DiskImage::create(directory.path(), "card", 16, ImageFs::ExFat).expect("a disk image");
        // Under a path that the system has no disk for, as when it does not
        // list the one that is there.
        let path = std::mem::replace(&mut image.image_path, directory.path().join("other.dmg"));
        let volume = volume_at(&image.mount_point);
        image.disconnect().expect("the disk leaves");
        assert_ne!(volume_at(&image.mount_point), volume);
        image.image_path = path;
        assert_eq!(device(&image), None);
    }

    /// A program that reads the disk itself keeps it busy, also when its volume
    /// is gone.
    #[test]
    fn a_disk_that_is_busy_after_its_volume_went_leaves_when_it_is_free() {
        if DiskImage::blocker().is_some() || cfg!(target_os = "linux") {
            return;
        }
        let program = std::env::current_exe().expect("this program");
        let on_a_disk = program.parent().expect("its folder");
        let directory = tempfile::tempdir_in(on_a_disk).expect("a temporary directory");
        let mut image =
            DiskImage::create(directory.path(), "card", 16, ImageFs::ExFat).expect("a disk image");
        let disk = image.disk_at_the_mount_point().expect("its disk");
        // macOS opens a disk with a mounted volume only by its raw name.
        let raw = disk.replacen("/dev/disk", "/dev/rdisk", 1);
        let reader = std::fs::File::open(raw).expect("the disk opens");
        let ends = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(2));
            drop(reader);
        });
        let path = std::mem::replace(&mut image.image_path, directory.path().join("other.dmg"));
        image.disconnect().expect("the disk leaves");
        ends.join().expect("the reader");
        image.image_path = path;
        assert_eq!(device(&image), None);
    }

    fn device(image: &DiskImage) -> Option<String> {
        DiskImage::device(&image.image_path).expect("a lookup")
    }

    /// `true` and `false` stand in for a `sudo` that gives the rights and
    /// for one that asks for a password.
    #[cfg(unix)]
    #[test]
    fn a_disk_needs_a_virtual_machine_and_on_linux_a_sudo_that_asks_for_no_password() {
        assert_eq!(refusal_on("linux", None, "true"), None);
        let asks = refusal_on("linux", None, "false").expect("no mount with a password");
        assert!(asks.contains("asks for a password"), "{asks}");
        assert_eq!(
            refusal_on("macos", None, "false"),
            None,
            "hdiutil needs none"
        );
        let person = refusal_on("linux", Some("a person works on it".to_string()), "true")
            .expect("no disk on the machine of a person");
        assert!(person.contains("a person works on it"), "{person}");
    }

    #[test]
    fn a_machine_that_is_not_virtual_makes_no_disk_image() {
        let Some(refusal) = DiskImage::refusal() else {
            // A CI runner is a virtual machine: the scenarios attach there.
            return;
        };
        let directory = tempfile::tempdir().expect("a temporary directory");
        let failure = DiskImage::create(directory.path(), "disk", 16, ImageFs::Apfs)
            .expect_err("no disk image");
        assert_eq!(failure.message, refusal);
        let left = std::fs::read_dir(directory.path()).expect("it lists");
        assert_eq!(left.count(), 0, "it made a file or a folder");
        for fs in [ImageFs::Plain, ImageFs::Btrfs, ImageFs::Apfs] {
            assert!(DiskImage::blocker_of(fs).is_some(), "{fs:?}");
        }
        assert!(DiskImage::blocker().is_some());
    }
}
