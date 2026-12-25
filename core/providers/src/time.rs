//! The time that the Google Drive provider goes by: the time of the device.
//! A test of a daemon that runs on a clock of its own shifts it, so that the
//! provider and the daemon agree on how old a look at the cloud is.

use std::time::{Duration, Instant, SystemTime};

#[cfg(any(test, feature = "scripted-transport"))]
thread_local! {
    static AHEAD: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
}

/// The provider is this far ahead of the device from now on, on this
/// thread.
#[cfg(any(test, feature = "scripted-transport"))]
pub fn run_ahead_by(ahead: Duration) {
    AHEAD.set(ahead);
}

/// How far this thread runs ahead, for a thread that it starts.
#[cfg(any(test, feature = "scripted-transport"))]
pub fn ahead() -> Duration {
    AHEAD.get()
}

#[cfg(not(any(test, feature = "scripted-transport")))]
fn ahead() -> Duration {
    Duration::ZERO
}

pub(crate) fn wall() -> SystemTime {
    SystemTime::now() + ahead()
}

pub(crate) fn instant() -> Instant {
    Instant::now() + ahead()
}

/// How long ago `at` was.
pub(crate) fn since(at: Instant) -> Duration {
    instant().saturating_duration_since(at)
}
