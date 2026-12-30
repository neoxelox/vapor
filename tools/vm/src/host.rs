//! The Mac that the harness runs on: its clock, and the programs that
//! the harness starts on it. Each program gets a limited time, so one
//! that hangs ends the call that started it and nothing else. A test
//! gives a stand-in for the clock, for the programs, or for both.

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;
use vapor_e2e::process::InTurn;

use crate::store_files::StoreFiles;
use crate::tart::Vm;

/// How often a program that runs is asked whether it ended.
const POLL: Duration = Duration::from_millis(10);

/// How long a program that was killed gets to go away. One that the
/// kernel cannot end now is left alone: the harness goes on.
const KILLED_WITHIN: Duration = Duration::from_secs(5);

/// How long a program gets that reads something of this Mac: its log,
/// or its load.
const READ_LIMIT: Duration = Duration::from_secs(30);

/// What the process of a VM writes to the log of macOS when another
/// program has the disk image of the VM open, and the filter that
/// finds it.
const DISK_REFUSED: &str = "Cannot acquire exclusive lock";
const VM_PROCESS: &str = "com.apple.Virtualization.VirtualMachine";

pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    fn sleep(&self, time: Duration);
}

/// What the harness needs of the Mac to work with `tart`.
pub trait Host: Clock {
    /// Runs `tart` to its end, or gives `None` when it did not end
    /// within `limit` and was killed.
    fn tart(
        &self,
        arguments: &[&str],
        printed: Printed,
        limit: Duration,
    ) -> io::Result<Option<Output>>;

    /// [`Host::tart`] with `input` on its standard input. For a secret:
    /// every program of the Mac can read the arguments of another one.
    fn tart_with_input(
        &self,
        arguments: &[&str],
        input: &str,
        limit: Duration,
    ) -> io::Result<Option<Output>>;

    /// Starts a `tart run`, which lives as long as its VM. Its output
    /// is added to `log`. A `detached` one outlives the harness.
    fn tart_run(
        &self,
        arguments: &[String],
        log: &Path,
        detached: bool,
    ) -> io::Result<Box<dyn Running>>;

    /// The VMs of Tart's store with their states, without the images
    /// that were pulled. No look attaches a disk image.
    fn vms(&self) -> Result<Vec<Vm>, String>;

    /// The system that a VM runs (`darwin`, `linux`), or `None` when
    /// the store does not say it.
    fn system(&self, name: &str) -> Option<String>;

    /// Whether Tart pulled this image.
    fn has_image(&self, repository: &str, digest: &str) -> bool;

    /// The line of the log of macOS that says that a VM could not start
    /// in the last `time` because its disk image was open somewhere
    /// else. Tart prints the same error for that as for other failed
    /// starts. An error says why the log cannot be read.
    fn refused_disk(&self, time: Duration) -> Result<Option<String>, String>;

    /// Whether the machine of the harness is the guest too
    /// ([`crate::here`]). Its directories and its clock are right then.
    fn is_the_guest(&self) -> bool {
        false
    }
}

/// Where the output of a program goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Printed {
    /// To the caller.
    Kept,
    /// To the terminal, for a call that a person watches.
    Shown,
}

/// A `tart run` that was started.
pub trait Running: Send {
    /// How it ended, or `None` while it runs.
    fn ended(&mut self) -> Option<ExitStatus>;
    /// Ends it at once, and waits a moment for it to go away.
    fn kill(&mut self);
}

/// The Mac of the contributor.
#[derive(Clone, Copy, Debug, Default)]
pub struct ThisMac;

impl Clock for ThisMac {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, time: Duration) {
        thread::sleep(time);
    }
}

impl Host for ThisMac {
    fn tart(
        &self,
        arguments: &[&str],
        printed: Printed,
        limit: Duration,
    ) -> io::Result<Option<Output>> {
        output_within(Command::new("tart").args(arguments), printed, limit, self)
    }

    fn tart_with_input(
        &self,
        arguments: &[&str],
        input: &str,
        limit: Duration,
    ) -> io::Result<Option<Output>> {
        let mut command = Command::new("tart");
        output_with_input(
            command.args(arguments),
            Some(input),
            Printed::Kept,
            limit,
            self,
        )
    }

    fn tart_run(
        &self,
        arguments: &[String],
        log: &Path,
        detached: bool,
    ) -> io::Result<Box<dyn Running>> {
        let out = File::options().create(true).append(true).open(log)?;
        let err = out.try_clone()?;
        let mut command = Command::new("tart");
        command.args(arguments);
        // A guest for a person must stay up for as long as that person
        // wants it. In a process group of its own it does not end when
        // the process that started the harness is stopped or times out.
        #[cfg(unix)]
        if detached {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(not(unix))]
        let _ = detached;
        let child = command
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn_in_turn()?;
        Ok(Box::new(child))
    }

    fn vms(&self) -> Result<Vec<Vm>, String> {
        StoreFiles::of_this_user().vms()
    }

    fn system(&self, name: &str) -> Option<String> {
        StoreFiles::of_this_user().system(name)
    }

    fn has_image(&self, repository: &str, digest: &str) -> bool {
        StoreFiles::of_this_user().has_image(repository, digest)
    }

    fn refused_disk(&self, time: Duration) -> Result<Option<String>, String> {
        let last = format!("{}s", time.as_secs() + 1);
        let filter =
            format!("process == \"{VM_PROCESS}\" AND eventMessage CONTAINS \"{DISK_REFUSED}\"");
        let show = ["show", "--last", &last, "--style", "compact"];
        let output = output_within(
            Command::new("/usr/bin/log")
                .args(show)
                .args(["--predicate", &filter]),
            Printed::Kept,
            READ_LIMIT,
            self,
        )
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("`log show` did not end within {}s", READ_LIMIT.as_secs()))?;
        if !output.status.success() {
            return Err(format!("`log show` ended with {}", output.status));
        }
        Ok(refused_disk_line(&String::from_utf8_lossy(&output.stdout)))
    }
}

/// The line about a refused disk image in `text`, what `log show`
/// printed. The message goes on after the words of the filter, so a
/// line that repeats the filter does not count.
fn refused_disk_line(text: &str) -> Option<String> {
    text.lines()
        .find(|line| line.contains(&format!("{DISK_REFUSED}, errno")))
        .map(|line| line.trim().to_string())
}

/// How much work the processors of this Mac have: the average number
/// of threads that ran or waited for a processor in the last minute.
/// The guests get their time from the same processors.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Load {
    pub one_minute: f64,
    pub cores: u32,
}

impl Load {
    /// The load now, or `None` where the system does not tell it.
    pub fn now() -> Option<Self> {
        let output = output_within(
            Command::new("/usr/sbin/sysctl").args(["-n", "vm.loadavg"]),
            Printed::Kept,
            READ_LIMIT,
            &ThisMac,
        )
        .ok()??;
        Some(Self {
            one_minute: parse_load(&String::from_utf8_lossy(&output.stdout))?,
            cores: thread::available_parallelism()
                .ok()
                .and_then(|cores| u32::try_from(cores.get()).ok())?,
        })
    }

    /// Whether threads wait for a processor.
    pub fn is_high(self) -> bool {
        self.one_minute > f64::from(self.cores)
    }
}

impl fmt::Display for Load {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "host load {:.0} on {} cores",
            self.one_minute, self.cores
        )
    }
}

/// The first number of what `sysctl -n vm.loadavg` prints.
fn parse_load(text: &str) -> Option<f64> {
    // A region with a decimal comma prints one here too.
    text.trim_start_matches(['{', ' '])
        .split_whitespace()
        .next()?
        .replace(',', ".")
        .parse()
        .ok()
}

impl Running for Child {
    fn ended(&mut self) -> Option<ExitStatus> {
        self.try_wait().ok().flatten()
    }

    fn kill(&mut self) {
        end(self, &ThisMac);
    }
}

/// Runs `command` to its end and gives its output. `None` says that it
/// did not end within `limit`: it is killed then, with every program
/// that it started. A command that ended and left its output open to
/// another program counts as one that did not end, because its output
/// never does.
pub fn output_within(
    command: &mut Command,
    printed: Printed,
    limit: Duration,
    clock: &dyn Clock,
) -> io::Result<Option<Output>> {
    output_with_input(command, None, printed, limit, clock)
}

/// [`output_within`] for a command that reads `input` from its standard
/// input. With none, the input of the command is empty.
pub fn output_with_input(
    command: &mut Command,
    input: Option<&str>,
    printed: Printed,
    limit: Duration,
    clock: &dyn Clock,
) -> io::Result<Option<Output>> {
    if printed == Printed::Kept {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        // Tart starts programs of its own, such as `diskutil`, and one
        // of them can be what hangs. In a process group of their own all
        // end at the limit. A call that a person watches stays in the group
        // of the terminal, so that Ctrl-C ends it.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(command, 0);
    }
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = command.stdin(stdin).spawn_in_turn()?;
    if let (Some(input), Some(mut pipe)) = (input, child.stdin.take()) {
        // A command that reads nothing must not hold the caller. One that
        // ended before it read its input says so with its exit status.
        let input = input.as_bytes().to_vec();
        thread::spawn(move || {
            let _ = pipe.write_all(&input);
        });
    }
    // The pipes are read while the command runs, so a command with a
    // lot of output cannot block on a full pipe.
    let stdout = read_to_end(child.stdout.take());
    let stderr = read_to_end(child.stderr.take());
    let deadline = clock.now() + limit;
    loop {
        if let Some(status) = child.try_wait()?
            && stdout.is_finished()
            && stderr.is_finished()
        {
            return Ok(Some(Output {
                status,
                stdout: stdout.join().unwrap_or_default(),
                stderr: stderr.join().unwrap_or_default(),
            }));
        }
        if clock.now() >= deadline {
            #[cfg(unix)]
            if printed == Printed::Kept {
                kill_group(child.id());
            }
            end(&mut child, clock);
            return Ok(None);
        }
        clock.sleep(POLL);
    }
}

fn read_to_end(pipe: Option<impl Read + Send + 'static>) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    })
}

/// Kills each program of the process group `group`. The group can
/// outlive the program that it is named after.
#[cfg(unix)]
fn kill_group(group: u32) {
    let _ = Command::new("/bin/kill")
        .args(["-KILL", "--", &format!("-{group}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Kills `child` and waits a moment for it to go away.
fn end(child: &mut Child, clock: &dyn Clock) {
    let _ = child.kill();
    let deadline = clock.now() + KILLED_WITHIN;
    while matches!(child.try_wait(), Ok(None)) && clock.now() < deadline {
        clock.sleep(POLL);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    const DAY: Duration = Duration::from_secs(86_400);

    /// A clock that stands still until `file` exists: the program under
    /// test reached the point that the test is about. Then each look at
    /// it is a day later than the one before. The program can reach that
    /// point before the harness reads the clock for the limit, and a
    /// clock that went on only once would never reach that limit.
    struct DaysGoByOnce {
        file: PathBuf,
        start: Instant,
        days: AtomicU32,
    }

    impl DaysGoByOnce {
        fn exists(file: PathBuf) -> Self {
            Self {
                file,
                start: Instant::now(),
                days: AtomicU32::new(0),
            }
        }
    }

    impl Clock for DaysGoByOnce {
        fn now(&self) -> Instant {
            let days = if self.file.exists() {
                self.days.fetch_add(1, Ordering::Relaxed) + 1
            } else {
                0
            };
            self.start + DAY * days
        }

        fn sleep(&self, _time: Duration) {
            thread::yield_now();
        }
    }

    fn sh(script: &str, directory: &Path) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]).current_dir(directory);
        command
    }

    const LIMIT: Duration = Duration::from_secs(60);

    #[test]
    fn only_the_line_of_the_refused_disk_is_taken_from_the_log() {
        // As macOS 27 printed it.
        const HEAD: &str = "Timestamp               Ty Process[PID:TID]\n";
        const LINE: &str = "2026-12-11 05:46:45.298 E  com.apple.Virtualization.VirtualMachine[57731:576c366] [com.apple.DiskImages2:Default] int FileLocalAsync::lock: <702> Cannot acquire exclusive lock, errno 35";
        let filter = format!("Filtering with \"eventMessage CONTAINS \"{DISK_REFUSED}\"\"\n");
        assert_eq!(refused_disk_line(&format!("{filter}{HEAD}")), None);
        assert_eq!(
            refused_disk_line(&format!("{filter}{HEAD}{LINE}\n")),
            Some(LINE.to_string())
        );
    }

    #[test]
    fn the_load_is_the_first_number_that_sysctl_prints() {
        // As macOS 27 printed it, and with a decimal comma.
        assert_eq!(parse_load("{ 19.19 31.98 48.69 }\n"), Some(19.19));
        assert_eq!(parse_load("{ 4,53 3,20 2,10 }\n"), Some(4.53));
        assert_eq!(parse_load(""), None);
    }

    #[test]
    fn a_program_that_ends_gives_its_status_and_all_of_its_output() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        // More than a pipe holds, on both pipes.
        let script = "i=0; while [ $i -lt 20000 ]; do echo out-$i; echo err-$i >&2; i=$((i+1)); done; exit 3";
        let output = output_within(
            &mut sh(script, directory.path()),
            Printed::Kept,
            DAY,
            &ThisMac,
        )
        .expect("the shell starts")
        .expect("the script ends");
        assert_eq!(output.status.code(), Some(3));
        assert!(output.stdout.ends_with(b"out-19999\n"));
        assert!(output.stderr.ends_with(b"err-19999\n"));
    }

    #[test]
    fn a_program_reads_its_input_to_the_end_and_no_argument_has_it() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        // More than a pipe holds.
        let input = "fixture-secret\n".repeat(20_000);
        let script = "ps -o args= -p $$ >&2; cat";
        let output = output_with_input(
            &mut sh(script, directory.path()),
            Some(&input),
            Printed::Kept,
            DAY,
            &ThisMac,
        )
        .expect("the shell starts")
        .expect("the script ends");
        assert_eq!(output.stdout, input.as_bytes());
        let arguments = String::from_utf8_lossy(&output.stderr);
        assert!(arguments.contains("cat"), "{arguments}");
        assert!(!arguments.contains("fixture-secret"), "{arguments}");
    }

    #[test]
    fn a_program_that_reads_no_input_does_not_hold_the_caller() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let output = output_with_input(
            &mut sh("exit 4", directory.path()),
            Some(&"x".repeat(1 << 20)),
            Printed::Kept,
            DAY,
            &ThisMac,
        )
        .expect("the shell starts")
        .expect("the script ends");
        assert_eq!(output.status.code(), Some(4));
    }

    /// Whether the program `pid` runs. One that was killed and that its
    /// parent did not ask about yet does not.
    fn runs(pid: &str) -> bool {
        let output = Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .expect("ps starts");
        let state = String::from_utf8_lossy(&output.stdout);
        !state.trim().is_empty() && !state.trim().starts_with('Z')
    }

    #[test]
    fn a_program_over_its_limit_is_killed_with_the_programs_it_started() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let clock = DaysGoByOnce::exists(directory.path().join("runs"));
        let output = output_within(
            &mut sh(
                "sleep 86400 & echo $$ $! > pids; mv pids runs; wait",
                directory.path(),
            ),
            Printed::Kept,
            LIMIT,
            &clock,
        )
        .expect("the shell starts");
        assert!(output.is_none(), "the program did not end on its own");

        let pids = std::fs::read_to_string(&clock.file).expect("the program wrote both pids");
        let pids: Vec<&str> = pids.split_whitespace().collect();
        assert_eq!(pids.len(), 2, "{pids:?}");
        // The signal is sent. A busy kernel can need a moment for it.
        let deadline = Instant::now() + KILLED_WITHIN;
        while pids.iter().any(|pid| runs(pid)) && Instant::now() < deadline {
            thread::yield_now();
        }
        assert!(!runs(pids[0]), "the program {} still runs", pids[0]);
        assert!(!runs(pids[1]), "what it started, {}, still runs", pids[1]);
    }

    #[test]
    fn a_program_that_leaves_its_output_open_does_not_hang_the_caller() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let clock = DaysGoByOnce::exists(directory.path().join("ended"));
        // The program ends, and a child of it keeps the output open
        // until the directory of the test goes. The time is over only
        // after the end of the program.
        let script = "touch held; \
            (while kill -0 $$ 2>/dev/null; do sleep 0.01; done; touch ended; \
            while [ -e held ]; do sleep 0.05; done) & exit 0";
        let output = output_within(
            &mut sh(script, directory.path()),
            Printed::Kept,
            LIMIT,
            &clock,
        )
        .expect("the shell starts");
        assert!(output.is_none(), "the output never ends");
    }
}
