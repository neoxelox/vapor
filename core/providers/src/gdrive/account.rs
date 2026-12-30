//! The moments in which a Google account got rate-limit answers. Drive
//! limits the requests of each user of a project, so every profile that
//! signs in to one account shares that limit. The engine of each profile
//! narrows its lanes at a moment that another profile of the account had.
//!
//! The jobs that were under way together are refused together. Each job
//! takes the count along when it begins ([`Began`]), and only the refusal of
//! one that began after the last moment did starts another moment. A job sends
//! more than one request: an upload looks for its folder first. So the count
//! at the request would make a second moment of the jobs of the first one.
//!
//! The account is known by the `permissionId` of its user. It stays in
//! this process's memory: it names a person, so it goes in no log,
//! status, or report.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

/// The count of each account that a provider of this process knows.
static ACCOUNTS: LazyLock<Mutex<HashMap<String, Arc<AtomicU64>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The moments with a rate-limit answer that one provider reports: its own
/// until it knows its account, then those of the account.
#[derive(Debug, Default)]
pub(super) struct RefusedMoments {
    count: Mutex<Count>,
}

thread_local! {
    /// The job that sends its requests on this thread.
    static JOB: RefCell<Option<Began>> = const { RefCell::new(None) };
}

/// What a job knew of the moments of its account when it began.
#[derive(Clone)]
pub(super) struct Began {
    counter: Arc<AtomicU64>,
    moments: u64,
}

impl Began {
    /// The account refused a request of this job for a rate limit.
    pub(super) fn was_refused(&self) {
        // A count that went on since is the moment of this job too.
        let _ = self.counter.compare_exchange(
            self.moments,
            self.moments + 1,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }
}

#[derive(Debug, Default)]
struct Count {
    /// Its own counter, or the one of its account after
    /// [`RefusedMoments::join`].
    counter: Arc<AtomicU64>,
    /// What the provider reported when it joined its account.
    before: u64,
    /// The count of the account at that moment.
    joined_at: u64,
    joined: bool,
}

impl Count {
    fn reported(&self) -> u64 {
        self.before
            + self
                .counter
                .load(Ordering::Relaxed)
                .saturating_sub(self.joined_at)
    }
}

impl RefusedMoments {
    /// A job begins on this thread, and sends its requests here until the next
    /// one does.
    pub(super) fn a_job_begins(&self) {
        JOB.set(Some(self.began_now()));
    }

    /// A request goes out now: the job that sends it, or the request alone when
    /// no job of this account runs on this thread.
    pub(super) fn sent_by(&self) -> Began {
        let now = self.began_now();
        JOB.with_borrow(|job| {
            job.as_ref()
                .filter(|job| Arc::ptr_eq(&job.counter, &now.counter))
                .cloned()
        })
        .unwrap_or(now)
    }

    fn began_now(&self) -> Began {
        let counter = self.lock().counter.clone();
        Began {
            moments: counter.load(Ordering::Relaxed),
            counter,
        }
    }

    /// The moments so far. It never goes down: at the join it goes on
    /// from what the provider counted alone, and the moments that the
    /// account had before are not new to it.
    pub(super) fn count(&self) -> u64 {
        self.lock().reported()
    }

    pub(super) fn knows_its_account(&self) -> bool {
        self.lock().joined
    }

    /// Counts the moments of `account` from now on, with every other
    /// provider of this process that signs in to it.
    pub(super) fn join(&self, account: &str) {
        let shared = ACCOUNTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(account.to_string())
            .or_default()
            .clone();
        let mut count = self.lock();
        if count.joined {
            return;
        }
        let before = count.reported();
        *count = Count {
            joined_at: shared.load(Ordering::Relaxed),
            counter: shared,
            before,
            joined: true,
        };
    }

    /// Counts alone again, from what the provider reported: a new
    /// sign-in can be of another account. The next check of the cloud
    /// root reads the account again.
    pub(super) fn leave(&self) {
        let mut count = self.lock();
        if !count.joined {
            return;
        }
        let before = count.reported();
        *count = Count {
            before,
            ..Count::default()
        };
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Count> {
        self.count
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
