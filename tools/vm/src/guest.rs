//! One running guest: a clone that the harness started, runs commands
//! in, and deletes at the end. Nothing here touches the host beyond
//! Tart's own store and the two directories the guest shares.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use vapor_e2e::wait::stop_requested;
use vapor_e2e::{Failure, ensure};

use crate::host::Running;
use crate::tart::{self, Share, Store, Tart};

/// Where a macOS guest mounts the directories that the host shares.
pub const GUEST_SHARES: &str = "/Volumes/My Shared Files";
/// The read-only share with the installer and the driver.
pub const STAGE_SHARE: &str = "stage";
/// The share a run writes its evidence to.
pub const RESULTS_SHARE: &str = "results";

/// `tart exec` gives a command a short `PATH`; scripts get this one.
const GUEST_PATH: &str = "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

/// A boot takes about 25 s and a resume about 10 s on an idle host.
const READY_TIMEOUT: Duration = Duration::from_secs(180);
/// How long one command in a guest gets unless the caller says more.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
/// How long one probe of a guest that is coming up gets.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// How long the moment of a start lasts at most: the time in which the
/// Virtualization framework brings the guest up, and in which no other
/// guest may start or stop. The framework restores a saved guest in
/// about 14 s, and a guest that boots answers after about 25 s.
const START_MOMENT: Duration = Duration::from_secs(60);
/// How long one probe in that moment gets.
const MOMENT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Gives the main volume of a guest the whole disk. The recovery
/// partition of the image is behind the volume, so it goes first; it is
/// gone already when an earlier try came that far. Tart makes the disk
/// longer, and the partition map knows of it after a repair.
const GROW_DISK: &str = r#"exec 2>&1
set -e
store=$(diskutil info -plist / | plutil -extract APFSPhysicalStores.0.APFSPhysicalStore raw -)
disk=${store%s*}
partitions=$(diskutil list "$disk")
recovery=$(echo "$partitions" | awk '$2 == "Apple_APFS_Recovery" && $3 == "Container" { print $4 }')
[ -z "$recovery" ] || sudo diskutil apfs deleteContainer "$recovery"
yes | sudo diskutil repairDisk "$disk"
sudo diskutil apfs resizeContainer "$store" 0"#;
/// How often the harness tries that. macOS checks the volume before it
/// grows, and that check can fail on a file that changes meanwhile.
const GROW_TRIES: u32 = 3;

/// How long a guest gets to save itself to disk.
const SUSPEND_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the `tart run` of a guest gets to end after Tart said that
/// the guest stopped. Then the harness kills it.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

pub fn guest_stage() -> String {
    format!("{GUEST_SHARES}/{STAGE_SHARE}")
}

pub fn guest_results() -> String {
    format!("{GUEST_SHARES}/{RESULTS_SHARE}")
}

/// Who a guest is for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Session {
    /// A guest of a run: it has no window, and it ends with the run.
    Run,
    /// The same with a route to the Internet, for the scenarios that
    /// run against a real cloud provider.
    RunWithInternet,
    /// A guest for a person. It has no time limit: it stays up until
    /// someone stops it, also after the harness and the process that
    /// started the harness are gone. With `window`, Tart shows its
    /// screen on the host. With `internet`, it has a route to the
    /// Internet, to test what needs it, such as a real cloud provider.
    Manual { window: bool, internet: bool },
}

/// `script` with the `PATH` of a guest.
fn with_path(script: &str) -> String {
    format!("export PATH={GUEST_PATH}; {script}")
}

/// What a script printed, or the failure of one that ended with a
/// non-zero status.
fn succeeded(script: &str, output: &Output) -> Result<String, Failure> {
    ensure!(
        output.status.success(),
        "in the guest, `{script}` ended with {}: {} {}",
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub struct Guest {
    tart: Tart,
    name: String,
    child: Option<Box<dyn Running>>,
    stage: PathBuf,
    results: PathBuf,
    session: Session,
    /// How long Tart's log was when this start began. A second try of
    /// a start adds to the log of the first.
    log_before: u64,
}

impl Guest {
    /// Starts the VM `name`, which exists and does not run. Returns
    /// when the moment of the start is over, so that another guest can
    /// start or stop, and does not wait for the guest to answer:
    /// [`Guest::come_up`] does. `stage` is shared read-only and
    /// `results` read-write.
    pub fn start(
        tart: &Tart,
        name: &str,
        stage: &Path,
        results: &Path,
        session: Session,
    ) -> Result<Self, Failure> {
        let mut guest = Self {
            tart: tart.clone(),
            name: name.to_string(),
            child: None,
            stage: stage.to_path_buf(),
            results: results.to_path_buf(),
            session,
            log_before: 0,
        };
        if let Err(failure) = guest.run() {
            // A VM that did not start must not stay behind.
            let _ = guest.destroy();
            return Err(failure);
        }
        Ok(guest)
    }

    /// Waits until the guest answers commands with both shares mounted
    /// and its clock set. The caller destroys a guest that does not
    /// come up.
    pub fn come_up(&mut self) -> Result<(), Failure> {
        self.wait_ready()?;
        if self.tart.is_the_guest() {
            return Ok(());
        }
        self.remount_shares()?;
        self.set_clock()
    }

    /// What Tart prints for this guest.
    fn tart_log(&self) -> PathBuf {
        self.results.join(format!("{}.tart.log", self.name))
    }

    fn run(&mut self) -> Result<(), Failure> {
        let log = self.tart_log();
        self.log_before = fs::metadata(&log).map_or(0, |log| log.len());
        let shares = [
            Share {
                name: STAGE_SHARE,
                path: &self.stage,
                read_only: true,
            },
            Share {
                name: RESULTS_SHARE,
                path: &self.results,
                read_only: false,
            },
        ];
        let (window, internet, detached) = match self.session {
            Session::Run => (false, false, false),
            Session::RunWithInternet => (false, true, false),
            Session::Manual { window, internet } => (window, internet, true),
        };
        self.child = Some(
            self.tart
                .start(&self.name, &shares, &log, window, internet, detached)?,
        );
        self.wait_moment()
    }

    /// Waits until the framework has brought the guest up. Tart says so
    /// for a guest that it restores from a saved state. A guest that
    /// boots shows it with its first answer. A start that takes longer
    /// than the moment is no failure: the guest can still come up, but
    /// the others wait no longer for it.
    fn wait_moment(&mut self) -> Result<(), Failure> {
        let log = self.tart_log();
        let before = self.log_before;
        let (tart, name) = (self.tart.clone(), self.name.clone());
        let child = &mut self.child;
        let mut exited = None;
        let over = tart.wait_until(START_MOMENT, "the moment of the start to end", || {
            exited = child.as_mut().and_then(|child| child.ended());
            exited.is_some()
                || tart::is_restored(&printed_since(&log, before)).unwrap_or_else(|| {
                    tart.exec(&name, &["/usr/bin/true"], MOMENT_PROBE_TIMEOUT)
                        .is_ok_and(|output| output.status.success())
                })
        });
        if let Some(status) = exited {
            return Err(self.ended_early(status));
        }
        if stop_requested() {
            return over;
        }
        if over.is_err() {
            println!(
                "[vm] the start of `{name}` takes more than {}s. Other guests can start now, and the wait for this one goes on",
                START_MOMENT.as_secs()
            );
        }
        Ok(())
    }

    /// The failure of a start whose `tart run` ended. The reason is in
    /// what Tart printed for this start, so the failure quotes its
    /// last lines.
    fn ended_early(&self, status: ExitStatus) -> Failure {
        let log = self.tart_log();
        Failure::new(format!(
            "tart stopped before the guest `{}` came up ({status}): {}; see {}",
            self.name,
            last_lines(&printed_since(&log, self.log_before), 3),
            log.display()
        ))
    }

    /// A guest that resumes from a saved state keeps what it knew of
    /// the shared directories when it was saved: a file that the host
    /// replaced since then can be missing in the guest. A new mount
    /// reads the directories as they are now.
    fn remount_shares(&self) -> Result<(), Failure> {
        self.sh_ok(&format!(
            "sudo umount -f '{GUEST_SHARES}' 2>/dev/null; sudo mkdir -p '{GUEST_SHARES}' \
             && sudo mount_virtiofs com.apple.virtio-fs.automount '{GUEST_SHARES}' \
             && ls '{}' '{}' >/dev/null",
            guest_stage(),
            guest_results()
        ))
        .map(drop)
    }

    fn wait_ready(&mut self) -> Result<(), Failure> {
        let (tart, name) = (self.tart.clone(), self.name.clone());
        // The login session and both shares are up when the Dock runs
        // and both directories list.
        let probe = format!(
            "/usr/bin/pgrep -x Dock >/dev/null && /bin/ls '{}' '{}' >/dev/null",
            guest_stage(),
            guest_results()
        );
        let child = &mut self.child;
        let mut exited = None;
        let ready = tart.wait_until(
            READY_TIMEOUT,
            "the guest to answer commands with its shares mounted",
            || {
                exited = child.as_mut().and_then(|child| child.ended());
                exited.is_some()
                    || tart
                        .exec(&name, &["/bin/sh", "-c", &probe], PROBE_TIMEOUT)
                        .is_ok_and(|output| output.status.success())
            },
        );
        if let Some(status) = exited {
            return Err(self.ended_early(status));
        }
        ready
    }

    /// A guest that was suspended resumes with the clock of the moment
    /// it was suspended, and a guest of a run has no network to correct
    /// it.
    fn set_clock(&self) -> Result<(), Failure> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| Failure::new(format!("the host clock is before 1970: {error}")))?
            .as_secs();
        self.sh_ok(&format!("sudo /bin/date -f %s {now} >/dev/null"))
            .map(drop)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The host directory the guest writes its evidence to.
    pub fn results(&self) -> &Path {
        &self.results
    }

    /// Runs `script` with `/bin/sh` in the guest, as the logged-in user.
    pub fn sh(&self, script: &str) -> Result<Output, Failure> {
        self.sh_within(script, COMMAND_TIMEOUT)
    }

    /// Like [`Guest::sh`], for a script that needs more or less time
    /// than a command gets by default.
    pub fn sh_within(&self, script: &str, timeout: Duration) -> Result<Output, Failure> {
        self.tart
            .exec(&self.name, &["/bin/sh", "-c", &with_path(script)], timeout)
    }

    /// Like [`Guest::sh`], but a non-zero exit is a failure that quotes
    /// the script's output. Returns standard output.
    pub fn sh_ok(&self, script: &str) -> Result<String, Failure> {
        succeeded(script, &self.sh(script)?)
    }

    /// Like [`Guest::sh_ok`], for a script that reads `input` from its
    /// standard input. A secret goes into a guest this way only. The
    /// failure quotes the script and what it printed, never the input.
    pub fn sh_with_input(&self, script: &str, input: &str) -> Result<String, Failure> {
        let output = self.tart.exec_with_input(
            &self.name,
            &["/bin/sh", "-c", &with_path(script)],
            input,
            COMMAND_TIMEOUT,
        )?;
        succeeded(script, &output)
    }

    /// Whether `script` exits with zero in the guest.
    pub fn succeeds(&self, script: &str) -> bool {
        self.sh(script).is_ok_and(|output| output.status.success())
    }

    /// Restarts the guest's operating system and waits for the login
    /// session of the new boot.
    pub fn reboot(&mut self) -> Result<(), Failure> {
        let boot_time = || self.sh_ok("sysctl -n kern.boottime").ok();
        let before =
            boot_time().ok_or_else(|| Failure::new("cannot read the boot time of the guest"))?;
        // The command ends with the connection, so its result says nothing.
        let _ = self.sh("sudo shutdown -r now");
        self.tart
            .wait_until(READY_TIMEOUT, "the guest to start a new boot", || {
                boot_time().is_some_and(|after| after != before)
            })?;
        self.wait_ready()?;
        self.set_clock()
    }

    /// Gives the main volume of the guest the whole disk. macOS calls a
    /// disk with less than 10 GiB free a low one and frees space until
    /// about 15 GB are free. The last stage of that work stops every
    /// recording of the screen. It starts at a boot, so the guest needs
    /// a new boot after this.
    pub fn grow_disk(&self) -> Result<(), Failure> {
        let mut error = String::new();
        for number in 1..=GROW_TRIES {
            error = match self.sh(GROW_DISK) {
                Ok(output) if output.status.success() => return Ok(()),
                Ok(output) => {
                    // An error of `tart exec` itself is on standard error.
                    let printed = [output.stdout, output.stderr].concat();
                    last_lines(&String::from_utf8_lossy(&printed), 5)
                }
                Err(failure) => failure.message,
            };
            println!(
                "[vm] try {number} of {GROW_TRIES} to grow the disk of `{}` failed: {error}",
                self.name
            );
        }
        Err(Failure::new(format!(
            "the disk of the guest `{}` did not grow in {GROW_TRIES} tries: {error}",
            self.name
        )))
    }

    /// How many bytes of the guest's disk are free.
    pub fn free_space(&self) -> Result<u64, Failure> {
        let free = self.sh_ok(
            "diskutil info -plist /System/Volumes/Data | plutil -extract APFSContainerFree raw -",
        )?;
        free.trim().parse().map_err(|_| {
            Failure::new(format!(
                "the free space of the guest reads `{}`",
                free.trim()
            ))
        })
    }

    /// Saves the running guest to disk and ends its `tart run`. A guest
    /// that Tart could not save, for example on a full disk, is
    /// deleted: nothing can resume from it.
    pub fn suspend(mut self) -> Result<(), Failure> {
        self.tart.suspend(&self.name)?;
        let ended = self.wait_child(SUSPEND_TIMEOUT, "tart to save the guest")?;
        let Some(status) = ended.filter(|status| !status.success()) else {
            return Ok(());
        };
        let log = self.tart_log();
        let failure = Failure::new(format!(
            "tart could not save the guest `{}` ({status}): {}; see {}",
            self.name,
            last_lines(&printed_since(&log, self.log_before), 3),
            log.display()
        ));
        let _ = self.destroy();
        Err(failure)
    }

    /// Stops the guest and deletes its clone.
    pub fn destroy(mut self) -> Result<(), Failure> {
        self.stop_now();
        self.tart.delete(&self.name)
    }

    /// Leaves the guest running after the harness exits.
    pub fn detach(mut self) {
        self.child = None;
    }

    fn stop_now(&mut self) {
        let _ = self.tart.stop(&self.name);
        if self.wait_child(EXIT_TIMEOUT, "tart to stop").is_err()
            && let Some(child) = self.child.as_mut()
        {
            child.kill();
        }
        self.child = None;
    }

    /// Waits for the end of the guest's `tart run` and says how it
    /// ended, or `None` when there is none.
    fn wait_child(&mut self, timeout: Duration, what: &str) -> Result<Option<ExitStatus>, Failure> {
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        let mut ended = None;
        self.tart.wait_until(timeout, what, || {
            ended = child.ended();
            ended.is_some()
        })?;
        self.child = None;
        Ok(ended)
    }
}

/// What `log` holds after its first `before` bytes.
fn printed_since(log: &Path, before: u64) -> String {
    let bytes = fs::read(log).unwrap_or_default();
    let from = usize::try_from(before).map_or(bytes.len(), |before| before.min(bytes.len()));
    String::from_utf8_lossy(&bytes[from..]).into_owned()
}

/// The last `count` lines of `text` that are not empty, on one line.
fn last_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return "it printed nothing".to_string();
    }
    lines[lines.len().saturating_sub(count)..].join(" | ")
}

impl Drop for Guest {
    /// A guest that a panic or an early return left behind is stopped
    /// and its clone deleted, so a failure on any path leaves no VM.
    /// It is the one stop that does not take the lock of the tier. The
    /// panic can come from work that has the lock, and a second lock by
    /// the same process never comes. A stop does not read a disk image,
    /// so it fails no start of another guest.
    fn drop(&mut self) {
        if self.child.is_some() {
            self.stop_now();
            let _ = self.tart.delete(&self.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_start_quotes_the_end_of_what_tart_printed() {
        let printed = "tart: starting\n\nError: one\n  Error: two \nError: three\nError: four\n\n";
        assert_eq!(
            last_lines(printed, 3),
            "Error: two | Error: three | Error: four"
        );
        assert_eq!(last_lines("only this\n", 3), "only this");
        assert_eq!(last_lines("\n \n", 3), "it printed nothing");
    }

    #[test]
    fn a_second_try_quotes_only_what_tart_printed_for_it() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let log = directory.path().join("guest.tart.log");
        let first = "restoring VM state from a snapshot...\nError: the first try failed\n";
        fs::write(&log, first).expect("the first try is written");
        let before = fs::metadata(&log).expect("the log exists").len();
        fs::write(&log, format!("{first}resuming VM...\n")).expect("the second try is added");

        assert_eq!(
            last_lines(&printed_since(&log, before), 3),
            "resuming VM..."
        );
        // A log that is shorter than it was, or missing, quotes nothing
        // of an earlier try.
        assert_eq!(printed_since(&log, 10_000), "");
        assert_eq!(printed_since(&directory.path().join("none.log"), 0), "");
    }
}
