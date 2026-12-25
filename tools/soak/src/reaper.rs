//! The daemons that this tool started end with it. A daemon is a child
//! of the tool, and a signal to the tool alone (a `kill`, a job that a
//! runner cancels) would leave it running on a sandbox, syncing, holding
//! its socket and its CPU. A key press in a terminal reaches the daemon
//! too, because it shares the tool's process group, but a signal sent to
//! one pid does not.
//!
//! The registry is a fixed set of atomic slots, because the handler of
//! a signal may only read memory and make calls that are safe there.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU32, Ordering};

use vapor_e2e::daemon::Daemon;

/// More daemons than a run of the tool has at one time, and the most tools that it
/// starts side by side.
pub const SLOTS: usize = 32;

static DAEMONS: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];
/// Other processes of this tool that it started. Each one ends its own daemon, so
/// a signal goes on to them and none of them is killed.
static TOOLS: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];

pub fn pass_signals_to(tool: u32) {
    hold(&TOOLS, tool);
}

pub fn no_signals_to(tool: u32) {
    release(&TOOLS, tool);
}

/// A daemon that a signal to the tool ends too. It leaves the registry
/// when it is dropped, before the daemon itself stops.
#[derive(Debug)]
pub struct Reaped(Daemon);

impl Reaped {
    pub fn new(daemon: Daemon) -> Self {
        register(daemon.pid());
        Self(daemon)
    }

    /// Leaves the daemon running after the tool ends: it leaves the
    /// registry, and its handle, which would end it, is never dropped.
    pub fn leave_running(self) {
        forget(self.0.pid());
        std::mem::forget(self);
    }
}

impl Deref for Reaped {
    type Target = Daemon;

    fn deref(&self) -> &Daemon {
        &self.0
    }
}

impl DerefMut for Reaped {
    fn deref_mut(&mut self) -> &mut Daemon {
        &mut self.0
    }
}

impl Drop for Reaped {
    fn drop(&mut self) {
        forget(self.0.pid());
    }
}

fn register(pid: u32) {
    hold(&DAEMONS, pid);
}

fn forget(pid: u32) {
    release(&DAEMONS, pid);
}

fn hold(slots: &[AtomicU32; SLOTS], pid: u32) {
    for slot in slots {
        if slot
            .compare_exchange(0, pid, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return;
        }
    }
}

fn release(slots: &[AtomicU32; SLOTS], pid: u32) {
    for slot in slots {
        let _ = slot.compare_exchange(pid, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// Sends `signal` to `pid` if it is a child of the tool that still runs, and
/// says whether it did. A daemon that ended and was waited for can stay in
/// the registry until its handle drops, and the system can give its pid
/// to another process by then: that process is no child of the tool,
/// so it is never signalled. Safe in a signal handler.
#[cfg(unix)]
fn signal_running_child(pid: libc::pid_t, signal: libc::c_int) -> bool {
    let mut status = 0;
    // SAFETY: `waitpid` and `kill` are safe in a signal handler, and
    // `status` is a valid place for `waitpid` to write. With `WNOHANG`,
    // `waitpid` answers 0 only for a child of this process that still
    // runs; for a child that ended it waits for it, which ends the
    // zombie, and for any other pid it fails.
    unsafe {
        if libc::waitpid(pid, &mut status, libc::WNOHANG) == 0 {
            return libc::kill(pid, signal) == 0;
        }
    }
    false
}

/// Ends every registered daemon when an interrupt, a termination, or a
/// hang-up ends the tool, then ends the tool with the same signal.
#[cfg(unix)]
pub fn install() {
    extern "C" fn on_signal(signal: libc::c_int) {
        for slot in &DAEMONS {
            let pid = slot.load(Ordering::SeqCst);
            if pid != 0 {
                signal_running_child(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        for slot in &TOOLS {
            let pid = slot.load(Ordering::SeqCst);
            if pid != 0 {
                signal_running_child(pid as libc::pid_t, signal);
            }
        }
        // SAFETY: `signal` and `raise` are safe in a signal handler; with
        // the default action back, the tool ends as the signal asks.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler reads atomics and calls functions that are
        // safe in a signal handler, nothing else.
        unsafe {
            libc::signal(signal, on_signal as *const () as libc::sighandler_t);
        }
    }
}

#[cfg(not(unix))]
pub fn install() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn registered() -> Vec<u32> {
        DAEMONS
            .iter()
            .map(|slot| slot.load(Ordering::SeqCst))
            .filter(|pid| *pid != 0)
            .collect()
    }

    #[test]
    fn a_pid_is_held_until_its_daemon_is_forgotten() {
        // Pids no process of the test has: the registry is global, and
        // other tests run at the same time.
        let pids = [4_000_001, 4_000_002, 4_000_003];
        for pid in pids {
            register(pid);
        }
        forget(pids[1]);
        let held = registered();
        assert!(held.contains(&pids[0]) && held.contains(&pids[2]));
        assert!(
            !held.contains(&pids[1]),
            "a forgotten pid is never signalled"
        );
        forget(pids[0]);
        forget(pids[2]);
        assert!(registered().iter().all(|pid| !pids.contains(pid)));
    }

    #[cfg(unix)]
    #[test]
    fn only_a_running_child_of_the_tool_is_killed() {
        use std::os::unix::process::ExitStatusExt;

        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("sleep");
        assert!(signal_running_child(
            child.id() as libc::pid_t,
            libc::SIGKILL
        ));
        let status = child.wait().expect("wait");
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        // Pid 1 runs, and it is no child of the tool.
        assert!(!signal_running_child(1, libc::SIGKILL));
    }
}
