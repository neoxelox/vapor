//! The wait of a test for work on another thread.

use std::time::{Duration, Instant};

/// How long a test waits for a worker before it fails. A count of
/// passes is no such limit: on a slow host a worker that prints the
/// backtrace of a planned panic outlasts millions of them. Only a hang
/// reaches this one.
const LIMIT: Duration = Duration::from_secs(60);

/// Calls `step` until it gives `true`, and lets the other threads run
/// between two calls. Panics with `what` when the limit runs out.
pub(crate) fn until(what: &str, mut step: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !step() {
        assert!(
            Instant::now() < deadline,
            "{what}: not done after {}s",
            LIMIT.as_secs()
        );
        std::thread::yield_now();
    }
}
