//! The requests that a provider sent to its cloud since the daemon
//! started, by what each one did and how the cloud answered. A worker
//! counts as it sends; status reads the counts from memory.

use std::sync::atomic::{AtomicU64, Ordering};

use vapor_shared::constants::request_kind;

/// What a request did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestKind {
    List,
    Get,
    Download,
    Upload,
    Create,
    Update,
    Delete,
    Changes,
    Other,
}

impl RequestKind {
    pub const ALL: [RequestKind; 9] = [
        RequestKind::List,
        RequestKind::Get,
        RequestKind::Download,
        RequestKind::Upload,
        RequestKind::Create,
        RequestKind::Update,
        RequestKind::Delete,
        RequestKind::Changes,
        RequestKind::Other,
    ];

    pub fn wire_name(self) -> &'static str {
        match self {
            RequestKind::List => request_kind::LIST,
            RequestKind::Get => request_kind::GET,
            RequestKind::Download => request_kind::DOWNLOAD,
            RequestKind::Upload => request_kind::UPLOAD,
            RequestKind::Create => request_kind::CREATE,
            RequestKind::Update => request_kind::UPDATE,
            RequestKind::Delete => request_kind::DELETE,
            RequestKind::Changes => request_kind::CHANGES,
            RequestKind::Other => request_kind::OTHER,
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// How the cloud answered a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestAnswer {
    /// Any answer that is no failure.
    Done,
    /// The cloud refused the request for its rate limit or its quota.
    RateLimited,
    /// An answer that is another failure.
    Failed,
    /// No answer came.
    Unanswered,
}

/// The requests of one kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestCount {
    pub kind: RequestKind,
    /// Every request sent, whatever the answer.
    pub sent: u64,
    pub rate_limited: u64,
    /// Another failure, or no answer.
    pub failed: u64,
    /// The ones of `failed` that got no answer.
    pub unanswered: u64,
}

/// The counts of one provider, shared by the threads that send.
#[derive(Debug, Default)]
pub struct RequestCounter {
    sent: [AtomicU64; RequestKind::ALL.len()],
    rate_limited: [AtomicU64; RequestKind::ALL.len()],
    failed: [AtomicU64; RequestKind::ALL.len()],
    unanswered: [AtomicU64; RequestKind::ALL.len()],
}

impl RequestCounter {
    pub fn record(&self, kind: RequestKind, answer: RequestAnswer) {
        let index = kind.index();
        self.sent[index].fetch_add(1, Ordering::Relaxed);
        match answer {
            RequestAnswer::Done => {}
            // Release: a read that sees the answer sees its request.
            RequestAnswer::RateLimited => {
                self.rate_limited[index].fetch_add(1, Ordering::Release);
            }
            RequestAnswer::Failed => {
                self.failed[index].fetch_add(1, Ordering::Release);
            }
            // Failed first: a read finds no more without an answer than
            // failed.
            RequestAnswer::Unanswered => {
                self.failed[index].fetch_add(1, Ordering::Release);
                self.unanswered[index].fetch_add(1, Ordering::Release);
            }
        }
    }

    /// The kinds with a request sent, in the order of [`RequestKind::ALL`].
    pub fn counts(&self) -> Vec<RequestCount> {
        RequestKind::ALL
            .into_iter()
            .filter_map(|kind| {
                let index = kind.index();
                // The answers first, with Acquire: a request counts as
                // sent before its answer does, so `sent` is then at
                // least the answers that were read.
                let unanswered = self.unanswered[index].load(Ordering::Acquire);
                let rate_limited = self.rate_limited[index].load(Ordering::Acquire);
                let failed = self.failed[index].load(Ordering::Acquire);
                let sent = self.sent[index].load(Ordering::Relaxed);
                (sent > 0).then_some(RequestCount {
                    kind,
                    sent,
                    rate_limited,
                    failed,
                    unanswered,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of the statistics hold the kinds by their place.
    #[test]
    fn the_kinds_are_in_the_order_in_which_the_statistics_keep_them() {
        for (place, kind) in RequestKind::ALL.into_iter().enumerate() {
            assert_eq!(kind as usize, place);
            assert_eq!(request_kind::ALL[place], kind.wire_name());
        }
    }
}
