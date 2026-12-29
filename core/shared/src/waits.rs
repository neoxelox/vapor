//! What the threads of this process wait for right now. A daemon that does
//! not end in time writes it to its log. One of them held it.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

struct Open {
    last: u64,
    waits: Vec<(u64, &'static str, Instant)>,
}

static OPEN: Mutex<Open> = Mutex::new(Open {
    last: 0,
    waits: Vec::new(),
});

/// A wait that is open until this is dropped.
#[must_use = "the wait ends when this is dropped"]
pub struct Wait(u64);

/// Opens a wait for `what`. The log of a user shows it, so it names no path.
pub fn begin(what: &'static str) -> Wait {
    let mut open = lock();
    open.last += 1;
    let number = open.last;
    open.waits.push((number, what, Instant::now()));
    Wait(number)
}

impl Drop for Wait {
    fn drop(&mut self) {
        lock().waits.retain(|(number, ..)| *number != self.0);
    }
}

/// The open waits with their age, the first one first:
/// `an upload (12.3 s), the end of a profile (5.0 s)`.
pub fn text() -> String {
    let named: Vec<String> = lock()
        .waits
        .iter()
        .map(|(_, what, since)| format!("{what} ({:.1} s)", since.elapsed().as_secs_f64()))
        .collect();
    named.join(", ")
}

fn lock() -> MutexGuard<'static, Open> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_is_named_until_it_ends() {
        let outer = begin("the outer wait of a test");
        let inner = begin("the inner wait of a test");
        let both = text();
        let (first, second) = (both.find("the outer wait"), both.find("the inner wait"));
        assert!(first.is_some() && first < second, "{both}");
        drop(inner);
        assert!(!text().contains("the inner wait"));
        assert!(text().contains("the outer wait of a test ("));
        drop(outer);
        assert!(!text().contains("the outer wait"));
    }
}
