//! Keeps the device from the sleep that comes when nobody uses it.
//!
//! A device on its charger sleeps soon after its screen goes off, and a
//! long sync stops there. A hold stops that sleep and no other: the
//! screen still goes off, and a closed lid, the menu of the system, and
//! an empty battery still put the device to sleep. It changes no setting.
//! It belongs to the process, so it is gone when the process ends, also
//! after a kill.
//!
//! macOS takes a power assertion (`macos.rs`). Linux and Windows cannot
//! keep the device awake yet (`unsupported.rs`).

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::NativeKeepAwake;

#[cfg(not(target_os = "macos"))]
mod unsupported;
#[cfg(not(target_os = "macos"))]
pub use unsupported::NativeKeepAwake;

#[cfg(test)]
mod contract;

/// The device stays awake until this value drops.
pub type AwakeHold = Box<dyn Send>;

pub trait KeepAwake: Send + Sync {
    /// Two holds are independent: the device can sleep when both are gone.
    /// `ErrorKind::Unsupported` on a host where Vapor cannot do it.
    fn hold(&self) -> io::Result<AwakeHold>;
}

/// Holds that stay in this process, for tests.
#[derive(Clone, Debug, Default)]
pub struct InMemoryKeepAwake {
    held: Arc<AtomicUsize>,
    taken: Arc<AtomicUsize>,
}

struct InMemoryHold(Arc<AtomicUsize>);

impl Drop for InMemoryHold {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl InMemoryKeepAwake {
    /// Whether a hold is there now.
    pub fn is_held(&self) -> bool {
        self.held.load(Ordering::SeqCst) > 0
    }

    /// How many holds there were.
    pub fn taken(&self) -> usize {
        self.taken.load(Ordering::SeqCst)
    }
}

impl KeepAwake for InMemoryKeepAwake {
    fn hold(&self) -> io::Result<AwakeHold> {
        self.held.fetch_add(1, Ordering::SeqCst);
        self.taken.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(InMemoryHold(self.held.clone())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_holds_in_memory_satisfy_the_contract() {
        let keep_awake = InMemoryKeepAwake::default();
        contract::run_contract(&keep_awake, &|| keep_awake.is_held());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_native_hold_satisfies_the_contract() {
        contract::run_contract(&NativeKeepAwake, &macos::this_process_holds_the_device);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_host_without_a_native_form_says_so() {
        let error = NativeKeepAwake.hold().err().expect("no hold");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }
}
