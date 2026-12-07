//! The rate-limit answers of a Google account. Drive limits the
//! requests of each user of a project, so every profile that signs in
//! to one account shares that limit. The engine of each profile narrows
//! its lanes at an answer that another profile of the account got.
//!
//! The account is known by the `permissionId` of its user. It stays in
//! this process's memory: it names a person, so it goes in no log,
//! status, or report.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

/// The count of each account that a provider of this process knows.
static ACCOUNTS: LazyLock<Mutex<HashMap<String, Arc<AtomicU64>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The rate-limit answers that one provider reports: its own until it
/// knows its account, then those of the account.
#[derive(Debug, Default)]
pub(super) struct AccountAnswers {
    count: Mutex<Count>,
}

#[derive(Debug, Default)]
struct Count {
    /// Its own counter, or the one of its account after
    /// [`AccountAnswers::join`].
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

impl AccountAnswers {
    pub(super) fn record(&self) {
        self.lock().counter.fetch_add(1, Ordering::Relaxed);
    }

    /// The answers so far. It never goes down: at the join it goes on
    /// from what the provider counted alone, and the answers that the
    /// account had before are not new to it.
    pub(super) fn count(&self) -> u64 {
        self.lock().reported()
    }

    pub(super) fn knows_its_account(&self) -> bool {
        self.lock().joined
    }

    /// Counts the answers of `account` from now on, with every other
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
