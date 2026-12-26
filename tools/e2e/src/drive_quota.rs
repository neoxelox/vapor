//! What the requests of a run cost in the quota of Google Drive. The
//! one table of these figures for every dev tool.
//!
//! The figures are Google's and Google can change them. Read on
//! 2026-12-07 from
//! <https://developers.google.com/workspace/drive/api/guides/quotas>:
//! quotas as of May 1, 2026, counted in units for each minute, with
//! 1 000 000 units for a project and 325 000 for each user of a project.

use vapor_providers::{RequestCount, RequestKind};

/// The units that one user of a project may use in a minute.
pub const UNITS_PER_USER_PER_MINUTE: u64 = 325_000;

/// The cost of one request of `kind`, in units.
///
/// The page names a cost for each method. A kind of the provider holds
/// more than one method in two places:
/// - `changes` holds the list of changes (100) and the start token of
///   the feed (5). It counts as a list: the start token is rare.
/// - `upload` holds the start of an upload session (a create, 50) and
///   each part sent to the session. The page names no cost for a part.
///   That it costs 50, as an edit, is an assumption.
pub fn cost(kind: RequestKind) -> u64 {
    match kind {
        RequestKind::List | RequestKind::Changes => 100,
        RequestKind::Download => 200,
        RequestKind::Create | RequestKind::Update | RequestKind::Delete | RequestKind::Upload => 50,
        RequestKind::Get | RequestKind::Other => 5,
    }
}

/// The units of the requests sent, whatever their answer: a request
/// that met a rate limit or failed counts as one that Drive took.
pub fn units(counts: &[RequestCount]) -> u64 {
    counts
        .iter()
        .map(|count| count.sent * cost(count.kind))
        .sum()
}

/// The kind of a request by its name in `vapor status --json`.
pub fn kind_named(name: &str) -> Option<RequestKind> {
    RequestKind::ALL
        .into_iter()
        .find(|kind| kind.wire_name() == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_weigh_each_kind_by_its_cost_and_count_every_answer() {
        let count = |kind, sent, rate_limited, failed| RequestCount {
            kind,
            sent,
            rate_limited,
            failed,
            unanswered: 0,
        };
        let counts = [
            count(RequestKind::List, 3, 1, 0),
            count(RequestKind::Download, 2, 0, 1),
            count(RequestKind::Upload, 4, 0, 0),
            count(RequestKind::Get, 10, 0, 0),
        ];
        assert_eq!(units(&counts), 300 + 400 + 200 + 50);
    }

    #[test]
    fn every_kind_has_its_name_in_the_status() {
        for kind in RequestKind::ALL {
            assert_eq!(kind_named(kind.wire_name()), Some(kind));
        }
        assert_eq!(kind_named("a kind of another build"), None);
    }
}
