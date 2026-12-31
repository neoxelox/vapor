//! A Mac for the tests: `tart` and its VMs in memory, and a clock that
//! moves only when the harness waits. No test starts a guest, and none
//! waits for real.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::guest::guest_results;
use crate::host::{Clock, Host, Printed, Running};
use crate::scenario::RECORDER_ENDED;
use crate::tart::{self, Vm};

/// How long a call that works takes.
const CALL: Duration = Duration::from_millis(100);
/// When a guest that was saved is restored, and when one that boots
/// answers its first command.
const RESTORED_AFTER: Duration = Duration::from_secs(14);
const BOOTED_AFTER: Duration = Duration::from_secs(25);

/// What the log of macOS says about a refused disk image.
pub const REFUSED_LINE: &str = "lock: Cannot acquire exclusive lock, errno 35";

/// How a `tart run` goes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Start {
    #[default]
    Works,
    /// The guest runs and never answers a command.
    NeverAnswers,
    /// Tart ends with the internal error of the framework, because
    /// another program has the disk image of the guest open.
    DiskInUse,
    /// Tart ends with the same error for a reason that nothing names.
    InternalError,
    /// Tart ends because the Mac runs as many guests as Apple permits.
    OverLimit,
}

impl Start {
    /// What Tart prints for a start that fails.
    fn error(self) -> Option<&'static str> {
        match self {
            Start::Works | Start::NeverAnswers => None,
            Start::DiskInUse | Start::InternalError => {
                Some("Error: NSLocalizedFailure=Internal Virtualization error.\n")
            }
            Start::OverLimit => Some("The number of VMs exceeds the system limit\n"),
        }
    }
}

/// One call of `tart`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Call {
    pub arguments: Vec<String>,
    /// What the call got on its standard input.
    pub input: String,
    /// Whether a process of the tier had the lock during the call.
    pub locked: bool,
}

struct Run {
    log: PathBuf,
    /// The host directory that the guest writes its evidence to.
    results: PathBuf,
    since: Duration,
    restores: bool,
    start: Start,
    restored: bool,
    ended: Option<ExitStatus>,
    /// The file for what the recorder prints, while one runs.
    recorder: Option<PathBuf>,
}

#[derive(Default)]
struct State {
    passed: Duration,
    vms: Vec<Vm>,
    /// The machine identifier of each VM, and the last one given out.
    identifiers: BTreeMap<String, u32>,
    identifier: u32,
    twins: bool,
    runs: BTreeMap<String, Run>,
    starts: VecDeque<Start>,
    /// When the log of macOS last named a refused disk image, and
    /// whether the log cannot be read.
    refused: Option<Duration>,
    log_is_hidden: bool,
    disk_is_full: bool,
    /// How long after its start a guest shows the screen capture
    /// question of macOS.
    asks_after: Duration,
    /// What `diskutil` prints for the next tries to grow the disk of a
    /// guest, each a failure, and the guests whose disk grew.
    grow_errors: VecDeque<&'static str>,
    grown: BTreeSet<String>,
    /// The free space of a guest whose disk grew, in bytes, when it is
    /// not the usual one.
    free: Option<u64>,
    /// Whether macOS ends each recording right after its start, and the
    /// exit status of a recorder that was stopped.
    ends_recordings: bool,
    recorder_status: u8,
    hangs: Option<&'static str>,
    hangs_at: Option<&'static str>,
    panics: Option<&'static str>,
    calls: Vec<Call>,
    /// Each look at the store: whether a process of the tier had the
    /// lock during it. And whether the store cannot be read.
    looks: Vec<bool>,
    store_is_lost: bool,
    most_running: usize,
    held: Duration,
    longest_hold: Duration,
}

impl State {
    fn new_identifier(&mut self, name: &str) {
        self.identifier += 1;
        self.identifiers.insert(name.to_string(), self.identifier);
    }
}

#[derive(Clone)]
pub struct Mac {
    born: Instant,
    lock: PathBuf,
    state: Arc<Mutex<State>>,
}

impl Mac {
    /// A Mac whose lock of the tier is the file `lock`.
    pub fn new(lock: &Path) -> Self {
        Self {
            born: Instant::now(),
            lock: lock.to_path_buf(),
            state: Arc::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("no test panicked with the state")
    }

    /// Adds a VM with a machine identifier of its own.
    pub fn add(&self, name: &str, source: &str, state: &str) {
        let vm = Vm {
            name: name.to_string(),
            source: source.to_string(),
            state: state.to_string(),
        };
        let mut state = self.state();
        state.vms.push(vm);
        state.new_identifier(name);
    }

    /// Marks a VM as saved to disk.
    pub fn save(&self, name: &str) {
        set(&mut self.state().vms, name, "suspended");
    }

    /// The call of `tart` that never ends from now on, by its first
    /// argument.
    pub fn hang(&self, call: Option<&'static str>) {
        self.state().hangs = call;
    }

    /// Lets each call that holds this text never end.
    pub fn hang_at(&self, text: &'static str) {
        self.state().hangs_at = Some(text);
    }

    /// Lets the harness panic at each call that holds this text.
    pub fn panic_at(&self, text: &'static str) {
        self.state().panics = Some(text);
    }

    /// How the next starts go, in turn. Each one after them works.
    pub fn starts(&self, starts: &[Start]) {
        self.state().starts.extend(starts);
    }

    /// Lets no guest be saved to disk from now on.
    pub fn fill_disk(&self) {
        self.state().disk_is_full = true;
    }

    /// Lets each guest show the screen capture question of macOS this
    /// long after its start.
    pub fn ask_after(&self, time: Duration) {
        self.state().asks_after = time;
    }

    /// Lets the next tries to grow the disk of a guest fail, in turn.
    pub fn refuse_to_grow(&self, errors: &[&'static str]) {
        self.state().grow_errors.extend(errors);
    }

    /// Lets macOS end each recording of a guest right after its start.
    pub fn end_recordings(&self) {
        self.state().ends_recordings = true;
    }

    /// Gives a guest whose disk grew this many free bytes.
    pub fn leave_free(&self, bytes: u64) {
        self.state().free = Some(bytes);
    }

    /// Lets each recorder that is stopped end with this exit status.
    pub fn fail_recordings(&self, status: u8) {
        self.state().recorder_status = status;
    }

    /// Lets nobody read the store of Tart from now on.
    pub fn lose_store(&self) {
        self.state().store_is_lost = true;
    }

    /// Each look at the store: whether a process of the tier had the
    /// lock during it.
    pub fn looks(&self) -> Vec<bool> {
        self.state().looks.clone()
    }

    /// Lets nobody read the log of macOS from now on.
    pub fn hide_log(&self) {
        self.state().log_is_hidden = true;
    }

    /// The VMs with their states, without the image.
    pub fn vms(&self) -> Vec<(String, String)> {
        self.state()
            .vms
            .iter()
            .filter(|vm| vm.source == "local")
            .map(|vm| (vm.name.clone(), vm.state.clone()))
            .collect()
    }

    /// The calls whose first argument is `name`.
    pub fn calls(&self, name: &str) -> Vec<Call> {
        self.state()
            .calls
            .iter()
            .filter(|call| call.arguments[0] == name)
            .cloned()
            .collect()
    }

    pub fn passed(&self) -> Duration {
        self.state().passed
    }

    /// The most VMs that ran at one time.
    pub fn most_running(&self) -> usize {
        self.state().most_running
    }

    /// Whether two VMs with one machine identifier ever ran at one time.
    pub fn had_twins(&self) -> bool {
        self.state().twins
    }

    /// The longest time for which one process kept the lock.
    pub fn longest_hold(&self) -> Duration {
        self.state().longest_hold
    }

    /// Whether a process of the tier has the lock now.
    pub fn is_locked(&self) -> bool {
        File::options()
            .write(true)
            .open(&self.lock)
            .is_ok_and(|lock| {
                let taken = lock.try_lock().is_err();
                let _ = lock.unlock();
                taken
            })
    }

    /// Moves the clock, and with it each guest that comes up.
    fn pass(&self, time: Duration) {
        let locked = self.is_locked();
        let mut state = self.state();
        state.passed += time;
        state.held = if locked {
            state.held + time
        } else {
            Duration::ZERO
        };
        state.longest_hold = state.longest_hold.max(state.held);
        let now = state.passed;
        let State {
            vms, runs, refused, ..
        } = &mut *state;
        for (name, run) in runs.iter_mut().filter(|(_, run)| run.ended.is_none()) {
            if run.restored || !run.restores || now < run.since + RESTORED_AFTER {
                continue;
            }
            if let Some(error) = run.start.error() {
                print(&run.log, error);
                if run.start == Start::DiskInUse {
                    *refused = Some(now);
                }
                run.ended = Some(ExitStatus::from_raw(1 << 8));
                set(vms, name, "stopped");
            } else {
                print(&run.log, "resuming VM...\n");
                run.restored = true;
            }
        }
    }

    fn answer(&self, arguments: &[&str]) -> Result<String, &'static str> {
        let mut state = self.state();
        let now = state.passed;
        if let ["set", name, options @ ..] = arguments
            && options.contains(&"--random-serial")
        {
            state.new_identifier(name);
        }
        let State {
            vms,
            runs,
            identifiers,
            disk_is_full,
            asks_after,
            grow_errors,
            grown,
            free,
            ends_recordings,
            recorder_status,
            ..
        } = &mut *state;
        let find = |vms: &[Vm], name: &str| {
            vms.iter()
                .find(|vm| vm.name == name)
                .map(|vm| vm.state.clone())
                .ok_or("the VM does not exist")
        };
        match arguments {
            ["--version"] => Ok("2.42.0\n".to_string()),
            ["set", name, ..] => find(vms, name).map(|_| String::new()),
            ["clone", source, name] => {
                let identifier = identifiers.get(*source).copied();
                let source = find(vms, source)?;
                if find(vms, name).is_ok() {
                    return Err("a VM has that name");
                }
                identifiers.extend(identifier.map(|id| ((*name).to_string(), id)));
                vms.push(Vm {
                    name: (*name).to_string(),
                    source: "local".to_string(),
                    state: source,
                });
                Ok(String::new())
            }
            ["rename", name, new_name] => {
                find(vms, name)?;
                if find(vms, new_name).is_ok() {
                    return Err("a VM has that name");
                }
                for vm in vms.iter_mut().filter(|vm| vm.name == *name) {
                    vm.name = (*new_name).to_string();
                }
                let identifier = identifiers.remove(*name);
                identifiers.extend(identifier.map(|id| ((*new_name).to_string(), id)));
                Ok(String::new())
            }
            ["delete", name] => {
                if find(vms, name)? == "running" {
                    return Err("the VM runs");
                }
                vms.retain(|vm| vm.name != *name);
                grown.remove(*name);
                Ok(String::new())
            }
            [verb @ ("stop" | "suspend"), name, ..] => {
                if find(vms, name)? != "running" {
                    return Err("the VM does not run");
                }
                // The command itself works: the `tart run` of the guest
                // is what fails to save it.
                let saved = *verb == "suspend" && !*disk_is_full;
                set(vms, name, if saved { "suspended" } else { "stopped" });
                if let Some(run) = runs.get_mut(*name) {
                    let failed = *verb == "suspend" && !saved;
                    if failed {
                        print(&run.log, "Error: the disk is full\n");
                    }
                    run.ended = Some(ExitStatus::from_raw(i32::from(failed) << 8));
                }
                Ok(String::new())
            }
            ["exec", "-i", name, command @ ..] | ["exec", name, command @ ..] => {
                let run = runs.get_mut(*name).ok_or("the VM does not run")?;
                let answers = run.ended.is_none()
                    && run.start == Start::Works
                    && (run.restored || (!run.restores && now >= run.since + BOOTED_AFTER));
                if !answers {
                    return Err("the guest does not answer");
                }
                let command = command.join(" ");
                let ended =
                    |status: u8| format!("{RECORDER_ENDED} 08:47:51 with exit status {status}\n");
                Ok(if command.contains("resizeContainer") {
                    if let Some(error) = grow_errors.pop_front() {
                        return Err(error);
                    }
                    grown.insert((*name).to_string());
                    String::new()
                } else if command.contains("APFSContainerFree") {
                    let free = if grown.contains(*name) {
                        free.unwrap_or(22_700_000_000)
                    } else {
                        7_500_000_000
                    };
                    format!("{free}\n")
                } else if command.contains("kern.boottime") {
                    format!("{:?}\n", run.since)
                } else if command.contains("shutdown -r") {
                    (run.since, run.restores, run.restored) = (now, false, false);
                    String::new()
                } else if command.contains("screencapture -x -v") {
                    let log = command
                        .split_once(&format!(">'{}/", guest_results()))
                        .and_then(|(_, file)| file.split_once('\''))
                        .map(|(file, _)| run.results.join(file))
                        .ok_or("the recorder prints to no file of the evidence")?;
                    if *ends_recordings {
                        print(&log, &ended(0));
                    } else {
                        run.recorder = Some(log);
                    }
                    String::new()
                } else if command.contains("pkill -INT -x screencapture") {
                    if let Some(log) = run.recorder.take() {
                        print(&log, &ended(*recorder_status));
                    }
                    String::new()
                } else if command.contains("allow-screen-capture") {
                    format!(r#"{{"pressed":{}}}"#, now - run.since >= *asks_after)
                } else if command.contains("permissions") {
                    r#"{"accessibility":true,"screenCapture":true,"postEvent":true}"#.to_string()
                } else {
                    String::new()
                })
            }
            _ => Err("the stand-in does not know this call"),
        }
    }
}

fn set(vms: &mut [Vm], name: &str, state: &str) {
    for vm in vms.iter_mut().filter(|vm| vm.name == name) {
        vm.state = state.to_string();
    }
}

fn print(log: &Path, text: &str) {
    File::options()
        .create(true)
        .append(true)
        .open(log)
        .and_then(|mut log| log.write_all(text.as_bytes()))
        .expect("the log of the guest takes a line");
}

impl Clock for Mac {
    fn now(&self) -> Instant {
        self.born + self.passed()
    }

    fn sleep(&self, time: Duration) {
        self.pass(time);
    }
}

impl Host for Mac {
    fn tart(
        &self,
        arguments: &[&str],
        _printed: Printed,
        limit: Duration,
    ) -> io::Result<Option<Output>> {
        self.tart_with_input(arguments, "", limit)
    }

    fn tart_with_input(
        &self,
        arguments: &[&str],
        input: &str,
        limit: Duration,
    ) -> io::Result<Option<Output>> {
        let locked = self.is_locked();
        let (hangs, panics) = {
            let mut state = self.state();
            state.calls.push(Call {
                arguments: arguments.iter().map(ToString::to_string).collect(),
                input: input.to_string(),
                locked,
            });
            let holds = |text: Option<&str>| {
                text.is_some_and(|text| arguments.iter().any(|argument| argument.contains(text)))
            };
            let hangs = state.hangs == Some(arguments[0]) || holds(state.hangs_at);
            (hangs, holds(state.panics))
        };
        assert!(!panics, "at a call");
        if hangs {
            self.pass(limit);
            return Ok(None);
        }
        self.pass(CALL);
        let answer = self.answer(arguments);
        Ok(Some(Output {
            status: ExitStatus::from_raw(i32::from(answer.is_err()) << 8),
            stdout: answer.clone().unwrap_or_default().into_bytes(),
            stderr: answer.err().unwrap_or_default().as_bytes().to_vec(),
        }))
    }

    fn tart_run(
        &self,
        arguments: &[String],
        log: &Path,
        _detached: bool,
    ) -> io::Result<Box<dyn Running>> {
        let name = arguments[1].clone();
        let locked = self.is_locked();
        let mut state = self.state();
        state.calls.push(Call {
            arguments: arguments.to_vec(),
            input: String::new(),
            locked,
        });
        let start = state.starts.pop_front().unwrap_or_default();
        let since = state.passed;
        let restores = state
            .vms
            .iter()
            .any(|vm| vm.name == name && vm.is_suspended());
        if restores {
            print(log, "restoring VM state from a snapshot...\n");
        }
        set(&mut state.vms, &name, "running");
        let mut running: Vec<_> = state
            .vms
            .iter()
            .filter(|vm| vm.is_running())
            .map(|vm| state.identifiers.get(&vm.name).copied())
            .collect();
        let count = running.len();
        running.sort_unstable();
        running.dedup();
        state.twins |= running.len() < count;
        state.most_running = state.most_running.max(count);
        state.runs.insert(
            name.clone(),
            Run {
                log: log.to_path_buf(),
                results: arguments
                    .iter()
                    .find_map(|argument| argument.strip_prefix("results:"))
                    .map(PathBuf::from)
                    .expect("a guest gets a directory for its evidence"),
                since,
                restores,
                start,
                restored: false,
                ended: None,
                recorder: None,
            },
        );
        drop(state);
        Ok(Box::new(TartRun {
            mac: self.clone(),
            name,
        }))
    }

    fn vms(&self) -> Result<Vec<Vm>, String> {
        let locked = self.is_locked();
        let mut state = self.state();
        state.looks.push(locked);
        if state.store_is_lost {
            return Err("the directory cannot be read".to_string());
        }
        let local = state.vms.iter().filter(|vm| vm.source == "local");
        Ok(local.cloned().collect())
    }

    fn system(&self, name: &str) -> Option<String> {
        let state = self.state();
        let known = state.vms.iter().any(|vm| vm.name == name);
        known.then(|| "darwin".to_string())
    }

    fn has_image(&self, repository: &str, digest: &str) -> bool {
        let image = format!("{repository}@{digest}");
        self.state().vms.iter().any(|vm| vm.name == image)
    }

    fn refused_disk(&self, time: Duration) -> Result<Option<String>, String> {
        let state = self.state();
        if state.log_is_hidden {
            return Err("`log show` ended with exit status: 77".to_string());
        }
        Ok(state
            .refused
            .filter(|at| state.passed <= *at + time)
            .map(|_| REFUSED_LINE.to_string()))
    }
}

struct TartRun {
    mac: Mac,
    name: String,
}

impl Running for TartRun {
    fn ended(&mut self) -> Option<ExitStatus> {
        self.mac.state().runs.get(&self.name)?.ended
    }

    fn kill(&mut self) {
        let mut state = self.mac.state();
        let State { vms, runs, .. } = &mut *state;
        if let Some(run) = runs.get_mut(&self.name) {
            run.ended = Some(ExitStatus::from_raw(9));
        }
        set(vms, &self.name, "stopped");
    }
}

/// The image of the tier, as the store of a Mac that is set up has it.
pub fn add_image(mac: &Mac) {
    mac.add(&tart::image(), "OCI", "stopped");
}
