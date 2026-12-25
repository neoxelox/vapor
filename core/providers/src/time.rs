//! The time that the Google Drive provider goes by: the time of the device.
//! A test of a daemon that runs on a clock of its own shifts it, so that the
//! provider and the daemon agree on how old a look at the cloud is.

use std::time::{Duration, Instant, SystemTime};

/// How far a thread is ahead of the device.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ahead {
    pub by: Duration,
    /// For how much of it the device was asleep. The clock that measures a time
    /// stands still then, and the one on the wall goes on.
    pub asleep: Duration,
}

#[cfg(any(test, feature = "scripted-transport"))]
thread_local! {
    static AHEAD: std::cell::Cell<Ahead> = const {
        std::cell::Cell::new(Ahead {
            by: Duration::ZERO,
            asleep: Duration::ZERO,
        })
    };
}

/// The provider is this far ahead of the device from now on, on this
/// thread.
#[cfg(any(test, feature = "scripted-transport"))]
pub fn run_ahead_by(ahead: Ahead) {
    AHEAD.set(ahead);
}

/// How far this thread runs ahead, for a thread that it starts.
#[cfg(any(test, feature = "scripted-transport"))]
pub fn ahead() -> Ahead {
    AHEAD.get()
}

#[cfg(not(any(test, feature = "scripted-transport")))]
fn ahead() -> Ahead {
    Ahead::default()
}

pub(crate) fn wall() -> SystemTime {
    SystemTime::now() + ahead().by
}

pub(crate) fn instant() -> Instant {
    let ahead = ahead();
    Instant::now() + ahead.by.saturating_sub(ahead.asleep)
}

/// How long ago `at` was.
pub(crate) fn since(at: Instant) -> Duration {
    instant().saturating_duration_since(at)
}
